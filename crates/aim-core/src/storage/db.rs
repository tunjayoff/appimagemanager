use crate::error::{AimError, Result};
use crate::integration::desktop::UpstreamCommand;
use crate::model::{AppRecord, InstallMode, LaunchProfile};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tracing::info;
use uuid::Uuid;

const CURRENT_SCHEMA_VERSION: i32 = 3;

/// Selects the columns in the order that [`map_row`] expects.
const SELECT_APPS: &str = "SELECT id, slug, name, version, comment, categories_json,
        install_mode_json, install_path, executable_path, bin_symlink, desktop_file, icon_name,
        installed_icons_json, source_sha256, file_size, update_info, custom_update_repo,
        launch_profile_json, installed_at, updated_at, exec_args_json, exec_env_json,
        recommended_qt_xcb
    FROM apps";

/// How long to wait for another process that holds a database lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// SQLite-backed persistent store for managed AppImages (WAL mode).
#[derive(Debug)]
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Opens (or initializes) the SQLite database at `path` and runs pending migrations.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        enable_wal(&conn)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        let mut db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    /// Opens an in-memory database (useful for unit tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let mut db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&mut self) -> Result<()> {
        let current = schema_version(&self.conn)?;
        if current > CURRENT_SCHEMA_VERSION {
            return Err(AimError::Operation(format!(
                "database schema version {current} is newer than supported version {CURRENT_SCHEMA_VERSION}; upgrade AppImage Manager to open this database"
            )));
        }
        if current == CURRENT_SCHEMA_VERSION {
            return Ok(());
        }
        let txn = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another process may have migrated while we waited for the write lock.
        let version = schema_version(&txn)?;
        if version > CURRENT_SCHEMA_VERSION {
            return Err(AimError::Operation(format!(
                "database schema version {version} is newer than supported version {CURRENT_SCHEMA_VERSION}; upgrade AppImage Manager to open this database"
            )));
        }
        if version == CURRENT_SCHEMA_VERSION {
            return Ok(());
        }

        if version < 1 {
            info!("Initializing SQLite schema v1");
            txn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS apps (
                    id                  TEXT PRIMARY KEY,
                    slug                TEXT NOT NULL UNIQUE,
                    name                TEXT NOT NULL,
                    version             TEXT NOT NULL,
                    comment             TEXT NOT NULL DEFAULT '',
                    categories_json     TEXT NOT NULL DEFAULT '[]',
                    install_mode_json   TEXT NOT NULL,
                    install_path        TEXT NOT NULL,
                    executable_path     TEXT NOT NULL,
                    bin_symlink         TEXT,
                    desktop_file        TEXT,
                    icon_name           TEXT,
                    installed_icons_json TEXT NOT NULL DEFAULT '[]',
                    source_sha256       TEXT,
                    file_size           INTEGER NOT NULL DEFAULT 0,
                    update_info         TEXT,
                    custom_update_repo  TEXT,
                    launch_profile_json TEXT NOT NULL DEFAULT '{}',
                    installed_at        TEXT NOT NULL,
                    updated_at          TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_apps_slug ON apps(slug);
                CREATE INDEX IF NOT EXISTS idx_apps_install_path ON apps(install_path);
                ",
            )?;
        }
        if version < 2 {
            info!("Migrating SQLite schema to v2");
            txn.execute_batch(
                "
                ALTER TABLE apps ADD COLUMN exec_args_json TEXT NOT NULL DEFAULT '[]';
                ALTER TABLE apps ADD COLUMN exec_env_json TEXT NOT NULL DEFAULT '{}';
                ",
            )?;
            backfill_upstream_commands(&txn)?;
        }
        if version < 3 {
            info!("Migrating SQLite schema to v3");
            txn.execute_batch(
                "
                ALTER TABLE apps ADD COLUMN recommended_qt_xcb INTEGER NOT NULL DEFAULT 0;
                ",
            )?;
            backfill_recommended_qt_xcb(&txn)?;
        }

        txn.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
        txn.commit()?;
        Ok(())
    }

    /// Inserts or replaces an application record atomically.
    pub fn upsert_app(&self, record: &AppRecord) -> Result<()> {
        let categories_json = serde_json::to_string(&record.categories)
            .map_err(|e| AimError::Serialization(e.to_string()))?;
        let install_mode_json = serde_json::to_string(&record.install_mode)
            .map_err(|e| AimError::Serialization(e.to_string()))?;
        let installed_icons_json = serde_json::to_string(&record.installed_icons)
            .map_err(|e| AimError::Serialization(e.to_string()))?;
        let launch_profile_json = serde_json::to_string(&record.launch_profile)
            .map_err(|e| AimError::Serialization(e.to_string()))?;
        let exec_args_json = serde_json::to_string(&record.exec_args)
            .map_err(|e| AimError::Serialization(e.to_string()))?;
        let exec_env_json = serde_json::to_string(&record.exec_env)
            .map_err(|e| AimError::Serialization(e.to_string()))?;

        let file_size_i64 = i64::try_from(record.file_size).unwrap_or(i64::MAX);

        self.conn.execute(
            "
            INSERT INTO apps (
                id, slug, name, version, comment, categories_json, install_mode_json,
                install_path, executable_path, bin_symlink, desktop_file, icon_name,
                installed_icons_json, source_sha256, file_size, update_info,
                custom_update_repo, launch_profile_json, installed_at, updated_at,
                exec_args_json, exec_env_json, recommended_qt_xcb
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16,
                ?17, ?18, ?19, ?20,
                ?21, ?22, ?23
            )
            ON CONFLICT(id) DO UPDATE SET
                slug = excluded.slug,
                name = excluded.name,
                version = excluded.version,
                comment = excluded.comment,
                categories_json = excluded.categories_json,
                install_mode_json = excluded.install_mode_json,
                install_path = excluded.install_path,
                executable_path = excluded.executable_path,
                bin_symlink = excluded.bin_symlink,
                desktop_file = excluded.desktop_file,
                icon_name = excluded.icon_name,
                installed_icons_json = excluded.installed_icons_json,
                source_sha256 = excluded.source_sha256,
                file_size = excluded.file_size,
                update_info = excluded.update_info,
                custom_update_repo = excluded.custom_update_repo,
                launch_profile_json = excluded.launch_profile_json,
                exec_args_json = excluded.exec_args_json,
                exec_env_json = excluded.exec_env_json,
                recommended_qt_xcb = excluded.recommended_qt_xcb,
                updated_at = excluded.updated_at
            ",
            params![
                record.id.to_string(),
                record.slug,
                record.name,
                record.version,
                record.comment,
                categories_json,
                install_mode_json,
                record.install_path.to_string_lossy(),
                record.executable_path.to_string_lossy(),
                record
                    .bin_symlink
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                record
                    .desktop_file
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                record.icon_name,
                installed_icons_json,
                record.source_sha256,
                file_size_i64,
                record.update_info,
                record.custom_update_repo,
                launch_profile_json,
                record.installed_at.to_rfc3339(),
                record.updated_at.to_rfc3339(),
                exec_args_json,
                exec_env_json,
                record.recommended_qt_xcb,
            ],
        )?;
        Ok(())
    }

    /// Updates only the launch profile and custom update repository of an existing app record
    /// without overwriting install paths, metadata, or `updated_at`.
    pub fn update_launch_profile(
        &self,
        id: Uuid,
        launch_profile: &LaunchProfile,
        custom_update_repo: Option<&str>,
    ) -> Result<bool> {
        let launch_profile_json = serde_json::to_string(launch_profile)
            .map_err(|e| AimError::Serialization(e.to_string()))?;
        let affected = self.conn.execute(
            "UPDATE apps
             SET launch_profile_json = ?2,
                 custom_update_repo = ?3
             WHERE id = ?1",
            params![id.to_string(), launch_profile_json, custom_update_repo],
        )?;
        Ok(affected > 0)
    }

    pub fn list_apps(&self) -> Result<Vec<AppRecord>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{SELECT_APPS} ORDER BY name COLLATE NOCASE ASC"))?;
        let rows = stmt.query_map([], map_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_by_id(&self, id: Uuid) -> Result<Option<AppRecord>> {
        let mut stmt = self.conn.prepare(&format!("{SELECT_APPS} WHERE id = ?1"))?;
        stmt.query_row(params![id.to_string()], map_row)
            .optional()
            .map_err(AimError::from)
    }

    pub fn get_by_slug(&self, slug: &str) -> Result<Option<AppRecord>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{SELECT_APPS} WHERE slug = ?1"))?;
        stmt.query_row(params![slug], map_row)
            .optional()
            .map_err(AimError::from)
    }

    /// Finds an app by UUID, exact slug, or case-insensitive name.
    ///
    /// Names are compared here because SQLite's `lower()` only knows ASCII. An exact spelling
    /// wins over one that differs in case, which wins over one that differs in the dot of an `i`.
    pub fn find_by_query(&self, query: &str) -> Result<Option<AppRecord>> {
        if let Ok(uuid) = Uuid::parse_str(query)
            && let Some(app) = self.get_by_id(uuid)?
        {
            return Ok(Some(app));
        }
        if let Some(app) = self.get_by_slug(query)? {
            return Ok(Some(app));
        }
        let mut apps = self.list_apps()?;
        let found = apps
            .iter()
            .position(|app| app.name == query)
            .or_else(|| {
                let lower = query.to_lowercase();
                apps.iter().position(|app| app.name.to_lowercase() == lower)
            })
            .or_else(|| {
                let folded = fold_name(query);
                apps.iter().position(|app| fold_name(&app.name) == folded)
            });
        Ok(found.map(|index| apps.swap_remove(index)))
    }

    pub fn delete_app(&self, id: Uuid) -> Result<bool> {
        let affected = self
            .conn
            .execute("DELETE FROM apps WHERE id = ?1", params![id.to_string()])?;
        Ok(affected > 0)
    }
}

/// Switches to WAL mode, which is persistent and therefore only contended on first use.
///
/// SQLite does not honour the busy timeout for this step when several processes open a new
/// database at once: it fails immediately to avoid a deadlock, so waiting is up to us.
fn enable_wal(conn: &Connection) -> Result<()> {
    let deadline = Instant::now() + BUSY_TIMEOUT;
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Err(e)
                if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return Ok(result?),
        }
    }
}

fn schema_version(conn: &Connection) -> Result<i32> {
    Ok(conn.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

/// Recovers the upstream command of apps installed before it was stored in the database. Their
/// desktop entries still contain the original `Exec=` value.
fn backfill_upstream_commands(conn: &Connection) -> Result<()> {
    let entries: Vec<(String, String)> = conn
        .prepare("SELECT id, desktop_file FROM apps WHERE desktop_file IS NOT NULL")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, desktop_file) in entries {
        let Some(command) = std::fs::read_to_string(&desktop_file)
            .ok()
            .and_then(|content| UpstreamCommand::from_managed_entry(&content))
        else {
            continue;
        };
        let args_json = serde_json::to_string(&command.args)
            .map_err(|e| AimError::Serialization(e.to_string()))?;
        let env_json = serde_json::to_string(&command.env)
            .map_err(|e| AimError::Serialization(e.to_string()))?;
        conn.execute(
            "UPDATE apps SET exec_args_json = ?2, exec_env_json = ?3 WHERE id = ?1",
            params![id, args_json, env_json],
        )?;
    }
    Ok(())
}

/// Seeds `recommended_qt_xcb` for pre-v3 rows that already had `force_qt_xcb` enabled.
fn backfill_recommended_qt_xcb(conn: &Connection) -> Result<()> {
    let entries: Vec<(String, String)> = conn
        .prepare("SELECT id, launch_profile_json FROM apps")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, profile_json) in entries {
        if serde_json::from_str::<LaunchProfile>(&profile_json).is_ok_and(|p| p.force_qt_xcb) {
            conn.execute(
                "UPDATE apps SET recommended_qt_xcb = 1 WHERE id = ?1",
                params![id],
            )?;
        }
    }
    Ok(())
}

/// Case-folds a name and treats the Turkish `I`/`ı` and `İ`/`i` pairs as one letter, so a name
/// is found whichever keyboard layout or locale it was typed with.
fn fold_name(name: &str) -> String {
    name.to_lowercase()
        .chars()
        // Lowercasing `İ` yields `i` followed by a combining dot.
        .filter(|c| *c != '\u{307}')
        .map(|c| if c == 'ı' { 'i' } else { c })
        .collect()
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AppRecord> {
    let id_str: String = row.get(0)?;
    let id = Uuid::parse_str(&id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;

    let slug: String = row.get(1)?;
    let name: String = row.get(2)?;

    let categories_json: String = row.get(5)?;
    let categories: Vec<String> = serde_json::from_str(&categories_json).unwrap_or_default();

    let install_mode_json: String = row.get(6)?;
    let install_mode: InstallMode = serde_json::from_str(&install_mode_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "corrupt install_mode_json for app '{name}' ({slug}): {e}; inspect or delete this row in apps.db"
                ),
            )),
        )
    })?;

    let icons_json: String = row.get(12)?;
    let installed_icons: Vec<PathBuf> = serde_json::from_str(&icons_json).unwrap_or_default();

    let profile_json: String = row.get(17)?;
    let launch_profile: LaunchProfile = serde_json::from_str(&profile_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            17,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "corrupt launch_profile_json for app '{name}' ({slug}): {e}; inspect or delete this row in apps.db"
                ),
            )),
        )
    })?;

    let exec_args_json: String = row.get(20)?;
    let exec_args: Vec<String> = serde_json::from_str(&exec_args_json).unwrap_or_default();

    let exec_env_json: String = row.get(21)?;
    let exec_env: BTreeMap<String, String> =
        serde_json::from_str(&exec_env_json).unwrap_or_default();
    let recommended_qt_xcb: bool = row.get(22)?;

    let installed_at_str: String = row.get(18)?;
    let installed_at = DateTime::parse_from_rfc3339(&installed_at_str)
        .map_or_else(|_| Utc::now(), |dt| dt.with_timezone(&Utc));

    let updated_at_str: String = row.get(19)?;
    let updated_at = DateTime::parse_from_rfc3339(&updated_at_str)
        .map_or_else(|_| Utc::now(), |dt| dt.with_timezone(&Utc));

    let file_size_i64: i64 = row.get(14)?;

    Ok(AppRecord {
        id,
        slug,
        name,
        version: row.get(3)?,
        comment: row.get(4)?,
        categories,
        install_mode,
        install_path: PathBuf::from(row.get::<_, String>(7)?),
        executable_path: PathBuf::from(row.get::<_, String>(8)?),
        bin_symlink: row.get::<_, Option<String>>(9)?.map(PathBuf::from),
        desktop_file: row.get::<_, Option<String>>(10)?.map(PathBuf::from),
        icon_name: row.get(11)?,
        installed_icons,
        source_sha256: row.get(13)?,
        file_size: u64::try_from(file_size_i64).unwrap_or(0),
        update_info: row.get(15)?,
        custom_update_repo: row.get(16)?,
        exec_args,
        exec_env,
        recommended_qt_xcb,
        launch_profile,
        installed_at,
        updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_first_opens_do_not_fail() {
        for _ in 0..20 {
            let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
            let path = tmp.path().join("apps.db");
            let results: Vec<Result<Vec<AppRecord>>> = std::thread::scope(|scope| {
                let workers: Vec<_> = (0..8)
                    .map(|_| scope.spawn(|| Database::open(&path).and_then(|db| db.list_apps())))
                    .collect();
                workers
                    .into_iter()
                    .map(|w| w.join().unwrap_or_else(|_| panic!("worker panicked")))
                    .collect()
            });
            for result in results {
                assert!(result.is_ok(), "{result:?}");
            }
        }
    }

    /// The `apps` table as created by the first releases of v2.
    const SCHEMA_V1: &str = "
        CREATE TABLE apps (
            id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
            version TEXT NOT NULL, comment TEXT NOT NULL DEFAULT '',
            categories_json TEXT NOT NULL DEFAULT '[]', install_mode_json TEXT NOT NULL,
            install_path TEXT NOT NULL, executable_path TEXT NOT NULL, bin_symlink TEXT,
            desktop_file TEXT, icon_name TEXT, installed_icons_json TEXT NOT NULL DEFAULT '[]',
            source_sha256 TEXT, file_size INTEGER NOT NULL DEFAULT 0, update_info TEXT,
            custom_update_repo TEXT, launch_profile_json TEXT NOT NULL DEFAULT '{}',
            installed_at TEXT NOT NULL, updated_at TEXT NOT NULL
        );
        PRAGMA user_version = 1;";

    #[test]
    fn schema_v1_databases_are_migrated_and_recover_upstream_flags() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let path = tmp.path().join("apps.db");
        let entry = tmp.path().join("demo.desktop");
        let written = std::fs::write(
            &entry,
            "[Desktop Entry]\nExec=/bin/demo --mine\n\
             X-AppImageManager-OriginalExec=env FOO=bar demo --no-sandbox %U\n",
        );
        assert!(written.is_ok());

        let conn = Connection::open(&path).unwrap_or_else(|e| panic!("open: {e}"));
        assert!(conn.execute_batch(SCHEMA_V1).is_ok());
        let desktop_files = [
            Some(entry.to_string_lossy().into_owned()),
            Some("/no/such.desktop".to_owned()),
            None,
        ];
        let profiles = [
            "{\"extra_args\":[\"--mine\"],\"force_qt_xcb\":true}",
            "{\"extra_args\":[\"--mine\"]}",
            "{\"extra_args\":[\"--mine\"]}",
        ];
        for (n, (desktop_file, profile_json)) in
            desktop_files.iter().zip(profiles.iter()).enumerate()
        {
            let inserted = conn.execute(
                "INSERT INTO apps (id, slug, name, version, install_mode_json, install_path,
                                   executable_path, desktop_file, launch_profile_json,
                                   installed_at, updated_at)
                 VALUES (?1, ?2, ?2, '1', '{\"type\":\"library\"}', '/x', '/x', ?3,
                         ?4, '2026-01-01T00:00:00Z',
                         '2026-01-01T00:00:00Z')",
                params![
                    Uuid::from_u128(n as u128).to_string(),
                    format!("app{n}"),
                    desktop_file,
                    profile_json
                ],
            );
            assert_eq!(inserted.ok(), Some(1));
        }
        drop(conn);

        // Several processes may start right after the update.
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let opened = Database::open(&path);
                    assert!(opened.is_ok(), "{opened:?}");
                });
            }
        });

        let apps = Database::open(&path)
            .and_then(|db| {
                assert_eq!(schema_version(&db.conn)?, CURRENT_SCHEMA_VERSION);
                db.list_apps()
            })
            .unwrap_or_else(|e| panic!("list: {e}"));
        assert_eq!(apps.len(), 3);
        assert!(
            apps.iter()
                .all(|a| a.launch_profile.extra_args == ["--mine"])
        );
        assert_eq!(apps[0].exec_args, ["--no-sandbox"]);
        assert_eq!(apps[0].exec_env.get("FOO").map(String::as_str), Some("bar"));
        assert!(apps[0].recommended_qt_xcb);
        for app in &apps[1..] {
            assert!(app.exec_args.is_empty() && app.exec_env.is_empty());
            assert!(!app.recommended_qt_xcb);
        }
    }

    #[test]
    fn corrupt_mode_or_profile_json_fails_closed() {
        let db = Database::open_in_memory().unwrap_or_else(|e| panic!("open: {e}"));
        let id = Uuid::new_v4();
        let inserted = db.conn.execute(
            "INSERT INTO apps (id, slug, name, version, install_mode_json, install_path,
                               executable_path, launch_profile_json, installed_at, updated_at)
             VALUES (?1, 'demo', 'Demo', '1', '{\"type\":\"library\"}', '/x', '/x',
                     '{\"sandbox\":{\"enabled\":true,\"allow_network\":\"bad\"}}',
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![id.to_string()],
        );
        assert_eq!(inserted.ok(), Some(1));
        let err = db
            .get_by_id(id)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("Demo") && err.contains("demo"), "{err}");
        assert!(matches!(db.list_apps(), Err(AimError::Database(_))));

        // Fix profile, corrupt install_mode_json: must also fail closed rather than becoming Library.
        let fixed = db.conn.execute(
            "UPDATE apps SET launch_profile_json = '{}', install_mode_json = '{\"type\":\"future\"}' WHERE id = ?1",
            params![id.to_string()],
        );
        assert_eq!(fixed.ok(), Some(1));
        assert!(matches!(db.get_by_id(id), Err(AimError::Database(_))));
    }

    #[test]
    fn newer_schema_version_is_rejected() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let path = tmp.path().join("future.db");
        let db = Database::open(&path).unwrap_or_else(|e| panic!("open: {e}"));
        assert!(
            db.conn
                .pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION + 1)
                .is_ok()
        );
        drop(db);
        let reopened = Database::open(&path);
        assert!(matches!(reopened, Err(AimError::Operation(_))));
    }

    #[test]
    fn update_launch_profile_modifies_only_profile_and_repo() {
        let db = Database::open_in_memory().unwrap_or_else(|e| panic!("open: {e}"));
        let id = Uuid::new_v4();
        let record = AppRecord {
            id,
            slug: "demo".into(),
            name: "Demo".into(),
            version: "2.0".into(),
            comment: "desc".into(),
            categories: vec!["Utility".into()],
            install_mode: InstallMode::Library,
            install_path: PathBuf::from("/lib/demo.AppImage"),
            executable_path: PathBuf::from("/lib/demo.AppImage"),
            bin_symlink: None,
            desktop_file: None,
            icon_name: None,
            installed_icons: Vec::new(),
            source_sha256: Some("abc".into()),
            file_size: 42,
            update_info: None,
            custom_update_repo: None,
            exec_args: vec!["--flag".into()],
            exec_env: BTreeMap::new(),
            recommended_qt_xcb: true,
            launch_profile: LaunchProfile::default(),
            installed_at: Utc::now(),
            updated_at: Utc::now(),
        };
        assert!(db.upsert_app(&record).is_ok());

        let mut profile = LaunchProfile::default();
        profile.sandbox.enabled = true;
        profile.extra_args = vec!["--extra".into()];
        let original_updated_at = record.updated_at;
        let updated = db
            .update_launch_profile(id, &profile, Some("owner/repo"))
            .unwrap_or_else(|e| panic!("update: {e}"));
        assert!(updated);

        let loaded = db
            .get_by_id(id)
            .unwrap_or_else(|e| panic!("get: {e}"))
            .unwrap_or_else(|| panic!("missing record"));
        assert_eq!(loaded.launch_profile, profile);
        assert_eq!(loaded.custom_update_repo.as_deref(), Some("owner/repo"));
        assert_eq!(loaded.version, "2.0");
        assert_eq!(loaded.updated_at, original_updated_at);
        assert!(loaded.recommended_qt_xcb);
    }
}

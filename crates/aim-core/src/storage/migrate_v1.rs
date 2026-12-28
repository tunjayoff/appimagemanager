use crate::appimage::inspect::derive_slug;
use crate::error::{AimError, Result};
use crate::model::{
    AppRecord, DefaultInstallMode, InstallMode, LaunchProfile, Settings, ThemePreference,
};
use crate::paths::{AppPaths, normalize_path};
use crate::storage::db::Database;
use crate::storage::lock::OperationLock;
use crate::storage::settings::save_settings;
use chrono::{DateTime, Local, NaiveDateTime, Utc};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
struct V1Database {
    #[serde(default)]
    installed_apps: Vec<V1AppEntry>,
}

#[derive(Debug, Deserialize)]
struct V1AppEntry {
    id: Option<String>,
    name: Option<String>,
    name_sanitized: Option<String>,
    version: Option<String>,
    install_path: Option<String>,
    executable_path: Option<String>,
    appimage_path: Option<String>,
    desktop_file_path: Option<String>,
    executable_symlink: Option<String>,
    icon_name: Option<String>,
    icon_path: Option<String>,
    install_mode: Option<String>,
    management_type: Option<String>,
    requires_root: Option<bool>,
    install_date: Option<String>,
    date_added: Option<String>,
}

#[derive(Debug, Deserialize)]
struct V1Settings {
    language: Option<String>,
    default_install_mode: Option<String>,
    dark_mode: Option<bool>,
}

/// Performs a safe, non-destructive one-time migration from Python v1 JSON files to v2 SQLite/TOML.
///
/// Original v1 files are renamed with a `.v1.bak` suffix so user data is never lost.
pub fn migrate_v1_if_present(paths: &AppPaths, db: &Database) -> Result<usize> {
    let mut imported_apps = 0usize;
    if !paths.v1_installed_json.is_file() && !paths.v1_settings_json.is_file() {
        return Ok(imported_apps);
    }
    let _lock = OperationLock::acquire(paths)?;

    let mut installed_error: Option<AimError> = None;
    if paths.v1_installed_json.is_file() {
        match std::fs::read_to_string(&paths.v1_installed_json) {
            Ok(raw) => match serde_json::from_str::<V1Database>(&raw) {
                Ok(v1_db) => {
                    for entry in v1_db.installed_apps {
                        let Some(mut record) = convert_v1_entry(entry, paths) else {
                            continue;
                        };
                        if db.get_by_id(record.id)?.is_some() {
                            continue;
                        }
                        if db.get_by_slug(&record.slug)?.is_some() {
                            let unique = unique_slug_for_db(&record.slug, db)?;
                            warn!(
                                "v1 slug '{}' collided with an existing record; importing '{}' as '{unique}'",
                                record.slug, record.name
                            );
                            record.slug = unique;
                        }
                        db.upsert_app(&record)?;
                        imported_apps += 1;
                    }
                    let backup = paths.v1_installed_json.with_extension("json.v1.bak");
                    if let Err(e) = std::fs::rename(&paths.v1_installed_json, &backup) {
                        warn!("Could not back up v1 installed.json: {e}");
                    } else {
                        info!(
                            "Migrated {imported_apps} app(s) from v1 database; backup at {}",
                            backup.display()
                        );
                    }
                }
                Err(e) => {
                    warn!("Quarantining malformed v1 installed.json: {e}");
                    let corrupt = paths.v1_installed_json.with_extension("json.v1.corrupt");
                    if let Err(rename_err) = std::fs::rename(&paths.v1_installed_json, &corrupt) {
                        warn!("Could not quarantine malformed v1 installed.json: {rename_err}");
                    }
                    installed_error = Some(AimError::Serialization(format!(
                        "malformed v1 installed.json (moved to {}): {e}",
                        corrupt.display()
                    )));
                }
            },
            Err(e) => {
                warn!("Could not read v1 installed.json: {e}");
                let corrupt = paths.v1_installed_json.with_extension("json.v1.corrupt");
                if let Err(rename_err) = std::fs::rename(&paths.v1_installed_json, &corrupt) {
                    warn!("Could not quarantine unreadable v1 installed.json: {rename_err}");
                }
                installed_error = Some(AimError::Operation(format!(
                    "could not read v1 installed.json (moved to {}): {e}",
                    corrupt.display()
                )));
            }
        }
    }

    if paths.v1_settings_json.is_file() {
        if paths.settings_file.is_file() {
            let backup = paths.v1_settings_json.with_extension("json.v1.bak");
            if let Err(e) = std::fs::rename(&paths.v1_settings_json, &backup) {
                warn!("Could not back up superseded v1 settings.json: {e}");
            } else {
                info!(
                    "v2 settings.toml already exists; backed up v1 settings.json to {}",
                    backup.display()
                );
            }
        } else if let Ok(raw) = std::fs::read_to_string(&paths.v1_settings_json) {
            match serde_json::from_str::<V1Settings>(&raw) {
                Ok(v1_set) => {
                    let mut settings = Settings::default();
                    if let Some(lang) = v1_set.language {
                        settings.language = lang;
                    }
                    if let Some(dark) = v1_set.dark_mode {
                        settings.theme = if dark {
                            ThemePreference::Dark
                        } else {
                            ThemePreference::Light
                        };
                    }
                    if let Some(mode) = v1_set.default_install_mode.as_deref() {
                        settings.default_install_mode = match mode {
                            "system" => DefaultInstallMode::ExtractSystem,
                            "user" => DefaultInstallMode::ExtractUser,
                            _ => DefaultInstallMode::Library,
                        };
                    }
                    save_settings(&paths.settings_file, &settings)?;
                    let backup = paths.v1_settings_json.with_extension("json.v1.bak");
                    let _ = std::fs::rename(&paths.v1_settings_json, backup);
                    info!("Migrated v1 settings.json to settings.toml");
                }
                Err(e) => {
                    warn!("Quarantining malformed v1 settings.json: {e}");
                    let corrupt = paths.v1_settings_json.with_extension("json.v1.corrupt");
                    let _ = std::fs::rename(&paths.v1_settings_json, corrupt);
                }
            }
        }
    }

    if let Some(err) = installed_error {
        return Err(err);
    }

    Ok(imported_apps)
}

fn unique_slug_for_db(base: &str, db: &Database) -> Result<String> {
    const MAX_LEN: usize = 80;
    for n in 2u32.. {
        let suffix = format!("-{n}");
        let max_prefix = MAX_LEN.saturating_sub(suffix.len());
        let prefix = base
            .get(..base.len().min(max_prefix))
            .unwrap_or(base)
            .trim_end_matches('-');
        let candidate = format!("{prefix}{suffix}");
        if db.get_by_slug(&candidate)?.is_none() {
            return Ok(candidate);
        }
    }
    Ok(format!("{base}-migrated"))
}

fn is_inside_dir(path: &Path, dir: &Path) -> bool {
    path.starts_with(dir) || normalize_path(path).starts_with(normalize_path(dir))
}

/// v1 stored `datetime.now().isoformat()`: local time without an offset.
fn parse_v1_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let raw = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(raw, format).ok())
        .and_then(|naive| naive.and_local_timezone(Local).earliest())
        .map(|dt| dt.with_timezone(&Utc))
}

/// Finds the icons that v1 copied to `<size>/apps/<icon_name>.<ext>` without recording them.
fn find_v1_icons(hicolor_dir: &Path, icon_name: &str) -> Vec<PathBuf> {
    let mut icons: Vec<PathBuf> = std::fs::read_dir(hicolor_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|size| std::fs::read_dir(size.path().join("apps")).ok())
        .flat_map(Iterator::flatten)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_stem().is_some_and(|stem| stem == icon_name)
                && path
                    .extension()
                    .is_some_and(|ext| ext == "png" || ext == "svg" || ext == "svgz")
        })
        .collect();
    icons.sort();
    icons
}

fn convert_v1_entry(entry: V1AppEntry, paths: &AppPaths) -> Option<AppRecord> {
    let name = entry.name?.trim().to_owned();
    if name.is_empty() {
        return None;
    }
    let id = entry
        .id
        .as_deref()
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or_else(Uuid::new_v4);

    let install_path = entry
        .install_path
        .or(entry.appimage_path.clone())
        .map(PathBuf::from)?;
    let source_file = entry
        .appimage_path
        .as_deref()
        .map_or(&*install_path, Path::new);
    let slug = derive_slug(&name, source_file, &id.simple().to_string());
    let executable_path = entry
        .executable_path
        .map_or_else(|| install_path.clone(), PathBuf::from);

    let install_mode = if entry.requires_root.unwrap_or(false)
        || entry.install_mode.as_deref() == Some("system")
    {
        InstallMode::ExtractSystem
    } else if entry.management_type.as_deref() == Some("registered") {
        if is_inside_dir(&install_path, &paths.v1_legacy_library_dir)
            || is_inside_dir(&install_path, &paths.library_dir)
        {
            InstallMode::Library
        } else {
            InstallMode::RegisterInPlace
        }
    } else if entry.install_mode.as_deref() == Some("custom") {
        let dir = install_path.parent().unwrap_or(&install_path).to_path_buf();
        InstallMode::Custom { dir }
    } else {
        InstallMode::ExtractUser
    };

    let installed_at = entry
        .install_date
        .or(entry.date_added)
        .as_deref()
        .and_then(parse_v1_timestamp)
        .unwrap_or_else(Utc::now);

    let bin_symlink = entry.executable_symlink.map(PathBuf::from);
    let installed_icons = if let Some(path) = entry.icon_path {
        vec![PathBuf::from(path)]
    } else if install_mode.requires_root() {
        // These went to the system theme, where a package may own an icon of the same name.
        Vec::new()
    } else {
        // Without an icon name v1 used its sanitized app name, like it did for the launcher.
        let launcher = bin_symlink
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str());
        let icon_name = [entry.icon_name.as_deref(), entry.name_sanitized.as_deref()]
            .into_iter()
            .chain([launcher])
            .flatten()
            .find(|name| !name.is_empty())
            .unwrap_or(&slug);
        find_v1_icons(&paths.user_hicolor_dir, icon_name)
    };

    Some(AppRecord {
        id,
        slug,
        name,
        version: entry.version.unwrap_or_else(|| "unknown".to_owned()),
        comment: String::new(),
        categories: vec!["Utility".to_owned()],
        install_mode,
        install_path,
        executable_path,
        bin_symlink,
        desktop_file: entry.desktop_file_path.map(PathBuf::from),
        icon_name: entry.icon_name,
        installed_icons,
        source_sha256: None,
        file_size: 0,
        update_info: None,
        custom_update_repo: None,
        // Lost: v1 dropped the flags and did not record the original command.
        exec_args: Vec::new(),
        exec_env: BTreeMap::new(),
        recommended_qt_xcb: false,
        launch_profile: LaunchProfile::default(),
        installed_at,
        updated_at: installed_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_timestamps_are_read_as_local_time() {
        for raw in [
            "2025-03-04T05:06:07.123456",
            "2025-03-04T05:06:07",
            "2025-03-04 05:06:07",
        ] {
            let local = parse_v1_timestamp(raw).map(|dt| dt.with_timezone(&Local));
            assert_eq!(
                local.map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string()),
                Some("2025-03-04 05:06:07".to_owned())
            );
        }
        assert_eq!(
            parse_v1_timestamp("2025-03-04T05:06:07+03:00").map(|dt| dt.to_rfc3339()),
            Some("2025-03-04T02:06:07+00:00".to_owned())
        );
        assert!(parse_v1_timestamp("yesterday").is_none());
    }
}

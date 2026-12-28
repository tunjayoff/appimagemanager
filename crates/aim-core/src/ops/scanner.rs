use crate::error::Result;
use crate::integration::desktop::{
    extract_managed_id, is_managed_desktop_content, remove_user_desktop_entry,
};
use crate::model::{AppHealth, AppRecord, InstallMode, LeftoverItem, LeftoverKind};
use crate::ops::transaction::{is_staging_name, remove_abandoned_staging, remove_any};
use crate::paths::{
    AppPaths, MANAGED_MARKER_FILE, SYSTEM_APPS_DIR, SYSTEM_APPS_DIR_V1, SYSTEM_DESKTOP_DIR,
    is_appimage_filename, normalize_path,
};
use crate::privilege::{PrivilegedPlan, run_privileged_plan};
use crate::storage::{Database, OperationLock};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::warn;
use uuid::Uuid;
use walkdir::WalkDir;

/// Verifies whether a managed app's files, executable, and desktop entry still exist on disk.
#[must_use]
pub fn check_app_health(app: &AppRecord) -> AppHealth {
    let mut missing = Vec::new();

    if !app.install_path.exists() {
        missing.push(app.install_path.clone());
    }
    if app.executable_path != app.install_path && !app.executable_path.exists() {
        missing.push(app.executable_path.clone());
    }
    if let Some(bin) = &app.bin_symlink
        && !bin.exists()
    {
        missing.push(bin.clone());
    }
    if let Some(desktop) = &app.desktop_file
        && !desktop.exists()
    {
        missing.push(desktop.clone());
    }

    if missing.is_empty() {
        AppHealth::Ok
    } else {
        AppHealth::MissingFiles { missing }
    }
}

/// Bytes that an app occupies in storage managed by us.
///
/// `AppRecord::file_size` is the size of the source AppImage, which differs a lot from the size
/// of an extracted app. A registered file belongs to the user and therefore counts as zero.
#[must_use]
pub fn disk_usage(app: &AppRecord) -> u64 {
    if app.install_mode == InstallMode::RegisterInPlace {
        0
    } else {
        compute_path_size(&app.install_path)
    }
}

/// Scans managed installation directories, XDG application directories and sandbox homes for
/// untracked remnants and orphaned `.desktop` entries.
///
/// Callers must not remove items without asking unless [`LeftoverItem::is_auto_cleanable`].
///
/// Temporary files of killed installs are deleted rather than reported, unless an operation is
/// running right now.
pub fn scan_maintenance(paths: &AppPaths, db: &Database) -> Result<Vec<LeftoverItem>> {
    if let Some(lock) = OperationLock::try_acquire(paths) {
        remove_abandoned_staging(paths, &lock);
    }
    let apps = db.list_apps()?;
    let user_app_ids: HashSet<Uuid> = apps.iter().map(|a| a.id).collect();
    let system_app_ids: HashSet<Uuid> = apps
        .iter()
        .filter(|a| a.install_mode.requires_root())
        .map(|a| a.id)
        .collect();
    let known_install_paths: HashSet<PathBuf> = apps
        .iter()
        .map(|a| normalize_path(&a.install_path))
        .collect();
    let known_desktop_paths: HashSet<PathBuf> = apps
        .iter()
        .filter_map(|a| a.desktop_file.as_ref().map(|p| normalize_path(p)))
        .collect();

    let mut items = Vec::new();

    // 1. Scan user and system managed app directories for untracked subdirectories.
    // Legacy v1 directories are never marked auto-cleanable because v1 records may have been
    // skipped or not yet migrated.
    let app_roots: Vec<(PathBuf, bool, bool)> = vec![
        (paths.user_apps_dir.clone(), false, false),
        (paths.v1_legacy_apps_dir.clone(), false, true),
        (PathBuf::from(SYSTEM_APPS_DIR), true, false),
        (PathBuf::from(SYSTEM_APPS_DIR_V1), true, true),
    ];

    for (root, requires_root, is_legacy_v1) in app_roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // A staging directory that is still here may belong to a running install.
            if !path.is_dir() || is_staging_name(&entry.file_name()) {
                continue;
            }
            if known_install_paths.contains(&normalize_path(&path)) {
                continue;
            }
            let is_marked = !is_legacy_v1
                && path
                    .join(MANAGED_MARKER_FILE)
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file());
            let label = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_owned();
            items.push(LeftoverItem {
                size_bytes: compute_path_size(&path),
                path,
                label,
                kind: if is_marked {
                    LeftoverKind::MarkedInstallDir
                } else {
                    LeftoverKind::UnmarkedInstallDir
                },
                requires_root,
                may_belong_to_other_user: requires_root,
            });
        }
    }

    // 2. Scan both v2 and legacy v1 libraries for AppImages without a record.
    for library_root in [&paths.library_dir, &paths.v1_legacy_library_dir] {
        for entry in fs::read_dir(library_root).into_iter().flatten().flatten() {
            let path = entry.path();
            if !path.is_file()
                || !is_appimage_filename(&path)
                || known_install_paths.contains(&normalize_path(&path))
            {
                continue;
            }
            items.push(LeftoverItem {
                size_bytes: compute_path_size(&path),
                label: entry.file_name().to_string_lossy().into_owned(),
                path,
                kind: LeftoverKind::UntrackedLibraryFile,
                requires_root: false,
                may_belong_to_other_user: false,
            });
        }
    }

    // 3. Scan XDG applications directories for orphaned managed `.desktop` files.
    let desktop_roots: Vec<(PathBuf, bool)> = vec![
        (paths.user_desktop_dir.clone(), false),
        (PathBuf::from(SYSTEM_DESKTOP_DIR), true),
        (PathBuf::from("/usr/share/applications"), true),
    ];

    for (dir, requires_root) in desktop_roots {
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if !path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("desktop"))
            {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            if !is_managed_desktop_content(&content) {
                continue;
            }
            if known_desktop_paths.contains(&normalize_path(&path)) {
                continue;
            }
            // A user may keep a customised copy of an app's entry, but a system-wide entry of
            // an app that is no longer system-wide is stale.
            let live_ids = if requires_root {
                &system_app_ids
            } else {
                &user_app_ids
            };
            if extract_managed_id(&content).is_some_and(|id| live_ids.contains(&id)) {
                continue;
            }

            let label = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("orphan.desktop")
                .to_owned();
            let size_bytes = path.metadata().map_or(0, |m| m.len());
            items.push(LeftoverItem {
                path,
                label,
                kind: LeftoverKind::OrphanDesktopFile,
                requires_root,
                size_bytes,
                may_belong_to_other_user: requires_root,
            });
        }
    }

    // 4. Sandbox homes that outlived their app because its data was kept on uninstall.
    let known_slugs: HashSet<&str> = apps.iter().map(|a| a.slug.as_str()).collect();
    for entry in fs::read_dir(paths.sandboxes_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = entry.path();
        let slug = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() && !known_slugs.contains(slug.as_str()) {
            items.push(sandbox_leftover(path, &slug));
        }
    }

    Ok(items)
}

/// Holds the app's settings and documents, so it is never removed without asking.
fn sandbox_leftover(path: PathBuf, app: &str) -> LeftoverItem {
    LeftoverItem {
        size_bytes: compute_path_size(&path),
        label: format!("{app} (sandbox)"),
        path,
        kind: LeftoverKind::UserConfigData,
        requires_root: false,
        may_belong_to_other_user: false,
    }
}

/// Shared XDG directories that belong to no single app, whatever that app is called.
const SHARED_XDG_DIRS: &[&str] = &[
    "applications",
    "autostart",
    "bash-completion",
    "containers",
    "dbus-1",
    "dconf",
    "desktop-directories",
    "fcitx5",
    "fish",
    "flatpak",
    "fontconfig",
    "fonts",
    "git",
    "glib-2.0",
    "gtk-3.0",
    "gtk-4.0",
    "gvfs-metadata",
    "ibus",
    "icons",
    "keyrings",
    "menus",
    "mesa_shader_cache",
    "mime",
    "pipewire",
    "polkit-1",
    "pulse",
    "sounds",
    "systemd",
    "themes",
    "thumbnails",
    "trash",
    "vulkan",
    "wireplumber",
    "zsh",
];

/// Finds potential user config/cache/data leftovers for a specific uninstalled app, including
/// its private sandbox home.
#[must_use]
pub fn find_user_data_leftovers(paths: &AppPaths, app_name: &str, slug: &str) -> Vec<LeftoverItem> {
    let mut candidates = HashSet::new();
    for raw in [app_name, slug] {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.len() >= 3 {
            candidates.insert(lower.clone());
            candidates.insert(lower.replace(' ', ""));
            candidates.insert(lower.replace(' ', "-"));
            candidates.insert(lower.replace(' ', "_"));
        }
    }

    // Never flag AppImage Manager's own directories.
    candidates.remove("appimage-manager");
    candidates.remove("appimagemanager");
    for shared in SHARED_XDG_DIRS {
        candidates.remove(*shared);
    }

    // The parents of our own directories are the XDG roots actually in use.
    let scan_roots: BTreeSet<&Path> = [&paths.config_dir, &paths.cache_dir, &paths.data_dir]
        .into_iter()
        .filter_map(|dir| dir.parent())
        .collect();

    let mut found = Vec::new();
    let sandbox_home = paths.sandbox_home(slug);
    if sandbox_home.is_dir() {
        found.push(sandbox_leftover(sandbox_home, app_name));
    }
    for root in scan_roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            // Only match real directories inside XDG roots; never flag standalone files or symlinks.
            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if candidates.contains(&fname) {
                let path = entry.path();
                found.push(LeftoverItem {
                    size_bytes: compute_path_size(&path),
                    label: entry.file_name().to_string_lossy().into_owned(),
                    path,
                    kind: LeftoverKind::UserConfigData,
                    requires_root: false,
                    may_belong_to_other_user: false,
                });
            }
        }
    }
    found
}

/// Detailed outcome of removing a batch of leftover items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftoverRemovalOutcome {
    pub removed: Vec<PathBuf>,
    pub skipped_in_use: Vec<PathBuf>,
    pub failed: Vec<PathBuf>,
    /// Set when privileged cleanup failed or was cancelled; user-owned removals in [`Self::removed`]
    /// are still preserved and remaining root-owned items appear in [`Self::failed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privileged_error: Option<String>,
}

/// Removes selected leftover items, batching any root-owned items into a single `pkexec` call.
///
/// Waits for running installs, then skips every item that has come to belong to an app since it
/// was found: a scan can see the files of an install that is not in the database yet.
pub fn remove_leftovers(paths: &AppPaths, db: &Database, items: &[LeftoverItem]) -> Result<usize> {
    let (outcome, priv_err) = remove_leftovers_with_runner(paths, db, items, run_privileged_plan)?;
    if let Some(err) = priv_err {
        return Err(err);
    }
    Ok(outcome.removed.len())
}

/// Like [`remove_leftovers`], returning separate lists of removed, skipped (in-use), and failed
/// paths so callers can distinguish skipped items from real failures and keep partial results even
/// when privileged cleanup fails or is cancelled.
pub fn remove_leftovers_detailed(
    paths: &AppPaths,
    db: &Database,
    items: &[LeftoverItem],
) -> Result<LeftoverRemovalOutcome> {
    let (outcome, _) = remove_leftovers_with_runner(paths, db, items, run_privileged_plan)?;
    Ok(outcome)
}

fn remove_leftovers_with_runner(
    paths: &AppPaths,
    db: &Database,
    items: &[LeftoverItem],
    run_privileged: impl FnOnce(&PrivilegedPlan) -> Result<()>,
) -> Result<(LeftoverRemovalOutcome, Option<crate::error::AimError>)> {
    let lock = OperationLock::acquire(paths)?;
    remove_abandoned_staging(paths, &lock);
    let mut in_use = HashSet::new();
    for app in db.list_apps()? {
        in_use.insert(normalize_path(&app.install_path));
        in_use.extend(app.desktop_file.as_deref().map(normalize_path));
        in_use.insert(normalize_path(&paths.sandbox_home(&app.slug)));
    }
    let mut outcome = LeftoverRemovalOutcome::default();
    let mut root_paths = Vec::new();

    for item in items {
        if in_use.contains(&normalize_path(&item.path)) {
            warn!("Keeping {}: it is in use again", item.path.display());
            outcome.skipped_in_use.push(item.path.clone());
            continue;
        }
        if item.requires_root {
            root_paths.push(item.path.clone());
            continue;
        }
        if item.path.symlink_metadata().is_err() {
            continue;
        }
        if item.kind == LeftoverKind::OrphanDesktopFile {
            match remove_user_desktop_entry(&item.path) {
                Ok(()) => outcome.removed.push(item.path.clone()),
                Err(e) => {
                    warn!("Failed to remove {}: {e}", item.path.display());
                    outcome.failed.push(item.path.clone());
                }
            }
        } else {
            match remove_any(&item.path) {
                Ok(()) => outcome.removed.push(item.path.clone()),
                Err(e) => {
                    warn!("Failed to remove {}: {e}", item.path.display());
                    outcome.failed.push(item.path.clone());
                }
            }
        }
    }

    let mut priv_err = None;
    if !root_paths.is_empty() {
        if let Err(e) = run_privileged(&PrivilegedPlan::RemoveOrphanFiles {
            paths: root_paths.clone(),
        }) {
            warn!("Privileged leftover cleanup failed: {e}");
            outcome.privileged_error = Some(e.to_string());
            priv_err = Some(e);
        }
        for path in root_paths {
            if path.symlink_metadata().is_err() {
                outcome.removed.push(path);
            } else {
                outcome.failed.push(path);
            }
        }
    }

    Ok((outcome, priv_err))
}

/// Total size of a file or directory tree. Symlinks inside a tree are not followed.
fn compute_path_size(path: &Path) -> u64 {
    WalkDir::new(path)
        .into_iter()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(fs::Metadata::is_file)
        .map(|m| m.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AimError;
    use tempfile::TempDir;

    #[test]
    fn privileged_cleanup_failure_preserves_user_removals_and_reports_failed_root_items() {
        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let home = tmp.path().join("home");
        let paths = AppPaths::from_roots(
            home.clone(),
            &home.join(".config"),
            &home.join(".local/share"),
            &home.join(".cache"),
        );
        assert!(paths.ensure_base_dirs().is_ok());
        let db = Database::open(&paths.database_file).unwrap_or_else(|e| panic!("db: {e}"));

        let user_orphan = paths.user_apps_dir.join("stale");
        assert!(fs::create_dir_all(&user_orphan).is_ok());
        assert!(fs::write(user_orphan.join(MANAGED_MARKER_FILE), "v2").is_ok());
        let fake_root_orphan = tmp.path().join("opt-app");
        assert!(fs::create_dir_all(&fake_root_orphan).is_ok());

        let items = vec![
            LeftoverItem {
                path: user_orphan.clone(),
                label: "stale".into(),
                kind: LeftoverKind::MarkedInstallDir,
                requires_root: false,
                size_bytes: 0,
                may_belong_to_other_user: false,
            },
            LeftoverItem {
                path: fake_root_orphan.clone(),
                label: "opt-app".into(),
                kind: LeftoverKind::MarkedInstallDir,
                requires_root: true,
                size_bytes: 0,
                may_belong_to_other_user: true,
            },
        ];

        let (outcome, err) = remove_leftovers_with_runner(&paths, &db, &items, |_| {
            Err(AimError::PrivilegeDenied("cancelled".into()))
        })
        .unwrap_or_else(|e| panic!("runner: {e}"));

        assert!(matches!(err, Some(AimError::PrivilegeDenied(_))));
        assert!(!user_orphan.exists(), "user item should have been removed");
        assert!(fake_root_orphan.exists(), "root item remains on disk");
        assert_eq!(outcome.removed, vec![user_orphan]);
        assert_eq!(outcome.failed, vec![fake_root_orphan]);
        assert!(
            outcome
                .privileged_error
                .as_deref()
                .is_some_and(|msg| msg.contains("cancelled"))
        );
    }
}

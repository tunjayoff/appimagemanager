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
    let app_roots: Vec<(PathBuf, bool)> = vec![
        (paths.user_apps_dir.clone(), false),
        (paths.v1_legacy_apps_dir.clone(), false),
        (PathBuf::from(SYSTEM_APPS_DIR), true),
        (PathBuf::from(SYSTEM_APPS_DIR_V1), true),
    ];

    for (root, requires_root) in app_roots {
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
            let is_marked = path.join(MANAGED_MARKER_FILE).exists();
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

    // 2. Scan the library for AppImages without a record.
    for entry in fs::read_dir(&paths.library_dir)
        .into_iter()
        .flatten()
        .flatten()
    {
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
    "dconf",
    "flatpak",
    "fontconfig",
    "fonts",
    "icons",
    "keyrings",
    "mime",
    "pulse",
    "sounds",
    "systemd",
    "themes",
    "trash",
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

/// Removes selected leftover items, batching any root-owned items into a single `pkexec` call.
///
/// Waits for running installs, then skips every item that has come to belong to an app since it
/// was found: a scan can see the files of an install that is not in the database yet.
pub fn remove_leftovers(paths: &AppPaths, db: &Database, items: &[LeftoverItem]) -> Result<usize> {
    let lock = OperationLock::acquire(paths)?;
    remove_abandoned_staging(paths, &lock);
    let mut in_use = HashSet::new();
    for app in db.list_apps()? {
        in_use.insert(normalize_path(&app.install_path));
        in_use.extend(app.desktop_file.as_deref().map(normalize_path));
        in_use.insert(normalize_path(&paths.sandbox_home(&app.slug)));
    }
    let mut removed = 0usize;
    let mut root_paths = Vec::new();

    for item in items {
        if in_use.contains(&normalize_path(&item.path)) {
            warn!("Keeping {}: it is in use again", item.path.display());
            continue;
        }
        if item.requires_root {
            root_paths.push(item.path.clone());
            continue;
        }
        if item.kind == LeftoverKind::OrphanDesktopFile {
            if remove_user_desktop_entry(&item.path).is_ok() {
                removed += 1;
            }
        } else if item.path.symlink_metadata().is_ok() {
            match remove_any(&item.path) {
                Ok(()) => removed += 1,
                Err(e) => warn!("Failed to remove {}: {e}", item.path.display()),
            }
        }
    }

    if !root_paths.is_empty() {
        let count = root_paths.len();
        run_privileged_plan(&PrivilegedPlan::RemoveOrphanFiles { paths: root_paths })?;
        removed += count;
    }

    Ok(removed)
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

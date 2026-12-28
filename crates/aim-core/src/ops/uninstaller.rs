use crate::error::{AimError, Result};
use crate::integration::bin_entry::{is_managed_bin_entry, managed_roots};
use crate::integration::desktop::remove_user_desktop_entry;
use crate::integration::icons::remove_user_icons;
use crate::model::{AppRecord, InstallMode};
use crate::ops::installer::known_targets;
use crate::ops::scanner::find_user_data_leftovers;
use crate::ops::transaction::{remove_abandoned_staging, remove_any};
use crate::paths::{AppPaths, MANAGED_MARKER_FILE};
use crate::privilege::{PrivilegedPlan, run_privileged_plan};
use crate::storage::{Database, OperationLock};
use std::fs;
use std::path::PathBuf;
use tracing::{info, warn};

/// Which user-data directories to purge alongside uninstalling an application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeMode {
    /// Keep all user config/cache/sandbox data.
    None,
    /// Remove only the app's private Bubblewrap sandbox home.
    SandboxOnly,
    /// Remove both the sandbox home and heuristically matched XDG config/cache/data directories.
    AllUserData,
}

/// Result of an uninstall operation.
#[derive(Debug, Clone)]
pub struct UninstallResult {
    pub removed_user_data: Vec<PathBuf>,
}

/// Completely uninstalls a managed application (files, desktop entry, icons, symlink, DB record).
///
/// For `RegisterInPlace` apps, the user's original `.AppImage` file is preserved; only desktop
/// integration and database tracking are removed.
///
/// Waits for running installs. The app is then looked up again, so what gets removed is its
/// current installation, even if `app` was read before an upgrade moved it.
pub fn uninstall_app(
    paths: &AppPaths,
    db: &Database,
    app: &AppRecord,
    purge_user_data: bool,
) -> Result<UninstallResult> {
    let purge = if purge_user_data {
        PurgeMode::AllUserData
    } else {
        PurgeMode::None
    };
    uninstall_app_with_purge(paths, db, app, purge)
}

/// Like [`uninstall_app`], with fine-grained control over user-data purging.
pub fn uninstall_app_with_purge(
    paths: &AppPaths,
    db: &Database,
    app: &AppRecord,
    purge: PurgeMode,
) -> Result<UninstallResult> {
    let lock = OperationLock::acquire(paths)?;
    remove_abandoned_staging(paths, &lock);
    let app = &db
        .get_by_id(app.id)?
        .ok_or_else(|| AimError::NotFound(app.name.clone()))?;
    info!("Uninstalling '{}' ({})", app.name, app.install_mode);

    if app.install_mode.requires_root() {
        let plan = PrivilegedPlan::UninstallSystem {
            install_dir: Some(app.install_path.clone()),
            bin_target: app.bin_symlink.clone(),
            desktop_target: app.desktop_file.clone(),
            icons: app.installed_icons.clone(),
        };
        run_privileged_plan(&plan)?;
    } else {
        // Remove the installation payload first so a refusal or permission error never leaves the
        // app half-uninstalled with missing menu entries or launchers.
        match app.install_mode {
            InstallMode::RegisterInPlace | InstallMode::ExtractSystem => {
                // Deliberately preserve original file for in-place registrations (system handled above).
            }
            InstallMode::Library => {
                if app.install_path.symlink_metadata().is_ok() {
                    fs::remove_file(&app.install_path)?;
                }
            }
            InstallMode::ExtractUser | InstallMode::Custom { .. } => {
                if let Ok(meta) = app.install_path.symlink_metadata() {
                    if !meta.is_dir() {
                        return Err(AimError::Operation(format!(
                            "refusing to remove '{}': expected an extracted directory",
                            app.install_path.display()
                        )));
                    }
                    let marker = app.install_path.join(MANAGED_MARKER_FILE);
                    let has_marker = marker.symlink_metadata().is_ok_and(|m| m.is_file());
                    if !has_marker {
                        warn!(
                            "Refusing to remove '{}': missing '{MANAGED_MARKER_FILE}' ownership marker",
                            app.install_path.display()
                        );
                        return Err(AimError::Operation(format!(
                            "refusing to remove '{}': missing '{MANAGED_MARKER_FILE}' marker; remove or move the directory manually to uninstall this record",
                            app.install_path.display()
                        )));
                    }
                    fs::remove_dir_all(&app.install_path)?;
                }
            }
        }

        if let Some(desktop) = &app.desktop_file
            && let Err(e) = remove_user_desktop_entry(desktop)
        {
            warn!("Could not remove desktop entry {}: {e}", desktop.display());
        }

        if !app.installed_icons.is_empty() {
            remove_user_icons(&paths.user_hicolor_dir, &app.installed_icons);
        }

        if let Some(bin) = &app.bin_symlink
            && bin.symlink_metadata().is_ok()
        {
            if !is_managed_bin_entry(bin, &managed_roots(paths), &known_targets(app)) {
                warn!("Keeping {}: it is no longer ours", bin.display());
            } else if let Err(e) = fs::remove_file(bin) {
                warn!("Could not remove bin link {}: {e}", bin.display());
            }
        }
    }

    db.delete_app(app.id)?;
    let _ = fs::remove_file(paths.launch_log(&app.slug));

    let mut removed_user_data = Vec::new();
    match purge {
        PurgeMode::None => {}
        PurgeMode::SandboxOnly => {
            let sandbox_home = paths.sandbox_home(&app.slug);
            if sandbox_home.symlink_metadata().is_ok() {
                match remove_any(&sandbox_home) {
                    Ok(()) => removed_user_data.push(sandbox_home),
                    Err(e) => warn!("Could not remove {}: {e}", sandbox_home.display()),
                }
            }
        }
        PurgeMode::AllUserData => {
            let leftovers = find_user_data_leftovers(paths, &app.name, &app.slug);
            for item in leftovers {
                match remove_any(&item.path) {
                    Ok(()) => removed_user_data.push(item.path),
                    Err(e) => warn!("Could not remove {}: {e}", item.path.display()),
                }
            }
        }
    }

    Ok(UninstallResult { removed_user_data })
}

use crate::error::{AimError, Result};
use crate::paths::{
    SYSTEM_APPS_DIR, SYSTEM_APPS_DIR_V1, SYSTEM_BIN_DIR, SYSTEM_DESKTOP_DIR, SYSTEM_HICOLOR_DIR,
};
use crate::privilege::manifest::PrivilegedPlan;
use std::path::{Component, Path};

/// Validates every target path in a `PrivilegedPlan` against strict system allowlists.
///
/// Fail-closed: rejects relative paths, `..` components, root paths themselves,
/// and any path outside the designated system prefixes.
pub fn validate_plan(plan: &PrivilegedPlan) -> Result<()> {
    match plan {
        PrivilegedPlan::InstallSystem {
            staging_dir,
            install_dir,
            wrapper_source,
            bin_target,
            desktop_source,
            desktop_target,
            icons,
        } => {
            ensure_safe_source(staging_dir)?;
            ensure_safe_source(wrapper_source)?;
            ensure_safe_source(desktop_source)?;
            ensure_strict_child(install_dir, Path::new(SYSTEM_APPS_DIR))?;
            ensure_strict_child(bin_target, Path::new(SYSTEM_BIN_DIR))?;
            ensure_strict_child(desktop_target, Path::new(SYSTEM_DESKTOP_DIR))?;
            ensure_desktop_extension(desktop_target)?;

            for (src, dst) in icons {
                ensure_safe_source(src)?;
                ensure_strict_child(dst, Path::new(SYSTEM_HICOLOR_DIR))?;
            }
        }
        PrivilegedPlan::UninstallSystem {
            install_dir,
            bin_target,
            desktop_target,
            icons,
        } => {
            if let Some(dir) = install_dir {
                ensure_system_app_dir(dir)?;
            }
            if let Some(bin) = bin_target {
                ensure_strict_child(bin, Path::new(SYSTEM_BIN_DIR))?;
            }
            if let Some(desk) = desktop_target {
                ensure_strict_child_of_any(
                    desk,
                    &[
                        Path::new(SYSTEM_DESKTOP_DIR),
                        Path::new("/usr/share/applications"),
                    ],
                )?;
                ensure_desktop_extension(desk)?;
            }
            for icon in icons {
                ensure_strict_child(icon, Path::new(SYSTEM_HICOLOR_DIR))?;
            }
        }
        PrivilegedPlan::RemoveOrphanFiles { paths } => {
            if paths.is_empty() {
                return Err(AimError::PrivilegeValidation("empty path list".into()));
            }
            for p in paths {
                let allowed_desktop = ensure_strict_child_of_any(
                    p,
                    &[
                        Path::new(SYSTEM_DESKTOP_DIR),
                        Path::new("/usr/share/applications"),
                    ],
                )
                .is_ok()
                    && ensure_desktop_extension(p).is_ok();

                let allowed_app_dir = ensure_system_app_dir(p).is_ok();

                if !allowed_desktop && !allowed_app_dir {
                    return Err(AimError::PrivilegeValidation(format!(
                        "orphan removal path outside allowlist: {}",
                        p.display()
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Accepts app directories of both v2 and v1, so migrated apps can be removed.
fn ensure_system_app_dir(path: &Path) -> Result<()> {
    ensure_strict_child_of_any(
        path,
        &[Path::new(SYSTEM_APPS_DIR), Path::new(SYSTEM_APPS_DIR_V1)],
    )
}

fn ensure_no_traversal(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(AimError::PrivilegeValidation(format!(
            "path must be absolute: {}",
            path.display()
        )));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(AimError::PrivilegeValidation(format!(
                "path traversal component '..' rejected: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn ensure_safe_source(path: &Path) -> Result<()> {
    ensure_no_traversal(path)?;
    if !path.exists() {
        return Err(AimError::PrivilegeValidation(format!(
            "source path does not exist: {}",
            path.display()
        )));
    }
    Ok(())
}

fn ensure_strict_child(path: &Path, allowed_root: &Path) -> Result<()> {
    ensure_no_traversal(path)?;
    let rel = path.strip_prefix(allowed_root).map_err(|_| {
        AimError::PrivilegeValidation(format!(
            "target '{}' is outside allowed directory '{}'",
            path.display(),
            allowed_root.display()
        ))
    })?;
    if rel.as_os_str().is_empty() {
        return Err(AimError::PrivilegeValidation(format!(
            "target cannot be the allowed root directory itself: {}",
            allowed_root.display()
        )));
    }
    Ok(())
}

fn ensure_strict_child_of_any(path: &Path, roots: &[&Path]) -> Result<()> {
    for root in roots {
        if ensure_strict_child(path, root).is_ok() {
            return Ok(());
        }
    }
    Err(AimError::PrivilegeValidation(format!(
        "target '{}' is outside all allowed directories",
        path.display()
    )))
}

fn ensure_desktop_extension(path: &Path) -> Result<()> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("desktop"))
    {
        Ok(())
    } else {
        Err(AimError::PrivilegeValidation(format!(
            "expected .desktop extension: {}",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn validator_blocks_dangerous_system_paths() {
        let evil_root = PrivilegedPlan::UninstallSystem {
            install_dir: Some(PathBuf::from("/opt/appimage-manager")),
            bin_target: None,
            desktop_target: None,
            icons: vec![],
        };
        assert!(validate_plan(&evil_root).is_err());

        let evil_traversal = PrivilegedPlan::UninstallSystem {
            install_dir: Some(PathBuf::from("/opt/appimage-manager/../../etc")),
            bin_target: None,
            desktop_target: None,
            icons: vec![],
        };
        assert!(validate_plan(&evil_traversal).is_err());

        let evil_bin = PrivilegedPlan::UninstallSystem {
            install_dir: None,
            bin_target: Some(PathBuf::from("/usr/bin/bash")),
            desktop_target: None,
            icons: vec![],
        };
        assert!(validate_plan(&evil_bin).is_err());

        let valid = PrivilegedPlan::UninstallSystem {
            install_dir: Some(PathBuf::from("/opt/appimage-manager/obsidian")),
            bin_target: Some(PathBuf::from("/usr/local/bin/obsidian")),
            desktop_target: Some(PathBuf::from(
                "/usr/local/share/applications/appimagemanager-obsidian.desktop",
            )),
            icons: vec![PathBuf::from(
                "/usr/share/icons/hicolor/128x128/apps/appimagemanager-obsidian.png",
            )],
        };
        assert!(validate_plan(&valid).is_ok());
    }

    #[test]
    fn v1_system_apps_can_be_uninstalled() {
        let plan = |dir: &str| PrivilegedPlan::UninstallSystem {
            install_dir: Some(PathBuf::from(dir)),
            bin_target: Some(PathBuf::from("/usr/local/bin/obsidian")),
            desktop_target: Some(PathBuf::from(
                "/usr/local/share/applications/appimagekit_obsidian.desktop",
            )),
            icons: vec![],
        };
        assert!(validate_plan(&plan("/opt/appimage-manager-apps/obsidian")).is_ok());
        assert!(validate_plan(&plan("/opt/appimage-manager-apps")).is_err());
        assert!(validate_plan(&plan("/opt/appimage-manager-apps/../x")).is_err());
        assert!(validate_plan(&plan("/opt/appimage-manager-apps-evil/x")).is_err());
    }
}

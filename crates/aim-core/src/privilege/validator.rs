use crate::error::{AimError, Result};
use crate::integration::bin_entry::{SYSTEM_COMMAND_DIRS, is_executable_file};
use crate::paths::{
    SYSTEM_APPS_DIR, SYSTEM_APPS_DIR_V1, SYSTEM_BIN_DIR, SYSTEM_DESKTOP_DIR, SYSTEM_HICOLOR_DIR,
    normalize_path,
};
use crate::privilege::manifest::PrivilegedPlan;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

const SYSTEM_DESKTOP_DIR_V1: &str = "/usr/share/applications";
const MANAGED_DESKTOP_PREFIX: &str = "appimagemanager-";
pub(crate) const LEGACY_V1_DESKTOP_PREFIX: &str = "appimagekit_";
const MANAGED_ICON_PREFIX: &str = "appimagemanager-";

/// Linux `O_NONBLOCK` (`0o4000` on x86, x86_64, arm, aarch64, riscv64, ppc64, s390x, loongarch64).
/// Prevents opening a FIFO source from hanging indefinitely before `fstat` checks its type.
const O_NONBLOCK: i32 = 0o4_000;

// Linux `fcntl.h` open flags differ by architecture (`asm-generic` vs `arm`/`arm64`/`ppc`).
#[cfg(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "powerpc",
    target_arch = "powerpc64"
))]
const O_DIRECTORY: i32 = 0o40_000;
#[cfg(not(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "powerpc",
    target_arch = "powerpc64"
)))]
const O_DIRECTORY: i32 = 0o200_000;

#[cfg(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "powerpc",
    target_arch = "powerpc64"
))]
pub(crate) const O_NOFOLLOW: i32 = 0o100_000;
#[cfg(not(any(
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "powerpc",
    target_arch = "powerpc64"
)))]
pub(crate) const O_NOFOLLOW: i32 = 0o400_000;

/// Target root directories and security constraints for privileged manifest operations.
///
/// Production code uses [`PrivilegeRoots::system`] / [`PrivilegeRoots::system_from_env`];
/// tests can substitute temporary directories to exercise the helper without root.
#[derive(Debug, Clone)]
pub struct PrivilegeRoots {
    pub system_apps_dir: PathBuf,
    pub system_apps_dir_v1: PathBuf,
    pub system_bin_dir: PathBuf,
    pub system_desktop_dir: PathBuf,
    pub system_desktop_dir_v1: PathBuf,
    pub system_hicolor_dir: PathBuf,
    /// System binary directories whose commands must never be shadowed by `bin_target`.
    pub system_command_dirs: Vec<PathBuf>,
    /// When set (e.g. from `PKEXEC_UID`), every source file and directory read by the helper
    /// must be owned by this UID.
    pub expected_source_uid: Option<u32>,
    /// Whether to invoke `update-desktop-database` and `gtk-update-icon-cache` after changes.
    pub refresh_caches: bool,
}

impl PrivilegeRoots {
    /// Standard Linux system directories (without enforcing `PKEXEC_UID`, suitable for client-side
    /// pre-validation before `pkexec` is invoked).
    #[must_use]
    pub fn system() -> Self {
        Self {
            system_apps_dir: PathBuf::from(SYSTEM_APPS_DIR),
            system_apps_dir_v1: PathBuf::from(SYSTEM_APPS_DIR_V1),
            system_bin_dir: PathBuf::from(SYSTEM_BIN_DIR),
            system_desktop_dir: PathBuf::from(SYSTEM_DESKTOP_DIR),
            system_desktop_dir_v1: PathBuf::from(SYSTEM_DESKTOP_DIR_V1),
            system_hicolor_dir: PathBuf::from(SYSTEM_HICOLOR_DIR),
            system_command_dirs: SYSTEM_COMMAND_DIRS.iter().map(PathBuf::from).collect(),
            expected_source_uid: None,
            refresh_caches: true,
        }
    }

    /// Standard Linux system directories with `PKEXEC_UID` enforced whenever present in the
    /// environment (always set by `pkexec`).
    pub fn system_from_env() -> Result<Self> {
        let mut roots = Self::system();
        if let Some(raw) = std::env::var_os("PKEXEC_UID") {
            let text = raw.to_string_lossy();
            let uid = text.parse::<u32>().map_err(|_| {
                AimError::PrivilegeValidation(format!("invalid PKEXEC_UID value '{text}'"))
            })?;
            roots.expected_source_uid = Some(uid);
        }
        Ok(roots)
    }

    #[must_use]
    pub fn system_managed_roots(&self) -> Vec<PathBuf> {
        vec![
            self.system_apps_dir.clone(),
            self.system_apps_dir_v1.clone(),
        ]
    }
}

/// Validates every target path in a `PrivilegedPlan` against the standard system allowlists.
///
/// Fail-closed: rejects relative paths, `..` components, root paths themselves,
/// multi-level target paths, symlinks escaping roots, and any path outside the designated
/// system prefixes.
pub fn validate_plan(plan: &PrivilegedPlan) -> Result<()> {
    validate_plan_with_roots(plan, &PrivilegeRoots::system())
}

/// Validates every source and target path in `plan` against `roots`.
pub fn validate_plan_with_roots(plan: &PrivilegedPlan, roots: &PrivilegeRoots) -> Result<()> {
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
            ensure_source_dir(staging_dir, roots.expected_source_uid)?;
            let _ = open_source_file_nofollow(wrapper_source, roots.expected_source_uid)?;
            let _ = open_source_file_nofollow(desktop_source, roots.expected_source_uid)?;

            ensure_direct_child(install_dir, &roots.system_apps_dir)?;
            ensure_canonical_parent_within(install_dir, &roots.system_apps_dir)?;

            ensure_direct_child(bin_target, &roots.system_bin_dir)?;
            ensure_canonical_parent_within(bin_target, &roots.system_bin_dir)?;
            ensure_bin_does_not_shadow_system_command(bin_target, roots)?;

            ensure_direct_child(desktop_target, &roots.system_desktop_dir)?;
            ensure_managed_desktop_name(desktop_target, false)?;
            ensure_canonical_parent_within(desktop_target, &roots.system_desktop_dir)?;

            for (src, dst) in icons {
                let _ = open_source_file_nofollow(src, roots.expected_source_uid)?;
                ensure_managed_icon_path(dst, &roots.system_hicolor_dir)?;
                ensure_canonical_parent_within(dst, &roots.system_hicolor_dir)?;
            }
        }
        PrivilegedPlan::UninstallSystem {
            install_dir,
            bin_target,
            desktop_target,
            icons,
        } => {
            if let Some(dir) = install_dir {
                let matched_root = ensure_system_app_dir(dir, roots)?;
                ensure_canonical_parent_within(dir, matched_root)?;
            }
            if let Some(bin) = bin_target {
                ensure_direct_child(bin, &roots.system_bin_dir)?;
                ensure_canonical_parent_within(bin, &roots.system_bin_dir)?;
            }
            if let Some(desk) = desktop_target {
                let matched_root = ensure_direct_child_of_any(
                    desk,
                    &[&roots.system_desktop_dir, &roots.system_desktop_dir_v1],
                )?;
                ensure_managed_desktop_name(desk, true)?;
                ensure_canonical_parent_within(desk, matched_root)?;
            }
            for icon in icons {
                ensure_managed_icon_path(icon, &roots.system_hicolor_dir)?;
                ensure_canonical_parent_within(icon, &roots.system_hicolor_dir)?;
            }
        }
        PrivilegedPlan::RemoveOrphanFiles { paths } => {
            if paths.is_empty() {
                return Err(AimError::PrivilegeValidation("empty path list".into()));
            }
            for p in paths {
                if let Ok(desk_root) = ensure_direct_child_of_any(
                    p,
                    &[&roots.system_desktop_dir, &roots.system_desktop_dir_v1],
                ) && ensure_managed_desktop_name(p, true).is_ok()
                {
                    ensure_canonical_parent_within(p, desk_root)?;
                    continue;
                }

                if let Ok(app_root) = ensure_system_app_dir(p, roots) {
                    ensure_canonical_parent_within(p, app_root)?;
                    continue;
                }

                return Err(AimError::PrivilegeValidation(format!(
                    "orphan removal path outside allowlist: {}",
                    p.display()
                )));
            }
        }
    }
    Ok(())
}

/// Opens a regular source file with `O_NOFOLLOW | O_NONBLOCK` and verifies file type and
/// optional UID ownership without blocking on FIFOs.
pub(crate) fn open_source_file_nofollow(path: &Path, expected_uid: Option<u32>) -> Result<File> {
    ensure_no_traversal(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            AimError::PrivilegeValidation(format!(
                "cannot open source file '{}' safely: {e}",
                path.display()
            ))
        })?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(AimError::PrivilegeValidation(format!(
            "source path is not a regular file: {}",
            path.display()
        )));
    }
    if let Some(uid) = expected_uid
        && meta.uid() != uid
    {
        return Err(AimError::PrivilegeValidation(format!(
            "source file '{}' is owned by uid {}, expected {uid}",
            path.display(),
            meta.uid()
        )));
    }
    Ok(file)
}

/// Validates that `path` is a real directory (not a symlink or FIFO) and matches `expected_uid` if set.
pub(crate) fn ensure_source_dir(path: &Path, expected_uid: Option<u32>) -> Result<()> {
    ensure_no_traversal(path)?;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_DIRECTORY | O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            AimError::PrivilegeValidation(format!(
                "cannot open source directory '{}' safely: {e}",
                path.display()
            ))
        })?;
    let meta = dir.metadata()?;
    if !meta.is_dir() {
        return Err(AimError::PrivilegeValidation(format!(
            "source path is not a directory: {}",
            path.display()
        )));
    }
    if let Some(uid) = expected_uid
        && meta.uid() != uid
    {
        return Err(AimError::PrivilegeValidation(format!(
            "source directory '{}' is owned by uid {}, expected {uid}",
            path.display(),
            meta.uid()
        )));
    }
    Ok(())
}

/// Verifies that the canonicalized parent (or deepest existing ancestor within `allowed_root`)
/// stays strictly inside `allowed_root`, blocking symlink pivots inside system directories.
pub(crate) fn ensure_canonical_parent_within(target: &Path, allowed_root: &Path) -> Result<()> {
    ensure_no_traversal(target)?;
    if !allowed_root.exists() {
        return Ok(());
    }
    let canon_root = fs::canonicalize(allowed_root).map_err(|e| {
        AimError::PrivilegeValidation(format!(
            "cannot canonicalize allowed root '{}': {e}",
            allowed_root.display()
        ))
    })?;
    let Some(parent) = target.parent() else {
        return Err(AimError::PrivilegeValidation(format!(
            "target has no parent directory: {}",
            target.display()
        )));
    };
    let mut ancestor = parent;
    while !ancestor.exists() {
        if ancestor.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            return Err(AimError::PrivilegeValidation(format!(
                "dangling symlink in target parent path: {}",
                ancestor.display()
            )));
        }
        if ancestor == allowed_root {
            break;
        }
        let Some(next) = ancestor.parent() else {
            break;
        };
        ancestor = next;
    }
    if ancestor.exists() {
        let canon_ancestor = fs::canonicalize(ancestor).map_err(|e| {
            AimError::PrivilegeValidation(format!(
                "cannot canonicalize ancestor '{}': {e}",
                ancestor.display()
            ))
        })?;
        if !canon_ancestor.starts_with(&canon_root) {
            return Err(AimError::PrivilegeValidation(format!(
                "target '{}' resolves outside allowed root '{}'",
                target.display(),
                allowed_root.display()
            )));
        }
    }
    Ok(())
}

fn ensure_bin_does_not_shadow_system_command(
    bin_target: &Path,
    roots: &PrivilegeRoots,
) -> Result<()> {
    let Some(name) = bin_target.file_name() else {
        return Err(AimError::PrivilegeValidation(format!(
            "bin target has no filename: {}",
            bin_target.display()
        )));
    };
    let target_dir_norm = normalize_path(&roots.system_bin_dir);
    for dir in &roots.system_command_dirs {
        if normalize_path(dir) == target_dir_norm {
            continue;
        }
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Err(AimError::PrivilegeValidation(format!(
                "bin target '{}' would shadow system command '{}'",
                bin_target.display(),
                candidate.display()
            )));
        }
    }
    Ok(())
}

/// Accepts direct-child app directories of both v2 and v1, so migrated apps can be removed.
fn ensure_system_app_dir<'a>(path: &Path, roots: &'a PrivilegeRoots) -> Result<&'a Path> {
    ensure_direct_child_of_any(path, &[&roots.system_apps_dir, &roots.system_apps_dir_v1])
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

/// Enforces that `path` is a direct single-segment child of `allowed_root` (`components().count() == 1`).
fn ensure_direct_child(path: &Path, allowed_root: &Path) -> Result<()> {
    ensure_no_traversal(path)?;
    let rel = path.strip_prefix(allowed_root).map_err(|_| {
        AimError::PrivilegeValidation(format!(
            "target '{}' is outside allowed directory '{}'",
            path.display(),
            allowed_root.display()
        ))
    })?;
    let mut comps = rel.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        (None, _) => Err(AimError::PrivilegeValidation(format!(
            "target cannot be the allowed root directory itself: {}",
            allowed_root.display()
        ))),
        _ => Err(AimError::PrivilegeValidation(format!(
            "target '{}' must be a direct child of '{}'",
            path.display(),
            allowed_root.display()
        ))),
    }
}

fn ensure_direct_child_of_any<'a>(path: &Path, roots: &[&'a Path]) -> Result<&'a Path> {
    for root in roots {
        if ensure_direct_child(path, root).is_ok() {
            return Ok(*root);
        }
    }
    Err(AimError::PrivilegeValidation(format!(
        "target '{}' is outside all allowed directories",
        path.display()
    )))
}

fn ensure_managed_desktop_name(path: &Path, allow_v1: bool) -> Result<()> {
    let valid_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("desktop"));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let valid_prefix = name.starts_with(MANAGED_DESKTOP_PREFIX)
        || (allow_v1 && name.starts_with(LEGACY_V1_DESKTOP_PREFIX));
    if valid_ext && valid_prefix {
        Ok(())
    } else {
        Err(AimError::PrivilegeValidation(format!(
            "desktop target '{}' must have managed prefix and .desktop extension",
            path.display()
        )))
    }
}

fn ensure_managed_icon_path(path: &Path, hicolor_root: &Path) -> Result<()> {
    ensure_no_traversal(path)?;
    let rel = path.strip_prefix(hicolor_root).map_err(|_| {
        AimError::PrivilegeValidation(format!(
            "icon target '{}' is outside '{}'",
            path.display(),
            hicolor_root.display()
        ))
    })?;
    let comps: Vec<Component<'_>> = rel.components().collect();
    let [
        Component::Normal(size_dir),
        Component::Normal(apps_dir),
        Component::Normal(filename),
    ] = comps.as_slice()
    else {
        return Err(AimError::PrivilegeValidation(format!(
            "icon target '{}' must match <size>/apps/<name>.<ext>",
            path.display()
        )));
    };
    let size_ok = size_dir.to_str().is_some_and(is_valid_hicolor_size_dir);
    let apps_ok = *apps_dir == "apps";
    let name_str = filename.to_str().unwrap_or("");
    let prefix_ok = name_str.starts_with(MANAGED_ICON_PREFIX);
    let ext_ok = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "svg" | "svgz"));
    if size_ok && apps_ok && prefix_ok && ext_ok {
        Ok(())
    } else {
        Err(AimError::PrivilegeValidation(format!(
            "icon target '{}' violates hicolor managed naming rules",
            path.display()
        )))
    }
}

fn is_valid_hicolor_size_dir(dir: &str) -> bool {
    if dir == "scalable" {
        return true;
    }
    dir.split_once('x').is_some_and(|(w, h)| {
        !w.is_empty()
            && w == h
            && w.bytes().all(|b| b.is_ascii_digit())
            && w.parse::<u32>().is_ok_and(|n| n > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use tempfile::TempDir;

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

        let evil_nested = PrivilegedPlan::UninstallSystem {
            install_dir: Some(PathBuf::from("/opt/appimage-manager/a/b")),
            bin_target: None,
            desktop_target: None,
            icons: vec![],
        };
        assert!(validate_plan(&evil_nested).is_err());

        let evil_bin = PrivilegedPlan::UninstallSystem {
            install_dir: None,
            bin_target: Some(PathBuf::from("/usr/bin/bash")),
            desktop_target: None,
            icons: vec![],
        };
        assert!(validate_plan(&evil_bin).is_err());

        let evil_desktop = PrivilegedPlan::UninstallSystem {
            install_dir: None,
            bin_target: None,
            desktop_target: Some(PathBuf::from("/usr/share/applications/firefox.desktop")),
            icons: vec![],
        };
        assert!(validate_plan(&evil_desktop).is_err());

        let evil_icon = PrivilegedPlan::UninstallSystem {
            install_dir: None,
            bin_target: None,
            desktop_target: None,
            icons: vec![PathBuf::from("/usr/share/icons/hicolor/index.theme")],
        };
        assert!(validate_plan(&evil_icon).is_err());

        let evil_icon_name = PrivilegedPlan::UninstallSystem {
            install_dir: None,
            bin_target: None,
            desktop_target: None,
            icons: vec![PathBuf::from(
                "/usr/share/icons/hicolor/128x128/apps/firefox.png",
            )],
        };
        assert!(validate_plan(&evil_icon_name).is_err());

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

    #[test]
    fn nofollow_source_checks_reject_symlinks_and_wrong_uid() {
        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let real_file = tmp.path().join("real.txt");
        let real_dir = tmp.path().join("real_dir");
        let link_file = tmp.path().join("link.txt");
        let link_dir = tmp.path().join("link_dir");
        assert!(fs::write(&real_file, "ok").is_ok());
        assert!(fs::create_dir(&real_dir).is_ok());
        assert!(symlink(&real_file, &link_file).is_ok());
        assert!(symlink(&real_dir, &link_dir).is_ok());

        let my_uid = fs::metadata(&real_file)
            .unwrap_or_else(|e| panic!("meta: {e}"))
            .uid();
        let wrong_uid = my_uid.wrapping_add(1);

        assert!(open_source_file_nofollow(&real_file, Some(my_uid)).is_ok());
        assert!(open_source_file_nofollow(&real_file, Some(wrong_uid)).is_err());
        assert!(open_source_file_nofollow(&link_file, Some(my_uid)).is_err());
        assert!(open_source_file_nofollow(&real_dir, Some(my_uid)).is_err());

        assert!(ensure_source_dir(&real_dir, Some(my_uid)).is_ok());
        assert!(ensure_source_dir(&real_dir, Some(wrong_uid)).is_err());
        assert!(ensure_source_dir(&link_dir, Some(my_uid)).is_err());
        assert!(ensure_source_dir(&real_file, Some(my_uid)).is_err());

        // A FIFO must be rejected immediately without blocking for a writer.
        let fifo = tmp.path().join("source.fifo");
        if std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|s| s.success())
        {
            let started = std::time::Instant::now();
            assert!(matches!(
                open_source_file_nofollow(&fifo, Some(my_uid)),
                Err(AimError::PrivilegeValidation(_))
            ));
            assert!(
                started.elapsed() < std::time::Duration::from_secs(2),
                "opening FIFO source blocked"
            );
        }
    }

    #[test]
    fn validator_rejects_bin_target_shadowing_system_command() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let root = tmp.path();
        let sys_bin = root.join("usr/bin");
        assert!(fs::create_dir_all(&sys_bin).is_ok());
        let sudo = sys_bin.join("sudo");
        assert!(fs::write(&sudo, "#!/bin/sh\n").is_ok());
        assert!(fs::set_permissions(&sudo, fs::Permissions::from_mode(0o755)).is_ok());

        let staging = root.join("staging");
        assert!(fs::create_dir_all(&staging).is_ok());
        let wrapper = root.join("wrapper.sh");
        let desktop = root.join("app.desktop");
        assert!(fs::write(&wrapper, "#!/bin/sh\n").is_ok());
        assert!(fs::write(&desktop, "[Desktop Entry]\n").is_ok());

        let roots = PrivilegeRoots {
            system_apps_dir: root.join("opt/appimage-manager"),
            system_apps_dir_v1: root.join("opt/appimage-manager-apps"),
            system_bin_dir: root.join("usr/local/bin"),
            system_desktop_dir: root.join("usr/local/share/applications"),
            system_desktop_dir_v1: root.join("usr/share/applications"),
            system_hicolor_dir: root.join("usr/share/icons/hicolor"),
            system_command_dirs: vec![sys_bin],
            expected_source_uid: None,
            refresh_caches: false,
        };

        let shadowing = PrivilegedPlan::InstallSystem {
            staging_dir: staging.clone(),
            install_dir: roots.system_apps_dir.join("sudo"),
            wrapper_source: wrapper.clone(),
            bin_target: roots.system_bin_dir.join("sudo"),
            desktop_source: desktop.clone(),
            desktop_target: roots
                .system_desktop_dir
                .join("appimagemanager-sudo.desktop"),
            icons: Vec::new(),
        };
        assert!(matches!(
            validate_plan_with_roots(&shadowing, &roots),
            Err(AimError::PrivilegeValidation(_))
        ));

        let safe = PrivilegedPlan::InstallSystem {
            staging_dir: staging,
            install_dir: roots.system_apps_dir.join("sudo"),
            wrapper_source: wrapper,
            bin_target: roots.system_bin_dir.join("sudo-appimage"),
            desktop_source: desktop,
            desktop_target: roots
                .system_desktop_dir
                .join("appimagemanager-sudo.desktop"),
            icons: Vec::new(),
        };
        assert!(validate_plan_with_roots(&safe, &roots).is_ok());
    }
}

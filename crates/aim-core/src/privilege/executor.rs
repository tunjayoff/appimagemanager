use crate::error::{AimError, Result};
use crate::integration::bin_entry::{
    ensure_bin_entry_available, is_managed_bin_entry, system_managed_roots,
};
use crate::integration::desktop::refresh_desktop_database;
use crate::integration::icons::refresh_icon_cache;
use crate::paths::{
    HELPER_BIN_NAME, MANAGED_MARKER_FILE, SYSTEM_DESKTOP_DIR, SYSTEM_HELPER_PATH,
    SYSTEM_HICOLOR_DIR,
};
use crate::privilege::manifest::PrivilegedPlan;
use crate::privilege::validator::validate_plan;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::NamedTempFile;
use tracing::{info, warn};
use walkdir::WalkDir;
use which::which;

/// Finds the program that applies a manifest as root, with the arguments that precede
/// `--manifest`.
///
/// A dedicated helper keeps the PolicyKit authorization limited to manifest execution. The main
/// binary is used only when no helper is installed, as in some development setups.
fn helper_command(current_exe: &Path, system_helper: &Path) -> (PathBuf, Option<&'static str>) {
    let exe_dir = current_exe.parent().unwrap_or(Path::new("/"));
    let candidates = [
        exe_dir.join(HELPER_BIN_NAME),
        // Same layout as the system package, for `make install-user` prefixes.
        exe_dir
            .with_file_name("lib/appimagemanager")
            .join(HELPER_BIN_NAME),
        system_helper.to_path_buf(),
    ];
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .map_or_else(
            || (current_exe.to_path_buf(), Some("__privileged-exec")),
            |helper| (helper, None),
        )
}

/// Client side: serializes a `PrivilegedPlan` to a `0600` temp file and runs the privileged
/// helper on it through `pkexec`.
pub fn run_privileged_plan(plan: &PrivilegedPlan) -> Result<()> {
    validate_plan(plan)?;

    let pkexec = which("pkexec").map_err(|_| {
        AimError::ToolUnavailable(
            "'pkexec' (PolicyKit) was not found in PATH. System-wide installation requires PolicyKit.".into(),
        )
    })?;

    let current_exe = std::env::current_exe().map_err(|e| {
        AimError::Operation(format!("could not resolve current executable path: {e}"))
    })?;

    let mut manifest_file = NamedTempFile::new()?;
    fs::set_permissions(manifest_file.path(), fs::Permissions::from_mode(0o600))?;
    let payload =
        serde_json::to_vec_pretty(plan).map_err(|e| AimError::Serialization(e.to_string()))?;
    manifest_file.write_all(&payload)?;
    manifest_file.as_file().sync_all()?;

    let (helper, subcommand) = helper_command(&current_exe, Path::new(SYSTEM_HELPER_PATH));
    info!(
        "Invoking pkexec for privileged plan via {}",
        helper.display()
    );
    let output = Command::new(pkexec)
        .arg(&helper)
        .args(subcommand)
        .arg("--manifest")
        .arg(manifest_file.path())
        .output()?;

    // NamedTempFile auto-removes on drop after pkexec finishes.
    drop(manifest_file);

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let combined = if stderr.is_empty() { stdout } else { stderr };
        if output.status.code() == Some(126) || output.status.code() == Some(127) {
            return Err(AimError::PrivilegeDenied(
                "Authorization was dismissed or denied".into(),
            ));
        }
        return Err(AimError::PrivilegeDenied(format!(
            "privileged helper exited with {}: {combined}",
            output.status
        )));
    }

    Ok(())
}

/// Server (root) side: reads a manifest file, re-validates every path, and applies operations
/// using pure Rust `std::fs` (zero shell invocation).
pub fn execute_manifest_as_root(manifest_path: &Path) -> Result<()> {
    let raw = fs::read(manifest_path)?;
    let plan: PrivilegedPlan =
        serde_json::from_slice(&raw).map_err(|e| AimError::Serialization(e.to_string()))?;

    validate_plan(&plan)?;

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
            ensure_bin_entry_available(&bin_target, &system_managed_roots(), &[])?;
            if install_dir.exists() {
                fs::remove_dir_all(&install_dir)?;
            }
            copy_dir_recursive(&staging_dir, &install_dir)?;
            fs::write(
                install_dir.join(MANAGED_MARKER_FILE),
                format!(
                    "Managed by AppImage Manager v{}\n",
                    crate::model::APP_VERSION
                ),
            )?;

            if let Some(parent) = bin_target.parent() {
                fs::create_dir_all(parent)?;
            }
            if bin_target.symlink_metadata().is_ok() {
                fs::remove_file(&bin_target)?;
            }
            fs::copy(&wrapper_source, &bin_target)?;
            fs::set_permissions(&bin_target, fs::Permissions::from_mode(0o755))?;

            if let Some(parent) = desktop_target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&desktop_source, &desktop_target)?;
            fs::set_permissions(&desktop_target, fs::Permissions::from_mode(0o644))?;

            for (src, dst) in &icons {
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(src, dst)?;
                fs::set_permissions(dst, fs::Permissions::from_mode(0o644))?;
            }

            refresh_desktop_database(Path::new(SYSTEM_DESKTOP_DIR));
            if !icons.is_empty() {
                refresh_icon_cache(Path::new(SYSTEM_HICOLOR_DIR));
            }
        }
        PrivilegedPlan::UninstallSystem {
            install_dir,
            bin_target,
            desktop_target,
            icons,
        } => {
            if let Some(dir) = install_dir
                && dir.exists()
            {
                fs::remove_dir_all(&dir)?;
            }
            if let Some(bin) = bin_target
                && bin.symlink_metadata().is_ok()
            {
                if is_managed_bin_entry(&bin, &system_managed_roots(), &[]) {
                    fs::remove_file(&bin)?;
                } else {
                    warn!("Keeping {}: it is not ours", bin.display());
                }
            }
            if let Some(desk) = desktop_target
                && desk.symlink_metadata().is_ok()
            {
                fs::remove_file(&desk)?;
                if let Some(parent) = desk.parent() {
                    refresh_desktop_database(parent);
                }
            }
            let mut removed_icons = false;
            for icon in &icons {
                if icon.symlink_metadata().is_ok() {
                    let _ = fs::remove_file(icon);
                    removed_icons = true;
                }
            }
            if removed_icons {
                refresh_icon_cache(Path::new(SYSTEM_HICOLOR_DIR));
            }
        }
        PrivilegedPlan::RemoveOrphanFiles { paths } => {
            let mut refresh_desktop = false;
            for path in paths {
                if path.symlink_metadata().is_err() {
                    continue;
                }
                if path.is_dir() && !path.is_symlink() {
                    fs::remove_dir_all(&path)?;
                } else {
                    if path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("desktop"))
                    {
                        refresh_desktop = true;
                    }
                    fs::remove_file(&path)?;
                }
            }
            if refresh_desktop {
                refresh_desktop_database(Path::new(SYSTEM_DESKTOP_DIR));
                refresh_desktop_database(Path::new("/usr/share/applications"));
            }
        }
    }

    Ok(())
}

/// Copies a directory tree without following symlinks.
///
/// Permissions are limited to `0o755`: a setuid bit from an AppImage would otherwise become a
/// root-owned setuid program.
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    fs::set_permissions(dst, fs::Permissions::from_mode(0o755))?;
    for entry in WalkDir::new(src).follow_links(false) {
        let entry = entry.map_err(|e| AimError::Operation(e.to_string()))?;
        let rel = entry
            .path()
            .strip_prefix(src)
            .map_err(|e| AimError::Operation(e.to_string()))?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dst.join(rel);
        let ft = entry.file_type();
        if ft.is_dir() {
            fs::create_dir_all(&target)?;
            let mode = masked_mode(&entry)? | 0o700;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
        } else if ft.is_symlink() {
            let link_target = fs::read_link(entry.path())?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            symlink(link_target, &target)?;
        } else if ft.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            // Not `fs::copy`, which would carry over the original mode for a moment.
            std::io::copy(&mut File::open(entry.path())?, &mut File::create(&target)?)?;
            fs::set_permissions(&target, fs::Permissions::from_mode(masked_mode(&entry)?))?;
        }
    }
    Ok(())
}

fn masked_mode(entry: &walkdir::DirEntry) -> Result<u32> {
    let meta = entry
        .metadata()
        .map_err(|e| AimError::Operation(e.to_string()))?;
    Ok(meta.permissions().mode() & 0o755)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn copying_strips_special_and_shared_write_bits() {
        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
        let chmod = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
        assert!(fs::create_dir_all(src.join("dir")).is_ok());
        assert!(fs::write(src.join("dir/tool"), "x").is_ok());
        assert!(chmod(&src.join("dir/tool"), 0o6777).is_ok());
        assert!(chmod(&src.join("dir"), 0o3777).is_ok());

        assert!(copy_dir_recursive(&src, &dst).is_ok());
        for path in ["dir", "dir/tool"] {
            let mode = fs::metadata(dst.join(path)).map(|m| m.permissions().mode() & 0o7777);
            assert_eq!(mode.ok(), Some(0o755), "{path}");
        }
    }

    #[test]
    fn helper_lookup_prefers_sibling_then_prefix_then_system() {
        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let exe = tmp.path().join("bin/appimagemanager");
        let sibling = tmp.path().join("bin").join(HELPER_BIN_NAME);
        let prefixed = tmp.path().join("lib/appimagemanager").join(HELPER_BIN_NAME);
        let system = tmp.path().join("system-helper");
        let create = |path: &Path| {
            path.parent()
                .is_some_and(|dir| fs::create_dir_all(dir).is_ok())
                && fs::write(path, "").is_ok()
        };

        assert_eq!(
            helper_command(&exe, &system),
            (exe.clone(), Some("__privileged-exec"))
        );
        for helper in [&system, &prefixed, &sibling] {
            assert!(create(helper));
            assert_eq!(helper_command(&exe, &system), (helper.clone(), None));
        }
    }
}

use crate::error::{AimError, Result};
use crate::integration::bin_entry::{ensure_bin_entry_available, is_managed_bin_entry};
use crate::integration::desktop::{is_managed_desktop_content, refresh_desktop_database};
use crate::integration::icons::refresh_icon_cache;
use crate::ops::transaction::{InstallTransaction, cleanup_abandoned_staging_in};
use crate::paths::{
    HELPER_BIN_NAME, MANAGED_MARKER_FILE, SYSTEM_HELPER_PATH, normalize_path,
    validate_archive_relative_path, validate_symlink_within_root, verify_symlinks_within_root,
    write_managed_marker,
};
use crate::privilege::manifest::PrivilegedPlan;
use crate::privilege::validator::{
    LEGACY_V1_DESKTOP_PREFIX, O_NOFOLLOW, PrivilegeRoots, ensure_canonical_parent_within,
    open_source_file_nofollow, validate_plan, validate_plan_with_roots,
};
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use tempfile::{NamedTempFile, TempDir};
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

/// Server (root) side: reads a manifest file, re-validates every path against the system
/// allowlists and `PKEXEC_UID`, and applies operations atomically using pure Rust `std::fs`.
pub fn execute_manifest_as_root(manifest_path: &Path) -> Result<()> {
    let roots = PrivilegeRoots::system_from_env()?;
    execute_manifest_with_roots(manifest_path, &roots)
}

/// Applies a manifest file using explicit `roots` (allows rootless integration testing).
pub fn execute_manifest_with_roots(manifest_path: &Path, roots: &PrivilegeRoots) -> Result<()> {
    let mut manifest_file = open_source_file_nofollow(manifest_path, roots.expected_source_uid)?;
    let mut raw = Vec::new();
    manifest_file.read_to_end(&mut raw)?;
    let plan: PrivilegedPlan =
        serde_json::from_slice(&raw).map_err(|e| AimError::Serialization(e.to_string()))?;

    validate_plan_with_roots(&plan, roots)?;
    // Serialize concurrent helper invocations across users so one invocation never deletes
    // another user's in-flight `.tmp*` staging directory.
    let _helper_lock = acquire_helper_lock(roots)?;

    match plan {
        PrivilegedPlan::InstallSystem {
            staging_dir,
            install_dir,
            wrapper_source,
            bin_target,
            desktop_source,
            desktop_target,
            icons,
        } => apply_install_system(
            roots,
            &staging_dir,
            &install_dir,
            &wrapper_source,
            &bin_target,
            &desktop_source,
            &desktop_target,
            &icons,
        ),
        PrivilegedPlan::UninstallSystem {
            install_dir,
            bin_target,
            desktop_target,
            icons,
        } => apply_uninstall_system(
            roots,
            install_dir.as_deref(),
            bin_target.as_deref(),
            desktop_target.as_deref(),
            &icons,
        ),
        PrivilegedPlan::RemoveOrphanFiles { paths } => apply_remove_orphans(roots, &paths),
    }
}

/// Acquires an exclusive root-owned advisory lock in `roots.system_apps_dir` for the lifetime of
/// a helper invocation.
fn acquire_helper_lock(roots: &PrivilegeRoots) -> Result<File> {
    fs::create_dir_all(&roots.system_apps_dir)?;
    let lock_path = roots.system_apps_dir.join(".aim-helper.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(&lock_path)?;
    file.lock()?;
    Ok(file)
}

#[allow(clippy::too_many_arguments)]
fn apply_install_system(
    roots: &PrivilegeRoots,
    staging_dir: &Path,
    install_dir: &Path,
    wrapper_source: &Path,
    bin_target: &Path,
    desktop_source: &Path,
    desktop_target: &Path,
    icons: &[(PathBuf, PathBuf)],
) -> Result<()> {
    ensure_bin_entry_available(bin_target, &roots.system_managed_roots(), &[])?;

    // Pin all source file descriptors with O_NOFOLLOW + UID check upfront.
    let mut wrapper_file = open_source_file_nofollow(wrapper_source, roots.expected_source_uid)?;
    let mut desktop_file = open_source_file_nofollow(desktop_source, roots.expected_source_uid)?;
    let mut icon_files = Vec::with_capacity(icons.len());
    for (src, dst) in icons {
        let f = open_source_file_nofollow(src, roots.expected_source_uid)?;
        icon_files.push((f, dst.as_path()));
    }

    fs::create_dir_all(&roots.system_apps_dir)?;
    // Recover/clean any `.tmp*` directory left behind if a previous helper was SIGKILLed.
    cleanup_abandoned_staging_in(&roots.system_apps_dir);
    ensure_canonical_parent_within(install_dir, &roots.system_apps_dir)?;
    if let Ok(meta) = install_dir.symlink_metadata() {
        if !meta.is_dir() {
            return Err(AimError::PrivilegeValidation(format!(
                "install target '{}' is not a directory",
                install_dir.display()
            )));
        }
        if !has_managed_marker(install_dir) {
            return Err(AimError::PrivilegeValidation(format!(
                "existing directory '{}' is missing {}",
                install_dir.display(),
                MANAGED_MARKER_FILE
            )));
        }
    }

    // Stage into a sibling temporary directory inside `system_apps_dir` so replacement is
    // same-filesystem and rolls back cleanly if any subsequent step fails.
    let staging_root = TempDir::new_in(&roots.system_apps_dir)?;
    let staged_payload = staging_root.path().join("payload");
    copy_dir_recursive_checked(staging_dir, &staged_payload, roots.expected_source_uid)?;
    write_managed_marker(&staged_payload)?;

    let mut txn = InstallTransaction::default();
    txn.swap_payload(staging_root, &staged_payload, install_dir)?;

    if let Some(parent) = bin_target.parent() {
        fs::create_dir_all(parent)?;
    }
    ensure_canonical_parent_within(bin_target, &roots.system_bin_dir)?;
    txn.protect(bin_target)?;
    write_atomic_from_file(&mut wrapper_file, bin_target, 0o755)?;

    if let Some(parent) = desktop_target.parent() {
        fs::create_dir_all(parent)?;
    }
    ensure_canonical_parent_within(desktop_target, &roots.system_desktop_dir)?;
    if desktop_target.symlink_metadata().is_ok_and(|m| m.is_file()) {
        let existing_desktop = fs::read_to_string(desktop_target)?;
        if !is_managed_desktop_content(&existing_desktop) {
            return Err(AimError::PrivilegeValidation(format!(
                "refusing to overwrite unmanaged desktop file: {}",
                desktop_target.display()
            )));
        }
    }
    txn.protect(desktop_target)?;
    write_atomic_from_file(&mut desktop_file, desktop_target, 0o644)?;

    for (icon_file, dst) in &mut icon_files {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        ensure_canonical_parent_within(dst, &roots.system_hicolor_dir)?;
        txn.protect(dst)?;
        write_atomic_from_file(icon_file, dst, 0o644)?;
    }

    txn.commit();

    if roots.refresh_caches {
        refresh_desktop_database(&roots.system_desktop_dir);
        if !icons.is_empty() {
            refresh_icon_cache(&roots.system_hicolor_dir);
        }
    }
    Ok(())
}

fn apply_uninstall_system(
    roots: &PrivilegeRoots,
    install_dir: Option<&Path>,
    bin_target: Option<&Path>,
    desktop_target: Option<&Path>,
    icons: &[PathBuf],
) -> Result<()> {
    cleanup_abandoned_staging_in(&roots.system_apps_dir);

    // Phase 1: Validate every target BEFORE deleting anything so a rejection never leaves a
    // partially deleted installation behind.
    let dir_to_remove = if let Some(dir) = install_dir
        && let Ok(meta) = dir.symlink_metadata()
    {
        validate_removable_app_dir(roots, dir, &meta)?;
        Some(dir)
    } else {
        None
    };

    let bin_to_remove = if let Some(bin) = bin_target
        && bin.symlink_metadata().is_ok()
    {
        ensure_canonical_parent_within(bin, &roots.system_bin_dir)?;
        if is_managed_bin_entry(bin, &roots.system_managed_roots(), &[]) {
            Some(bin)
        } else {
            warn!("Keeping {}: it is not ours", bin.display());
            None
        }
    } else {
        None
    };

    let desktop_to_remove = if let Some(desk) = desktop_target
        && let Ok(meta) = desk.symlink_metadata()
    {
        ensure_desktop_parent_within(roots, desk)?;
        if is_removable_desktop(roots, desk, &meta) {
            Some(desk)
        } else {
            warn!("Keeping {}: it is not ours", desk.display());
            None
        }
    } else {
        None
    };

    let mut icons_to_remove = Vec::new();
    for icon in icons {
        if let Ok(meta) = icon.symlink_metadata() {
            ensure_canonical_parent_within(icon, &roots.system_hicolor_dir)?;
            if !meta.is_dir() {
                icons_to_remove.push(icon);
            }
        }
    }

    // Phase 2: All checks passed; apply removals.
    if let Some(dir) = dir_to_remove {
        fs::remove_dir_all(dir)?;
    }
    if let Some(bin) = bin_to_remove {
        fs::remove_file(bin)?;
    }
    if let Some(desk) = desktop_to_remove {
        fs::remove_file(desk)?;
        if roots.refresh_caches
            && let Some(parent) = desk.parent()
        {
            refresh_desktop_database(parent);
        }
    }
    let mut removed_icons = false;
    for icon in icons_to_remove {
        let _ = fs::remove_file(icon);
        removed_icons = true;
    }
    if removed_icons && roots.refresh_caches {
        refresh_icon_cache(&roots.system_hicolor_dir);
    }
    Ok(())
}

fn apply_remove_orphans(roots: &PrivilegeRoots, paths: &[PathBuf]) -> Result<()> {
    let mut refresh_desktop = false;
    let mut skipped = Vec::new();

    for path in paths {
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        let is_desktop = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("desktop"));
        if is_desktop {
            ensure_desktop_parent_within(roots, path)?;
            if is_removable_desktop(roots, path, &meta) {
                fs::remove_file(path)?;
                refresh_desktop = true;
            } else {
                warn!("Skipping unmanaged desktop file: {}", path.display());
                skipped.push(path.display().to_string());
            }
        } else {
            match validate_removable_app_dir(roots, path, &meta) {
                Ok(()) => fs::remove_dir_all(path)?,
                Err(e) => {
                    warn!("Skipping orphan directory {}: {e}", path.display());
                    skipped.push(path.display().to_string());
                }
            }
        }
    }

    if refresh_desktop && roots.refresh_caches {
        refresh_desktop_database(&roots.system_desktop_dir);
        refresh_desktop_database(&roots.system_desktop_dir_v1);
    }
    if !skipped.is_empty() {
        return Err(AimError::PrivilegeValidation(format!(
            "skipped unmanaged orphan item(s): {}",
            skipped.join(", ")
        )));
    }
    Ok(())
}

fn validate_removable_app_dir(
    roots: &PrivilegeRoots,
    dir: &Path,
    meta: &fs::Metadata,
) -> Result<()> {
    let (matched_root, is_v2) = if dir.starts_with(&roots.system_apps_dir) {
        (&roots.system_apps_dir, true)
    } else {
        (&roots.system_apps_dir_v1, false)
    };
    ensure_canonical_parent_within(dir, matched_root)?;
    if !meta.is_dir() {
        return Err(AimError::PrivilegeValidation(format!(
            "refusing to remove non-directory app path: {}",
            dir.display()
        )));
    }
    if is_v2 && !has_managed_marker(dir) {
        return Err(AimError::PrivilegeValidation(format!(
            "refusing to remove directory without {}: {}",
            MANAGED_MARKER_FILE,
            dir.display()
        )));
    }
    Ok(())
}

fn ensure_desktop_parent_within(roots: &PrivilegeRoots, desk: &Path) -> Result<()> {
    let matched_root = if desk.starts_with(&roots.system_desktop_dir) {
        &roots.system_desktop_dir
    } else {
        &roots.system_desktop_dir_v1
    };
    ensure_canonical_parent_within(desk, matched_root)
}

/// Returns `true` if `desk` is a managed `.desktop` file we may safely delete: either a regular
/// file carrying our managed marker, or a v1 `appimagekit_*.desktop` symlink pointing into
/// `/opt/appimage-manager-apps` (even if dangling).
fn is_removable_desktop(roots: &PrivilegeRoots, desk: &Path, meta: &fs::Metadata) -> bool {
    if meta.is_file() {
        return fs::read_to_string(desk).is_ok_and(|content| is_managed_desktop_content(&content));
    }
    if meta.is_symlink() {
        return is_v1_managed_desktop_symlink(roots, desk);
    }
    false
}

fn is_v1_managed_desktop_symlink(roots: &PrivilegeRoots, desk: &Path) -> bool {
    let is_v1_name = desk
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(LEGACY_V1_DESKTOP_PREFIX));
    if !is_v1_name {
        return false;
    }
    let Ok(link) = fs::read_link(desk) else {
        return false;
    };
    let target = desk.parent().unwrap_or(Path::new("/")).join(link);
    let has_parent_dir = target.components().any(|c| c == Component::ParentDir);
    if !has_parent_dir && target.starts_with(&roots.system_apps_dir_v1) {
        return true;
    }
    fs::canonicalize(&target)
        .is_ok_and(|resolved| resolved.starts_with(normalize_path(&roots.system_apps_dir_v1)))
}

fn has_managed_marker(dir: &Path) -> bool {
    dir.join(MANAGED_MARKER_FILE)
        .symlink_metadata()
        .is_ok_and(|m| m.is_file())
}

/// Atomically writes `src_file` to `dst` via a sibling temporary file + explicit permissions +
/// `rename`, never copying source permission bits and never following a symlink at `dst`.
fn write_atomic_from_file(src_file: &mut File, dst: &Path, mode: u32) -> Result<()> {
    let dir = dst
        .parent()
        .ok_or_else(|| AimError::Operation(format!("no parent directory: {}", dst.display())))?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    std::io::copy(src_file, tmp.as_file_mut())?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(mode))?;
    tmp.as_file().sync_all()?;
    tmp.persist(dst).map_err(|e| AimError::Io(e.error))?;
    Ok(())
}

/// Copies a directory tree without following symlinks, enforcing UID ownership on sources,
/// stripping special/shared-write permission bits, and rejecting absolute or escaping symlinks.
fn copy_dir_recursive_checked(src: &Path, dst: &Path, expected_uid: Option<u32>) -> Result<()> {
    fs::create_dir_all(dst)?;
    fs::set_permissions(dst, fs::Permissions::from_mode(0o755))?;
    let canonical_dst = fs::canonicalize(dst)?;
    let mut deferred_dir_perms: Vec<(PathBuf, u32)> = Vec::new();
    let mut created_symlinks: Vec<PathBuf> = Vec::new();

    for entry in WalkDir::new(src).follow_links(false) {
        let entry = entry.map_err(|e| AimError::Operation(e.to_string()))?;
        let rel_raw = entry
            .path()
            .strip_prefix(src)
            .map_err(|e| AimError::Operation(e.to_string()))?;
        if rel_raw.as_os_str().is_empty() {
            continue;
        }
        let rel = validate_archive_relative_path(rel_raw)?;
        if rel == Path::new(MANAGED_MARKER_FILE) {
            return Err(AimError::PrivilegeValidation(format!(
                "staging directory may not contain reserved marker '{}'",
                rel.display()
            )));
        }

        let target = dst.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
            if !fs::canonicalize(parent)?.starts_with(&canonical_dst) {
                return Err(AimError::PathTraversal(rel.display().to_string()));
            }
        }

        let ft = entry.file_type();
        if ft.is_dir() {
            let meta = entry
                .metadata()
                .map_err(|e| AimError::Operation(e.to_string()))?;
            check_entry_uid(entry.path(), &meta, expected_uid)?;
            if target.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                return Err(AimError::PathTraversal(rel.display().to_string()));
            }
            fs::create_dir_all(&target)?;
            deferred_dir_perms.push((target, (meta.permissions().mode() & 0o755) | 0o700));
        } else if ft.is_symlink() {
            let meta = entry
                .metadata()
                .map_err(|e| AimError::Operation(e.to_string()))?;
            check_entry_uid(entry.path(), &meta, expected_uid)?;
            let link_target = fs::read_link(entry.path())?;
            validate_symlink_within_root(dst, &rel, &link_target)?;
            if target.symlink_metadata().is_ok() {
                return Err(AimError::PathTraversal(rel.display().to_string()));
            }
            symlink(&link_target, &target)?;
            created_symlinks.push(rel);
        } else if ft.is_file() {
            let mut src_file = open_source_file_nofollow(entry.path(), expected_uid)?;
            let mode = src_file.metadata()?.permissions().mode() & 0o755;
            // Not `fs::copy`, which would carry over the original mode for a moment.
            let mut dst_file = File::create(&target)?;
            std::io::copy(&mut src_file, &mut dst_file)?;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
        } else {
            return Err(AimError::PrivilegeValidation(format!(
                "unsupported special file in staging: {}",
                entry.path().display()
            )));
        }
    }

    verify_symlinks_within_root(&canonical_dst, &created_symlinks)?;

    for (dir_path, perm) in deferred_dir_perms.into_iter().rev() {
        if dir_path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            fs::set_permissions(&dir_path, fs::Permissions::from_mode(perm))?;
        }
    }
    Ok(())
}

fn check_entry_uid(path: &Path, meta: &fs::Metadata, expected_uid: Option<u32>) -> Result<()> {
    if let Some(uid) = expected_uid
        && meta.uid() != uid
    {
        return Err(AimError::PrivilegeValidation(format!(
            "staging entry '{}' is owned by uid {}, expected {uid}",
            path.display(),
            meta.uid()
        )));
    }
    Ok(())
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

        assert!(copy_dir_recursive_checked(&src, &dst, None).is_ok());
        for path in ["dir", "dir/tool"] {
            let mode = fs::metadata(dst.join(path)).map(|m| m.permissions().mode() & 0o7777);
            assert_eq!(mode.ok(), Some(0o755), "{path}");
        }
    }

    #[test]
    fn copying_rejects_absolute_and_chained_escaping_symlinks() {
        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let (src_abs, dst_abs) = (tmp.path().join("src_abs"), tmp.path().join("dst_abs"));
        assert!(fs::create_dir_all(&src_abs).is_ok());
        assert!(symlink("/etc/passwd", src_abs.join("leak")).is_ok());
        assert!(copy_dir_recursive_checked(&src_abs, &dst_abs, None).is_err());

        let (src_chain, dst_chain) = (tmp.path().join("src_chain"), tmp.path().join("dst_chain"));
        assert!(fs::create_dir_all(src_chain.join("a/b")).is_ok());
        assert!(symlink("../..", src_chain.join("a/b/r")).is_ok());
        assert!(symlink("a/b/r/../..", src_chain.join("esc")).is_ok());
        assert!(copy_dir_recursive_checked(&src_chain, &dst_chain, None).is_err());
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

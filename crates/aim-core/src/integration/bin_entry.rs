//! Launch entries in `bin` directories, and the ownership check that protects the user's own
//! scripts of the same name.

use crate::error::{AimError, Result};
use crate::paths::{AppPaths, SYSTEM_APPS_DIR, SYSTEM_APPS_DIR_V1, normalize_path};
use crate::shell::single_quote;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

/// Comment that identifies the wrapper scripts we generate.
pub const WRAPPER_MARKER: &str = "# Managed by AppImage Manager";

/// System-wide directories that only AppImage Manager installs into.
#[must_use]
pub fn system_managed_roots() -> Vec<PathBuf> {
    vec![
        PathBuf::from(SYSTEM_APPS_DIR),
        PathBuf::from(SYSTEM_APPS_DIR_V1),
    ]
}

/// Every directory, per-user or system-wide, that only AppImage Manager installs into.
#[must_use]
pub fn managed_roots(paths: &AppPaths) -> Vec<PathBuf> {
    let mut roots = vec![
        paths.library_dir.clone(),
        paths.user_apps_dir.clone(),
        paths.v1_legacy_apps_dir.clone(),
        paths.v1_legacy_library_dir.clone(),
    ];
    roots.extend(system_managed_roots());
    roots
}

/// Whether `entry` was created by AppImage Manager: a wrapper script carrying our marker, or a
/// symlink into one of `roots` or to one of `known_targets`.
#[must_use]
pub fn is_managed_bin_entry(entry: &Path, roots: &[PathBuf], known_targets: &[&Path]) -> bool {
    let Ok(meta) = entry.symlink_metadata() else {
        return false;
    };
    if meta.is_file() {
        return has_wrapper_marker(entry);
    }
    if !meta.is_symlink() {
        return false;
    }
    let Ok(link) = fs::read_link(entry) else {
        return false;
    };
    let target = entry.parent().unwrap_or(Path::new("/")).join(link);

    // Compare as written first, so a dangling link to a deleted app is still recognised.
    let has_parent_dir = target.components().any(|c| c == Component::ParentDir);
    let matches = |path: &Path| {
        known_targets.contains(&path) || roots.iter().any(|root| path.starts_with(root))
    };
    if !has_parent_dir && matches(&target) {
        return true;
    }
    fs::canonicalize(&target).is_ok_and(|resolved| {
        known_targets
            .iter()
            .any(|known| resolved == normalize_path(known))
            || roots
                .iter()
                .any(|root| resolved.starts_with(normalize_path(root)))
    })
}

/// Fails when `entry` exists but belongs to the user or another program.
pub fn ensure_bin_entry_available(
    entry: &Path,
    roots: &[PathBuf],
    known_targets: &[&Path],
) -> Result<()> {
    if entry.symlink_metadata().is_err() || is_managed_bin_entry(entry, roots, known_targets) {
        return Ok(());
    }
    Err(AimError::Operation(format!(
        "'{}' already exists and was not created by AppImage Manager. Rename or remove it, then try again.",
        entry.display()
    )))
}

/// Atomically points `entry` at `target`. The caller must have checked ownership.
pub fn write_bin_symlink(entry: &Path, target: &Path) -> Result<()> {
    replace_entry(entry, |tmp| symlink(target, tmp))
}

/// Atomically writes an executable wrapper script. The caller must have checked ownership.
pub fn write_bin_wrapper(entry: &Path, content: &str) -> Result<()> {
    replace_entry(entry, |tmp| {
        fs::write(tmp, content)?;
        fs::set_permissions(tmp, fs::Permissions::from_mode(0o755))
    })
}

fn replace_entry(entry: &Path, create: impl Fn(&Path) -> std::io::Result<()>) -> Result<()> {
    let dir = entry
        .parent()
        .ok_or_else(|| AimError::Operation(format!("no parent directory: {}", entry.display())))?;
    fs::create_dir_all(dir)?;
    let staging = tempfile::TempDir::new_in(dir)?;
    let tmp = staging.path().join("entry");
    create(&tmp)?;
    fs::rename(&tmp, entry)?;
    Ok(())
}

/// Builds the wrapper script for an extracted AppImage.
///
/// It must not change the working directory: `app ./file.txt` has to keep working.
#[must_use]
pub fn build_wrapper_script(app_name: &str, install_dir: &Path, rel_exec: &Path) -> String {
    let safe_name = app_name.replace(['\r', '\n'], " ");
    let app_dir = single_quote(&install_dir.to_string_lossy());
    let mut exec = String::new();
    for ch in rel_exec.to_string_lossy().chars() {
        if matches!(ch, '"' | '\\' | '$' | '`') {
            exec.push('\\');
        }
        exec.push(ch);
    }
    format!(
        "#!/bin/sh\n\
         {WRAPPER_MARKER} ({safe_name})\n\
         export APPDIR={app_dir}\n\
         export DESKTOPINTEGRATION=1\n\
         exec \"$APPDIR/{exec}\" \"$@\"\n"
    )
}

fn has_wrapper_marker(path: &Path) -> bool {
    let mut head = Vec::new();
    File::open(path)
        .and_then(|f| f.take(1024).read_to_end(&mut head))
        .is_ok()
        && String::from_utf8_lossy(&head)
            .lines()
            .any(|line| line.starts_with(WRAPPER_MARKER))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn ownership_covers_links_wrappers_and_foreign_files() {
        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let dir = tmp.path();
        let library = dir.join("library");
        let registered = dir.join("Downloads/x.AppImage");
        let roots = [library.clone()];
        let owned = |name: &str| is_managed_bin_entry(&dir.join(name), &roots, &[&registered]);

        assert!(symlink(library.join("gone.AppImage"), dir.join("dangling")).is_ok());
        assert!(symlink(&registered, dir.join("registered")).is_ok());
        assert!(symlink("/usr/bin/env", dir.join("foreign-link")).is_ok());
        assert!(symlink(library.join("../evil"), dir.join("escaping")).is_ok());
        assert!(fs::write(dir.join("script"), "#!/bin/sh\necho mine\n").is_ok());
        let wrapper = build_wrapper_script("Demo", Path::new("/opt/x"), Path::new("AppRun"));
        assert!(write_bin_wrapper(&dir.join("wrapper"), &wrapper).is_ok());

        for name in ["dangling", "registered", "wrapper"] {
            assert!(owned(name), "{name} is ours");
        }
        for name in ["foreign-link", "escaping", "script", "missing"] {
            assert!(!owned(name), "{name} is not ours");
        }
    }

    #[test]
    fn wrapper_does_not_change_directory() {
        let script = build_wrapper_script("Demo", Path::new("/a b/it's"), Path::new("AppRun"));
        assert!(!script.contains("cd "));
        assert!(script.contains("export APPDIR='/a b/it'\\''s'\n"));
        assert!(script.contains("exec \"$APPDIR/AppRun\" \"$@\"\n"));
    }
}

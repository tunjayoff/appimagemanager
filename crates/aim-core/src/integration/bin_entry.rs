//! Launch entries in `bin` directories, and the ownership check that protects the user's own
//! scripts of the same name.

use crate::error::{AimError, Result};
use crate::integration::desktop::manager_binary_path;
use crate::paths::{AppPaths, SYSTEM_APPS_DIR, SYSTEM_APPS_DIR_V1, normalize_path};
use crate::shell::single_quote;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use tracing::warn;

/// Comment that identifies the wrapper scripts we generate.
pub const WRAPPER_MARKER: &str = "# Managed by AppImage Manager";

/// Standard system binary directories checked to prevent shadowing system commands.
pub const SYSTEM_COMMAND_DIRS: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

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

/// Builds a wrapper script that launches an app through `appimagemanager run`, so terminal
/// invocations honour the app's Bubblewrap sandbox configuration.
#[must_use]
pub fn build_sandbox_wrapper_script(app_name: &str, slug: &str) -> String {
    let safe_name = app_name.replace(['\r', '\n'], " ");
    let manager = single_quote(&manager_binary_path().to_string_lossy());
    let safe_slug = single_quote(slug);
    format!(
        "#!/bin/sh\n\
         {WRAPPER_MARKER} ({safe_name})\n\
         exec {manager} run {safe_slug} -- \"$@\"\n"
    )
}

/// Returns all `PATH` directories plus [`SYSTEM_COMMAND_DIRS`] (deduplicated).
#[must_use]
pub fn command_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    for sys_dir in SYSTEM_COMMAND_DIRS {
        let p = PathBuf::from(sys_dir);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

/// Returns the path of an existing unmanaged executable named `command_name` in `search_dirs`
/// outside `target_bin_dir`, if installing `command_name` into `target_bin_dir` would shadow it.
#[must_use]
pub fn shadowed_command_path(
    command_name: &str,
    target_bin_dir: &Path,
    search_dirs: &[PathBuf],
    managed_roots: &[PathBuf],
    known_targets: &[&Path],
) -> Option<PathBuf> {
    let target_norm = normalize_path(target_bin_dir);
    for dir in search_dirs {
        if normalize_path(dir) == target_norm {
            continue;
        }
        let candidate = dir.join(command_name);
        if is_executable_file(&candidate)
            && !is_managed_bin_entry(&candidate, managed_roots, known_targets)
        {
            return Some(candidate);
        }
    }
    None
}

/// Chooses the launcher command name inside `target_bin_dir`, appending `-appimage` when `slug`
/// would shadow an existing unmanaged command in `PATH` or standard system binary directories.
#[must_use]
pub fn resolve_bin_command_name(
    slug: &str,
    target_bin_dir: &Path,
    managed_roots: &[PathBuf],
    known_targets: &[&Path],
) -> String {
    let search_dirs = command_search_dirs();
    resolve_bin_command_name_in(
        slug,
        target_bin_dir,
        &search_dirs,
        managed_roots,
        known_targets,
    )
}

/// Testable variant of [`resolve_bin_command_name`] taking explicit `search_dirs`.
#[must_use]
pub fn resolve_bin_command_name_in(
    slug: &str,
    target_bin_dir: &Path,
    search_dirs: &[PathBuf],
    managed_roots: &[PathBuf],
    known_targets: &[&Path],
) -> String {
    let Some(shadowed) = shadowed_command_path(
        slug,
        target_bin_dir,
        search_dirs,
        managed_roots,
        known_targets,
    ) else {
        return slug.to_owned();
    };
    let mut candidate = format!("{slug}-appimage");
    let mut suffix = 2u32;
    while shadowed_command_path(
        &candidate,
        target_bin_dir,
        search_dirs,
        managed_roots,
        known_targets,
    )
    .is_some()
    {
        candidate = format!("{slug}-appimage-{suffix}");
        suffix = suffix.saturating_add(1);
    }
    warn!(
        "Command '{slug}' would shadow '{}'; installing launcher as '{candidate}' instead",
        shadowed.display()
    );
    candidate
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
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

    #[test]
    fn sandbox_wrapper_delegates_to_manager_run() {
        let script = build_sandbox_wrapper_script("Demo App", "demo-app");
        assert!(script.contains(WRAPPER_MARKER));
        assert!(script.contains(" run 'demo-app' -- \"$@\"\n"));
    }

    #[test]
    fn command_shadowing_adds_appimage_suffix_and_ignores_target_and_managed_entries() {
        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let target_bin = tmp.path().join("local/bin");
        let sys_bin = tmp.path().join("usr/bin");
        let other_bin = tmp.path().join("usr/local/bin");
        for dir in [&target_bin, &sys_bin, &other_bin] {
            assert!(fs::create_dir_all(dir).is_ok());
        }

        let make_exec = |path: &Path, body: &str| {
            assert!(fs::write(path, body).is_ok());
            assert!(fs::set_permissions(path, fs::Permissions::from_mode(0o755)).is_ok());
        };
        make_exec(&sys_bin.join("sudo"), "#!/bin/sh\n");
        make_exec(&target_bin.join("demo"), "#!/bin/sh\n");
        let managed = build_wrapper_script(
            "Demo",
            Path::new("/opt/appimage-manager/demo"),
            Path::new("AppRun"),
        );
        make_exec(&other_bin.join("migrating"), &managed);

        let search_dirs = vec![target_bin.clone(), other_bin, sys_bin.clone()];
        let roots = vec![PathBuf::from("/opt/appimage-manager")];

        assert_eq!(
            resolve_bin_command_name_in("sudo", &target_bin, &search_dirs, &roots, &[]),
            "sudo-appimage"
        );
        make_exec(&sys_bin.join("sudo-appimage"), "#!/bin/sh\n");
        assert_eq!(
            resolve_bin_command_name_in("sudo", &target_bin, &search_dirs, &roots, &[]),
            "sudo-appimage-2"
        );
        assert_eq!(
            resolve_bin_command_name_in("demo", &target_bin, &search_dirs, &roots, &[]),
            "demo"
        );
        assert_eq!(
            resolve_bin_command_name_in("migrating", &target_bin, &search_dirs, &roots, &[]),
            "migrating"
        );
    }
}

use crate::model::SystemDiagnostics;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use which::which;

const LIBFUSE2_SONAME: &str = "libfuse.so.2";

/// Collects non-intrusive system diagnostics from `/etc/os-release`, `/proc`, `PATH`, and
/// standard library directories (falling back to `ldconfig -p` only if `libfuse.so.2` is not
/// found directly on disk).
#[must_use]
pub fn collect_diagnostics() -> SystemDiagnostics {
    let os_pretty_name = read_os_pretty_name().unwrap_or_else(|| "Linux".to_owned());
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")
        .map_or_else(|_| "unknown".to_owned(), |s| s.trim().to_owned());

    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".to_owned());
    let desktop_env = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".to_owned());

    SystemDiagnostics {
        os_pretty_name,
        kernel,
        arch: std::env::consts::ARCH.to_owned(),
        session_type,
        desktop_env,
        has_fuse2: detect_fuse2(),
        has_fuse3: which("fusermount3").is_ok(),
        has_bwrap: which("bwrap").is_ok(),
        has_pkexec: which("pkexec").is_ok(),
        has_update_desktop_db: which("update-desktop-database").is_ok(),
        has_icon_cache_tool: which("gtk-update-icon-cache").is_ok(),
    }
}

/// Checks whether Type 2 AppImages can mount via FUSE2: `fusermount`, `/dev/fuse`, and
/// `libfuse.so.2` must all be present.
#[must_use]
pub(crate) fn detect_fuse2() -> bool {
    let host_arch = std::env::consts::ARCH;
    let dirs = standard_lib_dirs(host_arch);
    detect_fuse2_with(
        which("fusermount").is_ok(),
        Path::new("/dev/fuse"),
        &dirs,
        host_arch,
        query_ldconfig_cache,
    )
}

fn detect_fuse2_with<F>(
    has_fusermount: bool,
    dev_fuse: &Path,
    lib_dirs: &[PathBuf],
    host_arch: &str,
    ldconfig_provider: F,
) -> bool
where
    F: FnOnce() -> Option<String>,
{
    if !has_fusermount || !dev_fuse.exists() {
        return false;
    }
    if lib_dirs
        .iter()
        .any(|dir| dir.join(LIBFUSE2_SONAME).is_file())
    {
        return true;
    }
    ldconfig_provider()
        .is_some_and(|output| ldconfig_output_has_libfuse2(&output, host_arch, Path::is_file))
}

fn standard_lib_dirs(host_arch: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(env_paths) = std::env::var_os("LD_LIBRARY_PATH") {
        dirs.extend(std::env::split_paths(&env_paths).filter(|p| !p.as_os_str().is_empty()));
    }
    let multiarch: &[&str] = match host_arch {
        "x86_64" => &["x86_64-linux-gnu"],
        "aarch64" => &["aarch64-linux-gnu"],
        "arm" => &["arm-linux-gnueabihf", "arm-linux-gnueabi"],
        "x86" => &["i386-linux-gnu"],
        "riscv64" => &["riscv64-linux-gnu"],
        "powerpc64" => &["powerpc64le-linux-gnu", "powerpc64-linux-gnu"],
        "s390x" => &["s390x-linux-gnu"],
        _ => &[],
    };
    for triplet in multiarch {
        dirs.push(PathBuf::from(format!("/usr/lib/{triplet}")));
        dirs.push(PathBuf::from(format!("/lib/{triplet}")));
    }
    for base in ["/usr/lib64", "/lib64", "/usr/lib", "/lib"] {
        dirs.push(PathBuf::from(base));
    }
    dirs
}

fn query_ldconfig_cache() -> Option<String> {
    for bin in ["ldconfig", "/sbin/ldconfig", "/usr/sbin/ldconfig"] {
        if let Ok(output) = Command::new(bin).arg("-p").output()
            && output.status.success()
        {
            return String::from_utf8(output.stdout).ok();
        }
    }
    None
}

fn ldconfig_output_has_libfuse2<P>(output: &str, host_arch: &str, path_exists: P) -> bool
where
    P: Fn(&Path) -> bool,
{
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(LIBFUSE2_SONAME) else {
            continue;
        };
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        if let Some(meta) = rest.split('(').nth(1).and_then(|s| s.split(')').next())
            && !ldconfig_meta_matches_arch(meta, host_arch)
        {
            continue;
        }
        if let Some(target) = rest.split("=>").nth(1).map(str::trim)
            && !target.is_empty()
            && path_exists(Path::new(target))
        {
            return true;
        }
    }
    false
}

fn ldconfig_meta_matches_arch(meta: &str, host_arch: &str) -> bool {
    let lower = meta.to_ascii_lowercase();
    match host_arch {
        "x86_64" => lower.contains("x86-64"),
        "aarch64" => lower.contains("aarch64"),
        _ => true,
    }
}

fn read_os_pretty_name() -> Option<String> {
    let content = fs::read_to_string("/etc/os-release").ok()?;
    for line in content.lines() {
        if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
            return Some(val.trim().trim_matches('"').to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn fuse2_requires_fusermount_dev_fuse_and_libfuse2() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let dev_fuse = tmp.path().join("fuse");
        let missing_dev = tmp.path().join("no-fuse");
        let lib_dir = tmp.path().join("lib");
        fs::create_dir_all(&lib_dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        fs::write(&dev_fuse, b"").unwrap_or_else(|e| panic!("write dev: {e}"));

        let dirs = vec![lib_dir.clone()];

        // Without libfuse.so.2 (and empty ldconfig), FUSE2 is unavailable.
        assert!(!detect_fuse2_with(true, &dev_fuse, &dirs, "x86_64", || {
            None
        }));

        // Dangling symlink for libfuse.so.2 must not count as installed.
        let lib_path = lib_dir.join(LIBFUSE2_SONAME);
        symlink(lib_dir.join("missing.so.2.9.9"), &lib_path)
            .unwrap_or_else(|e| panic!("symlink: {e}"));
        assert!(!detect_fuse2_with(true, &dev_fuse, &dirs, "x86_64", || {
            None
        }));
        fs::remove_file(&lib_path).unwrap_or_else(|e| panic!("rm: {e}"));

        // With a real libfuse.so.2 file, all three prerequisites must hold.
        fs::write(&lib_path, b"elf").unwrap_or_else(|e| panic!("write lib: {e}"));
        assert!(detect_fuse2_with(true, &dev_fuse, &dirs, "x86_64", || None));
        assert!(!detect_fuse2_with(
            false,
            &dev_fuse,
            &dirs,
            "x86_64",
            || None
        ));
        assert!(!detect_fuse2_with(
            true,
            &missing_dev,
            &dirs,
            "x86_64",
            || None
        ));
    }

    #[test]
    fn fuse2_falls_back_to_ldconfig_and_filters_arch() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let dev_fuse = tmp.path().join("fuse");
        let target_lib = tmp.path().join("libfuse.so.2.9.9");
        fs::write(&dev_fuse, b"").unwrap_or_else(|e| panic!("write dev: {e}"));
        fs::write(&target_lib, b"elf").unwrap_or_else(|e| panic!("write lib: {e}"));

        // Only fuse3 or libfuse.so.20 must not match.
        let wrong_libs = format!(
            "\tlibfuse3.so.4 (libc6,x86-64) => {}\n\tlibfuse.so.20 (libc6,x86-64) => {}\n",
            target_lib.display(),
            target_lib.display()
        );
        assert!(!detect_fuse2_with(true, &dev_fuse, &[], "x86_64", || Some(
            wrong_libs
        )));

        // 32-bit libc6 entry must not satisfy x86_64.
        let wrong_arch = format!("\tlibfuse.so.2 (libc6) => {}\n", target_lib.display());
        assert!(!detect_fuse2_with(true, &dev_fuse, &[], "x86_64", || Some(
            wrong_arch
        )));

        // Stale ldconfig entry pointing to a non-existent file must not match.
        let stale = "\tlibfuse.so.2 (libc6,x86-64) => /nonexistent/libfuse.so.2\n".to_owned();
        assert!(!detect_fuse2_with(true, &dev_fuse, &[], "x86_64", || Some(
            stale
        )));

        // Valid matching ldconfig entry succeeds.
        let valid = format!(
            "\tlibfuse.so.2 (libc6,x86-64) => {}\n",
            target_lib.display()
        );
        assert!(detect_fuse2_with(true, &dev_fuse, &[], "x86_64", || Some(
            valid
        )));
    }
}

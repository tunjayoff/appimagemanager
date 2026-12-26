use crate::model::SystemDiagnostics;
use std::fs;
use which::which;

/// Collects non-intrusive system diagnostics without invoking external tools like `lsb_release`.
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
        has_fuse2: which("fusermount").is_ok(),
        has_fuse3: which("fusermount3").is_ok(),
        has_bwrap: which("bwrap").is_ok(),
        has_pkexec: which("pkexec").is_ok(),
        has_update_desktop_db: which("update-desktop-database").is_ok(),
        has_icon_cache_tool: which("gtk-update-icon-cache").is_ok(),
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

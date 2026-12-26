use crate::error::Result;
use crate::model::{ExtractedIcon, IconFormat};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::{debug, warn};
use which::which;

/// Path of an icon below a `hicolor` theme root.
#[must_use]
pub fn icon_relative_path(slug: &str, icon: &ExtractedIcon) -> PathBuf {
    let size_dir = match (icon.format, icon.size) {
        (IconFormat::Svg | IconFormat::Svgz, _) => "scalable".to_owned(),
        (IconFormat::Png, Some(px)) => format!("{px}x{px}"),
        (IconFormat::Png, None) => "128x128".to_owned(),
    };
    Path::new(&size_dir).join("apps").join(format!(
        "{}.{}",
        icon_name_for_slug(slug),
        icon.format.extension()
    ))
}

/// Installs all extracted icons into `hicolor_dir` using their real PNG IHDR dimensions or `scalable`.
///
/// Returns `(icon_theme_name, list_of_written_paths)` so uninstallation can cleanly remove
/// every exact file that was installed.
pub fn install_user_icons(
    hicolor_dir: &Path,
    slug: &str,
    icons: &[ExtractedIcon],
) -> Result<(String, Vec<PathBuf>)> {
    let icon_theme_name = icon_name_for_slug(slug);
    let mut installed_paths = Vec::new();

    for icon in icons {
        let target_file = hicolor_dir.join(icon_relative_path(slug, icon));
        if let Some(dir) = target_file.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(&target_file, &icon.data)?;
        fs::set_permissions(&target_file, fs::Permissions::from_mode(0o644))?;
        installed_paths.push(target_file);
    }

    if !installed_paths.is_empty() {
        refresh_icon_cache(hicolor_dir);
    }

    Ok((icon_theme_name, installed_paths))
}

/// Removes a list of previously installed user icon files and updates the icon cache.
pub fn remove_user_icons(hicolor_dir: &Path, paths: &[PathBuf]) {
    let mut removed_any = false;
    for path in paths {
        if path.symlink_metadata().is_ok() {
            if let Err(e) = fs::remove_file(path) {
                warn!("Could not remove icon {}: {e}", path.display());
            } else {
                removed_any = true;
            }
        }
    }
    if removed_any {
        refresh_icon_cache(hicolor_dir);
    }
}

/// Runs `gtk-update-icon-cache` if present (non-fatal).
pub fn refresh_icon_cache(hicolor_dir: &Path) {
    if !hicolor_dir.is_dir() {
        return;
    }
    if let Ok(bin) = which("gtk-update-icon-cache") {
        match Command::new(bin)
            .args(["-f", "-t"])
            .arg(hicolor_dir)
            .output()
        {
            Ok(out) if out.status.success() => {
                debug!("Updated icon cache for {}", hicolor_dir.display());
            }
            Ok(out) => {
                debug!(
                    "gtk-update-icon-cache exited {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(e) => warn!("Failed to run gtk-update-icon-cache: {e}"),
        }
    }
}

/// Consistent icon name used inside `.desktop` files and `hicolor/*/apps/`.
#[must_use]
pub fn icon_name_for_slug(slug: &str) -> String {
    format!("appimagemanager-{slug}")
}

use crate::appimage::elf::inspect_elf_header;
use crate::appimage::squashfs::inspect_squashfs;
use crate::error::{AimError, Result};
use crate::integration::desktop::parse_desktop_entry;
use crate::model::{AppImageFormat, AppImageMetadata};
use crate::paths::sanitize_slug;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// Inspects an AppImage file safely without executing it.
///
/// Computes streaming SHA-256, validates ELF + SquashFS structure, extracts `.desktop`
/// metadata, icons (with real PNG IHDR dimensions / SVG detection), `.upd_info`, and
/// Qt5/Wayland hints.
pub fn inspect_appimage(path: &Path) -> Result<AppImageMetadata> {
    if !path.is_file() {
        return Err(AimError::InvalidAppImage {
            path: path.to_path_buf(),
            reason: "file does not exist or is not a regular file".into(),
        });
    }

    let file_size = path.metadata()?.len();
    let elf_info = inspect_elf_header(path)?;
    let sha256 = compute_sha256(path)?;

    let fallback_name = derive_name_from_filename(path);

    let (desktop_raw, icons, qt5_needs_xcb_fallback) = match elf_info.format {
        AppImageFormat::Type2ElfSquashFs => {
            let offset = elf_info
                .squashfs_offset
                .ok_or_else(|| AimError::InvalidAppImage {
                    path: path.to_path_buf(),
                    reason: "missing SquashFS offset for Type 2 AppImage".into(),
                })?;
            let sq = inspect_squashfs(path, offset, None)?;
            (
                sq.desktop_entry_content,
                sq.icons,
                sq.qt5_needs_xcb_fallback,
            )
        }
        AppImageFormat::Type1Iso9660 => {
            // Never auto-execute Type 1 AppImages during inspection; provide clean fallback metadata.
            (None, Vec::new(), false)
        }
    };

    let parsed = desktop_raw
        .as_deref()
        .map(parse_desktop_entry)
        .unwrap_or_default();

    let name = parsed
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_name);
    let slug = derive_slug(&name, path, &sha256);

    Ok(AppImageMetadata {
        source_path: path.to_path_buf(),
        file_size,
        sha256,
        format: elf_info.format,
        squashfs_offset: elf_info.squashfs_offset,
        name,
        slug,
        version: parsed.version,
        comment: parsed.comment,
        generic_name: parsed.generic_name,
        categories: if parsed.categories.is_empty() {
            vec!["Utility".to_owned()]
        } else {
            parsed.categories
        },
        mime_types: parsed.mime_types,
        keywords: parsed.keywords,
        startup_wm_class: parsed.startup_wm_class,
        exec_template: parsed.exec,
        terminal: parsed.terminal,
        icon_name: parsed.icon,
        raw_desktop_entry: desktop_raw,
        icons,
        update_info: elf_info.update_info,
        qt5_needs_xcb_fallback,
    })
}

/// Computes the hex-encoded SHA-256 digest of a file using streaming 64 KiB reads.
pub fn compute_sha256(path: &Path) -> Result<String> {
    let file = File::open(path)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Derives a slug from the app name, then from the file name, then from `unique_hex`.
///
/// Names without any Latin letter (`微信`, `Яндекс`) would otherwise be impossible to install.
pub(crate) fn derive_slug(name: &str, path: &Path, unique_hex: &str) -> String {
    sanitize_slug(name)
        .or_else(|e| {
            // A digits-only result is just the version number, which changes on every update.
            sanitize_slug(&derive_name_from_filename(path)).and_then(|slug| {
                if slug.contains(|c: char| c.is_ascii_alphabetic()) {
                    Ok(slug)
                } else {
                    Err(e)
                }
            })
        })
        .unwrap_or_else(|_| hash_slug(unique_hex))
}

/// Last-resort slug derived from a content hash or another unique hex string.
pub(crate) fn hash_slug(unique_hex: &str) -> String {
    format!("app-{}", unique_hex.get(..8).unwrap_or(unique_hex))
}

fn derive_name_from_filename(path: &Path) -> String {
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("AppImage");
    let stem = strip_download_unique_suffix(raw_stem);
    // Strip common architecture/version suffixes like `-1.2.3-x86_64`.
    let cleaned = stem
        .split(['-', '_'])
        .take_while(|part| {
            let lower = part.to_ascii_lowercase();
            !matches!(
                lower.as_str(),
                "x86" | "x86_64" | "amd64" | "aarch64" | "arm64" | "linux"
            ) && !part.chars().next().is_some_and(|c| c.is_ascii_digit())
        })
        .collect::<Vec<_>>()
        .join(" ");

    if cleaned.trim().is_empty() {
        stem.to_owned()
    } else {
        cleaned
    }
}

/// Strips the `-0<32 hex>` uniqueness suffix added by `updater::unique_download_name` so
/// digit-leading filenames such as `7zip.AppImage` derive the same name before and after download.
fn strip_download_unique_suffix(stem: &str) -> &str {
    let Some((prefix, suffix)) = stem.rsplit_once("-0") else {
        return stem;
    };
    if !prefix.is_empty() && suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        prefix
    } else {
        stem
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_latin_names_fall_back_to_filename_then_hash() {
        let sha = "0123456789abcdef";
        let slug = |name: &str, file: &str| derive_slug(name, Path::new(file), sha);
        assert_eq!(slug("Obsidian", "/x/whatever.AppImage"), "obsidian");
        assert_eq!(slug("微信", "/x/WeChat-4.0_x86_64.AppImage"), "wechat");
        assert_eq!(slug("微信", "/x/微信.AppImage"), "app-01234567");
        assert_eq!(slug("微信", "/x/微信 4.0.AppImage"), "app-01234567");
        assert_eq!(slug("Яндекс", "/x/Яндекс-1.2.AppImage"), "app-01234567");
    }

    #[test]
    fn download_unique_suffix_is_stripped_for_digit_leading_names() {
        let uuid = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
        assert_eq!(
            derive_name_from_filename(Path::new(&format!("/dl/7zip-0{uuid}.AppImage"))),
            derive_name_from_filename(Path::new("/orig/7zip.AppImage"))
        );
        assert_eq!(
            derive_name_from_filename(Path::new(&format!("/dl/7zip-0{uuid}.AppImage"))),
            "7zip"
        );
        assert_eq!(
            derive_name_from_filename(Path::new(&format!("/dl/7zip-24.09-0{uuid}.AppImage"))),
            "7zip-24.09"
        );
        assert_eq!(
            derive_name_from_filename(Path::new(&format!("/dl/Legacy-1.1-0{uuid}.AppImage"))),
            "Legacy"
        );
        // Short numeric suffixes are not 32-hex UUIDs and must not be stripped blindly.
        assert_eq!(
            derive_name_from_filename(Path::new("/dl/7zip-0123.AppImage")),
            "7zip-0123"
        );
    }
}

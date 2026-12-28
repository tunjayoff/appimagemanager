use crate::error::{AimError, Result};
use crate::integration::desktop::parse_desktop_entry;
use crate::model::{ExtractedIcon, IconFormat, ProgressEvent, ProgressStage};
use crate::paths::{
    MANAGED_MARKER_FILE, validate_archive_relative_path, validate_symlink_within_root,
    verify_symlinks_within_root,
};
use backhand::{FilesystemReader, InnerNode, Node, SquashfsFileReader};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tracing::warn;

/// Maximum number of filesystem entries allowed when extracting a SquashFS AppImage.
const MAX_EXTRACT_ENTRIES: usize = 200_000;
/// Maximum total uncompressed bytes allowed when extracting a SquashFS AppImage (16 GiB).
const MAX_EXTRACT_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// Maximum allowed expansion ratio (uncompressed / compressed SquashFS payload).
const MAX_COMPRESSION_RATIO: u64 = 200;
/// Uncompressed threshold (64 MiB) above which [`MAX_COMPRESSION_RATIO`] is enforced,
/// so tiny legitimate archives containing compressible scripts are not falsely rejected.
const MIN_RATIO_CHECK_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum size of a single embedded metadata or icon file read during inspection (16 MiB).
const MAX_INSPECT_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Summary extracted from a Type 2 AppImage SquashFS without executing anything.
#[derive(Debug)]
pub struct SquashFsInspection {
    pub desktop_entry_content: Option<String>,
    pub icons: Vec<ExtractedIcon>,
    pub qt5_needs_xcb_fallback: bool,
}

/// Reads `.desktop`, icons, and Qt5/Wayland hints directly from an AppImage's SquashFS payload.
pub fn inspect_squashfs(
    appimage_path: &Path,
    offset: u64,
    preferred_icon_name: Option<&str>,
) -> Result<SquashFsInspection> {
    let file = File::open(appimage_path)?;
    let reader = BufReader::new(file);
    let fs_reader = FilesystemReader::from_reader_with_offset(reader, offset).map_err(|e| {
        AimError::InvalidAppImage {
            path: appimage_path.to_path_buf(),
            reason: format!("failed to parse SquashFS at offset {offset}: {e}"),
        }
    })?;

    // Index nodes by normalized relative path (without leading `/`).
    let mut node_index: HashMap<PathBuf, usize> = HashMap::new();
    let nodes: Vec<&Node<SquashfsFileReader>> = fs_reader.files().collect();
    for (idx, node) in nodes.iter().enumerate() {
        let rel = strip_leading_slash(&node.fullpath);
        node_index.insert(rel, idx);
    }

    // 1. Locate best .desktop file (prefer top-level `*.desktop`).
    let desktop_node = find_best_desktop_node(&nodes);
    let desktop_entry_content = match desktop_node {
        Some(node) => match read_node_bytes_with_name(&fs_reader, &nodes, &node_index, node, 0) {
            Ok((bytes, _)) => String::from_utf8(bytes).ok(),
            Err(e) => {
                warn!("Skipping unreadable desktop entry in AppImage: {e}");
                None
            }
        },
        None => None,
    };

    // Determine icon name from `.desktop` if not passed explicitly.
    let desktop_icon_name = desktop_entry_content
        .as_deref()
        .and_then(|content| parse_desktop_entry(content).icon);
    let icon_hint = preferred_icon_name.or(desktop_icon_name.as_deref());

    // 2. Collect icons (.DirIcon + matching hicolor/root icons).
    let icons = collect_icons(&fs_reader, &nodes, &node_index, icon_hint);

    // 3. Detect legacy Qt5 apps lacking a Wayland platform plugin.
    let qt5_needs_xcb_fallback = detect_qt5_xcb_need(&nodes);

    Ok(SquashFsInspection {
        desktop_entry_content,
        icons,
        qt5_needs_xcb_fallback,
    })
}

/// Safely extracts an AppImage's SquashFS payload to `dest_dir` in pure Rust.
///
/// Rejects path traversal (`..`) and symlinks escaping `dest_dir`. Absolute symlinks are skipped
/// with a warning. Permission bits are limited to `0o755`, so setuid, setgid, sticky and
/// group/world-writable bits from the archive never reach the disk.
pub fn extract_squashfs_to<F>(
    appimage_path: &Path,
    offset: u64,
    dest_dir: &Path,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(ProgressEvent),
{
    let file = File::open(appimage_path)?;
    let archive_payload_len = file.metadata()?.len().saturating_sub(offset).max(1);
    let reader = BufReader::new(file);
    let fs_reader = FilesystemReader::from_reader_with_offset(reader, offset).map_err(|e| {
        AimError::InvalidAppImage {
            path: appimage_path.to_path_buf(),
            reason: format!("failed to parse SquashFS at offset {offset}: {e}"),
        }
    })?;

    let nodes: Vec<&Node<SquashfsFileReader>> = fs_reader.files().collect();
    validate_extraction_budget(appimage_path, &nodes, archive_payload_len)?;

    fs::create_dir_all(dest_dir)?;
    let canonical_root = fs::canonicalize(dest_dir)?;

    let total = nodes.len().max(1);
    let mut deferred_dir_perms: Vec<(PathBuf, u32)> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::with_capacity(nodes.len());
    let mut created_symlinks: Vec<PathBuf> = Vec::new();
    let mut extracted_bytes: u64 = 0;

    for (idx, node) in nodes.iter().enumerate() {
        let rel_raw = strip_leading_slash(&node.fullpath);
        if rel_raw.as_os_str().is_empty() {
            continue;
        }
        let rel = validate_archive_relative_path(&rel_raw)?;
        if rel == Path::new(MANAGED_MARKER_FILE) {
            return Err(AimError::PathTraversal(format!(
                "archive contains reserved marker '{}'",
                rel.display()
            )));
        }
        if !seen_paths.insert(rel.clone()) {
            return Err(AimError::PathTraversal(format!(
                "duplicate archive entry '{}'",
                rel.display()
            )));
        }

        let target_path = dest_dir.join(&rel);
        // The owner keeps rwx on dirs and rw on files so we can manage and uninstall them.
        let mode = u32::from(node.header.permissions) & 0o755;

        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
            // A crafted archive may list a path both as a symlink and as a directory.
            if !fs::canonicalize(parent)?.starts_with(&canonical_root) {
                return Err(AimError::PathTraversal(rel.display().to_string()));
            }
        }

        match &node.inner {
            InnerNode::Dir(_) => {
                if target_path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                    return Err(AimError::PathTraversal(format!(
                        "directory entry collides with symlink '{}'",
                        rel.display()
                    )));
                }
                fs::create_dir_all(&target_path)?;
                deferred_dir_perms.push((target_path, mode | 0o700));
            }
            InnerNode::File(file_reader) => {
                if target_path.is_symlink() {
                    fs::remove_file(&target_path)?;
                }
                let declared_len = u64::try_from(file_reader.file_len()).unwrap_or(u64::MAX);
                let mut src = fs_reader
                    .file(file_reader)
                    .reader()
                    .take(declared_len.saturating_add(1));
                let mut dst = File::create(&target_path)?;
                let written = std::io::copy(&mut src, &mut dst)?;
                if written > declared_len {
                    return Err(AimError::InvalidAppImage {
                        path: appimage_path.to_path_buf(),
                        reason: format!(
                            "archive file '{}' exceeded its declared size ({declared_len} bytes)",
                            rel.display()
                        ),
                    });
                }
                extracted_bytes = extracted_bytes.saturating_add(written);
                check_extracted_size(appimage_path, extracted_bytes, archive_payload_len)?;
                fs::set_permissions(&target_path, fs::Permissions::from_mode(mode | 0o600))?;
            }
            InnerNode::Symlink(sym) => {
                if sym.link.is_absolute() {
                    warn!(
                        "Skipping absolute symlink '{}' -> '{}'",
                        rel.display(),
                        sym.link.display()
                    );
                    continue;
                }
                validate_symlink_within_root(dest_dir, &rel, &sym.link)?;
                if target_path.symlink_metadata().is_ok() {
                    return Err(AimError::PathTraversal(format!(
                        "symlink entry collides with existing path '{}'",
                        rel.display()
                    )));
                }
                symlink(&sym.link, &target_path)?;
                created_symlinks.push(rel);
            }
            InnerNode::CharacterDevice(_)
            | InnerNode::BlockDevice(_)
            | InnerNode::NamedPipe
            | InnerNode::Socket => {
                // Deliberately ignore special device/socket nodes inside AppImages for security.
            }
        }

        if idx % 64 == 0 || idx + 1 == total {
            #[allow(clippy::cast_precision_loss)]
            let fraction = (idx + 1) as f64 / total as f64;
            on_progress(ProgressEvent {
                stage: ProgressStage::Extract,
                fraction,
                message: format!("Extracting ({}/{})", idx + 1, total),
            });
        }
    }

    // Verify every created symlink after extraction to catch chained or dangling escapes.
    verify_symlinks_within_root(&canonical_root, &created_symlinks)?;

    // Apply directory permissions bottom-up so read-only dirs don't block writing children.
    for (dir_path, perm) in deferred_dir_perms.into_iter().rev() {
        if dir_path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            let _ = fs::set_permissions(&dir_path, fs::Permissions::from_mode(perm));
        }
    }

    Ok(())
}

fn validate_extraction_budget(
    appimage_path: &Path,
    nodes: &[&Node<SquashfsFileReader>],
    archive_payload_len: u64,
) -> Result<()> {
    if nodes.len() > MAX_EXTRACT_ENTRIES {
        return Err(AimError::InvalidAppImage {
            path: appimage_path.to_path_buf(),
            reason: format!(
                "archive contains {} entries, exceeding limit of {MAX_EXTRACT_ENTRIES}",
                nodes.len()
            ),
        });
    }
    let mut declared_total: u64 = 0;
    for node in nodes {
        if let InnerNode::File(f) = &node.inner {
            let len = u64::try_from(f.file_len()).unwrap_or(u64::MAX);
            declared_total = declared_total.saturating_add(len);
        }
    }
    check_extracted_size(appimage_path, declared_total, archive_payload_len)
}

fn check_extracted_size(
    appimage_path: &Path,
    extracted_bytes: u64,
    archive_payload_len: u64,
) -> Result<()> {
    if extracted_bytes > MAX_EXTRACT_BYTES {
        return Err(AimError::InvalidAppImage {
            path: appimage_path.to_path_buf(),
            reason: format!(
                "uncompressed archive size ({extracted_bytes} bytes) exceeds limit of {MAX_EXTRACT_BYTES} bytes"
            ),
        });
    }
    if extracted_bytes > MIN_RATIO_CHECK_BYTES
        && extracted_bytes > archive_payload_len.saturating_mul(MAX_COMPRESSION_RATIO)
    {
        return Err(AimError::InvalidAppImage {
            path: appimage_path.to_path_buf(),
            reason: format!(
                "archive compression ratio exceeds {MAX_COMPRESSION_RATIO}x ({extracted_bytes} bytes from {archive_payload_len}-byte payload)"
            ),
        });
    }
    Ok(())
}

/// Detects PNG pixel width from PNG IHDR header, or SVG/SVGZ from content/extension.
#[must_use]
pub fn detect_icon_format_and_size(
    data: &[u8],
    name_hint: &str,
) -> Option<(IconFormat, Option<u32>)> {
    // PNG signature: 89 50 4E 47 0D 0A 1A 0A + IHDR chunk (width at bytes 16..20).
    if data.len() >= 24 && &data[0..8] == b"\x89PNG\r\n\x1a\n" && &data[12..16] == b"IHDR" {
        let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        let size = width.max(height);
        return Some((IconFormat::Png, Some(normalize_hicolor_size(size))));
    }

    // Gzipped SVG (.svgz)
    if data.len() >= 2
        && data[0] == 0x1f
        && data[1] == 0x8b
        && name_hint.to_ascii_lowercase().ends_with(".svgz")
    {
        return Some((IconFormat::Svgz, None));
    }

    // Plain XML/SVG check (scan up to 4 KiB to survive long XML license headers).
    let prefix_len = data.len().min(4096);
    let prefix = String::from_utf8_lossy(&data[..prefix_len]);
    let trimmed = prefix.trim_start();
    if trimmed.contains("<svg")
        || (trimmed.starts_with("<?xml") && name_hint.to_ascii_lowercase().ends_with(".svg"))
    {
        return Some((IconFormat::Svg, None));
    }

    None
}

/// Snaps a PNG pixel dimension to the nearest standard Freedesktop hicolor icon size.
#[must_use]
pub const fn normalize_hicolor_size(px: u32) -> u32 {
    const STANDARD: &[u32] = &[16, 22, 24, 32, 48, 64, 96, 128, 192, 256, 512];
    let mut best = 128;
    let mut best_diff = u32::MAX;
    let mut i = 0;
    while i < STANDARD.len() {
        let cand = STANDARD[i];
        let diff = cand.abs_diff(px);
        if diff < best_diff {
            best_diff = diff;
            best = cand;
        }
        i += 1;
    }
    best
}

fn strip_leading_slash(p: &Path) -> PathBuf {
    p.strip_prefix("/").unwrap_or(p).to_path_buf()
}

fn find_best_desktop_node<'a>(
    nodes: &[&'a Node<SquashfsFileReader>],
) -> Option<&'a Node<SquashfsFileReader>> {
    let is_desktop_file = |n: &Node<SquashfsFileReader>| {
        matches!(n.inner, InnerNode::File(_) | InnerNode::Symlink(_))
            && n.fullpath
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("desktop"))
    };

    // Priority 1: Top-level `*.desktop`
    let top_level = nodes
        .iter()
        .copied()
        .find(|n| is_desktop_file(n) && strip_leading_slash(&n.fullpath).components().count() == 1);
    if top_level.is_some() {
        return top_level;
    }

    // Priority 2: `usr/share/applications/*.desktop`
    let xdg_desktop = nodes.iter().copied().find(|n| {
        is_desktop_file(n) && strip_leading_slash(&n.fullpath).starts_with("usr/share/applications")
    });
    if xdg_desktop.is_some() {
        return xdg_desktop;
    }

    // Priority 3: Any `.desktop` file
    nodes.iter().copied().find(|n| is_desktop_file(n))
}

fn read_node_bytes_with_name(
    fs_reader: &FilesystemReader<'_>,
    nodes: &[&Node<SquashfsFileReader>],
    node_index: &HashMap<PathBuf, usize>,
    node: &Node<SquashfsFileReader>,
    depth: u8,
) -> Result<(Vec<u8>, String)> {
    if depth > 8 {
        return Err(AimError::PathTraversal(
            "symlink loop detected in SquashFS".into(),
        ));
    }
    match &node.inner {
        InnerNode::File(f) => {
            if f.file_len() > MAX_INSPECT_FILE_BYTES {
                return Err(AimError::Operation(format!(
                    "embedded file '{}' exceeds {MAX_INSPECT_FILE_BYTES}-byte limit",
                    node.fullpath.display()
                )));
            }
            let mut buf = Vec::with_capacity(f.file_len());
            let mut r = fs_reader
                .file(f)
                .reader()
                .take((MAX_INSPECT_FILE_BYTES as u64) + 1);
            r.read_to_end(&mut buf)?;
            if buf.len() > MAX_INSPECT_FILE_BYTES {
                return Err(AimError::Operation(format!(
                    "embedded file '{}' exceeds {MAX_INSPECT_FILE_BYTES}-byte limit",
                    node.fullpath.display()
                )));
            }
            let fname = node
                .fullpath
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("icon")
                .to_owned();
            Ok((buf, fname))
        }
        InnerNode::Symlink(sym) => {
            let rel = strip_leading_slash(&node.fullpath);
            let resolved = resolve_internal_symlink(&rel, &sym.link)?;
            let target_idx = node_index.get(&resolved).ok_or_else(|| {
                AimError::NotFound(format!(
                    "symlink target '{}' not found in SquashFS",
                    resolved.display()
                ))
            })?;
            read_node_bytes_with_name(fs_reader, nodes, node_index, nodes[*target_idx], depth + 1)
        }
        _ => Err(AimError::Operation("expected file or symlink node".into())),
    }
}

fn resolve_internal_symlink(link_rel: &Path, target: &Path) -> Result<PathBuf> {
    let base = if target.is_absolute() {
        strip_leading_slash(target)
    } else {
        link_rel
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(target)
    };
    let mut normalized = PathBuf::new();
    for comp in base.components() {
        match comp {
            std::path::Component::Normal(p) => normalized.push(p),
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    return Err(AimError::PathTraversal(target.display().to_string()));
                }
            }
            std::path::Component::CurDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {}
        }
    }
    Ok(normalized)
}

fn collect_icons(
    fs_reader: &FilesystemReader<'_>,
    nodes: &[&Node<SquashfsFileReader>],
    node_index: &HashMap<PathBuf, usize>,
    icon_hint: Option<&str>,
) -> Vec<ExtractedIcon> {
    let mut collected: Vec<ExtractedIcon> = Vec::new();
    let mut seen_sizes: Vec<(IconFormat, Option<u32>)> = Vec::new();

    let try_add = |collected: &mut Vec<ExtractedIcon>,
                   seen_sizes: &mut Vec<(IconFormat, Option<u32>)>,
                   node: &Node<SquashfsFileReader>| {
        match read_node_bytes_with_name(fs_reader, nodes, node_index, node, 0) {
            Ok((bytes, resolved_fname)) => {
                if let Some((fmt, size)) = detect_icon_format_and_size(&bytes, &resolved_fname) {
                    let key = (fmt, size);
                    if !seen_sizes.contains(&key) {
                        seen_sizes.push(key);
                        collected.push(ExtractedIcon {
                            data: bytes,
                            format: fmt,
                            size,
                            original_name: resolved_fname,
                        });
                    }
                }
            }
            Err(e) => warn!("Skipping icon '{}': {e}", node.fullpath.display()),
        }
    };

    // 1. Always check `.DirIcon` first.
    if let Some(&idx) = node_index.get(Path::new(".DirIcon")) {
        try_add(&mut collected, &mut seen_sizes, nodes[idx]);
    }

    // 2. Check all hicolor / pixmaps / root icons matching `icon_hint`.
    if let Some(hint) = icon_hint {
        let hint_stem = Path::new(hint)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(hint)
            .to_ascii_lowercase();

        for node in nodes {
            if !matches!(node.inner, InnerNode::File(_) | InnerNode::Symlink(_)) {
                continue;
            }
            let rel = strip_leading_slash(&node.fullpath);
            let Some(ext) = rel.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !matches!(ext.to_ascii_lowercase().as_str(), "png" | "svg" | "svgz") {
                continue;
            }
            let Some(stem) = rel.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem.eq_ignore_ascii_case(&hint_stem) {
                try_add(&mut collected, &mut seen_sizes, node);
            }
        }
    }

    // 3. Fallback: top-level PNG/SVG icon if nothing found yet.
    if collected.is_empty() {
        for node in nodes {
            let rel = strip_leading_slash(&node.fullpath);
            if rel.components().count() == 1
                && rel
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "svg"))
            {
                try_add(&mut collected, &mut seen_sizes, node);
            }
        }
    }

    collected
}

fn detect_qt5_xcb_need(nodes: &[&Node<SquashfsFileReader>]) -> bool {
    let mut has_qt5 = false;
    let mut has_wayland_plugin = false;

    for node in nodes {
        let path_str = node.fullpath.to_string_lossy().to_ascii_lowercase();
        if path_str.contains("libqt5") {
            has_qt5 = true;
        }
        if path_str.contains("/platforms/") && path_str.contains("wayland") {
            has_wayland_plugin = true;
        }
    }

    has_qt5 && !has_wayland_plugin
}

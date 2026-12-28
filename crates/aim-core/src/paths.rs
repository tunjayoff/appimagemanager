use crate::error::{AimError, Result};
use directories::{BaseDirs, UserDirs};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

pub const SYSTEM_APPS_DIR: &str = "/opt/appimage-manager";
/// System-wide install root used by v1.
pub const SYSTEM_APPS_DIR_V1: &str = "/opt/appimage-manager-apps";
pub const SYSTEM_BIN_DIR: &str = "/usr/local/bin";
pub const SYSTEM_DESKTOP_DIR: &str = "/usr/local/share/applications";
pub const SYSTEM_HICOLOR_DIR: &str = "/usr/share/icons/hicolor";
pub const MANAGED_MARKER_FILE: &str = ".aim_managed";
pub const CLI_BIN_NAME: &str = "appimagemanager";
pub const HELPER_BIN_NAME: &str = "appimagemanager-helper";
/// Must match the PolicyKit `exec.path` annotation and every package definition.
pub const SYSTEM_HELPER_PATH: &str = "/usr/lib/appimagemanager/appimagemanager-helper";

/// All resolved XDG and system paths used by AppImage Manager.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub home_dir: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub settings_file: PathBuf,
    pub database_file: PathBuf,
    pub library_dir: PathBuf,
    pub user_apps_dir: PathBuf,
    pub user_bin_dir: PathBuf,
    pub user_desktop_dir: PathBuf,
    pub user_hicolor_dir: PathBuf,
    pub default_watch_dir: PathBuf,
    /// Legacy v1 paths for automatic one-time migration.
    pub v1_installed_json: PathBuf,
    pub v1_settings_json: PathBuf,
    pub v1_legacy_apps_dir: PathBuf,
    pub v1_legacy_library_dir: PathBuf,
}

impl AppPaths {
    /// Resolves standard XDG directories respecting `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`.
    pub fn resolve() -> Result<Self> {
        let base = BaseDirs::new()
            .ok_or_else(|| AimError::Operation("could not determine user home directory".into()))?;
        let home_dir = base.home_dir().to_path_buf();

        Ok(Self::from_roots(
            home_dir,
            base.config_dir(),
            base.data_local_dir(),
            base.cache_dir(),
        ))
    }

    /// Constructs paths from explicit roots (ideal for deterministic integration tests).
    #[must_use]
    pub fn from_roots(
        home_dir: PathBuf,
        config_root: &Path,
        data_root: &Path,
        cache_root: &Path,
    ) -> Self {
        let config_dir = config_root.join("appimage-manager");
        let data_dir = data_root.join("appimage-manager");
        let cache_dir = cache_root.join("appimage-manager");
        let user_bin_dir = home_dir.join(".local").join("bin");

        Self {
            settings_file: config_dir.join("settings.toml"),
            database_file: data_dir.join("apps.db"),
            library_dir: data_dir.join("library"),
            user_apps_dir: data_dir.join("apps"),
            user_bin_dir,
            user_desktop_dir: data_root.join("applications"),
            user_hicolor_dir: data_root.join("icons").join("hicolor"),
            default_watch_dir: home_dir.join("Applications"),
            v1_installed_json: config_dir.join("installed.json"),
            v1_settings_json: config_dir.join("settings.json"),
            v1_legacy_apps_dir: data_root.join("appimage-manager-apps"),
            v1_legacy_library_dir: data_root.join("appimage-manager-library"),
            home_dir,
            config_dir,
            data_dir,
            cache_dir,
        }
    }

    /// Ensures core user config/data directories exist.
    pub fn ensure_base_dirs(&self) -> Result<()> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.library_dir,
            &self.user_apps_dir,
            &self.user_bin_dir,
            &self.user_desktop_dir,
            &self.user_hicolor_dir,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// Parent of every [`Self::sandbox_home`].
    #[must_use]
    pub fn sandboxes_dir(&self) -> PathBuf {
        self.data_dir.join("sandboxes")
    }

    /// Persistent private home directory used by an app while it is sandboxed.
    #[must_use]
    pub fn sandbox_home(&self, slug: &str) -> PathBuf {
        self.sandboxes_dir().join(slug)
    }

    /// Where updates are downloaded to before they are installed.
    #[must_use]
    pub fn downloads_dir(&self) -> PathBuf {
        self.cache_dir.join("downloads")
    }

    /// File that receives the stderr output of the app's most recent launch.
    #[must_use]
    pub fn launch_log(&self, slug: &str) -> PathBuf {
        self.cache_dir.join("logs").join(format!("{slug}.log"))
    }

    /// Returns candidate directories for quick "Recent AppImages" discovery (`Downloads`, `Desktop`).
    #[must_use]
    pub fn recent_appimage_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(user_dirs) = UserDirs::new() {
            if let Some(dl) = user_dirs.download_dir() {
                dirs.push(dl.to_path_buf());
            }
            if let Some(desk) = user_dirs.desktop_dir() {
                dirs.push(desk.to_path_buf());
            }
        }
        let fallback_dl = self.home_dir.join("Downloads");
        if !dirs.contains(&fallback_dl) {
            dirs.push(fallback_dl);
        }
        let fallback_desk = self.home_dir.join("Desktop");
        if !dirs.contains(&fallback_desk) {
            dirs.push(fallback_desk);
        }
        dirs.into_iter().filter(|p| p.is_dir()).collect()
    }
}

/// Converts an arbitrary application name into a safe, lowercase, traversal-free slug.
///
/// Guarantees:
/// - Contains only `[a-z0-9-]`; Turkish and other accented Latin letters are transliterated
/// - Never empty, never `.` or `..`, never starts/ends with `-`
/// - Rejects strings that contain no alphanumeric characters
pub fn sanitize_slug(input: &str) -> Result<String> {
    let decoded = percent_decode(input.trim());
    let mut slug = String::with_capacity(decoded.len());
    let mut last_was_dash = false;

    for lower in decoded.chars().flat_map(char::to_lowercase) {
        if is_combining_mark(lower) {
            continue;
        }
        if lower.is_ascii_alphanumeric() {
            slug.push(lower);
            last_was_dash = false;
        } else if let Some(ascii) = transliterate_latin(lower) {
            slug.push_str(ascii);
            last_was_dash = false;
        } else if !last_was_dash && !slug.is_empty() {
            slug.push('-');
            last_was_dash = true;
        }
    }

    while slug.ends_with('-') {
        slug.pop();
    }

    if slug.is_empty() || slug == "." || slug == ".." {
        return Err(AimError::InvalidName(input.to_owned()));
    }

    // Cap length so filenames stay well within Linux NAME_MAX (255 bytes).
    if slug.len() > 80 {
        slug.truncate(80);
        while slug.ends_with('-') {
            slug.pop();
        }
    }

    Ok(slug)
}

/// Combining diacritics, as found in decomposed (NFD) names and in lowercased `İ`.
const fn is_combining_mark(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}')
}

/// Maps a lowercase accented Latin letter to its closest ASCII spelling.
const fn transliterate_latin(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ə' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'æ' => "ae",
        'œ' => "oe",
        'ß' => "ss",
        'þ' => "th",
        _ => return None,
    })
}

/// Resolves symlinks when the path exists, otherwise returns it unchanged.
#[must_use]
pub(crate) fn normalize_path(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Validates that a relative path from an archive cannot escape its destination root.
pub fn validate_archive_relative_path(rel: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AimError::PathTraversal(rel.display().to_string()));
            }
        }
    }
    Ok(clean)
}

/// Validates that a symlink target inside `root` at `link_rel_path` does not escape `root`.
pub fn validate_symlink_within_root(
    root: &Path,
    link_rel_path: &Path,
    target: &Path,
) -> Result<()> {
    if target.is_absolute() {
        return Err(AimError::PathTraversal(format!(
            "absolute symlink target '{}' in '{}'",
            target.display(),
            link_rel_path.display()
        )));
    }

    let mut depth: i32 = 0;
    if let Some(parent) = link_rel_path.parent() {
        for comp in parent.components() {
            if matches!(comp, Component::Normal(_)) {
                depth += 1;
            }
        }
    }

    for comp in target.components() {
        match comp {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return Err(AimError::PathTraversal(format!(
                        "symlink '{}' -> '{}' escapes extraction root '{}'",
                        link_rel_path.display(),
                        target.display(),
                        root.display()
                    )));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(AimError::PathTraversal(target.display().to_string()));
            }
        }
    }

    Ok(())
}

/// Maximum symlink indirections followed while verifying symlinks inside an extraction root
/// (matches Linux `SYMLOOP_MAX`).
const MAX_SYMLINK_HOPS: usize = 40;

/// Resolves every symlink in `rel_symlinks` (relative to `canonical_root`) step-by-step and
/// rejects any chain that escapes `canonical_root`, uses an absolute target, or loops.
///
/// Unlike a lexical depth check, this follows intermediate symlinks — and unlike plain
/// `fs::canonicalize`, it also catches dangling symlinks pointing outside `canonical_root`.
pub(crate) fn verify_symlinks_within_root(
    canonical_root: &Path,
    rel_symlinks: &[PathBuf],
) -> Result<()> {
    for rel in rel_symlinks {
        let resolved = resolve_within_root(canonical_root, rel)?;
        if resolved.exists() && !fs::canonicalize(&resolved)?.starts_with(canonical_root) {
            return Err(AimError::PathTraversal(format!(
                "symlink '{}' resolves outside '{}'",
                rel.display(),
                canonical_root.display()
            )));
        }
    }
    Ok(())
}

fn resolve_within_root(canonical_root: &Path, rel: &Path) -> Result<PathBuf> {
    let mut queue: VecDeque<OsString> = VecDeque::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => queue.push_back(part.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AimError::PathTraversal(rel.display().to_string()));
            }
        }
    }

    let mut current = canonical_root.to_path_buf();
    let mut hops = 0usize;

    while let Some(part) = queue.pop_front() {
        if part == "." {
            continue;
        }
        if part == ".." {
            if current == canonical_root {
                return Err(AimError::PathTraversal(format!(
                    "symlink '{}' escapes '{}'",
                    rel.display(),
                    canonical_root.display()
                )));
            }
            current.pop();
            continue;
        }

        let next = current.join(&part);
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.is_symlink() => {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return Err(AimError::PathTraversal(format!(
                        "symlink loop at '{}'",
                        rel.display()
                    )));
                }
                let target = fs::read_link(&next)?;
                if target.is_absolute() {
                    return Err(AimError::PathTraversal(format!(
                        "absolute symlink target '{}' in '{}'",
                        target.display(),
                        rel.display()
                    )));
                }
                let mut prepended = Vec::new();
                for comp in target.components() {
                    match comp {
                        Component::Normal(p) => prepended.push(p.to_os_string()),
                        Component::CurDir => {}
                        Component::ParentDir => prepended.push(OsString::from("..")),
                        Component::RootDir | Component::Prefix(_) => {
                            return Err(AimError::PathTraversal(target.display().to_string()));
                        }
                    }
                }
                for item in prepended.into_iter().rev() {
                    queue.push_front(item);
                }
            }
            Ok(_) | Err(_) => {
                current = next;
            }
        }
    }

    if !current.starts_with(canonical_root) {
        return Err(AimError::PathTraversal(format!(
            "symlink '{}' escapes '{}'",
            rel.display(),
            canonical_root.display()
        )));
    }
    Ok(current)
}

/// Safely creates `.aim_managed` inside `install_dir` without following symlinks.
///
/// Any pre-existing entry at that path (including a symlink or directory) is removed first,
/// then the file is created exclusively with `O_CREAT | O_EXCL` (`create_new`).
pub(crate) fn write_managed_marker(install_dir: &Path) -> Result<()> {
    let marker = install_dir.join(MANAGED_MARKER_FILE);
    if let Ok(meta) = marker.symlink_metadata() {
        if meta.is_dir() {
            fs::remove_dir_all(&marker)?;
        } else {
            fs::remove_file(&marker)?;
        }
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&marker)?;
    writeln!(
        file,
        "Managed by AppImage Manager v{}",
        crate::model::APP_VERSION
    )?;
    Ok(())
}

/// Checks if a file has an `.appimage` extension (case-insensitive).
#[must_use]
pub fn is_appimage_filename(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("appimage"))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_slug_blocks_traversal_and_special_chars() {
        assert_eq!(
            sanitize_slug("Obsidian 1.8.0").ok().as_deref(),
            Some("obsidian-1-8-0")
        );
        assert_eq!(
            sanitize_slug("../../etc/passwd").ok().as_deref(),
            Some("etc-passwd")
        );
        assert_eq!(sanitize_slug("%2e%2e%2fevil").ok().as_deref(), Some("evil"));
        assert_eq!(
            sanitize_slug("My_Cool.App!").ok().as_deref(),
            Some("my-cool-app")
        );
        assert!(sanitize_slug("../../../").is_err());
        assert!(sanitize_slug("   ").is_err());
    }

    #[test]
    fn sanitize_slug_transliterates_turkish_and_latin_letters() {
        for (input, expected) in [
            ("türkçe-uygulama", "turkce-uygulama"),
            ("IŞIK ĞÜÖÇ İıŞş", "isik-guoc-iiss"),
            ("Café Müller Straße", "cafe-muller-strasse"),
            // Decomposed "ş" (s + U+0327), as produced by macOS.
            ("s\u{327}eker", "seker"),
        ] {
            assert_eq!(sanitize_slug(input).ok().as_deref(), Some(expected));
        }
        assert!(sanitize_slug("微信").is_err());
        assert!(sanitize_slug("Яндекс").is_err());
    }

    #[test]
    fn archive_path_validation_rejects_escape() {
        assert!(validate_archive_relative_path(Path::new("usr/bin/app")).is_ok());
        assert!(validate_archive_relative_path(Path::new("./usr/bin/app")).is_ok());
        assert!(validate_archive_relative_path(Path::new("../evil")).is_err());
        assert!(validate_archive_relative_path(Path::new("/etc/passwd")).is_err());
        assert!(validate_archive_relative_path(Path::new("usr/../../evil")).is_err());
    }

    #[test]
    fn symlink_validation_rejects_root_escape() {
        let root = Path::new("/tmp/extract");
        assert!(
            validate_symlink_within_root(
                root,
                Path::new("usr/bin/app"),
                Path::new("../lib/app/bin")
            )
            .is_ok()
        );
        assert!(
            validate_symlink_within_root(
                root,
                Path::new("usr/bin/app"),
                Path::new("../../../etc/shadow")
            )
            .is_err()
        );
        assert!(
            validate_symlink_within_root(root, Path::new(".DirIcon"), Path::new("/etc/passwd"))
                .is_err()
        );
    }

    #[test]
    fn write_managed_marker_replaces_symlink_without_touching_target() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let victim = tmp.path().join("victim");
        let app_dir = tmp.path().join("app");
        assert!(fs::write(&victim, "untouched").is_ok());
        assert!(fs::create_dir(&app_dir).is_ok());
        assert!(std::os::unix::fs::symlink(&victim, app_dir.join(MANAGED_MARKER_FILE)).is_ok());

        assert!(write_managed_marker(&app_dir).is_ok());
        assert_eq!(
            fs::read_to_string(&victim).ok().as_deref(),
            Some("untouched")
        );
        assert!(
            app_dir
                .join(MANAGED_MARKER_FILE)
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        );
    }

    #[test]
    fn verify_symlinks_catches_chained_dangling_and_loop_escapes() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let root = tmp.path().join("root");
        assert!(fs::create_dir_all(root.join("a/b")).is_ok());
        assert!(std::os::unix::fs::symlink("../..", root.join("a/b/r")).is_ok());
        assert!(std::os::unix::fs::symlink("a/b/r/../..", root.join("esc")).is_ok());
        assert!(
            std::os::unix::fs::symlink("a/b/r/../../missing", root.join("dangling_esc")).is_ok()
        );
        assert!(std::os::unix::fs::symlink("loop_b", root.join("loop_a")).is_ok());
        assert!(std::os::unix::fs::symlink("loop_a", root.join("loop_b")).is_ok());
        assert!(std::os::unix::fs::symlink("a/b/missing_ok", root.join("dangling_ok")).is_ok());

        let canon = fs::canonicalize(&root).unwrap_or_else(|e| panic!("canon: {e}"));
        assert!(verify_symlinks_within_root(&canon, &[PathBuf::from("a/b/r")]).is_ok());
        assert!(verify_symlinks_within_root(&canon, &[PathBuf::from("dangling_ok")]).is_ok());
        assert!(verify_symlinks_within_root(&canon, &[PathBuf::from("esc")]).is_err());
        assert!(verify_symlinks_within_root(&canon, &[PathBuf::from("dangling_esc")]).is_err());
        assert!(verify_symlinks_within_root(&canon, &[PathBuf::from("loop_a")]).is_err());
    }
}

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use uuid::Uuid;

/// Application Reverse-DNS Identifier used for Freedesktop, Wayland, and Polkit.
pub const APP_ID: &str = "io.github.tunjayoff.AppImageManager";
pub const APP_NAME: &str = "AppImage Manager";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// How an AppImage is stored and managed on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InstallMode {
    /// Copy the `.AppImage` intact into the user's managed library and integrate it.
    Library,
    /// Extract SquashFS contents into `~/.local/share/appimage-manager/apps/<slug>/`.
    ExtractUser,
    /// Extract SquashFS contents into `/opt/appimage-manager/<slug>/` via `pkexec`.
    ExtractSystem,
    /// Extract SquashFS contents into a user-chosen custom directory.
    Custom { dir: PathBuf },
    /// Keep the `.AppImage` in its original location and create symlink + desktop integration.
    RegisterInPlace,
}

impl InstallMode {
    #[must_use]
    pub const fn as_key(&self) -> &'static str {
        match self {
            Self::Library => "library",
            Self::ExtractUser => "extract_user",
            Self::ExtractSystem => "extract_system",
            Self::Custom { .. } => "custom",
            Self::RegisterInPlace => "register_in_place",
        }
    }

    #[must_use]
    pub const fn requires_root(&self) -> bool {
        matches!(self, Self::ExtractSystem)
    }

    #[must_use]
    pub const fn is_extracted(&self) -> bool {
        matches!(
            self,
            Self::ExtractUser | Self::ExtractSystem | Self::Custom { .. }
        )
    }
}

impl fmt::Display for InstallMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Library => f.write_str("Library"),
            Self::ExtractUser => f.write_str("User (Extracted)"),
            Self::ExtractSystem => f.write_str("System-wide"),
            Self::Custom { dir } => write!(f, "Custom ({})", dir.display()),
            Self::RegisterInPlace => f.write_str("Registered"),
        }
    }
}

/// Optional Bubblewrap (`bwrap`) sandboxing configuration for launching an app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxConfig {
    pub enabled: bool,
    pub allow_network: bool,
    pub allow_gpu: bool,
    pub allow_audio: bool,
    pub allow_home_ro: bool,
    pub extra_rw_paths: Vec<PathBuf>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            allow_network: true,
            allow_gpu: true,
            allow_audio: true,
            allow_home_ro: false,
            extra_rw_paths: Vec::new(),
        }
    }
}

/// Per-application execution customization.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchProfile {
    pub env_vars: BTreeMap<String, String>,
    pub extra_args: Vec<String>,
    pub force_qt_xcb: bool,
    pub extract_and_run: bool,
    pub sandbox: SandboxConfig,
}

/// Detected AppImage container format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppImageFormat {
    Type2ElfSquashFs,
    Type1Iso9660,
}

/// Extracted icon payload with dimensions/format metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedIcon {
    pub data: Vec<u8>,
    pub format: IconFormat,
    /// Pixel dimension (width) for PNG icons, `None` for vector formats.
    pub size: Option<u32>,
    pub original_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconFormat {
    Png,
    Svg,
    Svgz,
}

impl IconFormat {
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Svg => "svg",
            Self::Svgz => "svgz",
        }
    }
}

/// Metadata parsed from an `.AppImage` without executing it.
#[derive(Debug, Clone)]
pub struct AppImageMetadata {
    pub source_path: PathBuf,
    pub file_size: u64,
    pub sha256: String,
    pub format: AppImageFormat,
    pub squashfs_offset: Option<u64>,
    pub name: String,
    pub slug: String,
    pub version: Option<String>,
    pub comment: Option<String>,
    pub generic_name: Option<String>,
    pub categories: Vec<String>,
    pub mime_types: Vec<String>,
    pub keywords: Vec<String>,
    pub startup_wm_class: Option<String>,
    pub exec_template: Option<String>,
    pub terminal: bool,
    pub icon_name: Option<String>,
    pub raw_desktop_entry: Option<String>,
    pub icons: Vec<ExtractedIcon>,
    pub update_info: Option<String>,
    pub qt5_needs_xcb_fallback: bool,
}

impl AppImageMetadata {
    /// Returns the best icon candidate for preview (preferring SVG or largest PNG).
    #[must_use]
    pub fn best_preview_icon(&self) -> Option<&ExtractedIcon> {
        self.icons
            .iter()
            .find(|i| i.format == IconFormat::Svg)
            .or_else(|| {
                self.icons
                    .iter()
                    .filter(|i| i.format == IconFormat::Png)
                    .max_by_key(|i| i.size.unwrap_or(0))
            })
            .or_else(|| self.icons.first())
    }
}

/// Persistent database record of a managed AppImage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRecord {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub version: String,
    pub comment: String,
    pub categories: Vec<String>,
    pub install_mode: InstallMode,
    pub install_path: PathBuf,
    pub executable_path: PathBuf,
    pub bin_symlink: Option<PathBuf>,
    pub desktop_file: Option<PathBuf>,
    pub icon_name: Option<String>,
    pub installed_icons: Vec<PathBuf>,
    pub source_sha256: Option<String>,
    pub file_size: u64,
    pub update_info: Option<String>,
    pub custom_update_repo: Option<String>,
    /// Arguments from the AppImage's own `Exec=` line, without its field codes.
    #[serde(default)]
    pub exec_args: Vec<String>,
    /// Variables from a leading `env KEY=VALUE …` in the AppImage's own `Exec=` line.
    #[serde(default)]
    pub exec_env: BTreeMap<String, String>,
    /// Whether inspection detected a Qt5 app needing the XCB fallback on Wayland.
    #[serde(default)]
    pub recommended_qt_xcb: bool,
    pub launch_profile: LaunchProfile,
    pub installed_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Health status of an installed record against the filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AppHealth {
    Ok,
    MissingFiles { missing: Vec<PathBuf> },
}

impl AppHealth {
    #[must_use]
    pub const fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Kind of cleanup artifact found by the scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftoverKind {
    MarkedInstallDir,
    UnmarkedInstallDir,
    OrphanDesktopFile,
    UserConfigData,
    /// An `.AppImage` inside the managed library that no database record refers to.
    UntrackedLibraryFile,
}

/// A leftover/orphaned item discovered by the maintenance scanner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftoverItem {
    pub path: PathBuf,
    pub label: String,
    pub kind: LeftoverKind,
    pub requires_root: bool,
    pub size_bytes: u64,
    /// System-wide items cannot be told apart from another user's installation, because each
    /// user has their own database. Such items must never be preselected for removal.
    #[serde(default)]
    pub may_belong_to_other_user: bool,
}

impl LeftoverItem {
    /// Whether AppImage Manager is certain that it created this item for the current user.
    ///
    /// Anything else needs an explicit opt-in before removal.
    #[must_use]
    pub const fn is_auto_cleanable(&self) -> bool {
        !self.may_belong_to_other_user
            && matches!(
                self.kind,
                LeftoverKind::MarkedInstallDir | LeftoverKind::OrphanDesktopFile
            )
    }
}

/// Theme preference persisted in `settings.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

/// Default install mode persisted in `settings.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultInstallMode {
    #[default]
    Library,
    ExtractUser,
    ExtractSystem,
    RegisterInPlace,
}

impl DefaultInstallMode {
    #[must_use]
    pub const fn to_install_mode(self) -> InstallMode {
        match self {
            Self::Library => InstallMode::Library,
            Self::ExtractUser => InstallMode::ExtractUser,
            Self::ExtractSystem => InstallMode::ExtractSystem,
            Self::RegisterInPlace => InstallMode::RegisterInPlace,
        }
    }
}

/// Layout of the application library.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryViewMode {
    #[default]
    Grid,
    List,
}

/// Sort order of the application library.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibrarySortOrder {
    #[default]
    Name,
    Size,
    Updated,
    Installed,
}

/// User application settings stored in `~/.config/appimage-manager/settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `"auto"`, `"en"`, or `"tr"`.
    pub language: String,
    pub theme: ThemePreference,
    pub default_install_mode: DefaultInstallMode,
    pub watch_folder_enabled: bool,
    pub watch_folder_path: Option<PathBuf>,
    pub auto_check_updates: bool,
    pub default_sandbox: bool,
    pub library_view: LibraryViewMode,
    pub library_sort: LibrarySortOrder,
    /// Whether the sidebar is shown next to the content in wide windows.
    #[serde(default = "default_true")]
    pub sidebar_open: bool,
}

const fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "auto".to_owned(),
            theme: ThemePreference::System,
            default_install_mode: DefaultInstallMode::Library,
            watch_folder_enabled: false,
            watch_folder_path: None,
            auto_check_updates: true,
            default_sandbox: false,
            library_view: LibraryViewMode::Grid,
            library_sort: LibrarySortOrder::Name,
            sidebar_open: default_true(),
        }
    }
}

/// Step of a long-running operation. Fractions differ per install mode, so UIs must use this
/// instead of guessing the step from [`ProgressEvent::fraction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressStage {
    /// Emitted only by `download_update_asset`.
    Download,
    Inspect,
    Copy,
    Extract,
    /// Waiting for PolicyKit; the duration is unknown.
    Authorize,
    Integrate,
    Save,
    Done,
}

/// Progress updates emitted by long-running install/upgrade/download operations.
#[derive(Debug, Clone)]
pub struct ProgressEvent {
    pub stage: ProgressStage,
    pub fraction: f64,
    pub message: String,
}

/// Available update discovered for a managed application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCandidate {
    pub app_id: Uuid,
    pub app_name: String,
    pub current_version: String,
    pub latest_version: String,
    pub download_url: String,
    pub asset_name: String,
    pub asset_size: Option<u64>,
    pub release_url: Option<String>,
    pub release_notes: Option<String>,
    pub expected_sha256: Option<String>,
}

/// Outcome of an update check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // Short-lived, one per check; boxing would only add noise.
pub enum UpdateStatus {
    /// The app has neither embedded update information nor a custom repository.
    NoSource,
    UpToDate,
    Available(UpdateCandidate),
}

/// System environment diagnostics shown in About / `aim info`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemDiagnostics {
    pub os_pretty_name: String,
    pub kernel: String,
    pub arch: String,
    pub session_type: String,
    pub desktop_env: String,
    pub has_fuse2: bool,
    pub has_fuse3: bool,
    pub has_bwrap: bool,
    pub has_pkexec: bool,
    pub has_update_desktop_db: bool,
    pub has_icon_cache_tool: bool,
}

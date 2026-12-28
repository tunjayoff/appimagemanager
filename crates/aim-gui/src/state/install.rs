//! State of the install dialog. It outlives the dialog while files are being installed.

use super::error_text::ErrorText;
use super::model::{AppEntry, Model};
use aim_core::model::{AppImageFormat, AppImageMetadata, AppRecord, InstallMode, ProgressStage};
use aim_core::ops::updater::is_newer_version;
use aim_core::paths::sanitize_slug;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

/// Identifies a queue row and doubles as the request ID of its inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemId(pub u64);

#[derive(Debug)]
pub struct InstallSession {
    pub id: u64,
    pub items: Vec<QueueItem>,
    pub view: InstallView,
    /// `false` while the installation continues in the background.
    pub visible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallView {
    Queue,
    Review(ItemId),
    Progress,
}

#[derive(Debug)]
pub struct QueueItem {
    pub id: ItemId,
    pub path: PathBuf,
    pub status: ItemStatus,
    pub meta: Option<Arc<AppImageMetadata>>,
    /// Chosen by the user; otherwise the default applies.
    pub mode: Option<InstallMode>,
    /// The app this file was picked for with "Upgrade from File".
    pub target: Option<Uuid>,
    pub force_target: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemStatus {
    Inspecting,
    Ready,
    /// Not an AppImage we can read.
    Invalid(ErrorText),
    Waiting,
    Installing,
    Installed(InstalledItem),
    Failed(ErrorText),
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledItem {
    pub app_id: Uuid,
    pub name: String,
    pub version: String,
    pub was_upgrade: bool,
    pub original: Original,
}

/// What became of the downloaded file after it was copied into the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Original {
    /// The file is still in use, so it must not be offered for removal.
    InUse,
    Removable,
    Trashing,
    Trashed,
}

impl ItemStatus {
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        matches!(self, Self::Waiting | Self::Installing)
    }

    /// Whether the item was part of the current run.
    #[must_use]
    pub const fn was_started(&self) -> bool {
        matches!(
            self,
            Self::Waiting | Self::Installing | Self::Installed(_) | Self::Failed(_) | Self::Skipped
        )
    }
}

impl QueueItem {
    #[must_use]
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The app's name, or the file name until the file has been inspected.
    #[must_use]
    pub fn title(&self) -> String {
        self.meta
            .as_ref()
            .map_or_else(|| self.file_name(), |meta| meta.name.clone())
    }
}

impl InstallSession {
    #[must_use]
    pub fn item(&self, id: ItemId) -> Option<&QueueItem> {
        self.items.iter().find(|item| item.id == id)
    }

    pub fn item_mut(&mut self, id: ItemId) -> Option<&mut QueueItem> {
        self.items.iter_mut().find(|item| item.id == id)
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.items.iter().any(|item| item.status.is_pending())
    }

    /// Whether files are left that the user can still install.
    #[must_use]
    pub fn needs_decision(&self) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item.status, ItemStatus::Inspecting | ItemStatus::Ready))
    }

    #[must_use]
    pub fn current(&self) -> Option<&QueueItem> {
        self.items
            .iter()
            .find(|item| item.status == ItemStatus::Installing)
            .or_else(|| {
                self.items
                    .iter()
                    .find(|item| item.status == ItemStatus::Waiting)
            })
    }
}

/// How a file relates to the installed version of the same app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeKind {
    New,
    Newer,
    /// Same SHA-256.
    Identical,
    Older,
    /// Same version number, but a different file.
    SameVersion,
    /// The version numbers cannot be compared.
    Unknown,
}

#[must_use]
pub fn upgrade_kind(installed: Option<&AppRecord>, meta: &AppImageMetadata) -> UpgradeKind {
    let Some(app) = installed else {
        return UpgradeKind::New;
    };
    if app
        .source_sha256
        .as_deref()
        .is_some_and(|sha| sha.eq_ignore_ascii_case(&meta.sha256))
    {
        return UpgradeKind::Identical;
    }
    let Some(version) = meta.version.as_deref() else {
        return UpgradeKind::Unknown;
    };
    if is_newer_version(&app.version, version) {
        UpgradeKind::Newer
    } else if is_newer_version(version, &app.version) {
        UpgradeKind::Older
    } else if app.version == version {
        UpgradeKind::SameVersion
    } else {
        UpgradeKind::Unknown
    }
}

/// An install mode as offered in the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeChoice {
    Library,
    ExtractUser,
    ExtractSystem,
    InPlace,
    Custom,
}

/// Why a mode cannot be chosen for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeBlock {
    /// Type 1 images cannot be extracted.
    Type1,
    NoPkexec,
}

impl ModeChoice {
    pub const ALL: [Self; 5] = [
        Self::Library,
        Self::ExtractUser,
        Self::ExtractSystem,
        Self::InPlace,
        Self::Custom,
    ];

    #[must_use]
    pub const fn of(mode: &InstallMode) -> Self {
        match mode {
            InstallMode::Library => Self::Library,
            InstallMode::ExtractUser => Self::ExtractUser,
            InstallMode::ExtractSystem => Self::ExtractSystem,
            InstallMode::RegisterInPlace => Self::InPlace,
            InstallMode::Custom { .. } => Self::Custom,
        }
    }

    #[must_use]
    pub fn blocked(self, format: AppImageFormat, has_pkexec: bool) -> Option<ModeBlock> {
        let extracts = matches!(self, Self::ExtractUser | Self::ExtractSystem | Self::Custom);
        if extracts && format == AppImageFormat::Type1Iso9660 {
            Some(ModeBlock::Type1)
        } else if self == Self::ExtractSystem && !has_pkexec {
            Some(ModeBlock::NoPkexec)
        } else {
            None
        }
    }
}

/// Steps an operation goes through, in order.
#[must_use]
pub fn stages_for(mode: &InstallMode, previous: Option<&InstallMode>) -> Vec<ProgressStage> {
    let mut stages = vec![ProgressStage::Inspect];
    match mode {
        InstallMode::Library => stages.extend([ProgressStage::Copy, ProgressStage::Integrate]),
        InstallMode::RegisterInPlace => stages.push(ProgressStage::Integrate),
        InstallMode::ExtractUser | InstallMode::Custom { .. } => {
            stages.extend([ProgressStage::Extract, ProgressStage::Integrate]);
        }
        InstallMode::ExtractSystem => {
            stages.extend([ProgressStage::Extract, ProgressStage::Authorize]);
        }
    }
    // Leaving the system-wide mode needs the password once more, to remove the old files.
    if !mode.requires_root() && previous.is_some_and(InstallMode::requires_root) {
        stages.push(ProgressStage::Authorize);
    }
    stages.push(ProgressStage::Save);
    stages
}

/// Why a file that was read successfully cannot be installed right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallBlock {
    /// It contains another app than the one to upgrade, named here.
    Mismatch(String),
    /// Another operation on the installed app, named here, has to finish first.
    Busy(String),
}

impl Model {
    /// The installed app that `item` would replace, using the same rules as the core.
    #[must_use]
    pub fn installed_counterpart(&self, item: &QueueItem) -> Option<&AppEntry> {
        if let Some(target) = item.target {
            return self.app(target);
        }
        let meta = item.meta.as_ref()?;
        if sanitize_slug(&meta.name).is_ok() {
            self.apps.iter().find(|app| app.record.slug == meta.slug)
        } else {
            self.apps
                .iter()
                .find(|app| same_name(&app.record.name, &meta.name))
        }
    }

    /// The app that was meant to be upgraded, if the chosen file contains a different one.
    #[must_use]
    pub fn mismatched_target(&self, item: &QueueItem) -> Option<&AppRecord> {
        let target = &self.app(item.target?)?.record;
        let meta = item.meta.as_ref()?;
        let matches = meta.slug == target.slug || same_name(&meta.name, &target.name);
        (!matches && !item.force_target).then_some(target)
    }

    #[must_use]
    pub fn upgrade_kind(&self, item: &QueueItem) -> UpgradeKind {
        item.meta.as_ref().map_or(UpgradeKind::New, |meta| {
            upgrade_kind(
                self.installed_counterpart(item).map(|app| &app.record),
                meta,
            )
        })
    }

    /// The mode an item will be installed with: the user's choice, then the app's current mode,
    /// then the preferred default, as far as the file and the system support it.
    #[must_use]
    pub fn item_mode(&self, item: &QueueItem) -> InstallMode {
        let wanted = item.mode.clone().unwrap_or_else(|| {
            self.installed_counterpart(item).map_or_else(
                || self.settings.default_install_mode.to_install_mode(),
                |app| app.record.install_mode.clone(),
            )
        });
        let format = item
            .meta
            .as_ref()
            .map_or(AppImageFormat::Type2ElfSquashFs, |meta| meta.format);
        if ModeChoice::of(&wanted)
            .blocked(format, self.system.has_pkexec)
            .is_some()
        {
            InstallMode::Library
        } else {
            wanted
        }
    }

    #[must_use]
    pub fn install_block(&self, item: &QueueItem) -> Option<InstallBlock> {
        if let Some(expected) = self.mismatched_target(item) {
            return Some(InstallBlock::Mismatch(expected.name.clone()));
        }
        self.installed_counterpart(item)
            .filter(|app| self.jobs.busy(app.record.id).is_some())
            .map(|app| InstallBlock::Busy(app.record.name.clone()))
    }

    #[must_use]
    pub fn is_installable(&self, item: &QueueItem) -> bool {
        item.status == ItemStatus::Ready && self.install_block(item).is_none()
    }

    /// Another file in the queue that contains the same app in a newer version. If the versions
    /// cannot be compared, the file that was added first wins.
    #[must_use]
    pub fn superseded_by(&self, item: &QueueItem) -> Option<&QueueItem> {
        if !self.is_installable(item) {
            return None;
        }
        let version = |item: &QueueItem| {
            let meta = item.meta.as_ref();
            meta.and_then(|meta| meta.version.clone())
                .unwrap_or_default()
        };
        self.install
            .as_ref()?
            .items
            .iter()
            .filter(|other| self.is_installable(other) && self.is_same_app(item, other))
            .reduce(|best, other| {
                if is_newer_version(&version(best), &version(other)) {
                    other
                } else {
                    best
                }
            })
            .filter(|best| best.id != item.id)
    }

    /// Whether installing both files would replace one with the other.
    fn is_same_app(&self, a: &QueueItem, b: &QueueItem) -> bool {
        let installed = |item| self.installed_counterpart(item).map(|app| app.record.id);
        match (installed(a), installed(b), &a.meta, &b.meta) {
            (Some(a), Some(b), ..) => a == b,
            (None, None, Some(a), Some(b)) => a.slug == b.slug || same_name(&a.name, &b.name),
            _ => false,
        }
    }
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

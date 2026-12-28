use super::draft::ProfileDraft;
use super::error_text::ErrorText;
use super::install::InstallSession;
use super::msg::{DragInfo, Job, JobId, JobKind, RenamedUpdate};
use super::view_model::unmanaged_recent;
use aim_core::AppPaths;
use aim_core::model::{
    AppHealth, AppRecord, InstallMode, LeftoverItem, ProgressStage, Settings, SystemDiagnostics,
    UpdateCandidate,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::time::SystemTime;
use uuid::Uuid;

/// Everything the UI shows. Owned by the main loop and changed only by [`Model::update`].
#[derive(Debug)]
pub struct Model {
    pub paths: AppPaths,
    pub settings: Settings,
    pub system: SystemDiagnostics,
    pub apps: Vec<AppEntry>,
    /// `false` until the database has been read once, so the empty state never flashes.
    pub loaded: bool,
    pub ui: UiState,
    pub recent: Vec<RecentFile>,
    pub drafts: HashMap<Uuid, ProfileDraft>,
    /// Data folders found for the app whose detail page or uninstall dialog is open.
    pub user_data: HashMap<Uuid, Vec<LeftoverItem>>,
    pub install: Option<InstallSession>,
    pub uninstall: Option<UninstallPrompt>,
    pub maintenance: Maintenance,
    pub jobs: Jobs,
    pub batch: Option<UpdateBatch>,
    pub check: Option<UpdateCheckRun>,
    /// Downloaded updates that wait for [`super::msg::Msg::RenameAnswered`].
    pub renamed: HashMap<Uuid, RenamedUpdate>,
    /// Result of importing the data of v1, until the user has been told.
    pub migration: Option<Result<usize, ErrorText>>,
    pub(super) load_seq: u64,
    pub(super) loaded_seq: u64,
    pub(super) scan_seq: u64,
    pub(super) next_id: u64,
    /// The user asked to close the window; it closes once pending writes are finished.
    pub(super) closing: bool,
    pub(super) settings_writes: usize,
}

impl Model {
    #[must_use]
    pub fn new(paths: AppPaths, settings: Settings, system: SystemDiagnostics) -> Self {
        Self {
            paths,
            settings,
            system,
            apps: Vec::new(),
            loaded: false,
            ui: UiState::default(),
            recent: Vec::new(),
            drafts: HashMap::new(),
            user_data: HashMap::new(),
            install: None,
            uninstall: None,
            maintenance: Maintenance::default(),
            jobs: Jobs::default(),
            batch: None,
            check: None,
            renamed: HashMap::new(),
            migration: None,
            load_seq: 0,
            loaded_seq: 0,
            scan_seq: 0,
            next_id: 0,
            closing: false,
            settings_writes: 0,
        }
    }

    #[must_use]
    pub fn app(&self, id: Uuid) -> Option<&AppEntry> {
        self.apps.iter().find(|app| app.record.id == id)
    }

    pub(super) fn app_mut(&mut self, id: Uuid) -> Option<&mut AppEntry> {
        self.apps.iter_mut().find(|app| app.record.id == id)
    }

    /// The app's record with the unsaved but valid edits from its detail page applied.
    #[must_use]
    pub fn effective_record(&self, id: Uuid) -> Option<AppRecord> {
        let mut record = self.app(id)?.record.clone();
        if let Some(draft) = self.drafts.get(&id) {
            record.launch_profile = draft.build_profile(&record.launch_profile);
            record.custom_update_repo = draft.build_repo(record.custom_update_repo.as_deref());
        }
        Some(record)
    }

    #[must_use]
    pub const fn has_fuse(&self) -> bool {
        self.system.has_fuse2 || self.system.has_fuse3
    }

    /// Whether the sidebar takes up space next to the content, and so replaces the controls there
    /// that do the same.
    #[must_use]
    pub const fn sidebar_docked(&self) -> bool {
        !self.ui.layout.is_floating() && self.settings.sidebar_open
    }

    #[must_use]
    pub const fn sidebar_visible(&self) -> bool {
        if self.ui.layout.is_floating() {
            self.ui.overlay_open
        } else {
            self.settings.sidebar_open
        }
    }

    #[must_use]
    pub fn is_expanded(&self, section: SidebarSection) -> bool {
        self.ui
            .sections
            .get(&section)
            .copied()
            .unwrap_or_else(|| match section {
                SidebarSection::Filters => true,
                SidebarSection::Recent => !unmanaged_recent(self).is_empty(),
                SidebarSection::System => false,
            })
    }

    pub(super) const fn fresh_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

/// A managed app together with what the GUI found out about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    pub record: AppRecord,
    pub health: AppHealth,
    pub update: UpdateState,
    /// Why the last update check failed. An update found earlier stays usable.
    pub check_error: Option<ErrorText>,
    /// Measured in the background, because extracted apps consist of thousands of files.
    pub disk_usage: Option<u64>,
}

impl AppEntry {
    #[must_use]
    pub const fn new(record: AppRecord, health: AppHealth) -> Self {
        Self {
            record,
            health,
            update: UpdateState::Unknown,
            check_error: None,
            disk_usage: None,
        }
    }

    #[must_use]
    pub const fn candidate(&self) -> Option<&UpdateCandidate> {
        match &self.update {
            UpdateState::Available(candidate) => Some(candidate),
            _ => None,
        }
    }

    /// Broken apps whose program is gone cannot be launched.
    #[must_use]
    pub fn is_launchable(&self) -> bool {
        match &self.health {
            AppHealth::Ok => true,
            AppHealth::MissingFiles { missing } => !missing.contains(&self.record.executable_path),
        }
    }

    /// Whether a broken app can be repaired from its own files, without asking for the AppImage.
    #[must_use]
    pub fn can_self_repair(&self) -> bool {
        match &self.health {
            AppHealth::Ok => false,
            AppHealth::MissingFiles { missing } => {
                !self.record.install_mode.is_extracted()
                    && !missing.contains(&self.record.install_path)
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateState {
    #[default]
    Unknown,
    Checking,
    NoSource,
    UpToDate,
    Available(Box<UpdateCandidate>),
}

#[derive(Debug, Default)]
pub struct UiState {
    pub page: RootPage,
    pub detail: Option<Uuid>,
    pub filter: Filter,
    pub query: String,
    pub search_open: bool,
    pub drag: Option<DragInfo>,
    pub layout: Layout,
    /// The sidebar covers the content. Only in windows too narrow to dock it, and never saved.
    pub overlay_open: bool,
    /// Sidebar sections the user opened or closed. The others follow [`Model::is_expanded`].
    pub sections: BTreeMap<SidebarSection, bool>,
}

/// How much the width of the window allows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Layout {
    /// The sidebar is docked next to the content.
    #[default]
    Wide,
    /// The sidebar floats above the content.
    Medium,
    /// As before, with the page switcher at the bottom and apps always as a list.
    Narrow,
}

impl Layout {
    #[must_use]
    pub const fn is_floating(self) -> bool {
        !matches!(self, Self::Wide)
    }
}

/// Collapsible parts of the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SidebarSection {
    Filters,
    Recent,
    System,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RootPage {
    #[default]
    Library,
    Maintenance,
}

impl RootPage {
    pub const ALL: [Self; 2] = [Self::Library, Self::Maintenance];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Library => "library",
            Self::Maintenance => "maintenance",
        }
    }

    #[must_use]
    pub const fn title_key(self) -> &'static str {
        match self {
            Self::Library => "nav_apps",
            Self::Maintenance => "nav_maintenance",
        }
    }

    #[must_use]
    pub const fn icon_name(self) -> &'static str {
        match self {
            Self::Library => "view-grid-symbolic",
            Self::Maintenance => "edit-clear-all-symbolic",
        }
    }
}

/// Filter pills of the library, in display order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Updates,
    Issues,
    Library,
    Extracted,
    System,
    InPlace,
}

impl Filter {
    pub const ALL: [Self; 7] = [
        Self::All,
        Self::Updates,
        Self::Issues,
        Self::Library,
        Self::Extracted,
        Self::System,
        Self::InPlace,
    ];

    #[must_use]
    pub const fn label_key(self) -> &'static str {
        match self {
            Self::All => "filter_all",
            Self::Updates => "filter_updates",
            Self::Issues => "filter_issues",
            Self::Library => "filter_library",
            Self::Extracted => "filter_extracted",
            Self::System => "filter_system",
            Self::InPlace => "filter_in_place",
        }
    }

    /// The pill that stands for an install mode. Custom folders count as extracted.
    #[must_use]
    pub const fn for_mode(mode: &InstallMode) -> Self {
        match mode {
            InstallMode::Library => Self::Library,
            InstallMode::ExtractUser | InstallMode::Custom { .. } => Self::Extracted,
            InstallMode::ExtractSystem => Self::System,
            InstallMode::RegisterInPlace => Self::InPlace,
        }
    }
}

/// An `.AppImage` found in Downloads or on the desktop. Only its directory entry was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallPrompt {
    pub app_id: Uuid,
    /// Data folders the user ticked for removal. Empty by default.
    pub selected: BTreeSet<PathBuf>,
}

#[derive(Debug, Default)]
pub struct Maintenance {
    pub scan: ScanState,
    pub items: Vec<LeftoverItem>,
    pub checked: BTreeSet<PathBuf>,
    /// The library changed since the last scan.
    pub stale: bool,
}

impl Maintenance {
    #[must_use]
    pub fn selected(&self) -> Vec<LeftoverItem> {
        self.items
            .iter()
            .filter(|item| self.checked.contains(&item.path))
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ScanState {
    #[default]
    Idle,
    Scanning,
    Ready,
    Failed(ErrorText),
}

/// Operations that change files on disk.
#[derive(Debug, Default)]
pub struct Jobs {
    /// Waiting for the current exclusive job to finish.
    pub queue: VecDeque<Job>,
    pub running: BTreeMap<JobId, RunningJob>,
}

#[derive(Debug, Clone)]
pub struct RunningJob {
    pub job: Job,
    pub progress: Option<JobProgress>,
    /// The user asked to stop it.
    pub cancelling: bool,
}

impl RunningJob {
    /// Only a download can be stopped; afterwards files of the app are being replaced.
    #[must_use]
    pub fn is_cancellable(&self) -> bool {
        let downloading = self
            .progress
            .is_none_or(|progress| progress.stage == ProgressStage::Download);
        matches!(self.job.kind, JobKind::Update { .. }) && downloading && !self.cancelling
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JobProgress {
    pub stage: ProgressStage,
    pub fraction: f64,
}

/// What is happening to an app right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Busy {
    Queued,
    Running(Option<JobProgress>),
}

impl Jobs {
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.queue.is_empty() && self.running.is_empty()
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.queue.len() + self.running.len()
    }

    /// The job of `app`, if it can still be taken back.
    #[must_use]
    pub fn cancellable(&self, app: Uuid) -> Option<JobId> {
        let is_for_app = |job: &&Job| job.app_id == Some(app);
        self.running
            .values()
            .filter(|running| running.is_cancellable())
            .map(|running| &running.job)
            .find(is_for_app)
            .or_else(|| self.queue.iter().find(is_for_app))
            .map(|job| job.id)
    }

    /// Whether the settings of `app` are about to become meaningless.
    #[must_use]
    pub fn is_uninstalling(&self, app: Uuid) -> bool {
        self.running.values().any(|running| {
            running.job.app_id == Some(app) && matches!(running.job.kind, JobKind::Uninstall { .. })
        })
    }

    #[must_use]
    pub fn busy(&self, app: Uuid) -> Option<Busy> {
        self.running
            .values()
            .find(|running| running.job.app_id == Some(app))
            .map(|running| Busy::Running(running.progress))
            .or_else(|| {
                self.queue
                    .iter()
                    .any(|job| job.app_id == Some(app))
                    .then_some(Busy::Queued)
            })
    }
}

/// Progress of "Update All", which reports one summary instead of a toast per app.
#[derive(Debug, Default)]
pub struct UpdateBatch {
    pub pending: BTreeSet<Uuid>,
    pub updated: Vec<String>,
    /// App name and reason.
    pub failed: Vec<(String, ErrorText)>,
    pub cancelled: usize,
}

#[derive(Debug, Default)]
pub struct UpdateCheckRun {
    pub pending: BTreeSet<Uuid>,
    pub silent: bool,
    pub found: usize,
    pub with_source: usize,
    pub failed: Vec<(String, ErrorText)>,
}

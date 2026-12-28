use super::draft::{DraftSnapshot, EnvRow, EnvRowId};
use super::error_text::ErrorText;
use super::install::ItemId;
use super::model::{Filter, Layout, RecentFile, RootPage, SidebarSection};
use aim_core::model::{
    AppHealth, AppImageMetadata, AppRecord, DefaultInstallMode, InstallMode, LaunchProfile,
    LeftoverItem, LibrarySortOrder, LibraryViewMode, ProgressEvent, Settings, SystemDiagnostics,
    ThemePreference, UpdateCandidate, UpdateStatus,
};
use aim_core::ops::{InstallOptions, InstallResult};
use chrono::{DateTime, Utc};
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

/// Handle for sending messages to the main loop. Cheap to clone into signal handlers.
#[derive(Clone, Debug)]
pub struct Tx(async_channel::Sender<Msg>);

impl Tx {
    #[must_use]
    pub fn channel() -> (Self, async_channel::Receiver<Msg>) {
        let (tx, rx) = async_channel::unbounded();
        (Self(tx), rx)
    }

    /// Queues a message. The channel is unbounded, so this fails only during shutdown.
    pub fn send(&self, msg: Msg) {
        let _ = self.0.try_send(msg);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JobId(pub u64);

/// Something that happened: a user action or the result of an [`Effect`].
#[derive(Debug)]
pub enum Msg {
    // Library data
    Started,
    Refresh,
    WindowFocused,
    AppsLoaded(u64, Result<Vec<(AppRecord, AppHealth)>, ErrorText>),
    DiskMeasured(Vec<(Uuid, u64)>),
    RecentFound(Vec<RecentFile>),
    /// Which system tools are installed right now.
    Diagnosed(Box<SystemDiagnostics>),

    // Navigation and library view
    ShowPage(RootPage),
    OpenApp(Uuid),
    /// The detail page of this app was popped by the user.
    DetailClosed(Uuid),
    /// `Esc` that no dialog, popover or entry has handled.
    Back,
    SetFilter(Filter),
    SetSort(LibrarySortOrder),
    SetViewMode(LibraryViewMode),
    SetQuery(String),
    SetSearchOpen(bool),

    // Sidebar
    ToggleSidebar,
    SetSidebarOpen(bool),
    ToggleAccordion(SidebarSection),
    /// The window became wider or narrower than a breakpoint.
    LayoutChanged(Layout),

    // App actions
    Launch(Uuid),
    Launched {
        name: String,
        result: Result<(), ErrorText>,
    },
    OpenFolder(Uuid),
    OpenReleasePage(Uuid),
    Repair(Uuid),

    // Adding files
    PickFiles,
    PickUpgradeFile(Uuid),
    Drag(Option<DragInfo>),
    FilesOffered(Vec<PathBuf>),
    UpgradeFileChosen(Uuid, PathBuf),
    WatchDetected(PathBuf),
    WatchFailed(ErrorText),

    // Install dialog
    Inspected(ItemId, Result<Arc<AppImageMetadata>, ErrorText>),
    ReviewItem(ItemId),
    ShowQueue,
    RemoveItem(ItemId),
    SetItemMode(ItemId, InstallMode),
    PickCustomDir(ItemId),
    /// Install the file although its name does not match the app being upgraded.
    ForceTarget(ItemId),
    /// Install the file as an app of its own instead of an upgrade.
    DropTarget(ItemId),
    InstallItem(ItemId),
    InstallAll,
    SkipRemaining,
    InstallClosed(u64),
    TrashOriginal(ItemId),
    Trashed(ItemId, Result<(), String>),

    // Jobs
    JobProgress(JobId, ProgressEvent),
    JobDone(JobId, JobOutcome),
    /// Takes a waiting job out of the queue or stops a download.
    CancelJob(JobId),

    // Updates
    CheckAllUpdates {
        silent: bool,
    },
    CheckUpdate(Uuid),
    UpdateChecked(UpdateStamp, Result<UpdateStatus, ErrorText>),
    ApplyUpdate(Uuid),
    UpdateAll,
    /// The user answered whether an app with a new name is still the same app.
    RenameAnswered {
        app: Uuid,
        same_app: bool,
    },

    // Launch profile
    EditProfile(Uuid, ProfileEdit),
    FlushProfile(Uuid, u64),
    ProfileSaved {
        app: Uuid,
        rev: u64,
        result: Result<Box<AppRecord>, ErrorText>,
    },
    UndoEdit(Uuid, UndoEdit),
    PickRwFolders(Uuid),
    UserDataFound(Uuid, Vec<LeftoverItem>),

    // Uninstall
    RequestUninstall(Uuid),
    TogglePurge(PathBuf, bool),
    UninstallConfirmed,
    UninstallCancelled,

    // Maintenance
    Rescan,
    Scanned(u64, Result<Vec<LeftoverItem>, ErrorText>),
    ToggleLeftover(PathBuf, bool),
    RequestCleanup,
    CleanupConfirmed(Vec<PathBuf>),

    // Preferences
    ShowPreferences,
    ShowAbout,
    ShowShortcuts,
    PreferencesClosed,
    SetLanguage(String),
    SetTheme(ThemePreference),
    SetDefaultMode(DefaultInstallMode),
    SetDefaultSandbox(bool),
    SetAutoUpdates(bool),
    SetWatchEnabled(bool),
    PickWatchFolder,
    SetWatchFolder(Option<PathBuf>),
    SettingsSaved(Result<(), ErrorText>),

    // Misc
    CopyText(String),
    ShowDetails {
        heading: String,
        body: String,
    },
    CloseRequested,
    CloseConfirmed,
}

/// What to redraw. The shell reads the actual values from the model.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Language,
    Theme,
    /// Apps, their badges, or the counts derived from them.
    Library,
    /// Filter, sort order or search text.
    LibraryQuery,
    LibraryView,
    Search,
    /// Visibility of the sidebar, or of the sections in it.
    Sidebar,
    Recent,
    /// Availability of the system tools.
    System,
    Route,
    /// Health, update state or job progress of the open app.
    DetailStatus,
    /// Validation and command preview; never touches text the user is typing.
    DetailDraft,
    DetailEnvRows(Option<EnvFocus>),
    DetailFolders,
    /// Values changed underneath the widgets, e.g. by Undo.
    DetailRebuild,
    Install,
    InstallMode,
    InstallProgress,
    Uninstall,
    Maintenance,
    MaintenanceSelection,
    Preferences,
    PreferencesClosed,
    Drag,
    PickFiles(PickFiles),
    PickFolder(PickFolder),
    ShowPreferences,
    ShowAbout,
    ShowShortcuts,
    ShowDetails {
        heading: String,
        body: String,
    },
    ConfirmClose {
        jobs: usize,
        edits: UnsavedEdits,
    },
    ConfirmCleanup(Vec<LeftoverItem>),
    ConfirmRename {
        app: Uuid,
        name: String,
        found: String,
    },
    /// A new file in the watched folder, for when nobody is looking at the window.
    NotifyNewFile(PathBuf),
    OpenFolder(PathBuf),
    OpenUri(String),
    Copy(String),
    Toast(Toast),
    Announce(String),
    CloseWindow,
}

/// What happens to launch settings that are not saved yet when the window closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsavedEdits {
    None,
    /// The window waits for them, and so for an operation that keeps them from being written.
    SavedFirst,
    /// The user does not want to wait any longer.
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvFocus {
    pub row: EnvRowId,
    pub on_value: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickFiles {
    Install,
    Upgrade(Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickFolder {
    CustomDir(ItemId),
    Writable(Uuid),
    Watch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragInfo {
    /// The file list has not arrived yet.
    Reading,
    /// Number of AppImages among the dragged files.
    AppImages(usize),
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Toast {
    pub text: String,
    pub action: Option<ToastAction>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToastAction {
    Undo(Uuid, UndoEdit),
    Details { heading: String, body: String },
    Install(PathBuf),
    ShowUpdates,
}

/// Work that must not run inside `update`.
#[derive(Debug, Clone)]
pub enum Effect {
    LoadApps(u64),
    MeasureDisk(Vec<AppRecord>),
    /// Looks into the usual folders and into this one.
    DiscoverRecent(Option<PathBuf>),
    Diagnose,
    Inspect(ItemId, PathBuf),
    Run(JobId, JobKind),
    /// Stops the download of a job. Once the download is complete, this does nothing.
    AbortDownload(JobId),
    /// Deletes a download that was kept for [`JobKind::Renamed`].
    DiscardDownload(PathBuf),
    Launch(Box<AppRecord>),
    CheckUpdates(Vec<AppRecord>),
    DebounceProfile(Uuid, u64),
    SaveProfile {
        app: Uuid,
        rev: u64,
        profile: Box<LaunchProfile>,
        repo: Option<String>,
    },
    DiscoverUserData {
        app: Uuid,
        name: String,
        slug: String,
    },
    SaveSettings(Settings),
    Watch(Option<PathBuf>),
    Scan(u64),
    Trash(ItemId, PathBuf),
}

/// An operation in the job queue.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: JobId,
    pub kind: JobKind,
    /// The app whose controls are locked while the job is pending.
    pub app_id: Option<Uuid>,
    /// The install dialog item this job belongs to.
    pub item: Option<ItemId>,
}

#[derive(Debug, Clone)]
pub enum JobKind {
    Install {
        source: PathBuf,
        options: InstallOptions,
    },
    Update {
        app: Box<AppRecord>,
        candidate: Box<UpdateCandidate>,
    },
    /// An update that was already downloaded and contains the app under a new name.
    Renamed {
        app: Box<AppRecord>,
        file: PathBuf,
    },
    Repair(Box<AppRecord>),
    Uninstall {
        app: Box<AppRecord>,
        purge: Vec<LeftoverItem>,
    },
    Cleanup(Vec<LeftoverItem>),
}

impl JobKind {
    /// Uninstalling touches only files of one idle app, so it need not wait for a long download.
    #[must_use]
    pub const fn is_exclusive(&self) -> bool {
        !matches!(self, Self::Uninstall { .. })
    }
}

#[derive(Debug)]
pub enum JobOutcome {
    /// Install, update or repair.
    Installed(Result<Box<InstallResult>, ErrorText>),
    /// The downloaded update has another name. Its file was kept, so the user can decide.
    Renamed(RenamedUpdate),
    /// The download was stopped on request, before any file of the app was touched.
    Cancelled,
    Uninstalled(Result<RemovalReport, ErrorText>),
    Cleaned(RemovalReport),
}

/// A downloaded update whose name does not match the installed app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamedUpdate {
    pub file: PathBuf,
    pub found: String,
    /// Why the core refused it.
    pub reason: ErrorText,
}

/// What is really gone from disk afterwards, whatever the operation claimed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovalReport {
    pub removed: usize,
    pub requested: usize,
    pub error: Option<String>,
}

/// Identifies the exact state of an app that an update check ran against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateStamp {
    pub app: Uuid,
    pub updated_at: DateTime<Utc>,
    pub repo: Option<String>,
}

impl UpdateStamp {
    #[must_use]
    pub fn of(record: &AppRecord) -> Self {
        Self {
            app: record.id,
            updated_at: record.updated_at,
            repo: record.custom_update_repo.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileEdit {
    Args(String),
    /// Text of the name field. `KEY=VALUE` lines are split into rows.
    EnvKey(EnvRowId, String),
    EnvValue(EnvRowId, String),
    EnvAdd {
        after: Option<EnvRowId>,
    },
    EnvPreset(&'static str, &'static str),
    EnvRemove(EnvRowId),
    ForceQtXcb(bool),
    ExtractAndRun(bool),
    Sandbox(SandboxSwitch, bool),
    AddFolders(Vec<PathBuf>),
    RemoveFolder(PathBuf),
    Repo(String),
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxSwitch {
    Enabled,
    Network,
    Gpu,
    Audio,
    HomeReadOnly,
}

/// How to take back a destructive edit without losing later ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoEdit {
    EnvRow(usize, EnvRow),
    Folder(usize, PathBuf),
    All(Box<DraftSnapshot>),
}

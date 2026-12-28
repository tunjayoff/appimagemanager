//! Pure functions that turn model state into what the widgets display.

use super::draft::EnvIssue;
use super::error_text::ErrorText;
use super::install::{InstallBlock, ModeBlock, ModeChoice, QueueItem, UpgradeKind};
use super::model::{AppEntry, Busy, Filter, JobProgress, Model, RecentFile, UpdateState};
use super::msg::UnsavedEdits;
use aim_core::AimError;
use aim_core::i18n::{Language, current_language, t, tf};
use aim_core::integration::launcher::build_launch_plan;
use aim_core::model::{
    AppHealth, AppImageMetadata, AppRecord, InstallMode, LeftoverItem, LeftoverKind,
    LibrarySortOrder, ProgressStage,
};
use aim_core::ops::parse_github_update_source;
use chrono::{DateTime, Local, Utc};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use uuid::Uuid;

/// One library entry, detached from the model so list items can be compared and replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppVm {
    pub id: Uuid,
    pub name: String,
    /// "1.8.4 · Library"
    pub summary: String,
    pub icon: IconSource,
    pub badge: Badge,
    pub busy: bool,
    pub launchable: bool,
    has_update: bool,
    has_issue: bool,
    group: Filter,
    search_text: String,
    sort_name: String,
    size: u64,
    updated_at: DateTime<Utc>,
    installed_at: DateTime<Utc>,
}

/// Shown only for exceptions; a healthy, current app has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Badge {
    None,
    Issue,
    /// The version that is available.
    Update(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconSource {
    File(PathBuf),
    Name(String),
    Generic,
}

impl IconSource {
    #[must_use]
    pub fn for_app(app: &AppRecord) -> Self {
        let is_svg = |path: &&PathBuf| path.extension().is_some_and(|ext| ext == "svg");
        app.installed_icons
            .iter()
            .filter(is_svg)
            .chain(app.installed_icons.iter().rev())
            .find(|path| path.is_file())
            .cloned()
            .map(Self::File)
            .or_else(|| app.icon_name.clone().map(Self::Name))
            .unwrap_or(Self::Generic)
    }
}

impl AppVm {
    #[must_use]
    pub fn new(app: &AppEntry, busy: bool) -> Self {
        let record = &app.record;
        let badge = if !app.health.is_ok() {
            Badge::Issue
        } else if let Some(candidate) = app.candidate() {
            Badge::Update(candidate.latest_version.clone())
        } else {
            Badge::None
        };
        let search_text = [
            record.name.as_str(),
            &record.slug,
            &record.comment,
            &record.categories.join(" "),
        ]
        .map(fold_for_search)
        .join(" ");
        Self {
            id: record.id,
            name: record.name.clone(),
            summary: app_summary(record),
            icon: IconSource::for_app(record),
            badge,
            busy,
            launchable: app.is_launchable(),
            has_update: app.candidate().is_some(),
            has_issue: !app.health.is_ok(),
            group: Filter::for_mode(&record.install_mode),
            search_text,
            sort_name: sort_key(&record.name),
            size: app.disk_usage.unwrap_or(record.file_size),
            updated_at: record.updated_at,
            installed_at: record.installed_at,
        }
    }

    #[must_use]
    pub fn matches(&self, filter: Filter, query: &str) -> bool {
        let in_filter = match filter {
            Filter::All => true,
            Filter::Updates => self.has_update,
            Filter::Issues => self.has_issue,
            group => self.group == group,
        };
        in_filter
            && fold_for_search(query)
                .split_whitespace()
                .all(|word| self.search_text.contains(word))
    }

    /// Names ascend; sizes and dates show the largest and latest first.
    #[must_use]
    pub fn compare(&self, other: &Self, order: LibrarySortOrder) -> Ordering {
        match order {
            LibrarySortOrder::Name => Ordering::Equal,
            LibrarySortOrder::Size => other.size.cmp(&self.size),
            LibrarySortOrder::Updated => other.updated_at.cmp(&self.updated_at),
            LibrarySortOrder::Installed => other.installed_at.cmp(&self.installed_at),
        }
        .then_with(|| self.sort_name.cmp(&other.sort_name))
        .then_with(|| self.id.cmp(&other.id))
    }
}

/// View models of all apps, in the stable order of the model.
#[must_use]
pub fn app_vms(model: &Model) -> Vec<AppVm> {
    model
        .apps
        .iter()
        .map(|app| AppVm::new(app, model.jobs.busy(app.record.id).is_some()))
        .collect()
}

/// Number of apps behind each filter pill, in the order of [`Filter::ALL`].
#[must_use]
pub fn filter_counts(vms: &[AppVm]) -> [usize; Filter::ALL.len()] {
    Filter::ALL.map(|filter| vms.iter().filter(|vm| vm.matches(filter, "")).count())
}

/// Case folding that treats all four Turkish i's alike, so `ISPARTA`, `ısparta` and `isparta`
/// find each other regardless of the system language.
#[must_use]
pub fn fold_for_search(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|c| *c != '\u{307}')
        .map(|c| if c == 'ı' { 'i' } else { c })
        .collect()
}

/// Sort key that places accented Turkish letters right after their base letter.
fn sort_key(name: &str) -> String {
    let mut key = String::with_capacity(name.len());
    for c in fold_for_search(name.trim()).chars() {
        let base = match c {
            'ç' => 'c',
            'ğ' => 'g',
            'ö' => 'o',
            'ş' => 's',
            'ü' => 'u',
            other => {
                key.push(other);
                continue;
            }
        };
        key.extend([base, char::MAX]);
    }
    key
}

/// The version for display, or `None` if the AppImage carries none.
#[must_use]
pub fn display_version(version: &str) -> Option<&str> {
    let version = version.trim();
    (!version.is_empty() && version != "unknown").then_some(version)
}

#[must_use]
pub fn app_summary(record: &AppRecord) -> String {
    let mode = mode_label(&record.install_mode);
    match display_version(&record.version) {
        Some(version) if version.starts_with(|c: char| c.is_ascii_digit()) => {
            format!("v{version} · {mode}")
        }
        Some(version) => format!("{version} · {mode}"),
        None => mode,
    }
}

#[must_use]
pub fn mode_label(mode: &InstallMode) -> String {
    t(match mode {
        InstallMode::Library => "mode_short_library",
        InstallMode::ExtractUser => "mode_short_extracted",
        InstallMode::ExtractSystem => "mode_short_system",
        InstallMode::Custom { .. } => "mode_short_custom",
        InstallMode::RegisterInPlace => "mode_short_in_place",
    })
}

#[must_use]
pub fn choice_title(choice: ModeChoice) -> String {
    t(match choice {
        ModeChoice::Library => "mode_library_title",
        ModeChoice::ExtractUser => "mode_extract_user_title",
        ModeChoice::ExtractSystem => "mode_extract_system_title",
        ModeChoice::InPlace => "mode_register_title",
        ModeChoice::Custom => "mode_custom_title",
    })
}

#[must_use]
pub fn choice_description(choice: ModeChoice) -> String {
    t(match choice {
        ModeChoice::Library => "mode_library_desc",
        ModeChoice::ExtractUser => "mode_extract_user_desc",
        ModeChoice::ExtractSystem => "mode_extract_system_desc",
        ModeChoice::InPlace => "mode_register_desc",
        ModeChoice::Custom => "mode_custom_desc",
    })
}

#[must_use]
pub fn block_reason(block: ModeBlock) -> String {
    t(match block {
        ModeBlock::Type1 => "mode_blocked_type1",
        ModeBlock::NoPkexec => "mode_blocked_pkexec",
    })
}

/// Why the install button is disabled.
#[must_use]
pub fn install_block_text(block: &InstallBlock, meta: &AppImageMetadata) -> String {
    match block {
        InstallBlock::Mismatch(expected) => tf(
            "install_mismatch",
            &[("expected", expected), ("found", &meta.name)],
        ),
        InstallBlock::Busy(name) => tf("install_blocked_busy", &[("name", name)]),
    }
}

/// Warns that another file in the queue is installed instead of this one.
#[must_use]
pub fn superseded_text(newer: &QueueItem) -> String {
    let version = newer.meta.as_ref().and_then(|meta| meta.version.as_deref());
    match version {
        Some(version) => tf("queue_superseded", &[("version", version)]),
        None => t("queue_superseded_unknown"),
    }
}

/// The status line of the update section: an update that is known, and why the last check failed.
#[must_use]
pub fn update_status(app: &AppEntry) -> String {
    let status = match &app.update {
        UpdateState::Unknown => t("update_not_checked"),
        UpdateState::Checking => t("update_checking"),
        UpdateState::NoSource => t("update_no_source"),
        UpdateState::UpToDate => t("update_up_to_date"),
        UpdateState::Available(candidate) => {
            tf("update_ready", &[("version", &candidate.latest_version)])
        }
    };
    match &app.check_error {
        Some(e) if app.update == UpdateState::Unknown => e.message.clone(),
        Some(e) => format!("{status}\n{}", e.message),
        None => status,
    }
}

/// Label of the primary button for each kind of installation.
#[must_use]
pub fn install_action_label(kind: UpgradeKind) -> String {
    t(match kind {
        UpgradeKind::New => "btn_install",
        UpgradeKind::Newer => "btn_upgrade",
        UpgradeKind::Identical => "btn_reinstall",
        UpgradeKind::Older => "btn_downgrade",
        UpgradeKind::SameVersion | UpgradeKind::Unknown => "btn_replace",
    })
}

#[must_use]
pub fn stage_label(stage: ProgressStage) -> String {
    t(match stage {
        ProgressStage::Download => "stage_download",
        ProgressStage::Inspect => "stage_inspect",
        ProgressStage::Copy => "stage_copy",
        ProgressStage::Extract => "stage_extract",
        ProgressStage::Authorize => "stage_authorize",
        ProgressStage::Integrate => "stage_integrate",
        ProgressStage::Save => "stage_save",
        ProgressStage::Done => "stage_done",
    })
}

/// Status text and fraction of a job. No fraction means that the duration is unknown.
#[must_use]
pub fn busy_status(busy: Busy) -> (String, Option<f64>) {
    match busy {
        Busy::Queued => (t("status_queued"), None),
        Busy::Running(None) => (t("status_working"), None),
        Busy::Running(Some(progress)) => (stage_label(progress.stage), known_fraction(progress)),
    }
}

#[must_use]
pub fn known_fraction(progress: JobProgress) -> Option<f64> {
    let unknown = progress.stage == ProgressStage::Authorize
        || (progress.stage == ProgressStage::Download && progress.fraction <= 0.0);
    (!unknown).then_some(progress.fraction)
}

#[must_use]
pub fn env_issue_text(issue: EnvIssue) -> String {
    t(match issue {
        EnvIssue::MissingName => "env_missing_name",
        EnvIssue::InvalidName => "env_invalid_name",
        EnvIssue::Duplicate => "env_duplicate",
    })
}

/// Names the missing parts of a broken app, e.g. "App file, menu shortcut".
#[must_use]
pub fn missing_parts(app: &AppEntry) -> String {
    let AppHealth::MissingFiles { missing } = &app.health else {
        return String::new();
    };
    let record = &app.record;
    let mut parts: Vec<String> = Vec::new();
    for path in missing {
        let key = if Some(path) == record.bin_symlink.as_ref() {
            "missing_command"
        } else if Some(path) == record.desktop_file.as_ref() {
            "missing_menu_entry"
        } else {
            "missing_program"
        };
        let part = t(key);
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    parts.join(", ")
}

/// The command that "Launch" would run, or why it cannot run.
pub fn command_preview(model: &Model, id: Uuid) -> Result<String, ErrorText> {
    let record = model
        .effective_record(id)
        .ok_or_else(|| AimError::NotFound(id.to_string()))?;
    if record.launch_profile.sandbox.enabled && !model.system.has_bwrap {
        return Err(ErrorText {
            message: t("sandbox_unavailable"),
            detail: None,
        });
    }
    build_launch_plan(&record, &model.paths, &[])
        .map(|plan| plan.to_shell_preview())
        .map_err(ErrorText::from)
}

/// The update source embedded in the AppImage, as `owner/repo`.
#[must_use]
pub fn embedded_source(record: &AppRecord) -> Option<String> {
    parse_github_update_source(record.update_info.as_deref(), None)
        .map(|source| format!("{}/{}", source.owner, source.repo))
}

/// Data folders of an app that can be shared with its sandbox and are not shared yet.
#[must_use]
pub fn shareable_folders(model: &Model, id: Uuid) -> Vec<PathBuf> {
    let (Some(app), Some(draft)) = (model.app(id), model.drafts.get(&id)) else {
        return Vec::new();
    };
    let sandbox_home = model.paths.sandbox_home(&app.record.slug);
    model
        .user_data
        .get(&id)
        .into_iter()
        .flatten()
        .map(|item| &item.path)
        .filter(|path| {
            **path != sandbox_home && !draft.values.sandbox.extra_rw_paths.contains(path)
        })
        .cloned()
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderIssue {
    Missing,
    /// Sharing the whole home folder defeats the sandbox.
    ExposesHome,
}

#[must_use]
pub fn folder_issue(folder: &Path, home: &Path) -> Option<FolderIssue> {
    if home.starts_with(folder) {
        Some(FolderIssue::ExposesHome)
    } else if folder.is_dir() {
        None
    } else {
        Some(FolderIssue::Missing)
    }
}

#[must_use]
pub fn leftover_label(item: &LeftoverItem) -> String {
    t(match item.kind {
        LeftoverKind::MarkedInstallDir => "maint_kind_marked",
        LeftoverKind::UnmarkedInstallDir => "maint_kind_unmarked",
        LeftoverKind::UntrackedLibraryFile => "maint_kind_untracked_library",
        LeftoverKind::OrphanDesktopFile => "maint_kind_orphan_desktop",
        LeftoverKind::UserConfigData => "maint_kind_user_data",
    })
}

/// Disk usage by storage type. Files registered in place belong to the user and do not count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageUsage {
    pub library: u64,
    pub extracted: u64,
    pub system: u64,
}

impl StorageUsage {
    #[must_use]
    pub fn of(apps: &[AppEntry]) -> Self {
        let mut usage = Self::default();
        for app in apps {
            let size = app.disk_usage.unwrap_or(0);
            match Filter::for_mode(&app.record.install_mode) {
                Filter::Library => usage.library += size,
                Filter::Extracted => usage.extracted += size,
                Filter::System => usage.system += size,
                _ => {}
            }
        }
        usage
    }

    #[must_use]
    pub const fn total(self) -> u64 {
        self.library + self.extracted + self.system
    }

    /// Splits `columns` grid columns by share. Every segment that is not empty gets at least one.
    #[must_use]
    pub fn to_columns(self, columns: i32) -> [i32; 3] {
        let sizes = [self.library, self.extracted, self.system];
        let total = u128::from(self.total());
        if total == 0 {
            return [0; 3];
        }
        let mut result = sizes.map(|size| {
            let share = u128::from(size) * u128::from(columns.unsigned_abs()) / total;
            i32::try_from(share)
                .unwrap_or(columns)
                .max(i32::from(size > 0))
        });
        // Rounding differences go to the largest segment, where they are invisible.
        let difference = columns - result.iter().sum::<i32>();
        if let Some(largest) = result.iter_mut().max() {
            *largest += difference;
        }
        result
    }
}

/// Recent files that are not already registered in place.
#[must_use]
pub fn unmanaged_recent(model: &Model) -> Vec<&RecentFile> {
    model
        .recent
        .iter()
        .filter(|file| {
            !model
                .apps
                .iter()
                .any(|app| app.record.install_path == file.path)
        })
        .collect()
}

/// Broken apps and leftovers that wait on the maintenance page.
#[must_use]
pub fn maintenance_count(model: &Model) -> usize {
    let broken = model.apps.iter().filter(|app| !app.health.is_ok()).count();
    broken + model.maintenance.items.len()
}

/// A system program that some features need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemTool {
    pub name: &'static str,
    pub available: bool,
    missing_key: &'static str,
}

impl SystemTool {
    #[must_use]
    pub fn all(model: &Model) -> [Self; 3] {
        let tool = |name, available, missing_key| Self {
            name,
            available,
            missing_key,
        };
        [
            tool("FUSE", model.has_fuse(), "maint_fuse_missing"),
            tool("Bubblewrap", model.system.has_bwrap, "maint_bwrap_missing"),
            tool("PolicyKit", model.system.has_pkexec, "maint_pkexec_missing"),
        ]
    }

    /// "Available", or what does not work without it.
    #[must_use]
    pub fn status(self) -> String {
        t(if self.available {
            "maint_available"
        } else {
            self.missing_key
        })
    }
}

/// What the user risks by closing the window during `jobs` operations.
#[must_use]
pub fn close_text(jobs: usize, edits: UnsavedEdits) -> String {
    let jobs = (jobs > 0).then(|| tn("close_body", jobs));
    let edits = match edits {
        UnsavedEdits::None => None,
        UnsavedEdits::SavedFirst => Some(t("close_saves_first")),
        UnsavedEdits::Lost => Some(t("close_loses_edits")),
    };
    let parts: Vec<String> = jobs.into_iter().chain(edits).collect();
    parts.join(" ")
}

/// Looks up `{key}_one` or `{key}_other` and fills in `{count}`.
#[must_use]
pub fn tn(key: &str, count: usize) -> String {
    let suffix = if count == 1 { "one" } else { "other" };
    tf(&format!("{key}_{suffix}"), &[("count", &count.to_string())])
}

/// Formats a size in decimal units, as file managers do.
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GB", 1_000_000_000), ("MB", 1_000_000), ("kB", 1_000)];
    for (unit, factor) in UNITS {
        if bytes >= factor {
            let tenths = (u128::from(bytes) * 10 + u128::from(factor / 2)) / u128::from(factor);
            let separator = match current_language() {
                Language::En => '.',
                Language::Tr => ',',
            };
            return format!("{}{separator}{} {unit}", tenths / 10, tenths % 10);
        }
    }
    format!("{bytes} B")
}

#[must_use]
pub fn format_date(date: DateTime<Utc>) -> String {
    let local = date.with_timezone(&Local);
    let format = match current_language() {
        Language::En => "%Y-%m-%d %H:%M",
        Language::Tr => "%d.%m.%Y %H:%M",
    };
    local.format(format).to_string()
}

/// "today", "yesterday" or the number of days, by calendar date.
#[must_use]
pub fn format_age(modified: SystemTime, now: DateTime<Local>) -> String {
    let date = DateTime::<Local>::from(modified).date_naive();
    let days = (now.date_naive() - date).num_days();
    match usize::try_from(days) {
        Ok(0) | Err(_) => t("age_today"),
        Ok(1) => t("age_yesterday"),
        Ok(days) => tn("age_days", days),
    }
}

/// Shortens a path below the home directory to `~/…`.
#[must_use]
pub fn display_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

//! Tests of the state transitions. They run without a display.

use super::draft::{EnvIssue, ProfileDraft};
use super::error_text::ErrorText;
use super::install::{
    InstallBlock, InstallView, ItemId, ItemStatus, ModeBlock, ModeChoice, Original, UpgradeKind,
    stages_for,
};
use super::model::{
    AppEntry, Busy, Filter, Layout, Model, RecentFile, RootPage, ScanState, SidebarSection,
    UpdateState,
};
use super::msg::{
    Change, Effect, JobId, JobKind, JobOutcome, Msg, PickFiles, ProfileEdit, RemovalReport,
    RenamedUpdate, SandboxSwitch, ToastAction, UndoEdit, UnsavedEdits, UpdateStamp,
};
use super::view_model::{
    AppVm, Badge, FolderIssue, StorageUsage, app_vms, close_text, command_preview, display_path,
    filter_counts, fold_for_search, folder_issue, format_age, install_block_text,
    maintenance_count, tn, update_status,
};
use aim_core::model::{
    AppHealth, AppImageFormat, AppImageMetadata, AppRecord, DefaultInstallMode, InstallMode,
    LaunchProfile, LeftoverItem, LeftoverKind, LibrarySortOrder, LibraryViewMode, ProgressEvent,
    ProgressStage, Settings, SystemDiagnostics, UpdateCandidate, UpdateStatus,
};
use aim_core::ops::InstallResult;
use aim_core::{AimError, AppPaths};
use chrono::{DateTime, Duration, Local, Utc};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

fn system() -> SystemDiagnostics {
    SystemDiagnostics {
        os_pretty_name: String::new(),
        kernel: String::new(),
        arch: String::new(),
        session_type: String::new(),
        desktop_env: String::new(),
        has_fuse2: true,
        has_fuse3: true,
        has_bwrap: true,
        has_pkexec: true,
        has_update_desktop_db: true,
        has_icon_cache_tool: true,
    }
}

fn record(name: &str, version: &str, mode: InstallMode) -> AppRecord {
    let slug = name.to_lowercase().replace(' ', "-");
    let install_path = PathBuf::from(format!("/aim-test/library/{slug}.AppImage"));
    AppRecord {
        id: Uuid::new_v4(),
        name: name.to_owned(),
        version: version.to_owned(),
        comment: String::new(),
        categories: Vec::new(),
        install_mode: mode,
        executable_path: install_path.clone(),
        install_path,
        bin_symlink: Some(PathBuf::from(format!("/aim-test/bin/{slug}"))),
        desktop_file: Some(PathBuf::from(format!("/aim-test/{slug}.desktop"))),
        icon_name: None,
        installed_icons: Vec::new(),
        source_sha256: Some(format!("sha-{slug}-{version}")),
        file_size: 10,
        update_info: None,
        custom_update_repo: None,
        exec_args: Vec::new(),
        exec_env: std::collections::BTreeMap::new(),
        recommended_qt_xcb: false,
        launch_profile: LaunchProfile::default(),
        installed_at: DateTime::UNIX_EPOCH,
        updated_at: DateTime::UNIX_EPOCH,
        slug,
    }
}

fn metadata(name: &str, version: Option<&str>) -> AppImageMetadata {
    let slug = name.to_lowercase().replace(' ', "-");
    AppImageMetadata {
        source_path: PathBuf::from("/downloads/file.AppImage"),
        file_size: 10,
        sha256: format!("sha-{slug}-{}", version.unwrap_or("none")),
        format: AppImageFormat::Type2ElfSquashFs,
        squashfs_offset: Some(1),
        name: name.to_owned(),
        slug,
        version: version.map(str::to_owned),
        comment: None,
        generic_name: None,
        categories: Vec::new(),
        mime_types: Vec::new(),
        keywords: Vec::new(),
        startup_wm_class: None,
        exec_template: None,
        terminal: false,
        icon_name: None,
        raw_desktop_entry: None,
        icons: Vec::new(),
        update_info: None,
        qt5_needs_xcb_fallback: false,
    }
}

fn empty_model() -> Model {
    let root = Path::new("/aim-test");
    let paths = AppPaths::from_roots(
        root.join("home"),
        &root.join("config"),
        &root.join("data"),
        &root.join("cache"),
    );
    let settings = Settings {
        auto_check_updates: false,
        ..Settings::default()
    };
    Model::new(paths, settings, system())
}

/// A model that has finished loading `apps`.
fn model_with(apps: Vec<AppRecord>) -> Model {
    let mut model = empty_model();
    load(&mut model, apps.into_iter().map(healthy).collect());
    model
}

fn healthy(app: AppRecord) -> (AppRecord, AppHealth) {
    (app, AppHealth::Ok)
}

fn load(model: &mut Model, apps: Vec<(AppRecord, AppHealth)>) -> (Vec<Change>, Vec<Effect>) {
    let (_, effects) = model.update(Msg::Refresh);
    let seq = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::LoadApps(seq) => Some(*seq),
            _ => None,
        })
        .unwrap_or_else(|| panic!("refresh must load the apps"));
    model.update(Msg::AppsLoaded(seq, Ok(apps)))
}

fn candidate(app: &AppRecord, version: &str) -> UpdateCandidate {
    UpdateCandidate {
        app_id: app.id,
        app_name: app.name.clone(),
        current_version: app.version.clone(),
        latest_version: version.to_owned(),
        download_url: String::new(),
        asset_name: String::new(),
        asset_size: None,
        release_url: Some("https://github.com/a/b/releases".to_owned()),
        release_notes: None,
        expected_sha256: None,
    }
}

fn offer_update(model: &mut Model, app: &AppRecord) {
    let status = UpdateStatus::Available(candidate(app, "9.0"));
    model.update(Msg::UpdateChecked(UpdateStamp::of(app), Ok(status)));
}

fn install_result(app: &AppRecord, version: &str) -> Box<InstallResult> {
    let mut record = app.clone();
    record.version = version.to_owned();
    record.source_sha256 = Some(format!("sha-{}-{version}", app.slug));
    record.updated_at = Utc::now();
    Box::new(InstallResult {
        record,
        was_upgrade: true,
        previous_version: Some(app.version.clone()),
    })
}

fn reason(message: &str) -> ErrorText {
    ErrorText {
        message: message.to_owned(),
        detail: None,
    }
}

fn started_jobs(effects: &[Effect]) -> Vec<(JobId, JobKind)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Run(id, kind) => Some((*id, kind.clone())),
            _ => None,
        })
        .collect()
}

fn only_job(effects: &[Effect]) -> (JobId, JobKind) {
    match started_jobs(effects).as_slice() {
        [job] => job.clone(),
        jobs => panic!("expected exactly one started job, got {jobs:?}"),
    }
}

fn toasts(changes: &[Change]) -> Vec<(String, Option<ToastAction>)> {
    changes
        .iter()
        .filter_map(|change| match change {
            Change::Toast(toast) => Some((toast.text.clone(), toast.action.clone())),
            _ => None,
        })
        .collect()
}

fn inspections(effects: &[Effect]) -> Vec<ItemId> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Inspect(id, _) => Some(*id),
            _ => None,
        })
        .collect()
}

fn offer(model: &mut Model, files: &[&str]) -> Vec<ItemId> {
    let files = files.iter().map(PathBuf::from).collect();
    inspections(&model.update(Msg::FilesOffered(files)).1)
}

fn inspected(model: &mut Model, id: ItemId, meta: AppImageMetadata) {
    model.update(Msg::Inspected(id, Ok(Arc::new(meta))));
}

fn status(model: &Model, id: ItemId) -> ItemStatus {
    let item = model.install.as_ref().and_then(|session| session.item(id));
    item.map_or_else(|| panic!("no such item"), |item| item.status.clone())
}

fn item_view<T>(
    model: &Model,
    id: ItemId,
    read: impl FnOnce(&Model, &super::install::QueueItem) -> T,
) -> T {
    let item = model.install.as_ref().and_then(|session| session.item(id));
    item.map_or_else(|| panic!("no such item"), |item| read(model, item))
}

fn saved_profile(effects: &[Effect]) -> Option<(u64, LaunchProfile, Option<String>)> {
    effects.iter().find_map(|effect| match effect {
        Effect::SaveProfile {
            rev, profile, repo, ..
        } => Some((*rev, (**profile).clone(), repo.clone())),
        _ => None,
    })
}

// --- Loading -------------------------------------------------------------------------------------

#[test]
fn outdated_load_results_are_ignored() {
    let mut model = empty_model();
    model.update(Msg::Refresh);
    model.update(Msg::Refresh);
    let app = record("Krita", "5", InstallMode::Library);
    let (changes, effects) = model.update(Msg::AppsLoaded(1, Ok(vec![healthy(app.clone())])));
    assert!(changes.is_empty() && effects.is_empty() && !model.loaded);
    model.update(Msg::AppsLoaded(2, Ok(vec![healthy(app)])));
    assert_eq!(model.apps.len(), 1);
}

#[test]
fn reloading_unchanged_apps_redraws_nothing_and_keeps_findings() {
    let app = record("Krita", "5", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, &app);
    model.update(Msg::DiskMeasured(vec![(app.id, 42)]));

    let (changes, effects) = load(&mut model, vec![healthy(app.clone())]);
    assert!(changes.is_empty(), "{changes:?}");
    assert!(effects.is_empty(), "{effects:?}");
    assert!(model.app(app.id).is_some_and(|a| a.candidate().is_some()));

    // A new version invalidates what was known about the old one.
    let upgraded = AppRecord {
        updated_at: Utc::now(),
        ..app.clone()
    };
    let (changes, effects) = load(&mut model, vec![healthy(upgraded)]);
    assert!(changes.contains(&Change::Library));
    assert!(matches!(effects.as_slice(), [Effect::MeasureDisk(_)]));
    assert_eq!(
        model.app(app.id).map(|a| &a.update),
        Some(&UpdateState::Unknown)
    );
}

#[test]
fn removing_an_app_elsewhere_closes_its_page() {
    let app = record("Krita", "5", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::OpenApp(app.id));
    let (changes, _) = load(&mut model, Vec::new());
    assert!(changes.contains(&Change::Route));
    assert_eq!(model.ui.detail, None);
    assert!(model.drafts.is_empty(), "expected no drafts");
}

#[test]
fn updates_are_checked_automatically_only_after_the_first_load() {
    let app = record("Krita", "5", InstallMode::Library);
    let mut model = empty_model();
    model.settings.auto_check_updates = true;
    let is_check = |effect: &Effect| matches!(effect, Effect::CheckUpdates(_));
    let (_, effects) = load(&mut model, vec![healthy(app.clone())]);
    assert!(effects.iter().any(is_check));
    let (_, effects) = load(&mut model, vec![healthy(app)]);
    assert!(!effects.iter().any(is_check));
}

// --- Filtering, searching, sorting ---------------------------------------------------------------

#[test]
fn search_treats_turkish_letters_case_insensitively() {
    for variant in ["ISPARTA", "ısparta", "isparta", "İSPARTA", "I\u{307}sparta"] {
        assert_eq!(fold_for_search(variant), "isparta", "{variant}");
    }
    let entry = AppEntry::new(
        record("Işık İzleyici", "1", InstallMode::Library),
        AppHealth::Ok,
    );
    let vm = AppVm::new(&entry, false);
    for query in [
        "ışık",
        "IŞIK",
        "işik",
        "izle",
        "İZLE",
        "IZLE",
        "  izle  ışık ",
        "",
    ] {
        assert!(vm.matches(Filter::All, query), "{query:?}");
    }
    assert!(!vm.matches(Filter::All, "ışık krita"));
}

#[test]
fn filters_count_modes_updates_and_issues() {
    let custom = InstallMode::Custom {
        dir: PathBuf::from("/x"),
    };
    let apps = [
        record("A", "1", InstallMode::Library),
        record("B", "1", InstallMode::ExtractUser),
        record("C", "1", custom),
        record("D", "1", InstallMode::ExtractSystem),
        record("E", "1", InstallMode::RegisterInPlace),
    ];
    let mut model = empty_model();
    let mut loaded: Vec<_> = apps.iter().cloned().map(healthy).collect();
    loaded[1].1 = AppHealth::MissingFiles {
        missing: vec![apps[1].install_path.clone()],
    };
    load(&mut model, loaded);
    offer_update(&mut model, &apps[0]);
    offer_update(&mut model, &apps[1]);

    let vms = app_vms(&model);
    assert_eq!(filter_counts(&vms), [5, 2, 1, 1, 2, 1, 1]);
    // A broken app shows its problem rather than its update, and healthy ones show nothing.
    assert_eq!(vms[0].badge, Badge::Update("9.0".to_owned()));
    assert_eq!(vms[1].badge, Badge::Issue);
    assert!(!vms[1].launchable);
    assert_eq!(vms[2].badge, Badge::None);
}

#[test]
fn sorting_orders_names_ascending_and_the_rest_descending() {
    let day = |n| DateTime::UNIX_EPOCH + Duration::days(n);
    let make = |name: &str, size, updated, installed| {
        let mut app = record(name, "1", InstallMode::Library);
        app.updated_at = day(updated);
        app.installed_at = day(installed);
        let mut entry = AppEntry::new(app, AppHealth::Ok);
        entry.disk_usage = Some(size);
        AppVm::new(&entry, false)
    };
    let mut vms = [
        make("Ördek", 1, 3, 1),
        make("zebra", 2, 1, 2),
        make("Orman", 3, 2, 3),
        make("çilek", 2, 1, 2),
        make("Cam", 9, 0, 0),
    ];
    let mut order = |sort| {
        vms.sort_by(|a, b| a.compare(b, sort));
        vms.iter().map(|vm| vm.name.clone()).collect::<Vec<_>>()
    };
    assert_eq!(
        order(LibrarySortOrder::Name),
        ["Cam", "çilek", "Orman", "Ördek", "zebra"]
    );
    assert_eq!(
        order(LibrarySortOrder::Size),
        ["Cam", "Orman", "çilek", "zebra", "Ördek"]
    );
    assert_eq!(order(LibrarySortOrder::Updated)[0], "Ördek");
    assert_eq!(order(LibrarySortOrder::Installed)[0], "Orman");
}

#[test]
fn sort_and_view_are_saved_once_per_change() {
    let mut model = model_with(Vec::new());
    let (changes, effects) = model.update(Msg::SetSort(LibrarySortOrder::Size));
    assert_eq!(changes, [Change::LibraryQuery]);
    assert!(matches!(
        effects.as_slice(),
        [Effect::SaveSettings(s)] if s.library_sort == LibrarySortOrder::Size
    ));
    let (changes, effects) = model.update(Msg::SetSort(LibrarySortOrder::Size));
    assert!(changes.is_empty() && effects.is_empty());
    let (changes, _) = model.update(Msg::SetViewMode(LibraryViewMode::List));
    assert_eq!(changes, [Change::LibraryView]);
}

// --- Navigation ----------------------------------------------------------------------------------

#[test]
fn escape_leaves_the_detail_page_before_the_search() {
    let app = record("Krita", "5", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::SetSearchOpen(true));
    model.update(Msg::SetQuery("kri".to_owned()));
    model.update(Msg::OpenApp(app.id));
    model.update(Msg::Back);
    assert_eq!(model.ui.detail, None);
    assert!(model.ui.search_open);
    let (changes, _) = model.update(Msg::Back);
    assert!(changes.contains(&Change::Search) && changes.contains(&Change::LibraryQuery));
    assert!(!model.ui.search_open && model.ui.query.is_empty());
}

#[test]
fn a_late_close_signal_does_not_close_another_page() {
    let apps = [
        record("A", "1", InstallMode::Library),
        record("B", "1", InstallMode::Library),
    ];
    let mut model = model_with(apps.to_vec());
    model.update(Msg::OpenApp(apps[0].id));
    model.update(Msg::OpenApp(apps[1].id));
    model.update(Msg::DetailClosed(apps[0].id));
    assert_eq!(model.ui.detail, Some(apps[1].id));
}

#[test]
fn language_change_keeps_the_ui_state() {
    let app = record("Krita", "5", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::SetFilter(Filter::Library));
    model.update(Msg::SetQuery("kri".to_owned()));
    model.update(Msg::OpenApp(app.id));
    let (changes, effects) = model.update(Msg::SetLanguage("tr".to_owned()));
    assert_eq!(changes, [Change::Language]);
    assert!(matches!(effects.as_slice(), [Effect::SaveSettings(s)] if s.language == "tr"));
    assert_eq!(model.ui.filter, Filter::Library);
    assert_eq!(model.ui.query, "kri");
    assert_eq!(model.ui.detail, Some(app.id));
}

// --- Sidebar -------------------------------------------------------------------------------------

fn saved_sidebar(effects: &[Effect]) -> Vec<bool> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::SaveSettings(settings) => Some(settings.sidebar_open),
            _ => None,
        })
        .collect()
}

fn recent(name: &str) -> RecentFile {
    RecentFile {
        path: Path::new("/downloads").join(name),
        name: name.to_owned(),
        size: 1,
        modified: std::time::UNIX_EPOCH,
    }
}

#[test]
fn the_docked_sidebar_is_saved_once_per_change() {
    let mut model = model_with(Vec::new());
    assert!(model.sidebar_visible(), "open on fresh installs");
    let (changes, effects) = model.update(Msg::ToggleSidebar);
    assert_eq!(changes, [Change::Sidebar]);
    assert_eq!(saved_sidebar(&effects), [false]);
    assert!(!model.sidebar_visible() && !model.sidebar_docked());

    let (changes, effects) = model.update(Msg::SetSidebarOpen(false));
    assert_eq!((changes.len(), effects.len()), (0, 0));
    let (_, effects) = model.update(Msg::ToggleSidebar);
    assert_eq!(saved_sidebar(&effects), [true]);
}

#[test]
fn the_floating_sidebar_starts_closed_and_is_never_saved() {
    let mut model = model_with(Vec::new());
    model.update(Msg::LayoutChanged(Layout::Medium));
    assert!(!model.sidebar_visible());
    let (changes, effects) = model.update(Msg::ToggleSidebar);
    assert_eq!(changes, [Change::Sidebar]);
    assert_eq!(saved_sidebar(&effects).len(), 0);
    // It covers the content, so the controls there are not hidden.
    assert!(model.sidebar_visible() && !model.sidebar_docked());

    // Still floating, so it stays open; docked, the saved choice counts again.
    model.update(Msg::LayoutChanged(Layout::Narrow));
    assert!(model.sidebar_visible());
    model.settings.sidebar_open = false;
    model.update(Msg::LayoutChanged(Layout::Wide));
    assert!(!model.sidebar_visible());
}

#[test]
fn leaving_the_narrow_layout_restores_the_chosen_view() {
    let mut model = model_with(Vec::new());
    model.update(Msg::LayoutChanged(Layout::Narrow));
    let (changes, _) = model.update(Msg::LayoutChanged(Layout::Medium));
    assert_eq!(changes, [Change::Sidebar, Change::LibraryView]);
    let (changes, _) = model.update(Msg::LayoutChanged(Layout::Medium));
    assert_eq!(changes, []);
}

#[test]
fn the_floating_sidebar_makes_way_for_what_was_chosen_in_it() {
    for choice in [
        || Msg::ShowPage(RootPage::Maintenance),
        || Msg::SetFilter(Filter::All),
        || Msg::FilesOffered(vec!["/downloads/a.AppImage".into()]),
        || Msg::ShowPreferences,
    ] {
        let mut model = model_with(Vec::new());
        model.update(Msg::LayoutChanged(Layout::Medium));
        model.update(Msg::SetSidebarOpen(true));
        model.update(Msg::ToggleAccordion(SidebarSection::System));
        assert!(model.sidebar_visible());
        let (changes, _) = model.update(choice());
        assert!(changes.contains(&Change::Sidebar), "{:?}", choice());
        assert!(!model.sidebar_visible());
    }
    // The docked one covers nothing.
    let mut model = model_with(Vec::new());
    model.update(Msg::ShowPage(RootPage::Maintenance));
    assert!(model.sidebar_visible());
}

#[test]
fn sidebar_and_sections_survive_a_language_change() {
    let mut model = model_with(Vec::new());
    let sections = [
        SidebarSection::Filters,
        SidebarSection::Recent,
        SidebarSection::System,
    ];
    let expanded = |model: &Model| sections.map(|section| model.is_expanded(section));
    assert_eq!(expanded(&model), [true, false, false]);
    model.update(Msg::ToggleAccordion(SidebarSection::Filters));
    model.update(Msg::ToggleAccordion(SidebarSection::System));
    model.update(Msg::ToggleSidebar);
    let (changes, _) = model.update(Msg::SetLanguage("tr".to_owned()));
    assert_eq!(changes, [Change::Language]);
    assert_eq!(expanded(&model), [false, false, true]);
    assert!(!model.sidebar_visible());
}

#[test]
fn recent_downloads_expand_by_themselves_until_the_user_decides() {
    let mut model = model_with(Vec::new());
    let file = recent("a.AppImage");
    model.update(Msg::RecentFound(vec![file.clone()]));
    assert!(model.is_expanded(SidebarSection::Recent));

    // A file that is registered in place is not offered any more.
    let mut app = record("A", "1", InstallMode::RegisterInPlace);
    app.install_path = file.path;
    let (changes, _) = load(&mut model, vec![healthy(app)]);
    assert!(changes.contains(&Change::Recent));
    assert!(!model.is_expanded(SidebarSection::Recent));

    model.update(Msg::ToggleAccordion(SidebarSection::Recent));
    model.update(Msg::ToggleAccordion(SidebarSection::Recent));
    model.update(Msg::RecentFound(vec![recent("b.AppImage")]));
    assert!(!model.is_expanded(SidebarSection::Recent));
}

#[test]
fn choosing_a_filter_leads_back_to_the_library() {
    let app = record("Krita", "5", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::ShowPage(RootPage::Maintenance));
    let (changes, _) = model.update(Msg::SetFilter(Filter::Library));
    assert!(changes.contains(&Change::Route) && changes.contains(&Change::LibraryQuery));
    assert_eq!(model.ui.page, RootPage::Library);
    assert_eq!(model.ui.filter, Filter::Library);

    // Also with the filter that is active already, and from the page of an app.
    model.update(Msg::ShowPage(RootPage::Maintenance));
    model.update(Msg::SetFilter(Filter::Library));
    assert_eq!(model.ui.page, RootPage::Library);
    model.update(Msg::OpenApp(app.id));
    model.update(Msg::SetFilter(Filter::Library));
    assert_eq!(model.ui.detail, None);
}

#[test]
fn escape_closes_the_floating_sidebar_first() {
    let app = record("Krita", "5", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::LayoutChanged(Layout::Narrow));
    model.update(Msg::SetSearchOpen(true));
    model.update(Msg::OpenApp(app.id));
    model.update(Msg::ToggleSidebar);

    assert_eq!(model.update(Msg::Back).0, [Change::Sidebar]);
    assert_eq!(model.ui.detail, Some(app.id));
    model.update(Msg::Back);
    assert!(model.ui.detail.is_none() && model.ui.search_open);
    model.update(Msg::Back);
    assert!(!model.ui.search_open);

    // The docked sidebar is no layer that could be left.
    model.update(Msg::LayoutChanged(Layout::Wide));
    assert_eq!(model.update(Msg::Back).0, []);
    assert!(model.sidebar_visible());
}

#[test]
fn the_maintenance_count_adds_broken_apps_and_leftovers() {
    let app = record("A", "1", InstallMode::Library);
    let missing = AppHealth::MissingFiles {
        missing: vec![app.install_path.clone()],
    };
    let mut model = empty_model();
    load(&mut model, vec![(app, missing)]);
    assert_eq!(maintenance_count(&model), 1);
    let old = leftover("/a", LeftoverKind::MarkedInstallDir, false);
    scan(&mut model, vec![old]);
    assert_eq!(maintenance_count(&model), 2);
}

// --- Install queue -------------------------------------------------------------------------------

#[test]
fn one_file_opens_its_review_and_several_open_the_queue() {
    let mut model = model_with(Vec::new());
    let one = offer(&mut model, &["/d/a.AppImage"]);
    let view = |model: &Model| model.install.as_ref().map(|session| session.view);
    assert_eq!(view(&model), Some(InstallView::Review(one[0])));

    // The same file again is not queued twice, a new one is appended.
    let more = offer(&mut model, &["/d/a.AppImage", "/d/b.AppImage"]);
    assert_eq!(more.len(), 1);
    assert_eq!(view(&model), Some(InstallView::Queue));
    assert_eq!(model.install.as_ref().map(|s| s.items.len()), Some(2));
}

#[test]
fn inspections_are_matched_by_request_and_not_by_arrival() {
    let mut model = model_with(Vec::new());
    let ids = offer(&mut model, &["/d/a.AppImage", "/d/b.AppImage"]);
    inspected(&mut model, ids[1], metadata("Beta", Some("1")));
    model.update(Msg::Inspected(ids[0], Err(reason("broken"))));
    assert_eq!(
        status(&model, ids[0]),
        ItemStatus::Invalid(reason("broken"))
    );
    assert_eq!(item_view(&model, ids[1], |_, item| item.title()), "Beta");

    // A result for a dismissed dialog must not leak into the next one.
    let session = model.install.as_ref().map_or(0, |s| s.id);
    model.update(Msg::InstallClosed(session));
    let next = offer(&mut model, &["/d/c.AppImage"]);
    let (changes, _) = model.update(Msg::Inspected(
        ids[0],
        Ok(Arc::new(metadata("Late", Some("1")))),
    ));
    assert_eq!(changes, []);
    assert_eq!(status(&model, next[0]), ItemStatus::Inspecting);
}

#[test]
fn a_corrupt_file_does_not_stop_the_others() {
    let mut model = model_with(Vec::new());
    let ids = offer(&mut model, &["/d/a", "/d/bad", "/d/c", "/d/d"]);
    inspected(&mut model, ids[0], metadata("Alpha", Some("1")));
    model.update(Msg::Inspected(ids[1], Err(reason("not an ELF file"))));
    inspected(&mut model, ids[2], metadata("Gamma", Some("1")));
    inspected(&mut model, ids[3], metadata("Delta", Some("1")));

    let (_, effects) = model.update(Msg::InstallAll);
    let (first, _) = only_job(&effects);
    assert_eq!(status(&model, ids[0]), ItemStatus::Installing);
    assert_eq!(status(&model, ids[2]), ItemStatus::Waiting);

    let failed = JobOutcome::Installed(Err(reason("disk full")));
    let (_, effects) = model.update(Msg::JobDone(first, failed));
    let (second, _) = only_job(&effects);
    assert_eq!(
        status(&model, ids[0]),
        ItemStatus::Failed(reason("disk full"))
    );

    let gamma = record("Gamma", "1", InstallMode::Library);
    let done = JobOutcome::Installed(Ok(install_result(&gamma, "1")));
    let (_, effects) = model.update(Msg::JobDone(second, done));
    let (third, _) = only_job(&effects);
    let delta = record("Delta", "1", InstallMode::Library);
    let done = JobOutcome::Installed(Ok(install_result(&delta, "1")));
    let (changes, _) = model.update(Msg::JobDone(third, done));
    assert!(
        changes
            .iter()
            .any(|change| matches!(change, Change::Announce(_)))
    );
    // The result stays on screen, and both apps are in the library.
    let session = model.install.as_ref();
    assert_eq!(session.map(|s| s.view), Some(InstallView::Progress));
    assert_eq!(model.apps.len(), 2);
}

#[test]
fn remaining_files_can_be_skipped() {
    let mut model = model_with(Vec::new());
    let ids = offer(&mut model, &["/d/a", "/d/b"]);
    inspected(&mut model, ids[0], metadata("Alpha", Some("1")));
    inspected(&mut model, ids[1], metadata("Beta", Some("1")));
    let (_, effects) = model.update(Msg::InstallAll);
    let (job, _) = only_job(&effects);
    model.update(Msg::SkipRemaining);
    assert_eq!(status(&model, ids[1]), ItemStatus::Skipped);
    let alpha = record("Alpha", "1", InstallMode::Library);
    let done = JobOutcome::Installed(Ok(install_result(&alpha, "1")));
    let (_, effects) = model.update(Msg::JobDone(job, done));
    assert!(started_jobs(&effects).is_empty(), "{effects:?}");
    assert!(model.jobs.is_idle());
}

#[test]
fn installation_continues_in_the_background() {
    let mut model = model_with(Vec::new());
    let ids = offer(&mut model, &["/d/a"]);
    inspected(&mut model, ids[0], metadata("Alpha", Some("1")));
    let (_, effects) = model.update(Msg::InstallItem(ids[0]));
    let (job, _) = only_job(&effects);
    let session = model.install.as_ref().map_or(0, |s| s.id);
    model.update(Msg::InstallClosed(session));
    assert!(model.install.as_ref().is_some_and(|s| !s.visible));

    // Files dropped meanwhile reopen the same session.
    let more = offer(&mut model, &["/d/b"]);
    assert!(
        model
            .install
            .as_ref()
            .is_some_and(|s| s.visible && s.id == session)
    );
    model.update(Msg::RemoveItem(more[0]));
    model.update(Msg::InstallClosed(session));

    let failed = JobOutcome::Installed(Err(reason("disk full")));
    let (changes, _) = model.update(Msg::JobDone(job, failed));
    assert!(model.install.is_none());
    assert!(matches!(
        toasts(&changes).as_slice(),
        [(_, Some(ToastAction::Details { body, .. }))] if body.contains("disk full")
    ));
}

#[test]
fn files_added_during_a_run_are_offered_afterwards() {
    let mut model = model_with(Vec::new());
    let ids = offer(&mut model, &["/d/a"]);
    inspected(&mut model, ids[0], metadata("Alpha", Some("1")));
    let (_, effects) = model.update(Msg::InstallItem(ids[0]));
    let (job, _) = only_job(&effects);
    let more = offer(&mut model, &["/d/b"]);
    inspected(&mut model, more[0], metadata("Beta", Some("1")));
    assert_eq!(
        model.install.as_ref().map(|s| s.view),
        Some(InstallView::Progress)
    );
    let alpha = record("Alpha", "1", InstallMode::Library);
    model.update(Msg::JobDone(
        job,
        JobOutcome::Installed(Ok(install_result(&alpha, "1"))),
    ));
    assert_eq!(
        model.install.as_ref().map(|s| s.view),
        Some(InstallView::Queue)
    );
    assert_eq!(status(&model, more[0]), ItemStatus::Ready);
}

#[test]
fn upgrades_are_classified_by_checksum_then_version() {
    let app = record("Krita", "5.2.0", InstallMode::Library);
    let kind = |version: Option<&str>| {
        super::install::upgrade_kind(Some(&app), &metadata("Krita", version))
    };
    assert_eq!(kind(Some("5.3.0")), UpgradeKind::Newer);
    assert_eq!(kind(Some("5.2.0")), UpgradeKind::Identical);
    assert_eq!(kind(Some("5.1.9")), UpgradeKind::Older);
    assert_eq!(kind(None), UpgradeKind::Unknown);
    let mut same_number = metadata("Krita", Some("5.2.0"));
    same_number.sha256 = "different".to_owned();
    assert_eq!(
        super::install::upgrade_kind(Some(&app), &same_number),
        UpgradeKind::SameVersion
    );
    assert_eq!(
        super::install::upgrade_kind(None, &same_number),
        UpgradeKind::New
    );
}

#[test]
fn upgrades_default_to_the_current_mode_of_the_app() {
    let app = record("Krita", "5", InstallMode::ExtractUser);
    let mut model = model_with(vec![app]);
    model.settings.default_install_mode = DefaultInstallMode::RegisterInPlace;
    let ids = offer(&mut model, &["/d/k", "/d/o"]);
    inspected(&mut model, ids[0], metadata("Krita", Some("6")));
    inspected(&mut model, ids[1], metadata("Other", Some("1")));
    let mode = |model: &Model, id| item_view(model, id, Model::item_mode);
    assert_eq!(mode(&model, ids[0]), InstallMode::ExtractUser);
    assert_eq!(mode(&model, ids[1]), InstallMode::RegisterInPlace);
    model.update(Msg::SetItemMode(ids[0], InstallMode::Library));
    assert_eq!(mode(&model, ids[0]), InstallMode::Library);
}

#[test]
fn unavailable_modes_are_blocked_and_replaced_by_the_library() {
    let type1 = AppImageFormat::Type1Iso9660;
    let type2 = AppImageFormat::Type2ElfSquashFs;
    for choice in [
        ModeChoice::ExtractUser,
        ModeChoice::ExtractSystem,
        ModeChoice::Custom,
    ] {
        assert_eq!(choice.blocked(type1, true), Some(ModeBlock::Type1));
    }
    assert_eq!(ModeChoice::Library.blocked(type1, false), None);
    assert_eq!(ModeChoice::InPlace.blocked(type1, false), None);
    assert_eq!(
        ModeChoice::ExtractSystem.blocked(type2, false),
        Some(ModeBlock::NoPkexec)
    );

    let mut model = model_with(Vec::new());
    model.settings.default_install_mode = DefaultInstallMode::ExtractUser;
    let ids = offer(&mut model, &["/d/old"]);
    let legacy = AppImageMetadata {
        format: type1,
        ..metadata("Legacy", Some("1"))
    };
    inspected(&mut model, ids[0], legacy);
    assert_eq!(
        item_view(&model, ids[0], Model::item_mode),
        InstallMode::Library
    );
    model.update(Msg::SetItemMode(ids[0], InstallMode::ExtractUser));
    assert_eq!(
        item_view(&model, ids[0], Model::item_mode),
        InstallMode::Library
    );
}

#[test]
fn a_different_app_is_not_installed_as_an_upgrade() {
    let app = record("Obsidian", "1", InstallMode::ExtractUser);
    let mut model = model_with(vec![app.clone()]);
    let choose = |model: &mut Model| {
        let path = PathBuf::from("/d/krita.AppImage");
        let (_, effects) = model.update(Msg::UpgradeFileChosen(app.id, path));
        let id = inspections(&effects)[0];
        inspected(model, id, metadata("Krita", Some("5")));
        id
    };
    let id = choose(&mut model);
    assert!(item_view(&model, id, |m, item| m
        .mismatched_target(item)
        .is_some()));
    let (_, effects) = model.update(Msg::InstallItem(id));
    assert!(started_jobs(&effects).is_empty(), "{effects:?}");

    // Installing it on its own must not touch the app it was picked for.
    model.update(Msg::DropTarget(id));
    let (_, effects) = model.update(Msg::InstallItem(id));
    let (job, kind) = only_job(&effects);
    assert!(matches!(
        kind,
        JobKind::Install { options, .. }
            if options.target_app_id.is_none() && options.mode == InstallMode::Library
    ));
    model.update(Msg::JobDone(job, JobOutcome::Installed(Err(reason("")))));

    // A renamed app can be confirmed explicitly.
    let id = choose(&mut model);
    model.update(Msg::ForceTarget(id));
    let (_, effects) = model.update(Msg::InstallItem(id));
    assert!(matches!(
        only_job(&effects).1,
        JobKind::Install { options, .. }
            if options.target_app_id == Some(app.id)
                && options.force_target
                && options.mode == InstallMode::ExtractUser
    ));
}

#[test]
fn the_original_is_offered_for_removal_only_when_it_is_a_copy() {
    for (mode, expected) in [
        (InstallMode::Library, Original::Removable),
        (InstallMode::RegisterInPlace, Original::InUse),
    ] {
        let mut model = model_with(Vec::new());
        let ids = offer(&mut model, &["/d/a.AppImage"]);
        inspected(&mut model, ids[0], metadata("Alpha", Some("1")));
        model.update(Msg::SetItemMode(ids[0], mode.clone()));
        let (_, effects) = model.update(Msg::InstallItem(ids[0]));
        let app = record("Alpha", "1", mode);
        let done = JobOutcome::Installed(Ok(install_result(&app, "1")));
        model.update(Msg::JobDone(only_job(&effects).0, done));
        let ItemStatus::Installed(item) = status(&model, ids[0]) else {
            panic!("must be installed");
        };
        assert_eq!(item.original, expected);
        let (_, effects) = model.update(Msg::TrashOriginal(ids[0]));
        let trashes = effects.iter().any(|e| matches!(e, Effect::Trash(..)));
        assert_eq!(trashes, expected == Original::Removable);
    }
}

#[test]
fn stages_follow_the_install_mode() {
    use ProgressStage::{Authorize, Copy, Extract, Inspect, Integrate, Save};
    let system = InstallMode::ExtractSystem;
    assert_eq!(
        stages_for(&InstallMode::Library, None),
        [Inspect, Copy, Integrate, Save]
    );
    assert_eq!(
        stages_for(&system, None),
        [Inspect, Extract, Authorize, Save]
    );
    assert_eq!(
        stages_for(&system, Some(&system)),
        [Inspect, Extract, Authorize, Save]
    );
    assert_eq!(
        stages_for(&InstallMode::ExtractUser, Some(&system)),
        [Inspect, Extract, Integrate, Authorize, Save]
    );
}

// --- Jobs and updates ----------------------------------------------------------------------------

#[test]
fn update_all_runs_one_by_one_and_reports_once() {
    let apps = [
        record("A", "1", InstallMode::Library),
        record("B", "1", InstallMode::Library),
        record("C", "1", InstallMode::Library),
    ];
    let mut model = model_with(apps.to_vec());
    offer_update(&mut model, &apps[0]);
    offer_update(&mut model, &apps[1]);

    let (_, effects) = model.update(Msg::UpdateAll);
    let (first, _) = only_job(&effects);
    assert_eq!(model.jobs.busy(apps[1].id), Some(Busy::Queued));
    assert_eq!(model.jobs.busy(apps[2].id), None);
    // Pressing the button again must not queue anything twice.
    let (_, effects) = model.update(Msg::UpdateAll);
    assert!(effects.is_empty(), "{effects:?}");

    let failed = JobOutcome::Installed(Err(reason("no network")));
    let (changes, effects) = model.update(Msg::JobDone(first, failed));
    assert_eq!(toasts(&changes), []);
    let (second, _) = only_job(&effects);
    let done = JobOutcome::Installed(Ok(install_result(&apps[1], "9.0")));
    let (changes, _) = model.update(Msg::JobDone(second, done));
    assert!(matches!(
        toasts(&changes).as_slice(),
        [(_, Some(ToastAction::Details { body, .. }))]
            if body.contains("B 9.0") && body.contains("A: no network")
    ));
    assert!(model.batch.is_none());
    // The failed app keeps its update, so it can be retried.
    assert_eq!(filter_counts(&app_vms(&model))[1], 1);
}

#[test]
fn check_results_for_a_replaced_version_are_dropped() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    let (_, effects) = model.update(Msg::CheckUpdate(app.id));
    assert!(matches!(effects.as_slice(), [Effect::CheckUpdates(_)]));
    let upgraded = AppRecord {
        updated_at: Utc::now(),
        ..app.clone()
    };
    load(&mut model, vec![healthy(upgraded)]);
    offer_update(&mut model, &app);
    assert_eq!(
        model.app(app.id).map(|a| &a.update),
        Some(&UpdateState::Unknown)
    );
}

#[test]
fn manual_checks_report_and_silent_ones_do_not() {
    let app = record("A", "1", InstallMode::Library);
    for silent in [true, false] {
        let mut model = model_with(vec![app.clone()]);
        model.update(Msg::CheckAllUpdates { silent });
        let (changes, _) = model.update(Msg::UpdateChecked(
            UpdateStamp::of(&app),
            Err(reason("rate limit")),
        ));
        assert_eq!(toasts(&changes).is_empty(), silent);
        assert!(model.check.is_none());
    }
    // Asking while a silent check runs turns it into a reported one.
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::CheckAllUpdates { silent: true });
    let (_, effects) = model.update(Msg::CheckAllUpdates { silent: false });
    assert!(effects.is_empty(), "{effects:?}");
    let result = Ok(UpdateStatus::UpToDate);
    let (changes, _) = model.update(Msg::UpdateChecked(UpdateStamp::of(&app), result));
    assert_eq!(toasts(&changes).len(), 1);
}

#[test]
fn only_https_release_pages_are_opened() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, &app);
    let (changes, _) = model.update(Msg::OpenReleasePage(app.id));
    assert!(matches!(changes.as_slice(), [Change::OpenUri(_)]));

    let mut evil = candidate(&app, "9");
    evil.release_url = Some("file:///etc/passwd".to_owned());
    let status = UpdateStatus::Available(evil);
    model.update(Msg::UpdateChecked(UpdateStamp::of(&app), Ok(status)));
    let (changes, _) = model.update(Msg::OpenReleasePage(app.id));
    assert_eq!(changes, []);
}

#[test]
fn repair_uses_the_own_file_or_asks_for_one() {
    let library = record("Lib", "1", InstallMode::Library);
    let extracted = record("Ext", "1", InstallMode::ExtractUser);
    let gone = record("Gone", "1", InstallMode::Library);
    let broken = |app: &AppRecord, missing: &PathBuf| {
        let missing = vec![missing.clone()];
        (app.clone(), AppHealth::MissingFiles { missing })
    };
    let entry = library.desktop_file.clone().unwrap_or_default();
    let mut model = empty_model();
    load(
        &mut model,
        vec![
            broken(&library, &entry),
            broken(&extracted, &entry),
            broken(&gone, &gone.install_path),
        ],
    );
    let (_, effects) = model.update(Msg::Repair(library.id));
    assert!(matches!(only_job(&effects).1, JobKind::Repair(_)));
    for app in [&extracted, &gone] {
        let (changes, effects) = model.update(Msg::Repair(app.id));
        assert!(started_jobs(&effects).is_empty(), "{effects:?}");
        assert_eq!(changes, [Change::PickFiles(PickFiles::Upgrade(app.id))]);
    }
}

#[test]
fn closing_asks_only_while_jobs_are_running() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    let (changes, _) = model.update(Msg::CloseRequested);
    assert_eq!(changes, [Change::CloseWindow]);

    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, &app);
    model.update(Msg::ApplyUpdate(app.id));
    let (changes, _) = model.update(Msg::CloseRequested);
    assert_eq!(
        changes,
        [Change::ConfirmClose {
            jobs: 1,
            edits: UnsavedEdits::None,
        }]
    );
    let (changes, _) = model.update(Msg::CloseConfirmed);
    assert_eq!(changes, [Change::CloseWindow]);
}

#[test]
fn closing_waits_for_unsaved_edits() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::OpenApp(app.id));
    model.update(Msg::EditProfile(
        app.id,
        ProfileEdit::Args("--x".to_owned()),
    ));
    let (changes, effects) = model.update(Msg::CloseRequested);
    assert!(!changes.contains(&Change::CloseWindow));
    let Some((rev, profile, _)) = saved_profile(&effects) else {
        panic!("the edit must be saved");
    };
    let mut saved = app;
    saved.launch_profile = profile;
    let (changes, _) = model.update(Msg::ProfileSaved {
        app: saved.id,
        rev,
        result: Ok(Box::new(saved)),
    });
    assert!(changes.contains(&Change::CloseWindow));
}

// --- Launch profile ------------------------------------------------------------------------------

#[test]
fn quoted_arguments_survive_a_round_trip() {
    let mut app = record("A", "1", InstallMode::Library);
    app.launch_profile.extra_args = vec!["--title=a b".to_owned(), "-x".to_owned()];
    let mut draft = ProfileDraft::new(&app);
    assert_eq!(draft.build_profile(&app.launch_profile), app.launch_profile);
    draft.apply(
        ProfileEdit::Args(r#"--title="a b" -y"#.to_owned()),
        &LaunchProfile::default(),
    );
    let args = draft.build_profile(&app.launch_profile).extra_args;
    assert_eq!(args, ["--title=a b", "-y"]);
    // While a quote is open, the last valid arguments stay in effect.
    draft.apply(
        ProfileEdit::Args(r#"--title="a"#.to_owned()),
        &LaunchProfile::default(),
    );
    assert!(draft.args_error());
    let args = draft.build_profile(&app.launch_profile).extra_args;
    assert_eq!(args, app.launch_profile.extra_args);
}

#[test]
fn invalid_environment_rows_are_reported_and_not_saved() {
    let app = record("A", "1", InstallMode::Library);
    let mut draft = ProfileDraft::new(&app);
    for (key, value) in [
        ("GOOD", "1"),
        ("2BAD", "x"),
        ("", "x"),
        ("GOOD", "2"),
        ("", ""),
    ] {
        draft.apply(
            ProfileEdit::EnvAdd { after: None },
            &LaunchProfile::default(),
        );
        let id = draft.values.env.last().map_or(0, |row| row.id);
        draft.apply(
            ProfileEdit::EnvKey(id, key.to_owned()),
            &LaunchProfile::default(),
        );
        draft.apply(
            ProfileEdit::EnvValue(id, value.to_owned()),
            &LaunchProfile::default(),
        );
    }
    assert_eq!(
        draft.env_issues(),
        [
            None,
            Some(EnvIssue::InvalidName),
            Some(EnvIssue::MissingName),
            Some(EnvIssue::Duplicate),
            None,
        ]
    );
    let env = draft.build_profile(&app.launch_profile).env_vars;
    assert_eq!(
        env.into_iter().collect::<Vec<_>>(),
        [("GOOD".to_owned(), "1".to_owned())]
    );
    assert_eq!(
        draft.values.env.len(),
        5,
        "invalid rows must stay on screen"
    );
}

#[test]
fn pasted_assignments_are_split_into_rows() {
    let app = record("A", "1", InstallMode::Library);
    let mut draft = ProfileDraft::new(&app);
    draft.apply(
        ProfileEdit::EnvAdd { after: None },
        &LaunchProfile::default(),
    );
    let id = draft.values.env[0].id;
    let pasted = "export A=1\n# note\n\nB=\"x y\"\nC=a=b\n";
    draft.apply(
        ProfileEdit::EnvKey(id, pasted.to_owned()),
        &LaunchProfile::default(),
    );
    let rows: Vec<_> = draft
        .values
        .env
        .iter()
        .map(|row| (row.key.as_str(), row.value.as_str()))
        .collect();
    assert_eq!(rows, [("A", "1"), ("B", "x y"), ("C", "a=b")]);

    // Typing `=` after a name jumps to the value and keeps what is already there.
    draft.apply(
        ProfileEdit::EnvKey(id, "A2=".to_owned()),
        &LaunchProfile::default(),
    );
    assert_eq!(draft.values.env[0].key, "A2");
    assert_eq!(draft.values.env[0].value, "1");
}

#[test]
fn only_the_latest_edit_is_saved_and_unchanged_profiles_are_not() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::OpenApp(app.id));
    let edit = |model: &mut Model, text: &str| {
        let edit = ProfileEdit::Args(text.to_owned());
        let (_, effects) = model.update(Msg::EditProfile(app.id, edit));
        match effects.as_slice() {
            [Effect::DebounceProfile(_, rev)] => *rev,
            other => panic!("expected one debounce, got {other:?}"),
        }
    };
    let first = edit(&mut model, "-a");
    let second = edit(&mut model, "-ab");
    let (_, stale) = model.update(Msg::FlushProfile(app.id, first));
    assert!(stale.is_empty(), "{stale:?}");
    let (_, effects) = model.update(Msg::FlushProfile(app.id, second));
    let saved = saved_profile(&effects).map(|(_, profile, _)| profile.extra_args);
    assert_eq!(saved, Some(vec!["-ab".to_owned()]));

    // An edit made during the write is written right after it.
    let third = edit(&mut model, "-abc");
    let (_, pending) = model.update(Msg::FlushProfile(app.id, third));
    assert!(pending.is_empty(), "{pending:?}");
    let mut record = app.clone();
    record.launch_profile.extra_args = vec!["-ab".to_owned()];
    let (_, effects) = model.update(Msg::ProfileSaved {
        app: app.id,
        rev: second,
        result: Ok(Box::new(record.clone())),
    });
    assert_eq!(saved_profile(&effects).map(|(rev, ..)| rev), Some(third));

    record.launch_profile.extra_args = vec!["-abc".to_owned()];
    model.update(Msg::ProfileSaved {
        app: app.id,
        rev: third,
        result: Ok(Box::new(record)),
    });
    let fourth = edit(&mut model, "-abc ");
    let (_, effects) = model.update(Msg::FlushProfile(app.id, fourth));
    assert!(effects.is_empty(), "a trailing space changes nothing");
}

#[test]
fn leaving_the_page_saves_at_once_and_keeps_invalid_drafts() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::OpenApp(app.id));
    let network = ProfileEdit::Sandbox(SandboxSwitch::Network, false);
    model.update(Msg::EditProfile(app.id, network));
    let (_, effects) = model.update(Msg::DetailClosed(app.id));
    let Some((rev, profile, _)) = saved_profile(&effects) else {
        panic!("leaving must save");
    };
    assert!(!profile.sandbox.allow_network);
    let mut saved = app.clone();
    saved.launch_profile = profile;
    model.update(Msg::ProfileSaved {
        app: app.id,
        rev,
        result: Ok(Box::new(saved)),
    });
    assert!(model.drafts.is_empty(), "expected no drafts");

    model.update(Msg::OpenApp(app.id));
    let args = ProfileEdit::Args("'open".to_owned());
    model.update(Msg::EditProfile(app.id, args));
    let (_, effects) = model.update(Msg::DetailClosed(app.id));
    assert!(saved_profile(&effects).is_none());
    model.update(Msg::OpenApp(app.id));
    let text = model
        .drafts
        .get(&app.id)
        .map(|draft| draft.values.args.clone());
    assert_eq!(text.as_deref(), Some("'open"));
}

#[test]
fn edits_during_an_update_are_saved_after_it() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, &app);
    let (_, effects) = model.update(Msg::ApplyUpdate(app.id));
    let (job, _) = only_job(&effects);
    model.update(Msg::OpenApp(app.id));
    let edit = ProfileEdit::Args("-x".to_owned());
    model.update(Msg::EditProfile(app.id, edit));
    let (_, effects) = model.update(Msg::FlushProfile(app.id, 1));
    assert!(
        saved_profile(&effects).is_none(),
        "the update would overwrite it"
    );
    let done = JobOutcome::Installed(Ok(install_result(&app, "9.0")));
    let (_, effects) = model.update(Msg::JobDone(job, done));
    assert!(saved_profile(&effects).is_some());
}

#[test]
fn launching_uses_edits_that_are_not_saved_yet() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::OpenApp(app.id));
    let sandbox = ProfileEdit::Sandbox(SandboxSwitch::Enabled, true);
    model.update(Msg::EditProfile(app.id, sandbox));
    let (_, effects) = model.update(Msg::Launch(app.id));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Launch(record)] if record.launch_profile.sandbox.enabled
    ));
}

#[test]
fn removals_and_resets_can_be_undone() {
    let mut app = record("A", "1", InstallMode::Library);
    let env = &mut app.launch_profile.env_vars;
    env.insert("A".to_owned(), "1".to_owned());
    env.insert("B".to_owned(), "2".to_owned());
    app.launch_profile.sandbox.extra_rw_paths = vec!["/a".into(), "/b".into()];
    app.launch_profile.sandbox.enabled = true;
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::OpenApp(app.id));

    let undo = |model: &mut Model, edit| {
        let (changes, _) = model.update(Msg::EditProfile(app.id, edit));
        match toasts(&changes).as_slice() {
            [(_, Some(ToastAction::Undo(_, undo)))] => undo.clone(),
            other => panic!("expected an undo toast, got {other:?}"),
        }
    };
    let row = model.drafts[&app.id].values.env[0].id;
    let row_undo = undo(&mut model, ProfileEdit::EnvRemove(row));
    let folder_undo = undo(&mut model, ProfileEdit::RemoveFolder("/a".into()));
    let reset_undo = undo(&mut model, ProfileEdit::Reset);
    assert!(matches!(reset_undo, UndoEdit::All(_)));
    let built = |model: &Model| model.effective_record(app.id).map(|r| r.launch_profile);
    assert_eq!(built(&model), Some(LaunchProfile::default()));
    for undo in [reset_undo, folder_undo, row_undo] {
        model.update(Msg::UndoEdit(app.id, undo));
    }
    assert_eq!(built(&model), Some(app.launch_profile.clone()));
}

#[test]
fn an_invalid_repository_keeps_the_saved_one() {
    let mut app = record("A", "1", InstallMode::Library);
    app.custom_update_repo = Some("owner/repo".to_owned());
    let mut draft = ProfileDraft::new(&app);
    draft.apply(
        ProfileEdit::Repo("not a repo".to_owned()),
        &LaunchProfile::default(),
    );
    assert!(draft.repo_error());
    assert_eq!(
        draft.build_repo(Some("owner/repo")).as_deref(),
        Some("owner/repo")
    );
    draft.apply(
        ProfileEdit::Repo("  ".to_owned()),
        &LaunchProfile::default(),
    );
    assert!(!draft.repo_error());
    assert_eq!(draft.build_repo(Some("owner/repo")), None);
}

// --- Uninstall and maintenance -------------------------------------------------------------------

fn leftover(path: &str, kind: LeftoverKind, system: bool) -> LeftoverItem {
    LeftoverItem {
        path: PathBuf::from(path),
        label: path.to_owned(),
        kind,
        requires_root: system,
        size_bytes: 1,
        may_belong_to_other_user: system,
    }
}

#[test]
fn uninstall_removes_only_the_ticked_data() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::RequestUninstall(app.id));
    let data = |path| leftover(path, LeftoverKind::UserConfigData, false);
    let found = vec![data("/c/a"), data("/d/a")];
    model.update(Msg::UserDataFound(app.id, found));
    assert!(
        model
            .uninstall
            .as_ref()
            .is_some_and(|p| p.selected.is_empty())
    );
    model.update(Msg::TogglePurge("/d/a".into(), true));
    // A path that was never listed cannot be smuggled in.
    model.update(Msg::TogglePurge("/home".into(), true));
    let (_, effects) = model.update(Msg::UninstallConfirmed);
    let (job, kind) = only_job(&effects);
    let JobKind::Uninstall { purge, .. } = kind else {
        panic!("expected an uninstall job");
    };
    assert_eq!(purge, [data("/d/a")]);

    model.update(Msg::OpenApp(app.id));
    let report = RemovalReport {
        removed: 1,
        requested: 1,
        error: None,
    };
    let (changes, _) = model.update(Msg::JobDone(job, JobOutcome::Uninstalled(Ok(report))));
    assert!(changes.contains(&Change::Route));
    assert!(model.apps.is_empty() && model.ui.detail.is_none());
}

#[test]
fn uninstalling_does_not_wait_for_a_download() {
    let apps = [
        record("A", "1", InstallMode::Library),
        record("B", "1", InstallMode::Library),
    ];
    let mut model = model_with(apps.to_vec());
    offer_update(&mut model, &apps[0]);
    model.update(Msg::ApplyUpdate(apps[0].id));
    model.update(Msg::RequestUninstall(apps[1].id));
    let (_, effects) = model.update(Msg::UninstallConfirmed);
    assert!(matches!(only_job(&effects).1, JobKind::Uninstall { .. }));
    // The app that is being updated is locked.
    let (changes, effects) = model.update(Msg::RequestUninstall(apps[0].id));
    assert!(changes.is_empty() && effects.is_empty());
}

fn scan(model: &mut Model, items: Vec<LeftoverItem>) {
    let (_, effects) = model.update(Msg::Rescan);
    let [Effect::Scan(seq)] = effects.as_slice() else {
        panic!("expected a scan, got {effects:?}");
    };
    model.update(Msg::Scanned(*seq, Ok(items)));
}

#[test]
fn only_certain_leftovers_are_preselected() {
    let items = vec![
        leftover("/apps/old", LeftoverKind::MarkedInstallDir, false),
        leftover("/apps/unknown", LeftoverKind::UnmarkedInstallDir, false),
        leftover("/lib/x.AppImage", LeftoverKind::UntrackedLibraryFile, false),
        leftover("/opt/old", LeftoverKind::MarkedInstallDir, true),
        leftover("/a/foo.desktop", LeftoverKind::OrphanDesktopFile, false),
    ];
    let mut model = model_with(Vec::new());
    model.update(Msg::ShowPage(RootPage::Maintenance));
    scan(&mut model, items.clone());
    let selected = |model: &Model| {
        let items = model.maintenance.selected();
        items.into_iter().map(|item| item.label).collect::<Vec<_>>()
    };
    assert_eq!(selected(&model), ["/apps/old", "/a/foo.desktop"]);

    // A rescan keeps the user's decisions.
    model.update(Msg::ToggleLeftover("/apps/old".into(), false));
    model.update(Msg::ToggleLeftover("/opt/old".into(), true));
    scan(&mut model, items);
    assert_eq!(selected(&model), ["/opt/old", "/a/foo.desktop"]);
}

#[test]
fn cleanup_removes_exactly_what_was_confirmed() {
    let marked = |path| leftover(path, LeftoverKind::MarkedInstallDir, false);
    let mut model = model_with(Vec::new());
    model.update(Msg::ShowPage(RootPage::Maintenance));
    scan(&mut model, vec![marked("/a"), marked("/b"), marked("/c")]);
    let (changes, _) = model.update(Msg::RequestCleanup);
    assert!(matches!(changes.as_slice(), [Change::ConfirmCleanup(items)] if items.len() == 3));
    let confirmed = vec!["/a".into(), "/b".into(), "/etc".into()];
    let (_, effects) = model.update(Msg::CleanupConfirmed(confirmed));
    let (job, kind) = only_job(&effects);
    assert!(matches!(kind, JobKind::Cleanup(items) if items.len() == 2));

    let report = RemovalReport {
        removed: 1,
        requested: 2,
        error: Some("/b".to_owned()),
    };
    let (changes, effects) = model.update(Msg::JobDone(job, JobOutcome::Cleaned(report)));
    assert!(matches!(
        toasts(&changes).as_slice(),
        [(text, Some(ToastAction::Details { .. }))] if text.contains('1') && text.contains('2')
    ));
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Scan(_)))
    );
}

#[test]
fn nothing_is_scanned_or_cleaned_while_an_installation_runs() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::ShowPage(RootPage::Maintenance));
    let old = leftover("/a", LeftoverKind::MarkedInstallDir, false);
    scan(&mut model, vec![old.clone()]);
    offer_update(&mut model, &app);

    // The scan started before the job, so its result may contain half-installed files.
    let (_, effects) = model.update(Msg::Rescan);
    let [Effect::Scan(seq)] = effects.as_slice() else {
        panic!("expected a scan");
    };
    let (_, effects) = model.update(Msg::ApplyUpdate(app.id));
    let (job, _) = only_job(&effects);
    let fresh = leftover("/new", LeftoverKind::MarkedInstallDir, false);
    model.update(Msg::Scanned(*seq, Ok(vec![fresh])));
    assert_eq!(model.maintenance.items, [old]);
    let (_, effects) = model.update(Msg::Rescan);
    assert!(effects.is_empty(), "{effects:?}");
    assert_eq!(model.update(Msg::RequestCleanup).0, []);

    let done = JobOutcome::Installed(Ok(install_result(&app, "9.0")));
    let (_, effects) = model.update(Msg::JobDone(job, done));
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Scan(_)))
    );
    assert_eq!(model.maintenance.scan, ScanState::Scanning);
}

#[test]
fn progress_is_tracked_per_app() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, &app);
    let (_, effects) = model.update(Msg::ApplyUpdate(app.id));
    let (job, _) = only_job(&effects);
    let event = ProgressEvent {
        stage: ProgressStage::Copy,
        fraction: 1.7,
        message: String::new(),
    };
    model.update(Msg::JobProgress(job, event));
    assert!(matches!(
        model.jobs.busy(app.id),
        Some(Busy::Running(Some(p))) if p.stage == ProgressStage::Copy && p.fraction <= 1.0
    ));
}

// --- Formatting ----------------------------------------------------------------------------------

#[test]
fn storage_columns_fill_the_bar_and_show_small_segments() {
    let usage = |library, extracted, system| StorageUsage {
        library,
        extracted,
        system,
    };
    assert_eq!(usage(0, 0, 0).to_columns(100), [0, 0, 0]);
    assert_eq!(usage(50, 25, 25).to_columns(100), [50, 25, 25]);
    assert_eq!(usage(1_000_000, 1, 0).to_columns(100), [99, 1, 0]);
    let thirds = usage(1, 1, 1).to_columns(100);
    assert_eq!(thirds.iter().sum::<i32>(), 100);
}

#[test]
fn registered_files_do_not_count_as_our_storage() {
    let entry = |mode, size| {
        let mut entry = AppEntry::new(record("A", "1", mode), AppHealth::Ok);
        entry.disk_usage = Some(size);
        entry
    };
    let usage = StorageUsage::of(&[
        entry(InstallMode::Library, 3),
        entry(InstallMode::ExtractUser, 4),
        entry(InstallMode::RegisterInPlace, 100),
    ]);
    assert_eq!((usage.library, usage.extracted, usage.total()), (3, 4, 7));
}

#[test]
fn folders_that_expose_the_home_are_flagged() {
    let home = Path::new("/home/user");
    assert_eq!(folder_issue(home, home), Some(FolderIssue::ExposesHome));
    assert_eq!(
        folder_issue(Path::new("/"), home),
        Some(FolderIssue::ExposesHome)
    );
    assert_eq!(
        folder_issue(Path::new("/home/user/none"), home),
        Some(FolderIssue::Missing)
    );
    assert_eq!(folder_issue(Path::new("/usr"), home), None);
    assert_eq!(display_path(Path::new("/home/user/a"), home), "~/a");
    assert_eq!(display_path(Path::new("/home/user2"), home), "/home/user2");
}

#[test]
fn ages_follow_the_calendar_and_not_the_clock() {
    let now = Local::now();
    let days_ago = |days| std::time::SystemTime::from(now - Duration::days(days));
    let texts: Vec<String> = [0, 1, 2].map(|days| format_age(days_ago(days), now)).into();
    assert_eq!(
        texts.iter().collect::<std::collections::HashSet<_>>().len(),
        3
    );
    // Files from the future, e.g. after a clock change, count as new.
    assert_eq!(format_age(days_ago(-3), now), texts[0]);
}

// --- Translations --------------------------------------------------------------------------------

fn catalog(language: &str) -> std::collections::BTreeMap<String, String> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../aim-core/locales")
        .join(format!("{language}.json"));
    // Every line holds one entry: `  "key": "text",`
    std::fs::read_to_string(file)
        .unwrap_or_else(|e| panic!("{language}.json: {e}"))
        .lines()
        .filter_map(|line| line.trim().trim_end_matches(',').split_once("\": \""))
        .map(|(key, text)| {
            let text = text.trim_end_matches('"');
            (key.trim_matches('"').to_owned(), text.to_owned())
        })
        .collect()
}

fn placeholders(text: &str) -> std::collections::BTreeSet<&str> {
    text.split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
        .collect()
}

/// All string literals in the non-test sources of this crate that look like translation keys.
fn literals(dir: &Path, found: &mut std::collections::BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            literals(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") && !path.ends_with("tests.rs") {
            let source = std::fs::read_to_string(&path).unwrap_or_default();
            found.extend(source.split('"').map(str::to_owned));
        }
    }
}

#[test]
fn translations_use_the_same_placeholders() {
    let (en, tr) = (catalog("en"), catalog("tr"));
    assert!(en.len() > 250, "the catalog was not read correctly");
    for (key, text) in &en {
        assert_eq!(placeholders(text), placeholders(&tr[key]), "{key}");
    }
}

#[test]
fn every_translation_is_used_and_every_used_one_exists() {
    let mut used = std::collections::BTreeSet::new();
    literals(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut used,
    );
    let en = catalog("en");
    for key in en.keys() {
        let base = key.trim_end_matches("_one").trim_end_matches("_other");
        assert!(used.contains(key) || used.contains(base), "unused: {key}");
    }
    // Key prefixes that no other kind of string uses.
    for prefix in [
        "btn_", "toast_", "maint_", "prefs_", "sandbox_", "sidebar_", "status_", "error_",
    ] {
        for key in used.iter().filter(|text| text.starts_with(prefix)) {
            let exists = en.contains_key(key) || en.contains_key(&format!("{key}_other"));
            assert!(exists, "missing: {key}");
        }
    }
}

// --- Command preview -----------------------------------------------------------------------------

#[test]
fn command_preview_shows_the_flags_of_the_app_itself() {
    let mut app = record("A", "1", InstallMode::Library);
    app.exec_args = vec!["--no-sandbox".into()];
    app.exec_env.insert("FOO".into(), "bar".into());
    app.launch_profile.extra_args = vec!["--mine".into()];
    let model = model_with(vec![app.clone()]);
    let preview = command_preview(&model, app.id).unwrap_or_default();
    assert!(preview.contains("FOO=bar "), "{preview}");
    assert!(
        preview.ends_with("a.AppImage --no-sandbox --mine"),
        "{preview}"
    );
}

// --- Failures and cancelled work -----------------------------------------------------------------

fn edit_args(model: &mut Model, app: Uuid, args: &str) -> u64 {
    model.update(Msg::EditProfile(app, ProfileEdit::Args(args.to_owned())));
    model.drafts[&app].rev
}

/// Types `args` on the detail page of `app` and lets writing them fail.
fn fail_to_save(model: &mut Model, app: &AppRecord, args: &str) {
    model.update(Msg::OpenApp(app.id));
    let rev = edit_args(model, app.id, args);
    let (_, effects) = model.update(Msg::FlushProfile(app.id, rev));
    assert!(saved_profile(&effects).is_some());
    let result = Err(reason("disk full"));
    let (changes, _) = model.update(Msg::ProfileSaved {
        app: app.id,
        rev,
        result,
    });
    assert_eq!(toasts(&changes).len(), 1);
}

#[test]
fn edits_that_could_not_be_saved_are_kept() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    fail_to_save(&mut model, &app, "--mine");

    let (changes, _) = load(&mut model, vec![healthy(app.clone())]);
    assert!(!changes.contains(&Change::DetailRebuild));
    assert_eq!(model.drafts[&app.id].values.args, "--mine");

    // Leaving the page tries again, and success makes it an ordinary draft.
    let (_, effects) = model.update(Msg::Back);
    let Some((rev, launch_profile, _)) = saved_profile(&effects) else {
        panic!("not tried again");
    };
    assert!(model.drafts.contains_key(&app.id));
    let saved = AppRecord {
        launch_profile,
        ..app.clone()
    };
    model.update(Msg::ProfileSaved {
        app: app.id,
        rev,
        result: Ok(Box::new(saved)),
    });
    assert!(model.drafts.is_empty(), "expected no drafts");
}

#[test]
fn a_failed_save_does_not_block_closing() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    fail_to_save(&mut model, &app, "--mine");
    let (changes, effects) = model.update(Msg::CloseRequested);
    assert_eq!(changes, [Change::CloseWindow]);
    assert!(effects.is_empty(), "{effects:?}");
}

#[test]
fn a_failed_check_keeps_the_known_update() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, &app);
    model.update(Msg::CheckUpdate(app.id));
    model.update(Msg::UpdateChecked(
        UpdateStamp::of(&app),
        Err(reason("offline")),
    ));
    let entry = &model.apps[0];
    assert!(entry.candidate().is_some());
    assert_eq!(entry.check_error, Some(reason("offline")));
    let status = update_status(entry);
    assert!(status.contains("9.0") && status.contains("offline"));

    // The error survives a reload and goes away with the next check.
    load(&mut model, vec![healthy(app.clone())]);
    assert!(model.apps[0].check_error.is_some());
    model.update(Msg::CheckUpdate(app.id));
    assert_eq!(model.apps[0].check_error, None);
}

#[test]
fn a_failed_first_check_can_be_repeated() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::CheckUpdate(app.id));
    assert_eq!(model.apps[0].update, UpdateState::Checking);
    let failed = Err(reason("offline"));
    model.update(Msg::UpdateChecked(UpdateStamp::of(&app), failed));
    assert_eq!(model.apps[0].update, UpdateState::Unknown);
    assert_eq!(update_status(&model.apps[0]), "offline");
    let (_, effects) = model.update(Msg::CheckUpdate(app.id));
    assert!(matches!(effects.as_slice(), [Effect::CheckUpdates(_)]));
}

#[test]
fn a_waiting_update_can_be_taken_back() {
    let apps = ["A", "B"].map(|name| record(name, "1", InstallMode::Library));
    let mut model = model_with(apps.to_vec());
    for app in &apps {
        offer_update(&mut model, app);
        model.update(Msg::ApplyUpdate(app.id));
    }
    let Some(waiting) = model.jobs.cancellable(apps[1].id) else {
        panic!("a waiting job can always be cancelled");
    };
    let (changes, effects) = model.update(Msg::CancelJob(waiting));
    assert!(effects.is_empty(), "{effects:?}");
    assert!(changes.contains(&Change::DetailStatus));
    assert_eq!(toasts(&changes).len(), 1);
    assert_eq!(model.jobs.busy(apps[1].id), None);
    assert!(model.jobs.busy(apps[0].id).is_some());
    assert!(model.apps[1].candidate().is_some());
}

#[test]
fn only_the_download_of_a_running_update_can_be_stopped() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, &app);
    let (id, _) = only_job(&model.update(Msg::ApplyUpdate(app.id)).1);
    let progress = |model: &mut Model, stage| {
        let event = ProgressEvent {
            stage,
            fraction: 0.5,
            message: String::new(),
        };
        model.update(Msg::JobProgress(id, event));
    };
    assert_eq!(model.jobs.cancellable(app.id), Some(id));
    progress(&mut model, ProgressStage::Copy);
    assert_eq!(model.jobs.cancellable(app.id), None);
    let (_, effects) = model.update(Msg::CancelJob(id));
    assert!(effects.is_empty(), "{effects:?}");

    progress(&mut model, ProgressStage::Download);
    let (_, effects) = model.update(Msg::CancelJob(id));
    assert!(matches!(effects.as_slice(), [Effect::AbortDownload(job)] if *job == id));
    // It stays busy until the download has really ended, and cannot be stopped twice.
    assert!(model.jobs.busy(app.id).is_some());
    let (_, effects) = model.update(Msg::CancelJob(id));
    assert!(effects.is_empty(), "{effects:?}");
    let (changes, _) = model.update(Msg::JobDone(id, JobOutcome::Cancelled));
    assert_eq!(toasts(&changes).len(), 1);
    assert!(model.jobs.is_idle());
    assert!(model.apps[0].candidate().is_some());
}

#[test]
fn update_all_counts_cancelled_updates() {
    let apps = ["A", "B"].map(|name| record(name, "1", InstallMode::Library));
    let mut model = model_with(apps.to_vec());
    for app in &apps {
        offer_update(&mut model, app);
    }
    let (first, _) = only_job(&model.update(Msg::UpdateAll).1);
    let waiting = model.jobs.cancellable(apps[1].id);
    let (changes, _) = model.update(Msg::CancelJob(waiting.unwrap_or(first)));
    assert_eq!(toasts(&changes), []);
    let done = JobOutcome::Installed(Ok(install_result(&apps[0], "9.0")));
    let (changes, _) = model.update(Msg::JobDone(first, done));
    let expected = [tn("summary_updated", 1), tn("summary_cancelled", 1)].join(", ");
    assert_eq!(toasts(&changes), [(expected, None)]);
    assert!(model.batch.is_none());
}

/// Lets the running update of the only app turn out to be called "New".
fn rename_during_update(model: &mut Model, app: &AppRecord) -> Vec<Change> {
    offer_update(model, app);
    let (id, _) = only_job(&model.update(Msg::ApplyUpdate(app.id)).1);
    let update = RenamedUpdate {
        file: "/cache/renamed-1/new.AppImage".into(),
        found: "New".to_owned(),
        reason: reason("mismatch"),
    };
    model
        .update(Msg::JobDone(id, JobOutcome::Renamed(update)))
        .0
}

#[test]
fn a_renamed_update_is_installed_only_after_asking() {
    let app = record("Old", "1", InstallMode::Library);
    let answer = |same_app| Msg::RenameAnswered {
        app: app.id,
        same_app,
    };
    let mut model = model_with(vec![app.clone()]);
    let changes = rename_during_update(&mut model, &app);
    assert_eq!(toasts(&changes), []);
    assert!(changes.contains(&Change::ConfirmRename {
        app: app.id,
        name: "Old".to_owned(),
        found: "New".to_owned(),
    }));
    let (_, effects) = model.update(answer(true));
    let (id, kind) = only_job(&effects);
    assert!(matches!(kind, JobKind::Renamed { file, .. } if file.ends_with("new.AppImage")));
    // An answer counts only once.
    let (_, duplicate) = model.update(answer(true));
    assert!(duplicate.is_empty(), "{duplicate:?}");
    let done = JobOutcome::Installed(Ok(install_result(&app, "9.0")));
    assert_eq!(toasts(&model.update(Msg::JobDone(id, done)).0).len(), 1);

    let mut model = model_with(vec![app.clone()]);
    rename_during_update(&mut model, &app);
    let (_, effects) = model.update(answer(false));
    assert!(matches!(effects.as_slice(), [Effect::DiscardDownload(_)]));
    assert!(model.jobs.is_idle() && model.renamed.is_empty());
}

#[test]
fn a_renamed_update_of_a_removed_app_is_discarded() {
    let app = record("Old", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    rename_during_update(&mut model, &app);
    load(&mut model, Vec::new());
    let (_, effects) = model.update(Msg::RenameAnswered {
        app: app.id,
        same_app: true,
    });
    assert!(matches!(effects.as_slice(), [Effect::DiscardDownload(_)]));
}

// --- Several files of one app --------------------------------------------------------------------

#[test]
fn only_the_newest_of_several_versions_is_installed() {
    let mut model = model_with(Vec::new());
    let ids = offer(&mut model, &["/d/a1", "/d/a3", "/d/a2", "/d/b"]);
    for (id, name, version) in [
        (ids[0], "A", "1"),
        (ids[1], "A", "3"),
        (ids[2], "A", "2"),
        (ids[3], "B", "1"),
    ] {
        inspected(&mut model, id, metadata(name, Some(version)));
    }
    let newer = |model: &Model, id| {
        item_view(model, id, |model, item| {
            model.superseded_by(item).map(|item| item.id)
        })
    };
    assert_eq!(newer(&model, ids[0]), Some(ids[1]));
    assert_eq!(newer(&model, ids[1]), None);
    assert_eq!(newer(&model, ids[3]), None);

    let (_, effects) = model.update(Msg::InstallAll);
    assert!(matches!(
        only_job(&effects).1,
        JobKind::Install { source, .. } if source.ends_with("a3")
    ));
    assert_eq!(model.jobs.count(), 2);
    assert_eq!(status(&model, ids[0]), ItemStatus::Skipped);
    assert_eq!(status(&model, ids[2]), ItemStatus::Skipped);
}

#[test]
fn removing_the_newer_file_brings_the_older_one_back() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app]);
    let ids = offer(&mut model, &["/d/a2", "/d/same", "/d/a3"]);
    inspected(&mut model, ids[0], metadata("A", Some("2")));
    // Without comparable versions the first file wins, so exactly one is installed.
    inspected(&mut model, ids[1], metadata("A", None));
    inspected(&mut model, ids[2], metadata("A", Some("3")));
    model.update(Msg::RemoveItem(ids[2]));
    let (_, effects) = model.update(Msg::InstallAll);
    assert!(matches!(
        only_job(&effects).1,
        JobKind::Install { source, .. } if source.ends_with("a2")
    ));
    assert_eq!(model.jobs.count(), 1);
}

#[test]
fn a_busy_app_explains_why_its_file_cannot_be_installed() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, &app);
    let ids = offer(&mut model, &["/d/a2"]);
    inspected(&mut model, ids[0], metadata("A", Some("2")));
    let block = |model: &Model| item_view(model, ids[0], Model::install_block);
    assert_eq!(block(&model), None);
    let (id, _) = only_job(&model.update(Msg::ApplyUpdate(app.id)).1);
    assert_eq!(block(&model), Some(InstallBlock::Busy("A".to_owned())));
    let text = install_block_text(
        &InstallBlock::Busy("A".to_owned()),
        &metadata("A", Some("2")),
    );
    assert!(text.contains('A') && !text.contains('_'));
    // The open dialog is redrawn when the reason is gone.
    let (changes, _) = model.update(Msg::JobDone(id, JobOutcome::Cancelled));
    assert!(changes.contains(&Change::Install));
    assert_eq!(block(&model), None);
}

#[test]
fn an_app_without_its_program_is_not_launchable() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = empty_model();
    for (path, launchable) in [
        (app.executable_path.clone(), false),
        (app.desktop_file.clone().unwrap_or_default(), true),
    ] {
        let missing = vec![path];
        let health = AppHealth::MissingFiles { missing };
        load(&mut model, vec![(app.clone(), health)]);
        assert_eq!(model.apps[0].is_launchable(), launchable);
        assert_eq!(app_vms(&model)[0].launchable, launchable);
        let (_, effects) = model.update(Msg::Launch(app.id));
        assert_eq!(!effects.is_empty(), launchable);
    }
}

// --- System tools, the watched folder and the import ----------------------------------------------

#[test]
fn system_tools_are_checked_again_and_redrawn_only_when_they_change() {
    let mut model = model_with(Vec::new());
    for msg in [Msg::WindowFocused, Msg::Refresh] {
        let (_, effects) = model.update(msg);
        assert!(effects.iter().any(|e| matches!(e, Effect::Diagnose)));
    }
    let (changes, _) = model.update(Msg::Diagnosed(Box::new(system())));
    assert_eq!(changes, []);
    let mut without = system();
    without.has_bwrap = false;
    let (changes, _) = model.update(Msg::Diagnosed(Box::new(without)));
    assert_eq!(changes, [Change::System]);
    assert!(!model.system.has_bwrap);
}

#[test]
fn new_files_are_announced_unless_they_are_ours() {
    let app = record("A", "1", InstallMode::RegisterInPlace);
    let mut model = model_with(vec![app.clone()]);
    let in_library = model.paths.library_dir.join("b.AppImage");
    for ours in [app.install_path, in_library] {
        let (changes, _) = model.update(Msg::WatchDetected(ours));
        assert_eq!(changes, []);
    }
    let new = PathBuf::from("/watched/new.AppImage");
    let (changes, _) = model.update(Msg::WatchDetected(new.clone()));
    assert!(changes.contains(&Change::NotifyNewFile(new.clone())));
    assert!(matches!(
        toasts(&changes).as_slice(),
        [(_, Some(ToastAction::Install(path)))] if *path == new
    ));
}

#[test]
fn recent_files_include_the_watched_folder_only_while_it_is_watched() {
    let searched = |effects: &[Effect]| {
        effects.iter().find_map(|effect| match effect {
            Effect::DiscoverRecent(dir) => Some(dir.clone()),
            _ => None,
        })
    };
    let mut model = model_with(Vec::new());
    assert_eq!(searched(&model.update(Msg::Refresh).1), Some(None));
    let default = model.paths.default_watch_dir.clone();
    let (_, effects) = model.update(Msg::SetWatchEnabled(true));
    assert_eq!(searched(&effects), Some(Some(default)));
    let other = PathBuf::from("/other");
    let (_, effects) = model.update(Msg::SetWatchFolder(Some(other.clone())));
    assert_eq!(searched(&effects), Some(Some(other)));
    let (_, effects) = model.update(Msg::SetWatchEnabled(false));
    assert_eq!(searched(&effects), Some(None));
}

#[test]
fn the_import_from_v1_is_reported_once() {
    let started = |migration| {
        let mut model = empty_model();
        model.migration = migration;
        let first = toasts(&model.update(Msg::Started).0);
        assert_eq!(toasts(&model.update(Msg::Started).0), []);
        first
    };
    assert_eq!(started(None), []);
    assert_eq!(started(Some(Ok(0))), []);
    assert_eq!(started(Some(Ok(2))), [(tn("toast_migrated", 2), None)]);
    assert!(matches!(
        started(Some(Err(reason("unreadable")))).as_slice(),
        [(_, Some(ToastAction::Details { body, .. }))] if body == "unreadable"
    ));
}

#[test]
fn turkish_texts_call_leftovers_by_one_name() {
    let tr = catalog("tr");
    for key in ["maint_cleanable", "maint_empty", "maint_kind_marked"] {
        let text = tr[key].to_lowercase();
        assert!(text.contains("kalıntı") && !text.contains("artık"), "{key}");
    }
    assert_eq!(tr["detail_sandbox"], "Sandbox");
}

// --- Closing during an operation, and resetting ---------------------------------------------------

/// An app that is being updated while its arguments have been edited.
fn edited_during_update(app: &AppRecord) -> (Model, JobId) {
    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, app);
    let (id, _) = only_job(&model.update(Msg::ApplyUpdate(app.id)).1);
    model.update(Msg::OpenApp(app.id));
    let rev = edit_args(&mut model, app.id, "--mine");
    let (_, effects) = model.update(Msg::FlushProfile(app.id, rev));
    assert!(saved_profile(&effects).is_none(), "waits for the update");
    (model, id)
}

fn close_question(model: &mut Model) -> Option<(usize, UnsavedEdits)> {
    let (changes, _) = model.update(Msg::CloseRequested);
    changes.into_iter().find_map(|change| match change {
        Change::ConfirmClose { jobs, edits } => Some((jobs, edits)),
        _ => None,
    })
}

#[test]
fn closing_during_an_update_saves_the_edits_first() {
    let app = record("A", "1", InstallMode::Library);
    let (mut model, _) = edited_during_update(&app);
    assert_eq!(
        close_question(&mut model),
        Some((1, UnsavedEdits::SavedFirst))
    );
    let (changes, effects) = model.update(Msg::CloseConfirmed);
    assert!(!changes.contains(&Change::CloseWindow));
    assert_eq!(toasts(&changes).len(), 1);
    let Some((rev, launch_profile, _)) = saved_profile(&effects) else {
        panic!("the edit is lost");
    };
    assert_eq!(launch_profile.extra_args, ["--mine"]);
    let saved = AppRecord {
        launch_profile,
        ..app.clone()
    };
    let (changes, _) = model.update(Msg::ProfileSaved {
        app: app.id,
        rev,
        result: Ok(Box::new(saved)),
    });
    assert!(changes.contains(&Change::CloseWindow));
}

#[test]
fn nobody_has_to_wait_forever_to_close() {
    let app = record("A", "1", InstallMode::Library);
    let (mut model, _) = edited_during_update(&app);
    model.update(Msg::CloseConfirmed);
    assert_eq!(close_question(&mut model), Some((1, UnsavedEdits::Lost)));
    let (changes, _) = model.update(Msg::CloseConfirmed);
    assert_eq!(changes, [Change::CloseWindow]);

    // Another process can hold up the edits although nothing is running here.
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::OpenApp(app.id));
    edit_args(&mut model, app.id, "--mine");
    assert_eq!(close_question(&mut model), None);
    assert_eq!(close_question(&mut model), Some((0, UnsavedEdits::Lost)));
}

#[test]
fn a_failed_save_keeps_the_window_open_and_the_queue_going() {
    let app = record("A", "1", InstallMode::Library);
    let other = record("B", "1", InstallMode::Library);
    let (mut model, id) = edited_during_update(&app);
    load(
        &mut model,
        vec![healthy(app.clone()), healthy(other.clone())],
    );
    offer_update(&mut model, &other);
    model.update(Msg::ApplyUpdate(other.id));
    let (_, effects) = model.update(Msg::CloseConfirmed);
    let Some((rev, ..)) = saved_profile(&effects) else {
        panic!("the edit is lost");
    };
    // The next update would only be interrupted.
    let (_, effects) = model.update(Msg::JobDone(id, JobOutcome::Cancelled));
    assert!(started_jobs(&effects).is_empty(), "{effects:?}");

    let (changes, effects) = model.update(Msg::ProfileSaved {
        app: app.id,
        rev,
        result: Err(reason("disk full")),
    });
    assert!(!changes.contains(&Change::CloseWindow));
    assert_eq!(
        only_job(&effects).0,
        model.jobs.running.keys().copied().next().unwrap_or(id)
    );
    assert!(model.jobs.busy(other.id).is_some());
}

#[test]
fn settings_of_an_app_that_is_being_removed_do_not_hold_up_closing() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    model.update(Msg::OpenApp(app.id));
    edit_args(&mut model, app.id, "--mine");
    model.update(Msg::RequestUninstall(app.id));
    model.update(Msg::UninstallConfirmed);
    assert_eq!(close_question(&mut model), Some((1, UnsavedEdits::None)));
    let (changes, effects) = model.update(Msg::CloseConfirmed);
    assert_eq!(changes, [Change::CloseWindow]);
    assert!(effects.is_empty(), "{effects:?}");
}

#[test]
fn edits_that_cannot_be_saved_are_not_announced_when_closing() {
    let app = record("A", "1", InstallMode::Library);
    let mut model = model_with(vec![app.clone()]);
    offer_update(&mut model, &app);
    model.update(Msg::ApplyUpdate(app.id));
    model.update(Msg::OpenApp(app.id));
    edit_args(&mut model, app.id, "'open");
    assert_eq!(close_question(&mut model), Some((1, UnsavedEdits::None)));
}

#[test]
fn the_close_question_says_what_happens_to_the_edits() {
    let texts = [
        close_text(1, UnsavedEdits::None),
        close_text(1, UnsavedEdits::SavedFirst),
        close_text(1, UnsavedEdits::Lost),
    ];
    assert!(texts[1].starts_with(&texts[0]) && texts[2].starts_with(&texts[0]));
    assert!(texts[1] != texts[0] && texts[2] != texts[0] && texts[1] != texts[2]);
    assert!(texts[2].ends_with(&close_text(0, UnsavedEdits::Lost)));
}

#[test]
fn a_reset_keeps_what_the_app_needs_to_start() {
    for recommended in [true, false] {
        let mut app = record("Old Qt", "1", InstallMode::Library);
        app.recommended_qt_xcb = recommended;
        app.launch_profile.force_qt_xcb = !recommended;
        app.launch_profile.extra_args = vec!["--mine".to_owned()];
        let mut model = model_with(vec![app.clone()]);
        model.update(Msg::OpenApp(app.id));
        let (changes, _) = model.update(Msg::EditProfile(app.id, ProfileEdit::Reset));
        let values = model.drafts[&app.id].values.clone();
        assert_eq!(values.force_qt_xcb, recommended);
        assert!(values.args.is_empty(), "{:?}", values.args);

        let undo = toasts(&changes).into_iter().find_map(|(_, action)| action);
        let Some(ToastAction::Undo(id, undo)) = undo else {
            panic!("a reset can be undone");
        };
        model.update(Msg::UndoEdit(id, undo));
        assert_eq!(model.drafts[&app.id].values.force_qt_xcb, !recommended);
    }
}

#[test]
fn the_preview_explains_errors_like_every_other_place() {
    let mut model = model_with(Vec::new());
    let missing = Uuid::new_v4();
    let expected = ErrorText::from(AimError::NotFound(missing.to_string()));
    assert_eq!(command_preview(&model, missing), Err(expected));

    let mut app = record("A", "1", InstallMode::Library);
    app.launch_profile.sandbox.enabled = true;
    load(&mut model, vec![healthy(app.clone())]);
    model.system.has_bwrap = false;
    let error = command_preview(&model, app.id).err();
    assert!(error.is_some_and(|e| e.message.contains("bubblewrap") && e.detail.is_none()));
}

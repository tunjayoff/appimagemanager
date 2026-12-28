//! The window: builds the widgets from the model and applies changes to them.

mod actions;
mod drop_overlay;
mod layout;
mod pickers;
mod sidebar;
mod toasts;

use crate::dialogs::install::InstallDialog;
use crate::dialogs::preferences::PreferencesDialog;
use crate::dialogs::uninstall::UninstallDialog;
use crate::dialogs::{about, confirm, shortcuts};
use crate::pages::detail::DetailPage;
use crate::pages::library::LibraryPage;
use crate::pages::maintenance::MaintenancePage;
use crate::state::effects::EffectRunner;
use crate::state::model::{Filter, Layout, Model, RootPage};
use crate::state::msg::{Change, Msg, Toast, ToastAction, Tx, UnsavedEdits};
use crate::state::update::file_name;
use crate::state::view_model::unmanaged_recent;
use crate::widgets::recent_list::recent_list;
use crate::widgets::restore_scroll;
use aim_core::i18n::{self, t, tf};
use aim_core::model::{APP_NAME, ThemePreference};
use drop_overlay::DropOverlay;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use layout::{AdaptiveWidgets, LayoutBin};
use libadwaita as adw;
use libadwaita::prelude::*;
use sidebar::Sidebar;
use std::path::Path;
use toasts::Toasts;

/// Only the latest new file is announced; the others are in the list of recent files.
const NEW_FILE_NOTIFICATION: &str = "new-appimage";

/// Creates the window and starts the main loop, which owns the model and all widgets.
pub fn start(
    app: &adw::Application,
    model: Model,
    tx: &Tx,
    messages: async_channel::Receiver<Msg>,
) -> adw::ApplicationWindow {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(APP_NAME)
        .default_width(980)
        .default_height(680)
        .width_request(360)
        .height_request(480)
        .build();
    actions::install(app, &window, &model, tx);
    drop_overlay::connect_drop_target(&window, tx);
    let sender = tx.clone();
    // The loop decides when to close, after pending edits have been written.
    window.connect_close_request(move |_| {
        sender.send(Msg::CloseRequested);
        glib::Propagation::Stop
    });
    let sender = tx.clone();
    window.connect_is_active_notify(move |window| {
        if window.is_active() {
            // The toast and the list of recent files say the same.
            if let Some(app) = window.application() {
                app.withdraw_notification(NEW_FILE_NOTIFICATION);
            }
            sender.send(Msg::WindowFocused);
        }
    });

    apply_theme(model.settings.theme);
    let effects = EffectRunner::new(model.paths.clone(), tx.clone());
    let shell = Shell::build(
        &window,
        &model,
        tx,
        Dialogs::default(),
        LayoutBin::new(&window),
        Toasts::new(&window),
    );
    tx.send(Msg::Started);
    glib::MainContext::default().spawn_local(run(model, shell, effects, messages));
    window
}

async fn run(
    mut model: Model,
    mut shell: Shell,
    mut effects: EffectRunner,
    messages: async_channel::Receiver<Msg>,
) {
    while let Ok(msg) = messages.recv().await {
        let (changes, to_run) = model.update(msg);
        for effect in to_run {
            effects.run(effect);
        }
        for change in changes {
            if change == Change::Language {
                i18n::set_language_from_setting(&model.settings.language);
                shell = shell.rebuild(&model);
            } else {
                shell.apply(&model, change);
            }
        }
    }
}

/// Dialogs outlive the window content, which is replaced when the language changes.
#[derive(Debug, Default)]
struct Dialogs {
    install: Option<InstallDialog>,
    preferences: Option<PreferencesDialog>,
    uninstall: Option<UninstallDialog>,
}

#[derive(Debug)]
struct Shell {
    window: adw::ApplicationWindow,
    tx: Tx,
    toasts: Toasts,
    split: adw::OverlaySplitView,
    /// Reports that the user closed the floating sidebar with a click next to it or a swipe.
    split_handler: glib::SignalHandlerId,
    sidebar: Sidebar,
    nav: adw::NavigationView,
    root: RootWidgets,
    library: LibraryPage,
    maintenance: MaintenancePage,
    detail: Option<DetailPage>,
    drop_overlay: DropOverlay,
    dialogs: Dialogs,
    /// Dropped last, because it has to outlive the widgets above.
    layout: LayoutBin,
}

/// Header bar and page switcher of the root page.
#[derive(Debug)]
struct RootWidgets {
    page: adw::NavigationPage,
    /// "switcher", "title" next to the docked sidebar, which switches pages itself, or "app" where
    /// the switcher is at the bottom.
    title: gtk4::Stack,
    switcher_bar: adw::ViewSwitcherBar,
    page_title: adw::WindowTitle,
    stack: adw::ViewStack,
    add_button: gtk4::MenuButton,
    search_button: gtk4::ToggleButton,
    search_bar: gtk4::SearchBar,
    search_entry: gtk4::SearchEntry,
    add_popover: gtk4::Popover,
}

impl Shell {
    fn build(
        window: &adw::ApplicationWindow,
        model: &Model,
        tx: &Tx,
        dialogs: Dialogs,
        mut layout: LayoutBin,
        toasts: Toasts,
    ) -> Self {
        let library = LibraryPage::new(model, tx);
        let maintenance = MaintenancePage::new(model, tx);
        let root = RootWidgets::new(model, tx, &library, &maintenance);

        let nav = adw::NavigationView::new();
        // It would also pop pages underneath an open dialog. `win.back` knows better.
        nav.set_pop_on_escape(false);
        nav.add(&root.page);
        let sender = tx.clone();
        nav.connect_popped(move |_, page| {
            // The page is recognised by the app ID it carries as its widget name.
            if let Ok(id) = uuid::Uuid::parse_str(&page.widget_name()) {
                sender.send(Msg::DetailClosed(id));
            }
        });

        let sidebar = Sidebar::new(window.application().as_ref(), model, tx);
        let split = adw::OverlaySplitView::builder()
            .sidebar(&sidebar.root)
            .content(&nav)
            .min_sidebar_width(240.0)
            .max_sidebar_width(280.0)
            .sidebar_width_fraction(0.25)
            .collapsed(model.ui.layout.is_floating())
            .show_sidebar(model.sidebar_visible())
            .build();
        let sender = tx.clone();
        let split_handler = split.connect_show_sidebar_notify(move |split| {
            sender.send(Msg::SetSidebarOpen(split.shows_sidebar()));
        });

        let drop_overlay = DropOverlay::new();
        let overlay = gtk4::Overlay::builder().child(&split).build();
        overlay.add_overlay(&drop_overlay.root);
        toasts.overlay.set_child(Some(&overlay));
        let adaptive = AdaptiveWidgets {
            split: split.clone(),
            title: root.title.clone(),
            switcher_bar: root.switcher_bar.clone(),
            views: library.views.clone(),
            view_switch: library.view_switch.clone(),
            row_buttons: maintenance.row_buttons.clone(),
        };
        layout.show(&toasts.overlay, adaptive, tx);

        let mut shell = Self {
            window: window.clone(),
            tx: tx.clone(),
            toasts,
            split,
            split_handler,
            sidebar,
            nav,
            root,
            library,
            maintenance,
            detail: None,
            drop_overlay,
            dialogs,
            layout,
        };
        shell.sync_recent(model);
        shell.sync_sidebar(model);
        shell.sync_search(model);
        shell.sync_route(model, false);
        shell
    }

    /// Recreates everything in the current language. The model holds the state to restore.
    fn rebuild(self, model: &Model) -> Self {
        let positions = self
            .scroll_adjustments()
            .map(|adj| adj.map(|adj| adj.value()));
        let mut shell = Self::build(
            &self.window,
            model,
            &self.tx,
            self.dialogs,
            self.layout,
            self.toasts,
        );
        for (adjustment, position) in shell.scroll_adjustments().iter().zip(positions) {
            if let (Some(adjustment), Some(position)) = (adjustment, position) {
                restore_scroll(adjustment, position);
            }
        }
        if let Some(install) = &mut shell.dialogs.install {
            install.retranslate(model);
        }
        if let Some(preferences) = &mut shell.dialogs.preferences {
            preferences.retranslate(model);
        }
        shell
    }

    fn scroll_adjustments(&self) -> [Option<gtk4::Adjustment>; 3] {
        [
            self.library.scroll_adjustment(),
            Some(self.maintenance.root.vadjustment()),
            self.detail.as_ref().and_then(DetailPage::scroll_adjustment),
        ]
    }

    fn apply(&mut self, model: &Model, change: Change) {
        match change {
            // Handled by the main loop, which replaces the shell.
            Change::Language => {}
            Change::Theme => apply_theme(model.settings.theme),
            Change::Library => {
                self.library.sync_apps(model);
                self.root.sync_attention(model);
                self.sidebar.sync(model);
            }
            Change::LibraryQuery => {
                self.library.sync_query(model);
                actions::sync_sort(&self.window, model);
                self.sidebar.sync(model);
            }
            Change::LibraryView => self.library.sync_view(model),
            Change::Search => self.sync_search(model),
            Change::Sidebar => self.sync_sidebar(model),
            Change::Recent => {
                self.library.sync_recent(model);
                self.sidebar.sync_recent(model);
                self.sync_recent(model);
            }
            Change::System => {
                self.maintenance.sync(model);
                self.sidebar.sync_system(model);
                self.with_detail(|page| page.rebuild(model));
                if let Some(preferences) = &mut self.dialogs.preferences {
                    preferences.rebuild(model);
                }
                self.sync_install(model);
            }
            Change::Route => self.sync_route(model, true),
            Change::DetailStatus => self.with_detail(|page| page.sync_status(model)),
            Change::DetailDraft => self.with_detail(|page| page.sync_draft(model)),
            Change::DetailEnvRows(focus) => {
                self.with_detail(|page| page.set_env_rows(model, focus));
            }
            Change::DetailFolders => self.with_detail(|page| page.sync_folders(model)),
            Change::DetailRebuild => self.with_detail(|page| page.rebuild(model)),
            Change::Install => self.sync_install(model),
            Change::InstallMode => {
                if let Some(install) = &self.dialogs.install {
                    install.sync_mode(model);
                }
            }
            Change::InstallProgress => {
                if let Some(install) = &self.dialogs.install {
                    install.sync_progress(model);
                }
            }
            Change::Uninstall => self.sync_uninstall(model),
            Change::Maintenance => {
                self.maintenance.sync(model);
                self.sidebar.sync(model);
            }
            Change::MaintenanceSelection => self.maintenance.sync_selection(model),
            Change::Preferences => {
                if let Some(preferences) = &self.dialogs.preferences {
                    preferences.sync(model);
                }
            }
            Change::PreferencesClosed => self.dialogs.preferences = None,
            Change::Drag => self.drop_overlay.sync(model),
            Change::PickFiles(purpose) => pickers::pick_files(&self.window, purpose, &self.tx),
            Change::PickFolder(purpose) => pickers::pick_folder(&self.window, purpose, &self.tx),
            Change::ShowPreferences => {
                if self.window.visible_dialog().is_none() {
                    let preferences = PreferencesDialog::new(model, &self.tx);
                    preferences.dialog.present(Some(&self.window));
                    self.dialogs.preferences = Some(preferences);
                }
            }
            Change::ShowAbout => {
                if self.window.visible_dialog().is_none() {
                    about::about_dialog(&model.system).present(Some(&self.window));
                }
            }
            Change::ShowShortcuts => shortcuts::shortcuts_window(&self.window).present(),
            Change::ShowDetails { heading, body } => {
                confirm::details_dialog(&heading, &body, &self.tx).present(Some(&self.window));
            }
            Change::ConfirmClose { jobs, edits } => self.confirm_close(jobs, edits),
            Change::ConfirmCleanup(items) => {
                confirm::cleanup_dialog(&items, &model.paths.home_dir, &self.tx)
                    .present(Some(&self.window));
            }
            Change::ConfirmRename { app, name, found } => {
                confirm::rename_dialog(app, &name, &found, &self.tx).present(Some(&self.window));
            }
            Change::NotifyNewFile(path) => self.notify_new_file(&path),
            Change::OpenFolder(path) => pickers::open_folder(&self.window, &path, &self.tx),
            Change::OpenUri(uri) => pickers::open_uri(&self.window, &uri, &self.tx),
            Change::Copy(text) => self.window.clipboard().set_text(&text),
            Change::Toast(toast) => self.show_toast(toast),
            Change::Announce(text) => {
                self.toasts
                    .overlay
                    .upcast_ref::<gtk4::Widget>()
                    .announce(&text, gtk4::AccessibleAnnouncementPriority::Medium);
            }
            Change::CloseWindow => self.window.destroy(),
        }
    }

    fn with_detail(&mut self, apply: impl FnOnce(&mut DetailPage)) {
        if let Some(detail) = &mut self.detail {
            apply(detail);
        }
    }

    fn sync_route(&mut self, model: &Model, animate: bool) {
        let name = model.ui.page.name();
        if self.root.stack.visible_child_name().as_deref() != Some(name) {
            self.root.stack.set_visible_child_name(name);
        }
        self.root.sync_page(model, &self.split);
        self.sidebar.sync(model);

        let shown = self.detail.as_ref().map(|detail| detail.id);
        if shown == model.ui.detail {
            return;
        }
        self.detail = model
            .ui
            .detail
            .map(|id| DetailPage::new(id, model, &self.tx));
        match &self.detail {
            Some(detail) => {
                detail.page.set_widget_name(&detail.id.to_string());
                if animate && shown.is_none() {
                    self.nav.push(&detail.page);
                } else {
                    self.nav
                        .replace(&[self.root.page.clone(), detail.page.clone()]);
                }
            }
            // The user may already have left the page with the back button.
            None if self.nav.visible_page().as_ref() != Some(&self.root.page) => {
                self.nav.pop_to_page(&self.root.page);
            }
            None => {}
        }
    }

    fn sync_sidebar(&self, model: &Model) {
        // Unpinned, the sidebar hides and shows without animation when the window crosses the
        // breakpoint. One that the user has closed must not appear at all then.
        self.split.set_pin_sidebar(!model.settings.sidebar_open);
        let visible = model.sidebar_visible();
        if self.split.shows_sidebar() != visible {
            self.split.block_signal(&self.split_handler);
            self.split.set_show_sidebar(visible);
            self.split.unblock_signal(&self.split_handler);
        }
        if model.ui.overlay_open {
            self.sidebar.grab_focus();
        }
        self.sidebar.sync(model);
        self.library.sync_sidebar(model);
        self.root.sync_sidebar(model);
        actions::sync_sidebar(&self.window, model);
    }

    fn sync_search(&self, model: &Model) {
        let open = model.ui.search_open;
        let root = &self.root;
        if root.search_bar.is_search_mode() != open {
            root.search_bar.set_search_mode(open);
        }
        // When typing opened the search, the entry has the focus and the first letter already;
        // focusing it again would select that letter and the next one would replace it.
        let focused = root
            .search_entry
            .state_flags()
            .contains(gtk4::StateFlags::FOCUS_WITHIN);
        if open && !focused && model.ui.detail.is_none() {
            root.search_entry.grab_focus();
        }
    }

    fn sync_recent(&self, model: &Model) {
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .width_request(300)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        let choose = gtk4::Button::builder()
            .label(t("btn_choose_appimage"))
            .css_classes(["suggested-action"])
            .build();
        let (tx, popover) = (self.tx.clone(), self.root.add_popover.downgrade());
        choose.connect_clicked(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
            tx.send(Msg::PickFiles);
        });
        content.append(&choose);
        if let Some(recent) = recent_list(&unmanaged_recent(model), true, &self.tx) {
            content.append(&recent);
        }
        self.root.add_popover.set_child(Some(&content));
    }

    fn sync_install(&mut self, model: &Model) {
        let session = model.install.as_ref().filter(|session| session.visible);
        match (session, &mut self.dialogs.install) {
            (Some(_), Some(dialog)) => dialog.sync(model),
            (Some(session), None) => {
                let install = InstallDialog::new(session.id, model, &self.tx);
                install.dialog.present(Some(&self.window));
                self.dialogs.install = Some(install);
            }
            // The user closed it; an installation may continue in the background.
            (None, _) => self.dialogs.install = None,
        }
    }

    fn sync_uninstall(&mut self, model: &Model) {
        match (&model.uninstall, &mut self.dialogs.uninstall) {
            (Some(_), Some(dialog)) => dialog.sync(model),
            (Some(prompt), None) => {
                self.dialogs.uninstall = UninstallDialog::new(prompt.app_id, model, &self.tx);
                if let Some(dialog) = &self.dialogs.uninstall {
                    dialog.dialog.present(Some(&self.window));
                }
            }
            (None, _) => self.dialogs.uninstall = None,
        }
    }

    fn confirm_close(&self, jobs: usize, edits: UnsavedEdits) {
        const NAME: &str = "confirm-close";
        let already_asking = self
            .window
            .visible_dialog()
            .is_some_and(|dialog| dialog.widget_name() == NAME);
        if !already_asking {
            let dialog = confirm::close_dialog(jobs, edits, &self.tx);
            dialog.set_widget_name(NAME);
            dialog.present(Some(&self.window));
        }
    }

    fn show_toast(&self, toast: Toast) {
        let widget = adw::Toast::builder()
            .use_markup(false)
            .title(&toast.text)
            .timeout(if toast.action.is_some() { 8 } else { 4 })
            .build();
        if let Some(action) = toast.action {
            widget.set_button_label(Some(&t(match &action {
                ToastAction::Undo(..) => "btn_undo",
                ToastAction::Details { .. } => "btn_details",
                ToastAction::Install(_) => "btn_inspect",
                ToastAction::ShowUpdates => "btn_show",
            })));
            let tx = self.tx.clone();
            widget.connect_button_clicked(move |_| match action.clone() {
                ToastAction::Undo(app, undo) => tx.send(Msg::UndoEdit(app, undo)),
                ToastAction::Details { heading, body } => {
                    tx.send(Msg::ShowDetails { heading, body });
                }
                ToastAction::Install(path) => tx.send(Msg::FilesOffered(vec![path])),
                ToastAction::ShowUpdates => tx.send(Msg::SetFilter(Filter::Updates)),
            });
        }
        self.toasts.show(&self.window, widget);
    }

    /// Toasts are gone after a few seconds, so nobody would notice them in the background.
    fn notify_new_file(&self, path: &Path) {
        let Some(app) = self
            .window
            .application()
            .filter(|_| !self.window.is_active())
        else {
            return;
        };
        let name = file_name(path);
        let notification = gio::Notification::new(&tf("toast_watch_detected", &[("name", &name)]));
        notification.set_body(Some(&t("notify_new_file")));
        let uri = gio::File::for_path(path).uri();
        notification.set_default_action_and_target_value(
            &format!("app.{}", actions::INSPECT),
            Some(&uri.to_variant()),
        );
        app.send_notification(Some(NEW_FILE_NOTIFICATION), &notification);
    }
}

impl RootWidgets {
    fn new(model: &Model, tx: &Tx, library: &LibraryPage, maintenance: &MaintenancePage) -> Self {
        let stack = adw::ViewStack::builder().vexpand(true).build();
        let children: [&gtk4::Widget; 2] =
            [library.root.upcast_ref(), maintenance.root.upcast_ref()];
        for (page, child) in RootPage::ALL.into_iter().zip(children) {
            stack.add_titled_with_icon(
                child,
                Some(page.name()),
                &t(page.title_key()),
                page.icon_name(),
            );
        }
        stack.set_visible_child_name(model.ui.page.name());
        let sender = tx.clone();
        stack.connect_visible_child_name_notify(move |stack| {
            let page =
                if stack.visible_child_name().as_deref() == Some(RootPage::Maintenance.name()) {
                    RootPage::Maintenance
                } else {
                    RootPage::Library
                };
            sender.send(Msg::ShowPage(page));
        });

        let sidebar_button = gtk4::ToggleButton::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text(t("sidebar_toggle"))
            .action_name("win.toggle-sidebar")
            .build();
        crate::widgets::set_accessible_label(&sidebar_button, &t("sidebar_toggle"));
        let add_popover = gtk4::Popover::new();
        let add_button = gtk4::MenuButton::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(t("install_title"))
            .popover(&add_popover)
            .build();
        crate::widgets::set_accessible_label(&add_button, &t("install_title"));
        let search_button = gtk4::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text(t("search_placeholder"))
            // The search bar follows this button, and closing it would erase the restored query.
            .active(model.ui.search_open)
            .build();
        crate::widgets::set_accessible_label(&search_button, &t("search_placeholder"));
        let menu_button = gtk4::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text(t("menu_main"))
            .menu_model(&main_menu())
            .primary(true)
            .build();
        crate::widgets::set_accessible_label(&menu_button, &t("menu_main"));
        let switcher = adw::ViewSwitcher::builder()
            .stack(&stack)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .build();
        let page_title = adw::WindowTitle::new("", "");
        let title = gtk4::Stack::builder().hhomogeneous(false).build();
        title.add_named(&switcher, Some("switcher"));
        title.add_named(&page_title, Some("title"));
        title.add_named(&adw::WindowTitle::new(APP_NAME, ""), Some("app"));
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_start(&sidebar_button);
        header.pack_start(&add_button);
        header.pack_end(&menu_button);
        header.pack_end(&search_button);

        let search_entry = gtk4::SearchEntry::builder()
            .placeholder_text(t("search_placeholder"))
            .text(&model.ui.query)
            .hexpand(true)
            .build();
        let search_bar = gtk4::SearchBar::builder()
            .child(
                &adw::Clamp::builder()
                    .maximum_size(480)
                    .child(&search_entry)
                    .build(),
            )
            .search_mode_enabled(model.ui.search_open)
            .build();
        search_bar.connect_entry(&search_entry);
        search_button
            .bind_property("active", &search_bar, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();
        let sender = tx.clone();
        search_bar.connect_search_mode_enabled_notify(move |bar| {
            sender.send(Msg::SetSearchOpen(bar.is_search_mode()));
        });
        let sender = tx.clone();
        search_entry.connect_search_changed(move |entry| {
            sender.send(Msg::SetQuery(entry.text().to_string()));
        });

        let switcher_bar = adw::ViewSwitcherBar::builder().stack(&stack).build();
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&search_bar);
        toolbar.add_bottom_bar(&switcher_bar);
        toolbar.set_content(Some(&stack));
        let page = adw::NavigationPage::builder()
            .title(APP_NAME)
            .tag("root")
            .child(&toolbar)
            .build();

        Self {
            page,
            title,
            switcher_bar,
            page_title,
            stack,
            add_button,
            search_button,
            search_bar,
            search_entry,
            add_popover,
        }
    }

    /// The docked sidebar has its own page list and install button.
    fn sync_sidebar(&self, model: &Model) {
        let docked = model.sidebar_docked();
        self.title.set_visible_child_name(match model.ui.layout {
            Layout::Narrow => "app",
            _ if docked => "title",
            _ => "switcher",
        });
        self.add_button.set_visible(!docked);
    }

    /// Only the library can be searched, also by simply starting to type. The keys count in the
    /// sidebar as well, but not on a detail page.
    fn sync_page(&self, model: &Model, split: &adw::OverlaySplitView) {
        self.page_title.set_title(&t(model.ui.page.title_key()));
        let in_library = model.ui.page == RootPage::Library;
        self.search_button.set_visible(in_library);
        self.search_bar.set_visible(in_library);
        let capture = in_library && model.ui.detail.is_none();
        self.search_bar
            .set_key_capture_widget(capture.then_some(split));
    }

    /// Marks the maintenance tab when an app is broken.
    fn sync_attention(&self, model: &Model) {
        if let Some(child) = self.stack.child_by_name(RootPage::Maintenance.name()) {
            let broken = model.apps.iter().any(|app| !app.health.is_ok());
            self.stack.page(&child).set_needs_attention(broken);
        }
    }
}

fn main_menu() -> gio::Menu {
    let library = gio::Menu::new();
    library.append(Some(&t("menu_check_updates")), Some("win.check-updates"));
    library.append(Some(&t("btn_refresh")), Some("win.refresh"));
    let application = gio::Menu::new();
    application.append(Some(&t("menu_preferences")), Some("win.preferences"));
    application.append(Some(&t("menu_shortcuts")), Some("win.shortcuts"));
    application.append(Some(&t("menu_about")), Some("win.about"));
    let menu = gio::Menu::new();
    menu.append_section(None, &library);
    menu.append_section(None, &application);
    menu
}

fn apply_theme(theme: ThemePreference) {
    adw::StyleManager::default().set_color_scheme(match theme {
        ThemePreference::System => adw::ColorScheme::Default,
        ThemePreference::Light => adw::ColorScheme::ForceLight,
        ThemePreference::Dark => adw::ColorScheme::ForceDark,
    });
}

use crate::state::model::{Filter, Layout, Model};
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::{AppVm, app_vms, filter_counts, tn, unmanaged_recent};
use crate::widgets::app_card::app_card;
use crate::widgets::app_row::app_row;
use crate::widgets::filter_bar::FilterBar;
use crate::widgets::recent_list::recent_list;
use crate::widgets::{app_icon_name, centered_label, clamped_page};
use aim_core::i18n::{t, tf};
use aim_core::model::{APP_ID, LibrarySortOrder, LibraryViewMode};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

const LIBRARY_WIDTH: i32 = 1100;

#[derive(Debug)]
pub struct LibraryPage {
    pub root: gtk4::Box,
    banner: adw::Banner,
    /// "loading", "empty" or "apps"
    states: gtk4::Stack,
    empty: gtk4::Box,
    filters: FilterBar,
    /// Takes the place of the filters while they are in the sidebar.
    count: gtk4::Label,
    /// "views" or "none"
    results: gtk4::Stack,
    no_results: adw::StatusPage,
    clear: gtk4::Button,
    /// "grid" or "list"
    pub views: gtk4::Stack,
    pub view_switch: gtk4::Box,
    grid_button: gtk4::ToggleButton,
    list_button: gtk4::ToggleButton,
    store: gio::ListStore,
    filtered: gtk4::FilterListModel,
    sorted: gtk4::SortListModel,
    tx: Tx,
}

impl LibraryPage {
    pub fn new(model: &Model, tx: &Tx) -> Self {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let banner = adw::Banner::builder()
            .use_markup(false)
            .button_label(t("btn_update_all"))
            .build();
        let sender = tx.clone();
        banner.connect_button_clicked(move |_| sender.send(Msg::UpdateAll));
        root.append(&banner);

        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let filtered = gtk4::FilterListModel::new(Some(store.clone()), None::<gtk4::CustomFilter>);
        let sorted = gtk4::SortListModel::new(Some(filtered.clone()), None::<gtk4::CustomSorter>);

        let views = gtk4::Stack::builder()
            .transition_type(gtk4::StackTransitionType::Crossfade)
            .transition_duration(200)
            // Otherwise the hidden grid would dictate the minimum width of the window.
            .hhomogeneous(false)
            .build();
        views.add_named(&grid(&sorted, tx), Some("grid"));
        views.add_named(&list(&sorted, tx), Some("list"));

        let clear = gtk4::Button::builder()
            .halign(gtk4::Align::Center)
            .css_classes(["pill"])
            .build();
        let sender = tx.clone();
        clear.connect_clicked(move |_| {
            sender.send(Msg::SetSearchOpen(false));
            sender.send(Msg::SetFilter(Filter::All));
        });
        let no_results = adw::StatusPage::builder()
            .icon_name("system-search-symbolic")
            .child(&clear)
            .vexpand(true)
            .build();
        let results = gtk4::Stack::builder().hhomogeneous(false).build();
        results.add_named(&views, Some("views"));
        results.add_named(&no_results, Some("none"));

        let filters = FilterBar::new(tx);
        let (view_switch, grid_button, list_button) = view_switch(tx);
        let toolbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let count = gtk4::Label::builder()
            .hexpand(true)
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["heading", "dim-label"])
            .build();
        toolbar.append(&filters.root);
        toolbar.append(&count);
        toolbar.append(&sort_button());
        toolbar.append(&view_switch);
        let toolbar = adw::Clamp::builder()
            .maximum_size(LIBRARY_WIDTH)
            .tightening_threshold(LIBRARY_WIDTH * 3 / 4)
            .margin_top(12)
            .margin_start(12)
            .margin_end(12)
            .child(&toolbar)
            .build();
        let apps = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        apps.append(&toolbar);
        apps.append(&results);

        let loading = gtk4::Spinner::builder()
            .spinning(true)
            .width_request(32)
            .height_request(32)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .build();
        let empty = gtk4::Box::new(gtk4::Orientation::Vertical, 24);
        let states = gtk4::Stack::builder()
            .vexpand(true)
            .hhomogeneous(false)
            .build();
        states.add_named(&loading, Some("loading"));
        states.add_named(&clamped_page(&empty, 560), Some("empty"));
        states.add_named(&apps, Some("apps"));
        root.append(&states);

        let page = Self {
            root,
            banner,
            states,
            empty,
            filters,
            count,
            results,
            no_results,
            clear,
            views,
            view_switch,
            grid_button,
            list_button,
            store,
            filtered,
            sorted,
            tx: tx.clone(),
        };
        page.sync_sidebar(model);
        page.sync_view(model);
        page.sync_query(model);
        page.sync_recent(model);
        page.sync_apps(model);
        page
    }

    /// Updates the list, replacing only entries that changed so that focus and scrolling stay.
    pub fn sync_apps(&self, model: &Model) {
        let vms = app_vms(model);
        self.update_store(&vms);
        self.filters.sync(&filter_counts(&vms), model.ui.filter);

        let updates = model
            .apps
            .iter()
            .filter(|app| app.candidate().is_some())
            .filter(|app| model.jobs.busy(app.record.id).is_none())
            .count();
        if updates > 0 {
            self.banner.set_title(&tn("banner_updates", updates));
        }
        self.banner.set_revealed(updates > 0);

        self.states.set_visible_child_name(if !model.loaded {
            "loading"
        } else if model.apps.is_empty() {
            "empty"
        } else {
            "apps"
        });
        self.sync_results(model);
    }

    pub fn sync_query(&self, model: &Model) {
        let (filter, query) = (model.ui.filter, model.ui.query.clone());
        self.filtered
            .set_filter(Some(&gtk4::CustomFilter::new(move |object| {
                read_vm(object).is_some_and(|vm| vm.matches(filter, &query))
            })));
        let order = model.settings.library_sort;
        self.sorted
            .set_sorter(Some(&gtk4::CustomSorter::new(move |a, b| {
                match (read_vm(a), read_vm(b)) {
                    (Some(a), Some(b)) => a.compare(&b, order).into(),
                    _ => gtk4::Ordering::Equal,
                }
            })));
        self.filters
            .sync(&filter_counts(&app_vms(model)), model.ui.filter);
        self.sync_results(model);
    }

    pub fn sync_view(&self, model: &Model) {
        let (name, button) = match model.settings.library_view {
            LibraryViewMode::Grid => ("grid", &self.grid_button),
            LibraryViewMode::List => ("list", &self.list_button),
        };
        // A narrow window has no room for the grid, nor for the buttons to choose it.
        let narrow = model.ui.layout == Layout::Narrow;
        self.views
            .set_visible_child_name(if narrow { "list" } else { name });
        if !button.is_active() {
            button.set_active(true);
        }
    }

    /// The docked sidebar has the same filters.
    pub fn sync_sidebar(&self, model: &Model) {
        let docked = model.sidebar_docked();
        self.filters.root.set_visible(!docked);
        self.count.set_visible(docked);
    }

    /// Rebuilds the page that is shown while no app is installed.
    pub fn sync_recent(&self, model: &Model) {
        while let Some(child) = self.empty.first_child() {
            self.empty.remove(&child);
        }
        let choose = gtk4::Button::builder()
            .label(t("btn_choose_appimage"))
            .halign(gtk4::Align::Center)
            .action_name("win.open")
            .css_classes(["pill", "suggested-action"])
            .build();
        // Not a status page: that one scrolls by itself, inside our own scroller.
        let icon = gtk4::Image::builder()
            .icon_name(app_icon_name())
            .pixel_size(96)
            .margin_bottom(12)
            .css_classes(["dim-label"])
            .build();
        if icon.icon_name().as_deref() == Some(APP_ID) {
            icon.remove_css_class("dim-label");
        }
        let status = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .margin_top(36)
            .margin_bottom(12)
            .build();
        status.append(&icon);
        status.append(&centered_label(&t("empty_title"), &["title-1"]));
        status.append(&centered_label(&t("empty_desc"), &[]));
        choose.set_margin_top(12);
        status.append(&choose);
        self.empty.append(&status);
        if let Some(recent) = recent_list(&unmanaged_recent(model), false, &self.tx) {
            self.empty.append(&recent);
        }
    }

    pub fn scroll_adjustment(&self) -> Option<gtk4::Adjustment> {
        self.views
            .visible_child()
            .and_downcast::<gtk4::ScrolledWindow>()
            .map(|scroller| scroller.vadjustment())
    }

    fn update_store(&self, vms: &[AppVm]) {
        let old: Vec<AppVm> = self
            .store
            .iter::<glib::Object>()
            .filter_map(|object| object.ok().and_then(|object| read_vm(&object)))
            .collect();
        let object = |vm: &AppVm| glib::BoxedAnyObject::new(vm.clone());
        let same_apps =
            old.len() == vms.len() && old.iter().zip(vms).all(|(old, new)| old.id == new.id);
        if same_apps {
            for (position, (old, new)) in (0..).zip(old.iter().zip(vms)) {
                if old != new {
                    self.store.splice(position, 1, &[object(new)]);
                }
            }
        } else {
            let objects: Vec<_> = vms.iter().map(object).collect();
            self.store.splice(0, self.store.n_items(), &objects);
        }
    }

    fn sync_results(&self, model: &Model) {
        let count = self.sorted.iter::<glib::Object>().count();
        self.count.set_label(&tn("library_count", count));
        let found = count > 0;
        self.results
            .set_visible_child_name(if found { "views" } else { "none" });
        if found {
            return;
        }
        let query = model.ui.query.trim();
        if query.is_empty() {
            self.no_results.set_title(&t("no_filter_match"));
            self.no_results.set_description(None);
            self.clear.set_label(&t("btn_show_all"));
        } else {
            self.no_results.set_title(&t("no_search_match"));
            // Descriptions are parsed as markup, and this one repeats what the user typed.
            let text = tf("no_search_match_desc", &[("query", query)]);
            let text = glib::markup_escape_text(&text);
            self.no_results.set_description(Some(&text));
            self.clear.set_label(&t("btn_clear_search"));
        }
    }
}

fn read_vm(object: &glib::Object) -> Option<AppVm> {
    let boxed = object.downcast_ref::<glib::BoxedAnyObject>()?;
    boxed.try_borrow::<AppVm>().ok().map(|vm| vm.clone())
}

/// Cards share the full width in equal columns, however few of them the filter leaves.
fn grid(apps: &gtk4::SortListModel, tx: &Tx) -> gtk4::ScrolledWindow {
    let factory = gtk4::SignalListItemFactory::new();
    let sender = tx.clone();
    factory.connect_bind(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk4::ListItem>()
            && let Some(vm) = item.item().and_then(|object| read_vm(&object))
        {
            item.set_child(Some(&app_card(&vm, &sender)));
            item.set_accessible_label(&format!("{}, {}", vm.name, vm.summary));
        }
    });
    factory.connect_unbind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk4::ListItem>() {
            item.set_child(None::<&gtk4::Widget>);
        }
    });
    let grid = gtk4::GridView::builder()
        .model(&gtk4::NoSelection::new(Some(apps.clone())))
        .factory(&factory)
        .single_click_activate(true)
        .max_columns(5)
        .css_classes(["app-grid"])
        .build();
    let (model, tx) = (apps.clone(), tx.clone());
    grid.connect_activate(move |_, position| open_app(&model, position, &tx));

    // The stylesheet insets the cards by 12 px, which aligns them with the toolbar.
    let clamp = adw::ClampScrollable::builder()
        .maximum_size(LIBRARY_WIDTH + 24)
        .tightening_threshold(LIBRARY_WIDTH * 3 / 4 + 24)
        .child(&grid)
        .build();
    gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&clamp)
        .build()
}

fn list(apps: &gtk4::SortListModel, tx: &Tx) -> gtk4::ScrolledWindow {
    let list = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .valign(gtk4::Align::Start)
        .css_classes(["boxed-list"])
        .build();
    let sender = tx.clone();
    list.bind_model(Some(apps), move |object| match read_vm(object) {
        Some(vm) => app_row(&vm, &sender).upcast(),
        None => gtk4::ListBoxRow::new().upcast(),
    });
    let (model, tx) = (apps.clone(), tx.clone());
    list.connect_row_activated(move |_, row| {
        if let Ok(position) = u32::try_from(row.index()) {
            open_app(&model, position, &tx);
        }
    });
    clamped_page(&list, 760)
}

fn open_app(apps: &gtk4::SortListModel, position: u32, tx: &Tx) {
    if let Some(vm) = apps.item(position).and_then(|object| read_vm(&object)) {
        tx.send(Msg::OpenApp(vm.id));
    }
}

fn sort_button() -> gtk4::MenuButton {
    let menu = gio::Menu::new();
    for (order, label) in [
        (LibrarySortOrder::Name, "sort_name"),
        (LibrarySortOrder::Size, "sort_size"),
        (LibrarySortOrder::Updated, "sort_updated"),
        (LibrarySortOrder::Installed, "sort_installed"),
    ] {
        let item = gio::MenuItem::new(Some(&t(label)), None);
        let target = sort_name(order).to_variant();
        item.set_action_and_target_value(Some("win.library-sort"), Some(&target));
        menu.append_item(&item);
    }
    let button = gtk4::MenuButton::builder()
        .icon_name("view-sort-descending-symbolic")
        .tooltip_text(t("sort_by"))
        .menu_model(&menu)
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    crate::widgets::set_accessible_label(&button, &t("sort_by"));
    button
}

/// Name of a sort order as state of the `win.library-sort` action.
pub const fn sort_name(order: LibrarySortOrder) -> &'static str {
    match order {
        LibrarySortOrder::Name => "name",
        LibrarySortOrder::Size => "size",
        LibrarySortOrder::Updated => "updated",
        LibrarySortOrder::Installed => "installed",
    }
}

pub fn parse_sort(name: &str) -> LibrarySortOrder {
    match name {
        "size" => LibrarySortOrder::Size,
        "updated" => LibrarySortOrder::Updated,
        "installed" => LibrarySortOrder::Installed,
        _ => LibrarySortOrder::Name,
    }
}

fn view_switch(tx: &Tx) -> (gtk4::Box, gtk4::ToggleButton, gtk4::ToggleButton) {
    let button = |icon: &str, label: &str, mode: LibraryViewMode| {
        let button = gtk4::ToggleButton::builder()
            .icon_name(icon)
            .tooltip_text(t(label))
            .build();
        crate::widgets::set_accessible_label(&button, &t(label));
        let tx = tx.clone();
        button.connect_toggled(move |button| {
            if button.is_active() {
                tx.send(Msg::SetViewMode(mode));
            }
        });
        button
    };
    let grid = button("view-grid-symbolic", "view_grid", LibraryViewMode::Grid);
    let list = button("view-list-symbolic", "view_list", LibraryViewMode::List);
    list.set_group(Some(&grid));
    let group = gtk4::Box::builder()
        .valign(gtk4::Align::Center)
        .css_classes(["linked"])
        .build();
    group.append(&grid);
    group.append(&list);
    (group, grid, list)
}

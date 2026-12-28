//! The collapsible panel on the left: pages, filters, recent downloads and quick actions.

use crate::state::model::{Filter, Model, RecentFile, RootPage, SidebarSection};
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::{
    StorageUsage, SystemTool, app_vms, filter_counts, format_age, format_bytes, maintenance_count,
    unmanaged_recent,
};
use crate::widgets::accordion::Accordion;
use crate::widgets::{set_accessible_label, tool_icon, wrapped_label};
use aim_core::i18n::{t, tf};
use aim_core::model::APP_NAME;
use chrono::Local;
use gtk4::prelude::*;
use gtk4::{accessible, pango};
use libadwaita as adw;
use std::cell::RefCell;
use std::path::PathBuf;

#[derive(Debug)]
pub struct Sidebar {
    pub root: adw::ToolbarView,
    pages: Vec<CountRow>,
    filters: Accordion,
    filter_rows: Vec<CountRow>,
    recent: Accordion,
    recent_content: gtk4::Box,
    system: Accordion,
    system_content: gtk4::Box,
    /// The part of `system_content` that lists the system tools.
    readiness: RefCell<gtk4::Box>,
    storage: gtk4::Label,
    tx: Tx,
}

impl Sidebar {
    pub fn new(app: Option<&gtk4::Application>, model: &Model, tx: &Tx) -> Self {
        let page_list = sidebar_list();
        let pages: Vec<CountRow> = RootPage::ALL
            .into_iter()
            .map(|page| CountRow::new(Some(page.icon_name()), &t(page.title_key())))
            .collect();
        for page in &pages {
            page_list.append(&page.row);
            page.count.add_css_class("pill-status");
        }
        pages[1].count.add_css_class("caution");
        pages[1].count.add_css_class("warning");
        let sender = tx.clone();
        page_list.connect_row_activated(move |_, row| {
            if let Some(page) = by_index(&RootPage::ALL, row) {
                sender.send(Msg::ShowPage(page));
            }
        });

        let install = gtk4::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("list-add-symbolic")
                    .label(t("btn_install_appimage"))
                    .can_shrink(true)
                    .build(),
            )
            .action_name("win.open")
            .margin_top(6)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();

        let filter_list = sidebar_list();
        filter_list.add_css_class("filter-list");
        let filter_rows: Vec<CountRow> = Filter::ALL
            .into_iter()
            .map(|filter| CountRow::new(None, &t(filter.label_key())))
            .collect();
        for (filter, row) in Filter::ALL.into_iter().zip(&filter_rows) {
            if filter == Filter::Library {
                row.row.add_css_class("group-start");
            }
            filter_list.append(&row.row);
        }
        let sender = tx.clone();
        filter_list.connect_row_activated(move |_, row| {
            if let Some(filter) = by_index(&Filter::ALL, row) {
                sender.send(Msg::SetFilter(filter));
            }
        });

        let recent_content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let storage = gtk4::Label::builder()
            .css_classes(["dim-label", "numeric"])
            .build();
        let system_content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        system_content.append(&quick_actions(app));
        let readiness = readiness(model, &storage);
        system_content.append(&readiness);

        let section = |title: &str, content: &gtk4::Widget, section: SidebarSection| {
            let tx = tx.clone();
            Accordion::new(&t(title), content, move || {
                tx.send(Msg::ToggleAccordion(section));
            })
        };
        let filters = section(
            "sidebar_filters",
            filter_list.upcast_ref(),
            SidebarSection::Filters,
        );
        let recent = section(
            "sidebar_recent",
            recent_content.upcast_ref(),
            SidebarSection::Recent,
        );
        let system = section(
            "sidebar_system",
            system_content.upcast_ref(),
            SidebarSection::System,
        );

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .margin_bottom(12)
            .build();
        content.append(&page_list);
        content.append(&install);
        for accordion in [&filters, &recent, &system] {
            content.append(&accordion.root);
        }
        let scroller = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .child(&content)
            .build();
        // The window buttons stay on the content, which is always at the end of the window.
        let header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new(APP_NAME, ""))
            .show_end_title_buttons(false)
            .build();
        let root = adw::ToolbarView::new();
        root.add_top_bar(&header);
        root.set_content(Some(&scroller));

        let sidebar = Self {
            root,
            pages,
            filters,
            filter_rows,
            recent,
            recent_content,
            system,
            system_content,
            readiness: RefCell::new(readiness),
            storage,
            tx: tx.clone(),
        };
        sidebar.sync_recent(model);
        sidebar
    }

    /// Updates everything except the list of recent downloads.
    pub fn sync(&self, model: &Model) {
        let counts = [model.apps.len(), maintenance_count(model)];
        for ((page, row), count) in RootPage::ALL.into_iter().zip(&self.pages).zip(counts) {
            row.set_count(count);
            row.count.set_visible(count > 0);
            row.set_selected(page == model.ui.page);
        }

        // Like the filter bar, which an empty library does not have either.
        self.filters.root.set_visible(!model.apps.is_empty());
        let counts = filter_counts(&app_vms(model));
        for ((filter, row), count) in Filter::ALL.into_iter().zip(&self.filter_rows).zip(counts) {
            let active = filter == model.ui.filter;
            row.set_count(count);
            row.row
                .set_visible(filter != Filter::Issues || count > 0 || active);
            row.set_selected(active && model.ui.page == RootPage::Library);
        }

        self.storage
            .set_label(&format_bytes(StorageUsage::of(&model.apps).total()));
        for (accordion, section) in [
            (&self.filters, SidebarSection::Filters),
            (&self.recent, SidebarSection::Recent),
            (&self.system, SidebarSection::System),
        ] {
            accordion.sync(model.is_expanded(section));
        }
    }

    /// Shows which system tools were found by the latest check.
    pub fn sync_system(&self, model: &Model) {
        let old = self.readiness.borrow().clone();
        // The label moves over to the new list.
        if let Some(line) = self.storage.parent().and_downcast::<gtk4::Box>() {
            line.remove(&self.storage);
        }
        let new = readiness(model, &self.storage);
        self.system_content.remove(&old);
        self.system_content.append(&new);
        self.readiness.replace(new);
    }

    pub fn sync_recent(&self, model: &Model) {
        while let Some(child) = self.recent_content.first_child() {
            self.recent_content.remove(&child);
        }
        let files = unmanaged_recent(model);
        if files.is_empty() {
            let hint = wrapped_label(&t("sidebar_recent_empty"), &["caption", "dim-label"]);
            hint.set_margin_top(6);
            hint.set_margin_bottom(12);
            hint.set_margin_start(14);
            hint.set_margin_end(14);
            self.recent_content.append(&hint);
        } else {
            self.recent_content.append(&recent_files(&files, &self.tx));
        }
        self.sync(model);
    }

    /// Newer versions of Libadwaita move the focus into a floating sidebar by themselves, but 1.5
    /// leaves it in the content, where a search entry would take the `Escape` key.
    pub fn grab_focus(&self) {
        let focused = self
            .root
            .state_flags()
            .contains(gtk4::StateFlags::FOCUS_WITHIN);
        if !focused {
            self.root.child_focus(gtk4::DirectionType::TabForward);
        }
    }
}

/// A row with a name and the number of things behind it.
#[derive(Debug)]
struct CountRow {
    row: gtk4::ListBoxRow,
    count: gtk4::Label,
}

impl CountRow {
    fn new(icon: Option<&str>, label: &str) -> Self {
        let count = gtk4::Label::builder()
            .valign(gtk4::Align::Center)
            .css_classes(["sidebar-count"])
            .build();
        let row = sidebar_row(icon, label, Some(&count));
        Self { row, count }
    }

    fn set_count(&self, count: usize) {
        self.count.set_label(&count.to_string());
    }

    /// The list box would also move its own selection with the arrow keys, before a row is
    /// activated. Here only the model decides which row is marked.
    fn set_selected(&self, selected: bool) {
        if selected {
            self.row.set_state_flags(gtk4::StateFlags::SELECTED, false);
        } else {
            self.row.unset_state_flags(gtk4::StateFlags::SELECTED);
        }
        self.row
            .update_state(&[accessible::State::Selected(Some(selected))]);
    }
}

fn by_index<T: Copy>(items: &[T], row: &gtk4::ListBoxRow) -> Option<T> {
    let index = usize::try_from(row.index()).ok()?;
    items.get(index).copied()
}

fn sidebar_list() -> gtk4::ListBox {
    gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["navigation-sidebar"])
        .build()
}

fn sidebar_row(icon: Option<&str>, label: &str, suffix: Option<&gtk4::Label>) -> gtk4::ListBoxRow {
    let line = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    if let Some(icon) = icon {
        line.append(&gtk4::Image::from_icon_name(icon));
    }
    let label = gtk4::Label::builder()
        .label(label)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        .build();
    line.append(&label);
    if let Some(suffix) = suffix {
        line.append(suffix);
    }
    gtk4::ListBoxRow::builder().child(&line).build()
}

/// AppImages in Downloads and on the desktop. A click opens the install dialog.
fn recent_files(files: &[&RecentFile], tx: &Tx) -> gtk4::ListBox {
    let list = sidebar_list();
    for file in files {
        // The extension is the same everywhere and would push the version out of sight.
        let name = file.path.file_stem().unwrap_or_default();
        let name = gtk4::Label::builder()
            .label(name.to_string_lossy())
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::Middle)
            .build();
        let details = format!(
            "{} · {}",
            format_bytes(file.size),
            format_age(file.modified, Local::now())
        );
        let details = gtk4::Label::builder()
            .label(details)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label", "numeric"])
            .build();
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        content.append(&name);
        content.append(&details);
        let row = gtk4::ListBoxRow::builder()
            .child(&content)
            .tooltip_text(file.path.display().to_string())
            .build();
        set_accessible_label(&row, &tf("inspect_named", &[("name", &file.name)]));
        list.append(&row);
    }
    let paths: Vec<PathBuf> = files.iter().map(|file| file.path.clone()).collect();
    let tx = tx.clone();
    list.connect_row_activated(move |_, row| {
        let path = usize::try_from(row.index())
            .ok()
            .and_then(|index| paths.get(index));
        if let Some(path) = path {
            tx.send(Msg::FilesOffered(vec![path.clone()]));
        }
    });
    list
}

fn quick_actions(app: Option<&gtk4::Application>) -> gtk4::ListBox {
    let list = sidebar_list();
    for (icon, label, action) in [
        (
            "software-update-available-symbolic",
            "menu_check_updates",
            "win.check-updates",
        ),
        (
            "emblem-system-symbolic",
            "menu_preferences",
            "win.preferences",
        ),
        ("input-keyboard-symbolic", "menu_shortcuts", "win.shortcuts"),
        ("help-about-symbolic", "sidebar_about", "win.about"),
    ] {
        let label = t(label);
        let row = sidebar_row(Some(icon), &label, None);
        row.set_action_name(Some(action));
        let shortcut = app
            .and_then(|app| app.accels_for_action(action).into_iter().next())
            .and_then(gtk4::accelerator_parse)
            .map(|(key, modifiers)| gtk4::accelerator_get_label(key, modifiers));
        row.set_tooltip_text(Some(&match shortcut {
            Some(shortcut) => format!("{label} ({shortcut})"),
            None => label,
        }));
        list.append(&row);
    }
    list
}

/// Which system programs were found, and how much space the apps take up.
fn readiness(model: &Model, storage: &gtk4::Label) -> gtk4::Box {
    let content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(6)
        .css_classes(["readiness"])
        .build();
    let line = |name: &str, value: &gtk4::Widget| {
        let line = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let name = gtk4::Label::builder()
            .label(name)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["dim-label"])
            .build();
        line.append(&name);
        line.append(value);
        content.append(&line);
        line
    };
    for tool in SystemTool::all(model) {
        let icon = tool_icon(tool);
        let status = tool.status();
        set_accessible_label(&icon, &status);
        line(tool.name, icon.upcast_ref()).set_tooltip_text(Some(&status));
    }
    line(&t("sidebar_storage"), storage.upcast_ref());
    content
}

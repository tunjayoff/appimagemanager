use crate::state::model::{AppEntry, Model, ScanState};
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::{
    IconSource, StorageUsage, SystemTool, display_path, format_bytes, leftover_label, missing_parts,
};
use crate::widgets::storage_bar::storage_bar;
use crate::widgets::{action_row, clamped_page, icon_button, icon_image, note_row, tool_icon};
use aim_core::i18n::{t, tf};
use aim_core::model::LeftoverItem;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

#[derive(Debug)]
pub struct MaintenancePage {
    pub root: gtk4::ScrolledWindow,
    /// Never shown. Rows are rebuilt all the time, so their buttons copy the orientation of this
    /// box, which the window changes when it is too narrow for buttons next to each other.
    pub row_buttons: gtk4::Box,
    content: gtk4::Box,
    clean: gtk4::Button,
    tx: Tx,
}

impl MaintenancePage {
    pub fn new(model: &Model, tx: &Tx) -> Self {
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 24);
        let clean = gtk4::Button::builder()
            .valign(gtk4::Align::Center)
            .css_classes(["destructive-action"])
            .build();
        let sender = tx.clone();
        clean.connect_clicked(move |_| sender.send(Msg::RequestCleanup));
        let page = Self {
            root: clamped_page(&content, 760),
            row_buttons: gtk4::Box::new(gtk4::Orientation::Horizontal, 0),
            content,
            clean,
            tx: tx.clone(),
        };
        page.sync(model);
        page
    }

    pub fn sync(&self, model: &Model) {
        let scroll = self.root.vadjustment().value();
        while let Some(child) = self.content.first_child() {
            self.content.remove(&child);
        }
        self.content
            .append(&storage_bar(StorageUsage::of(&model.apps)));
        if let Some(broken) = self.broken_apps(model) {
            self.content.append(&broken);
        }
        self.content.append(&self.leftovers(model));
        self.content.append(&environment(model));
        self.sync_selection(model);
        self.root.vadjustment().set_value(scroll);
    }

    /// Updates only the button, so the ticked checkbox keeps the focus.
    pub fn sync_selection(&self, model: &Model) {
        let selected = model.maintenance.selected();
        let size: u64 = selected.iter().map(|item| item.size_bytes).sum();
        self.clean.set_label(&tf(
            "btn_clean_selected",
            &[
                ("count", &selected.len().to_string()),
                ("size", &format_bytes(size)),
            ],
        ));
        self.clean.set_visible(!selected.is_empty());
        self.clean.set_sensitive(model.jobs.is_idle());
    }

    fn broken_apps(&self, model: &Model) -> Option<adw::PreferencesGroup> {
        let mut broken = model
            .apps
            .iter()
            .filter(|app| !app.health.is_ok())
            .peekable();
        broken.peek()?;
        let group = adw::PreferencesGroup::builder()
            .title(t("maint_broken"))
            .build();
        for app in broken {
            let busy = model.jobs.busy(app.record.id).is_some();
            group.add(&self.broken_row(app, busy));
        }
        Some(group)
    }

    fn broken_row(&self, app: &AppEntry, busy: bool) -> adw::ActionRow {
        let id = app.record.id;
        let missing = tf("detail_missing", &[("parts", &missing_parts(app))]);
        let row = action_row(&app.record.name, &missing);
        row.add_prefix(&icon_image(&IconSource::for_app(&app.record), 32));
        row.set_activatable(true);
        let tx = self.tx.clone();
        row.connect_activated(move |_| tx.send(Msg::OpenApp(id)));

        let buttons = gtk4::Box::builder()
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .valign(gtk4::Align::Center)
            .build();
        self.row_buttons
            .bind_property("orientation", &buttons, "orientation")
            .sync_create()
            .build();
        let button = |label: &str, msg: fn(uuid::Uuid) -> Msg| {
            let button = gtk4::Button::builder()
                .label(t(label))
                .sensitive(!busy)
                .build();
            let tx = self.tx.clone();
            button.connect_clicked(move |_| tx.send(msg(id)));
            buttons.append(&button);
        };
        if app.can_self_repair() {
            button("btn_repair", Msg::Repair);
        } else {
            button("btn_choose_file", Msg::PickUpgradeFile);
        }
        button("btn_remove", Msg::RequestUninstall);
        row.add_suffix(&buttons);
        row
    }

    fn leftovers(&self, model: &Model) -> adw::PreferencesGroup {
        let maintenance = &model.maintenance;
        let group = adw::PreferencesGroup::builder()
            .title(t("maint_cleanable"))
            .description(t("maint_cleanable_desc"))
            .build();
        let controls = gtk4::Box::builder().spacing(6).build();
        let scanning = maintenance.scan == ScanState::Scanning;
        if scanning {
            controls.append(&gtk4::Spinner::builder().spinning(true).build());
        } else {
            let rescan = icon_button("view-refresh-symbolic", &t("btn_scan"));
            rescan.set_sensitive(model.jobs.is_idle());
            let tx = self.tx.clone();
            rescan.connect_clicked(move |_| tx.send(Msg::Rescan));
            controls.append(&rescan);
        }
        if let Some(parent) = self.clean.parent().and_downcast::<gtk4::Box>() {
            parent.remove(&self.clean);
        }
        controls.append(&self.clean);
        group.set_header_suffix(Some(&controls));

        if !model.jobs.is_idle() {
            group.add(&note_row(
                "dialog-information-symbolic",
                &t("maint_wait_for_jobs"),
            ));
        }
        if let ScanState::Failed(e) = &maintenance.scan {
            let row = action_row(&t("maint_scan_failed"), &e.message);
            row.set_tooltip_text(Some(&e.to_string()));
            row.add_prefix(&gtk4::Image::from_icon_name("dialog-warning-symbolic"));
            group.add(&row);
        } else if maintenance.items.is_empty() {
            match maintenance.scan {
                ScanState::Ready => {
                    group.add(&note_row("object-select-symbolic", &t("maint_empty")));
                }
                _ if model.jobs.is_idle() => {
                    group.add(&note_row("system-search-symbolic", &t("maint_scanning")));
                }
                _ => {}
            }
        }
        for item in &maintenance.items {
            let checked = maintenance.checked.contains(&item.path);
            group.add(&self.leftover_row(item, checked, model));
        }
        group
    }

    fn leftover_row(&self, item: &LeftoverItem, checked: bool, model: &Model) -> adw::ActionRow {
        let subtitle = format!(
            "{} · {}\n{}",
            leftover_label(item),
            format_bytes(item.size_bytes),
            display_path(&item.path, &model.paths.home_dir)
        );
        let row = action_row(&item.label, &subtitle);
        let check = gtk4::CheckButton::builder()
            .active(checked)
            .valign(gtk4::Align::Center)
            .build();
        let (tx, path) = (self.tx.clone(), item.path.clone());
        check.connect_toggled(move |check| {
            tx.send(Msg::ToggleLeftover(path.clone(), check.is_active()));
        });
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        let badge = if item.requires_root {
            Some(("maint_badge_system", "maint_badge_system_desc"))
        } else if item.is_auto_cleanable() {
            None
        } else {
            Some(("maint_badge_unknown", "maint_badge_unknown_desc"))
        };
        if let Some((text, description)) = badge {
            let label = gtk4::Label::builder()
                .label(t(text))
                .tooltip_text(t(description))
                .valign(gtk4::Align::Center)
                .css_classes(["pill-status", "caution", "warning"])
                .build();
            row.add_suffix(&label);
        }
        row
    }
}

/// Availability of the system tools that some features need.
fn environment(model: &Model) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(t("maint_system"))
        .build();
    for tool in SystemTool::all(model) {
        let row = action_row(tool.name, &tool.status());
        row.add_suffix(&tool_icon(tool));
        group.add(&row);
    }
    group
}

use super::{close_button, dialog_page};
use crate::state::install::{InstallSession, ItemStatus, QueueItem, UpgradeKind};
use crate::state::model::Model;
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::{
    block_reason, format_bytes, install_block_text, superseded_text, tn,
};
use crate::widgets::{action_row, embedded_icon, icon_button, remove_children};
use aim_core::i18n::{t, tf};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

/// All offered files with their individual state.
#[derive(Debug)]
pub struct QueuePage {
    pub page: adw::NavigationPage,
    list: gtk4::ListBox,
    install: gtk4::Button,
    tx: Tx,
}

impl QueuePage {
    pub fn new(dialog: &adw::Dialog, tx: &Tx) -> Self {
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .valign(gtk4::Align::Start)
            .css_classes(["boxed-list"])
            .build();
        let content = crate::widgets::clamped_page(&list, 520);
        let (page, header) = dialog_page(&t("install_title_many"), "queue", &content);
        header.pack_start(&close_button(dialog, "btn_cancel"));
        let install = gtk4::Button::builder()
            .css_classes(["suggested-action"])
            .build();
        let sender = tx.clone();
        install.connect_clicked(move |_| sender.send(Msg::InstallAll));
        header.pack_end(&install);
        Self {
            page,
            list,
            install,
            tx: tx.clone(),
        }
    }

    pub fn sync(&self, model: &Model, session: &InstallSession) {
        let ready = session
            .items
            .iter()
            .filter(|item| model.is_installable(item) && model.superseded_by(item).is_none())
            .count();
        self.install.set_label(&tn("btn_install_count", ready));
        self.install.set_sensitive(ready > 0);
        remove_children(&self.list);
        for item in &session.items {
            self.list.append(&self.row(model, item));
        }
    }

    fn row(&self, model: &Model, item: &QueueItem) -> adw::ActionRow {
        let row = action_row(&item.title(), &subtitle(model, item));
        row.set_title_lines(1);
        let path = item.path.display();
        row.set_tooltip_text(Some(&match &item.status {
            ItemStatus::Invalid(e) | ItemStatus::Failed(e) => format!("{path}\n\n{e}"),
            _ => path.to_string(),
        }));
        if let Some(meta) = &item.meta {
            row.add_prefix(&embedded_icon(meta, 32));
        } else {
            row.add_prefix(
                &gtk4::Image::builder()
                    .icon_name("application-x-executable")
                    .pixel_size(32)
                    .build(),
            );
        }
        let state_icon = |icon: &str, class: &str| {
            let image = gtk4::Image::from_icon_name(icon);
            image.add_css_class(class);
            row.add_suffix(&image);
        };
        let blocked = model.install_block(item).is_some() || model.superseded_by(item).is_some();
        match &item.status {
            ItemStatus::Inspecting | ItemStatus::Installing => {
                row.add_suffix(&gtk4::Spinner::builder().spinning(true).build());
            }
            ItemStatus::Invalid(_) | ItemStatus::Failed(_) => {
                state_icon("dialog-error-symbolic", "error");
            }
            ItemStatus::Ready if blocked => state_icon("dialog-warning-symbolic", "warning"),
            ItemStatus::Installed(_) => state_icon("object-select-symbolic", "success"),
            ItemStatus::Ready | ItemStatus::Waiting | ItemStatus::Skipped => {}
        }
        if !item.status.was_started() {
            let label = tf("queue_remove", &[("name", &item.title())]);
            let remove = icon_button("window-close-symbolic", &label);
            let (tx, id) = (self.tx.clone(), item.id);
            remove.connect_clicked(move |_| tx.send(Msg::RemoveItem(id)));
            row.add_suffix(&remove);
        }
        if item.status == ItemStatus::Ready {
            row.add_suffix(&gtk4::Image::from_icon_name("go-next-symbolic"));
            row.set_activatable(true);
            let (tx, id) = (self.tx.clone(), item.id);
            row.connect_activated(move |_| tx.send(Msg::ReviewItem(id)));
        }
        row
    }

    /// The queue is not visible during a run, so only its button needs to follow.
    pub fn sync_progress(&self, session: &InstallSession) {
        if session.is_running() {
            self.install.set_sensitive(false);
        }
    }
}

fn subtitle(model: &Model, item: &QueueItem) -> String {
    match &item.status {
        ItemStatus::Inspecting => t("status_inspecting"),
        ItemStatus::Invalid(e) | ItemStatus::Failed(e) => e.message.clone(),
        ItemStatus::Waiting => t("status_queued"),
        ItemStatus::Installing => t("status_working"),
        ItemStatus::Installed(_) => t("stage_done"),
        ItemStatus::Skipped => t("status_skipped"),
        ItemStatus::Ready => {
            let Some(meta) = &item.meta else {
                return String::new();
            };
            if let Some(block) = model.install_block(item) {
                return install_block_text(&block, meta);
            }
            if let Some(newer) = model.superseded_by(item) {
                return superseded_text(newer);
            }
            let new = meta.version.as_deref().unwrap_or_default();
            let installed = model
                .installed_counterpart(item)
                .map(|app| app.record.version.as_str())
                .unwrap_or_default();
            let kind = match model.upgrade_kind(item) {
                UpgradeKind::New => new.to_owned(),
                UpgradeKind::Newer => format!("{} {installed} → {new}", t("queue_upgrade")),
                UpgradeKind::Older => format!("{} {installed} → {new}", t("queue_downgrade")),
                UpgradeKind::Identical => t("queue_identical"),
                UpgradeKind::SameVersion | UpgradeKind::Unknown => t("queue_replace"),
            };
            let size = format_bytes(meta.file_size);
            let mut parts = vec![kind, size];
            parts.retain(|part| !part.is_empty());
            // A mode that was asked for but does not work with this file should not go unnoticed.
            let wanted = item
                .mode
                .clone()
                .unwrap_or_else(|| model.settings.default_install_mode.to_install_mode());
            if let Some(block) = crate::state::install::ModeChoice::of(&wanted)
                .blocked(meta.format, model.system.has_pkexec)
            {
                parts.push(block_reason(block));
            }
            parts.join(" · ")
        }
    }
}

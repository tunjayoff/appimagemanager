use super::{close_button, dialog_page};
use crate::state::install::{
    InstallSession, InstalledItem, ItemId, ItemStatus, Original, QueueItem, stages_for,
};
use crate::state::model::{JobProgress, Model};
use crate::state::msg::{Msg, Tx};
use crate::state::update::install_summary;
use crate::state::view_model::{display_version, known_fraction};
use crate::widgets::stage_list::StageList;
use crate::widgets::{
    action_row, centered_label, clamped_page, embedded_icon, error_explanation,
    set_accessible_label, set_progress, wrapped_label,
};
use aim_core::i18n::{t, tf};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

/// Steps of the running installation, then its result.
#[derive(Debug)]
pub struct ProgressPage {
    pub page: adw::NavigationPage,
    /// "running" or "finished"
    stack: gtk4::Stack,
    title: gtk4::Label,
    position: gtk4::Label,
    stages: adw::Bin,
    stage_list: Option<(ItemId, StageList)>,
    bar: gtk4::ProgressBar,
    skip: gtk4::Button,
    finished: gtk4::Box,
    dialog: adw::Dialog,
    tx: Tx,
}

impl ProgressPage {
    pub fn new(dialog: &adw::Dialog, tx: &Tx) -> Self {
        let title = wrapped_label("", &["title-2"]);
        let position = wrapped_label("", &["dim-label", "numeric"]);
        let stages = adw::Bin::new();
        let bar = gtk4::ProgressBar::new();
        let background = close_button(dialog, "btn_background");
        let skip = gtk4::Button::with_label(&t("btn_skip_remaining"));
        let sender = tx.clone();
        skip.connect_clicked(move |_| sender.send(Msg::SkipRemaining));
        for button in [&background, &skip] {
            button.add_css_class("pill");
            button.set_halign(gtk4::Align::Center);
        }
        let running = gtk4::Box::new(gtk4::Orientation::Vertical, 18);
        let heading = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        heading.append(&title);
        heading.append(&position);
        running.append(&heading);
        running.append(&stages);
        running.append(&bar);
        running.append(&background);
        running.append(&skip);

        let finished = gtk4::Box::new(gtk4::Orientation::Vertical, 18);
        let stack = gtk4::Stack::new();
        stack.add_named(&clamped_page(&running, 460), Some("running"));
        stack.add_named(&clamped_page(&finished, 460), Some("finished"));
        let (page, _) = dialog_page(&t("install_title"), "progress", &stack);
        Self {
            page,
            stack,
            title,
            position,
            stages,
            stage_list: None,
            bar,
            skip,
            finished,
            dialog: dialog.clone(),
            tx: tx.clone(),
        }
    }

    pub fn sync(&mut self, model: &Model, session: &InstallSession) {
        let started: Vec<&QueueItem> = session
            .items
            .iter()
            .filter(|item| item.status.was_started())
            .collect();
        if started.is_empty() {
            return;
        }
        if let Some(current) = session.current() {
            self.stack.set_visible_child_name("running");
            self.title
                .set_label(&tf("installing_named", &[("name", &current.title())]));
            let finished = started
                .iter()
                .filter(|item| !item.status.is_pending())
                .count();
            self.position.set_visible(started.len() > 1);
            self.position.set_label(&tf(
                "install_position",
                &[
                    ("current", &(finished + 1).to_string()),
                    ("total", &started.len().to_string()),
                ],
            ));
            let waiting = |item: &&QueueItem| item.status == ItemStatus::Waiting;
            self.skip.set_visible(started.iter().any(waiting));
            if self.stage_list.as_ref().map(|(id, _)| *id) != Some(current.id) {
                let previous = model
                    .installed_counterpart(current)
                    .map(|app| &app.record.install_mode);
                let stages = StageList::new(&stages_for(&model.item_mode(current), previous));
                self.stages.set_child(Some(&stages.root));
                self.stage_list = Some((current.id, stages));
            }
            self.sync_progress(model, session);
        } else {
            self.stage_list = None;
            self.show_result(session, &started);
        }
    }

    pub fn sync_progress(&self, model: &Model, session: &InstallSession) {
        let Some(current) = session.current() else {
            return;
        };
        let progress = job_progress(model, current.id);
        if let Some((_, stages)) = &self.stage_list {
            stages.sync(progress);
        }
        set_progress(&self.bar, progress.and_then(known_fraction));
    }

    fn show_result(&self, session: &InstallSession, started: &[&QueueItem]) {
        while let Some(child) = self.finished.first_child() {
            self.finished.remove(&child);
        }
        match started {
            [item] => self.show_single(item, session),
            _ => self.show_many(session),
        }
        self.stack.set_visible_child_name("finished");
    }

    fn show_single(&self, item: &QueueItem, session: &InstallSession) {
        match (&item.status, &item.meta) {
            (ItemStatus::Installed(done), Some(meta)) => {
                self.finished.append(&embedded_icon(meta, 96));
                let title = centered_label(&install_summary(session), &["title-2"]);
                self.finished.append(&title);
                if let Some(version) = display_version(&done.version) {
                    let version = tf("version_named", &[("version", version)]);
                    self.finished
                        .append(&centered_label(&version, &["dim-label"]));
                }
                let launch = gtk4::Button::builder()
                    .label(t("btn_launch"))
                    .css_classes(["pill", "suggested-action"])
                    .build();
                let (tx, app, dialog) = (self.tx.clone(), done.app_id, self.dialog.downgrade());
                launch.connect_clicked(move |_| {
                    tx.send(Msg::Launch(app));
                    if let Some(dialog) = dialog.upgrade() {
                        dialog.close();
                    }
                });
                self.append_buttons(Some(&launch));
                if let Some(trash) = self.trash_button(item.id, done) {
                    self.finished.append(&trash);
                }
            }
            (status, _) => {
                let icon = gtk4::Image::builder()
                    .icon_name("dialog-error-symbolic")
                    .pixel_size(64)
                    .css_classes(["error"])
                    .build();
                self.finished.append(&icon);
                let title = centered_label(&install_summary(session), &["title-2"]);
                self.finished.append(&title);
                if let ItemStatus::Failed(e) = status {
                    self.finished.append(&error_explanation(e));
                }
                self.append_buttons(None);
            }
        }
    }

    fn show_many(&self, session: &InstallSession) {
        let title = centered_label(&install_summary(session), &["title-2"]);
        self.finished.append(&title);
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        for item in &session.items {
            let (subtitle, icon, class) = match &item.status {
                ItemStatus::Installed(done) => (
                    display_version(&done.version)
                        .unwrap_or_default()
                        .to_owned(),
                    "object-select-symbolic",
                    "success",
                ),
                ItemStatus::Failed(e) | ItemStatus::Invalid(e) => {
                    (e.message.clone(), "dialog-error-symbolic", "error")
                }
                _ => (
                    t("status_skipped"),
                    "dialog-information-symbolic",
                    "dim-label",
                ),
            };
            let row = action_row(&item.title(), &subtitle);
            if let ItemStatus::Failed(e) | ItemStatus::Invalid(e) = &item.status {
                row.set_tooltip_text(Some(&e.to_string()));
            }
            let image = gtk4::Image::from_icon_name(icon);
            image.add_css_class(class);
            row.add_prefix(&image);
            if let ItemStatus::Installed(done) = &item.status
                && let Some(trash) = self.trash_button(item.id, done)
            {
                let label = trash.label().unwrap_or_default();
                trash.set_icon_name("user-trash-symbolic");
                trash.set_tooltip_text(Some(&label));
                set_accessible_label(&trash, &label);
                row.add_suffix(&trash);
            }
            list.append(&row);
        }
        self.finished.append(&list);
        self.append_buttons(None);
    }

    fn append_buttons(&self, primary: Option<&gtk4::Button>) {
        let done = close_button(&self.dialog, "btn_done");
        done.add_css_class("pill");
        let buttons = gtk4::Box::builder()
            .spacing(12)
            .halign(gtk4::Align::Center)
            .build();
        buttons.append(&done);
        if let Some(primary) = primary {
            buttons.append(primary);
        } else {
            done.add_css_class("suggested-action");
        }
        self.finished.append(&buttons);
    }

    /// The download is a leftover copy once the app is installed elsewhere.
    fn trash_button(&self, id: ItemId, done: &InstalledItem) -> Option<gtk4::Button> {
        let label = match done.original {
            Original::InUse => return None,
            Original::Removable | Original::Trashing => t("btn_trash_original"),
            Original::Trashed => t("toast_trashed"),
        };
        let button = gtk4::Button::builder()
            .label(label)
            .tooltip_text(t("btn_trash_original_desc"))
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .sensitive(done.original == Original::Removable)
            .css_classes(["flat"])
            .build();
        let tx = self.tx.clone();
        button.connect_clicked(move |_| tx.send(Msg::TrashOriginal(id)));
        Some(button)
    }
}

fn job_progress(model: &Model, item: ItemId) -> Option<JobProgress> {
    model
        .jobs
        .running
        .values()
        .find(|running| running.job.item == Some(item))
        .and_then(|running| running.progress)
}

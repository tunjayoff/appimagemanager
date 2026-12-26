use super::{action_row, icon_button};
use crate::state::model::Model;
use crate::state::msg::{Msg, ProfileEdit, Tx};
use crate::state::view_model::{FolderIssue, display_path, folder_issue, shareable_folders};
use aim_core::i18n::{t, tf};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use uuid::Uuid;

/// Folders a sandboxed app may write to.
#[derive(Debug)]
pub struct PathListEditor {
    pub group: adw::PreferencesGroup,
    rows: Vec<adw::ActionRow>,
    app: Uuid,
    tx: Tx,
}

impl PathListEditor {
    pub fn new(app: Uuid, model: &Model, tx: &Tx) -> Self {
        let group = adw::PreferencesGroup::builder()
            .title(t("sandbox_folders"))
            .description(t("sandbox_folders_desc"))
            .build();
        let add = icon_button("list-add-symbolic", &t("sandbox_folder_add"));
        let sender = tx.clone();
        add.connect_clicked(move |_| sender.send(Msg::PickRwFolders(app)));
        group.set_header_suffix(Some(&add));
        let mut editor = Self {
            group,
            rows: Vec::new(),
            app,
            tx: tx.clone(),
        };
        editor.sync(model);
        editor
    }

    pub fn sync(&mut self, model: &Model) {
        for row in self.rows.drain(..) {
            self.group.remove(&row);
        }
        let Some(draft) = model.drafts.get(&self.app) else {
            return;
        };
        let app = self.app;
        let home = &model.paths.home_dir;
        for folder in &draft.values.sandbox.extra_rw_paths {
            let shown = display_path(folder, home);
            let row = action_row(&shown, "");
            row.add_prefix(&gtk4::Image::from_icon_name("folder-symbolic"));
            if let Some(issue) = folder_issue(folder, home) {
                row.set_subtitle(&t(match issue {
                    FolderIssue::Missing => "sandbox_folder_missing",
                    FolderIssue::ExposesHome => "sandbox_folder_home",
                }));
                let icon = gtk4::Image::from_icon_name("dialog-warning-symbolic");
                icon.add_css_class("warning");
                row.add_suffix(&icon);
            }
            let label = tf("sandbox_folder_remove", &[("path", &shown)]);
            let remove = icon_button("user-trash-symbolic", &label);
            let (tx, folder) = (self.tx.clone(), folder.clone());
            remove.connect_clicked(move |_| {
                let edit = ProfileEdit::RemoveFolder(folder.clone());
                tx.send(Msg::EditProfile(app, edit));
            });
            row.add_suffix(&remove);
            self.add(row);
        }

        // Data the app already has outside the sandbox and would otherwise seem to have lost.
        for folder in shareable_folders(model, app) {
            let row = action_row(&display_path(&folder, home), &t("sandbox_folder_suggested"));
            row.add_prefix(&gtk4::Image::from_icon_name("folder-symbolic"));
            row.add_css_class("suggestion");
            let share = gtk4::Button::builder()
                .label(t("btn_share"))
                .valign(gtk4::Align::Center)
                .build();
            let tx = self.tx.clone();
            share.connect_clicked(move |_| {
                let edit = ProfileEdit::AddFolders(vec![folder.clone()]);
                tx.send(Msg::EditProfile(app, edit));
            });
            row.add_suffix(&share);
            self.add(row);
        }
    }

    fn add(&mut self, row: adw::ActionRow) {
        self.group.add(&row);
        self.rows.push(row);
    }
}

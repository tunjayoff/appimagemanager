use super::confirm::destructive_dialog;
use crate::state::model::Model;
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::{display_path, format_bytes};
use crate::widgets::{action_row, remove_children, wrapped_label};
use aim_core::i18n::{t, tf};
use aim_core::model::InstallMode;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use uuid::Uuid;

/// Asks before uninstalling and offers the app's data folders, none of them preselected.
#[derive(Debug)]
pub struct UninstallDialog {
    pub dialog: adw::AlertDialog,
    app: Uuid,
    data: gtk4::Box,
    list: gtk4::ListBox,
    filled: bool,
    tx: Tx,
}

impl UninstallDialog {
    pub fn new(app: Uuid, model: &Model, tx: &Tx) -> Option<Self> {
        let record = &model.app(app)?.record;
        let file = display_path(&record.install_path, &model.paths.home_dir);
        let body = match record.install_mode {
            InstallMode::RegisterInPlace => tf("uninstall_body_in_place", &[("path", &file)]),
            InstallMode::ExtractSystem => {
                format!("{} {}", t("uninstall_body"), t("needs_password"))
            }
            _ => t("uninstall_body"),
        };
        let heading = tf("uninstall_title", &[("name", &record.name)]);
        let dialog = destructive_dialog(&heading, &body, &t("btn_uninstall"));

        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let scroller = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(220)
            .child(&list)
            .build();
        let data = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .visible(false)
            .build();
        data.append(&wrapped_label(&t("uninstall_data"), &["heading"]));
        data.append(&wrapped_label(
            &t("uninstall_data_desc"),
            &["caption", "dim-label"],
        ));
        data.append(&scroller);
        dialog.set_extra_child(Some(&data));

        let sender = tx.clone();
        dialog.connect_response(None, move |_, response| {
            sender.send(if response == "confirm" {
                Msg::UninstallConfirmed
            } else {
                Msg::UninstallCancelled
            });
        });
        let mut this = Self {
            dialog,
            app,
            data,
            list,
            filled: false,
            tx: tx.clone(),
        };
        this.sync(model);
        Some(this)
    }

    /// Fills in the data folders once they have been found and measured.
    pub fn sync(&mut self, model: &Model) {
        let Some(items) = model.user_data.get(&self.app).filter(|_| !self.filled) else {
            return;
        };
        self.filled = true;
        remove_children(&self.list);
        for item in items {
            let row = action_row(
                &display_path(&item.path, &model.paths.home_dir),
                &format_bytes(item.size_bytes),
            );
            let check = gtk4::CheckButton::builder()
                .valign(gtk4::Align::Center)
                .build();
            let (tx, path) = (self.tx.clone(), item.path.clone());
            check.connect_toggled(move |check| {
                tx.send(Msg::TogglePurge(path.clone(), check.is_active()));
            });
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            self.list.append(&row);
        }
        self.data.set_visible(!items.is_empty());
    }
}

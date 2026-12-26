use super::{action_row, icon_button};
use crate::state::model::RecentFile;
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::{format_age, format_bytes};
use aim_core::i18n::{t, tf};
use chrono::Local;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::path::PathBuf;

/// AppImages found in Downloads and on the desktop, or `None` if there are none.
///
/// `compact` replaces the button labels with icons, for use in a popover.
pub fn recent_list(files: &[&RecentFile], compact: bool, tx: &Tx) -> Option<adw::PreferencesGroup> {
    if files.is_empty() {
        return None;
    }
    let group = adw::PreferencesGroup::builder()
        .title(t("recent_title"))
        .build();
    if files.len() > 1 {
        let all = gtk4::Button::builder()
            .label(t("btn_inspect_all"))
            .valign(gtk4::Align::Center)
            .css_classes(["flat"])
            .build();
        let paths: Vec<PathBuf> = files.iter().map(|file| file.path.clone()).collect();
        let tx = tx.clone();
        all.connect_clicked(move |button| {
            close_popover(button);
            tx.send(Msg::FilesOffered(paths.clone()));
        });
        group.set_header_suffix(Some(&all));
    }
    for file in files {
        let details = format!(
            "{} · {}",
            format_bytes(file.size),
            format_age(file.modified, Local::now())
        );
        let row = action_row(&file.name, &details);
        row.set_title_lines(1);
        row.set_tooltip_text(Some(&file.path.display().to_string()));
        let label = tf("inspect_named", &[("name", &file.name)]);
        let button = if compact {
            icon_button("go-next-symbolic", &label)
        } else {
            row.add_prefix(&gtk4::Image::from_icon_name(
                "application-x-executable-symbolic",
            ));
            let button = gtk4::Button::builder()
                .label(t("btn_inspect"))
                .valign(gtk4::Align::Center)
                .build();
            super::set_accessible_label(&button, &label);
            button
        };
        let (tx, path) = (tx.clone(), file.path.clone());
        button.connect_clicked(move |button| {
            close_popover(button);
            tx.send(Msg::FilesOffered(vec![path.clone()]));
        });
        row.add_suffix(&button);
        row.set_activatable_widget(Some(&button));
        group.add(&row);
    }
    Some(group)
}

fn close_popover(widget: &impl IsA<gtk4::Widget>) {
    if let Some(popover) = widget
        .ancestor(gtk4::Popover::static_type())
        .and_downcast::<gtk4::Popover>()
    {
        popover.popdown();
    }
}

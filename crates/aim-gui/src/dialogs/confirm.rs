use crate::state::msg::{Msg, Tx, UnsavedEdits};
use crate::state::view_model::{close_text, display_path, format_bytes, tn};
use crate::widgets::{action_row, wrapped_label};
use aim_core::i18n::{t, tf};
use aim_core::model::LeftoverItem;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Asks before quitting interrupts running installations.
pub fn close_dialog(jobs: usize, edits: UnsavedEdits, tx: &Tx) -> adw::AlertDialog {
    let body = close_text(jobs, edits);
    let dialog = destructive_dialog(&t("close_title"), &body, &t("btn_close_anyway"));
    let tx = tx.clone();
    dialog.connect_response(Some("confirm"), move |_, _| tx.send(Msg::CloseConfirmed));
    dialog
}

/// Asks whether a downloaded update with another name is still the same app. Closing the dialog
/// means no.
pub fn rename_dialog(app: Uuid, name: &str, found: &str, tx: &Tx) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::builder()
        .heading(tf("rename_title", &[("name", name)]))
        .body(tf("rename_body", &[("name", name), ("found", found)]))
        .build();
    dialog.add_responses(&[
        ("cancel", &t("btn_cancel")),
        ("confirm", &t("btn_rename_upgrade")),
    ]);
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let tx = tx.clone();
    dialog.connect_response(None, move |_, response| {
        tx.send(Msg::RenameAnswered {
            app,
            same_app: response == "confirm",
        });
    });
    dialog
}

/// Lists exactly what will be deleted.
pub fn cleanup_dialog(items: &[LeftoverItem], home: &Path, tx: &Tx) -> adw::AlertDialog {
    let needs_password = items.iter().any(|item| item.requires_root);
    let mut body = t("cleanup_body");
    if needs_password {
        body = format!("{body} {}", t("needs_password"));
    }
    let dialog = destructive_dialog(&tn("cleanup_title", items.len()), &body, &t("btn_delete"));
    let list = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    for item in items {
        let row = action_row(
            &display_path(&item.path, home),
            &format_bytes(item.size_bytes),
        );
        row.set_activatable(false);
        list.append(&row);
    }
    dialog.set_extra_child(Some(&scroller(&list)));

    let paths: Vec<PathBuf> = items.iter().map(|item| item.path.clone()).collect();
    let tx = tx.clone();
    dialog.connect_response(Some("confirm"), move |_, _| {
        tx.send(Msg::CleanupConfirmed(paths.clone()));
    });
    dialog
}

/// The full text of an error, which can be copied into a bug report.
pub fn details_dialog(heading: &str, body: &str, tx: &Tx) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::builder().heading(heading).build();
    let text = wrapped_label(body, &[]);
    text.set_selectable(true);
    text.set_focusable(false);
    dialog.set_extra_child(Some(&scroller(&text)));
    dialog.add_responses(&[("copy", &t("btn_copy")), ("close", &t("btn_close"))]);
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    let (tx, body) = (tx.clone(), body.to_owned());
    dialog.connect_response(Some("copy"), move |_, _| {
        tx.send(Msg::CopyText(body.clone()));
    });
    dialog
}

/// An alert whose safe choice is the default.
pub fn destructive_dialog(heading: &str, body: &str, confirm: &str) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .build();
    dialog.add_responses(&[("cancel", &t("btn_cancel")), ("confirm", confirm)]);
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog
}

fn scroller(child: &impl IsA<gtk4::Widget>) -> gtk4::ScrolledWindow {
    gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(260)
        .child(child)
        .build()
}

use super::note_row;
use crate::state::draft::ProfileDraft;
use crate::state::msg::{Msg, ProfileEdit, Tx};
use aim_core::i18n::t;
use gtk4::prelude::*;
use libadwaita as adw;
use uuid::Uuid;

/// Extra command line arguments, quoted like in a shell.
#[derive(Debug)]
pub struct ArgsRow {
    pub entry: adw::EntryRow,
    pub error: adw::ActionRow,
}

impl ArgsRow {
    pub fn new(app: Uuid, draft: &ProfileDraft, tx: &Tx) -> Self {
        let entry = adw::EntryRow::builder()
            .use_markup(false)
            .title(t("detail_extra_args"))
            .text(&draft.values.args)
            .build();
        let tx = tx.clone();
        entry.connect_changed(move |entry| {
            let text = entry.text().to_string();
            tx.send(Msg::EditProfile(app, ProfileEdit::Args(text)));
        });
        let error = note_row("dialog-warning-symbolic", &t("args_unbalanced"));
        error.add_css_class("error");
        let row = Self { entry, error };
        row.sync(draft);
        row
    }

    pub fn sync(&self, draft: &ProfileDraft) {
        let invalid = draft.args_error();
        set_error(&self.entry, invalid);
        self.error.set_visible(invalid);
    }
}

pub fn set_error(widget: &impl IsA<gtk4::Widget>, invalid: bool) {
    if invalid {
        widget.add_css_class("error");
    } else {
        widget.remove_css_class("error");
    }
}

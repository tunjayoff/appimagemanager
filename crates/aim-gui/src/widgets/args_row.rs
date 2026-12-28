use super::note_row;
use crate::state::draft::ProfileDraft;
use crate::state::msg::{Msg, ProfileEdit, Tx};
use aim_core::i18n::t;
use gtk4::accessible;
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
        link_error(&entry, &error);
        let row = Self { entry, error };
        row.sync(draft);
        row
    }

    pub fn sync(&self, draft: &ProfileDraft) {
        let invalid = draft.args_error();
        set_field_error(&self.entry, invalid);
        self.error.set_visible(invalid);
    }
}

/// Lets screen readers find the text that explains why the content of `field` is invalid.
pub fn link_error(
    field: &(impl IsA<gtk4::Editable> + IsA<gtk4::Widget>),
    error: &impl IsA<gtk4::Widget>,
) {
    let error: &gtk4::Accessible = error.upcast_ref::<gtk4::Widget>().upcast_ref();
    for part in accessible_parts(field) {
        part.update_relation(&[accessible::Relation::ErrorMessage(&[error])]);
    }
}

/// Marks a text field for everyone, not just for those who see its colour.
pub fn set_field_error(field: &(impl IsA<gtk4::Editable> + IsA<gtk4::Widget>), invalid: bool) {
    set_error(field, invalid);
    let state = if invalid {
        gtk4::AccessibleInvalidState::True
    } else {
        gtk4::AccessibleInvalidState::False
    };
    for part in accessible_parts(field) {
        part.update_state(&[accessible::State::Invalid(state)]);
    }
}

/// The field, and the text inside it that has the focus.
fn accessible_parts(
    field: &(impl IsA<gtk4::Editable> + IsA<gtk4::Widget>),
) -> impl Iterator<Item = gtk4::Widget> {
    let text = field.delegate().and_dynamic_cast::<gtk4::Widget>().ok();
    std::iter::once(field.clone().upcast()).chain(text)
}

pub fn set_error(widget: &impl IsA<gtk4::Widget>, invalid: bool) {
    if invalid {
        widget.add_css_class("error");
    } else {
        widget.remove_css_class("error");
    }
}

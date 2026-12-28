use super::args_row::{link_error, set_field_error};
use super::{icon_button, remove_children, set_accessible_label};
use crate::state::draft::{EnvRow, EnvRowId, ProfileDraft};
use crate::state::msg::{EnvFocus, Msg, ProfileEdit, Tx};
use crate::state::view_model::env_issue_text;
use aim_core::i18n::t;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use uuid::Uuid;

/// Settings that commonly fix display problems.
const PRESETS: [(&str, &str); 4] = [
    ("GDK_BACKEND", "x11"),
    ("QT_SCALE_FACTOR", "1.5"),
    ("ELECTRON_OZONE_PLATFORM_HINT", "auto"),
    ("LC_ALL", "C.UTF-8"),
];

/// Environment variables as pairs of entries.
#[derive(Debug)]
pub struct EnvEditor {
    pub group: adw::PreferencesGroup,
    list: gtk4::ListBox,
    rows: Vec<RowWidgets>,
    app: Uuid,
    tx: Tx,
}

#[derive(Debug)]
struct RowWidgets {
    id: EnvRowId,
    key: gtk4::Entry,
    value: gtk4::Entry,
    issue: gtk4::Label,
}

impl EnvEditor {
    pub fn new(app: Uuid, draft: &ProfileDraft, tx: &Tx) -> Self {
        let group = adw::PreferencesGroup::builder()
            .title(t("detail_env"))
            .description(t("detail_env_desc"))
            .build();
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        group.add(&list);

        let buttons = gtk4::Box::builder()
            .spacing(4)
            .valign(gtk4::Align::Center)
            .build();
        buttons.append(&presets_button(app, tx));
        let add = icon_button("list-add-symbolic", &t("env_add"));
        let sender = tx.clone();
        add.connect_clicked(move |_| {
            sender.send(Msg::EditProfile(app, ProfileEdit::EnvAdd { after: None }));
        });
        buttons.append(&add);
        group.set_header_suffix(Some(&buttons));

        let mut editor = Self {
            group,
            list,
            rows: Vec::new(),
            app,
            tx: tx.clone(),
        };
        editor.set_rows(draft, None);
        editor
    }

    /// Recreates the rows after one was added, removed or split.
    pub fn set_rows(&mut self, draft: &ProfileDraft, focus: Option<EnvFocus>) {
        remove_children(&self.list);
        self.rows = draft
            .values
            .env
            .iter()
            .map(|row| {
                let (widget, handles) = self.build_row(row);
                self.list.append(&widget);
                handles
            })
            .collect();
        self.list.set_visible(!self.rows.is_empty());
        self.sync(draft);
        if let Some(focus) = focus
            && let Some(row) = self.rows.iter().find(|row| row.id == focus.row)
        {
            let entry = if focus.on_value { &row.value } else { &row.key };
            entry.grab_focus();
            entry.set_position(-1);
        }
    }

    /// Updates the error texts without touching what the user is typing.
    pub fn sync(&self, draft: &ProfileDraft) {
        for (row, issue) in self.rows.iter().zip(draft.env_issues()) {
            set_field_error(&row.key, issue.is_some());
            row.issue.set_visible(issue.is_some());
            if let Some(issue) = issue {
                row.issue.set_label(&env_issue_text(issue));
            }
        }
    }

    fn build_row(&self, row: &EnvRow) -> (gtk4::ListBoxRow, RowWidgets) {
        let id = row.id;
        let entry = |text: &str, label: &str, chars: i32| {
            let entry = gtk4::Entry::builder()
                .text(text)
                .placeholder_text(label)
                .hexpand(true)
                .width_chars(chars)
                .css_classes(["monospace"])
                .build();
            set_accessible_label(&entry, label);
            entry
        };
        let key = entry(&row.key, &t("env_name"), 8);
        let value = entry(&row.value, &t("env_value"), 6);
        let remove = icon_button("user-trash-symbolic", &t("env_remove"));
        let issue = gtk4::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .css_classes(["caption", "error"])
            .build();
        link_error(&key, &issue);

        self.on_edit(&key, move |text| ProfileEdit::EnvKey(id, text));
        self.on_edit(&value, move |text| ProfileEdit::EnvValue(id, text));
        for field in [&key, &value] {
            let (tx, app) = (self.tx.clone(), self.app);
            field.connect_activate(move |_| {
                let edit = ProfileEdit::EnvAdd { after: Some(id) };
                tx.send(Msg::EditProfile(app, edit));
            });
        }
        let (tx, app) = (self.tx.clone(), self.app);
        remove.connect_clicked(move |_| {
            tx.send(Msg::EditProfile(app, ProfileEdit::EnvRemove(id)));
        });

        let fields = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        fields.append(&key);
        fields.append(&value);
        fields.append(&remove);
        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(4)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(12)
            .margin_end(8)
            .build();
        content.append(&fields);
        content.append(&issue);
        let widget = gtk4::ListBoxRow::builder()
            .child(&content)
            .activatable(false)
            .focusable(false)
            .build();
        let handles = RowWidgets {
            id,
            key,
            value,
            issue,
        };
        (widget, handles)
    }

    fn on_edit(&self, entry: &gtk4::Entry, edit: impl Fn(String) -> ProfileEdit + 'static) {
        let (tx, app) = (self.tx.clone(), self.app);
        entry.connect_changed(move |entry| {
            tx.send(Msg::EditProfile(app, edit(entry.text().to_string())));
        });
    }
}

fn presets_button(app: Uuid, tx: &Tx) -> gtk4::MenuButton {
    let popover = gtk4::Popover::builder().css_classes(["menu"]).build();
    let list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    for (key, value) in PRESETS {
        let label = gtk4::Label::builder()
            .label(format!("{key}={value}"))
            .xalign(0.0)
            .css_classes(["monospace"])
            .build();
        let button = gtk4::Button::builder()
            .child(&label)
            .css_classes(["flat"])
            .build();
        let (tx, popover) = (tx.clone(), popover.clone());
        button.connect_clicked(move |_| {
            popover.popdown();
            tx.send(Msg::EditProfile(app, ProfileEdit::EnvPreset(key, value)));
        });
        list.append(&button);
    }
    popover.set_child(Some(&list));
    let button = gtk4::MenuButton::builder()
        .icon_name("view-list-bullet-symbolic")
        .tooltip_text(t("env_presets"))
        .popover(&popover)
        .css_classes(["flat"])
        .build();
    set_accessible_label(&button, &t("env_presets"));
    button
}

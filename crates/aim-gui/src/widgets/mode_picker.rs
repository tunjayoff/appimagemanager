use super::{action_row, note_row};
use crate::state::install::{ModeChoice, QueueItem};
use crate::state::model::Model;
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::{block_reason, choice_description, choice_title, display_path};
use aim_core::i18n::t;
use aim_core::model::{AppImageFormat, InstallMode};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

/// Expandable list of install methods. Collapsed, it shows only the selected one.
#[derive(Debug)]
pub struct ModePicker {
    pub row: adw::ExpanderRow,
    options: Vec<ModeOption>,
    fuse_note: adw::ActionRow,
}

#[derive(Debug)]
struct ModeOption {
    choice: ModeChoice,
    row: adw::ActionRow,
    radio: gtk4::CheckButton,
}

impl ModePicker {
    pub fn new(model: &Model, item: &QueueItem, tx: &Tx) -> Self {
        let row = adw::ExpanderRow::builder()
            .use_markup(false)
            .title(t("install_method"))
            .build();
        row.add_prefix(&gtk4::Image::from_icon_name("folder-symbolic"));
        let format = item
            .meta
            .as_ref()
            .map_or(AppImageFormat::Type2ElfSquashFs, |meta| meta.format);

        let mut options: Vec<ModeOption> = Vec::new();
        for choice in ModeChoice::ALL {
            let blocked = choice.blocked(format, model.system.has_pkexec);
            let subtitle = blocked.map_or_else(|| choice_description(choice), block_reason);
            let option = action_row(&choice_title(choice), &subtitle);
            // The radio only mirrors the model; the row takes the click. That way a cancelled
            // folder dialog cannot leave a wrong option selected.
            let radio = gtk4::CheckButton::builder()
                .can_target(false)
                .focusable(false)
                .valign(gtk4::Align::Center)
                .build();
            radio.set_group(options.first().map(|option| &option.radio));
            option.add_prefix(&radio);
            option.set_activatable(true);
            option.set_sensitive(blocked.is_none());
            let (tx, id) = (tx.clone(), item.id);
            option.connect_activated(move |_| {
                tx.send(match choice {
                    ModeChoice::Library => Msg::SetItemMode(id, InstallMode::Library),
                    ModeChoice::ExtractUser => Msg::SetItemMode(id, InstallMode::ExtractUser),
                    ModeChoice::ExtractSystem => Msg::SetItemMode(id, InstallMode::ExtractSystem),
                    ModeChoice::InPlace => Msg::SetItemMode(id, InstallMode::RegisterInPlace),
                    ModeChoice::Custom => Msg::PickCustomDir(id),
                });
            });
            row.add_row(&option);
            options.push(ModeOption {
                choice,
                row: option,
                radio,
            });
        }
        let picker = Self {
            row,
            options,
            fuse_note: note_row("dialog-information-symbolic", &t("fuse_missing_hint")),
        };
        picker.sync(model, item);
        picker
    }

    pub fn sync(&self, model: &Model, item: &QueueItem) {
        let mode = model.item_mode(item);
        let selected = ModeChoice::of(&mode);
        let mut subtitle = choice_title(selected);
        for option in &self.options {
            option.radio.set_active(option.choice == selected);
            if let (ModeChoice::Custom, InstallMode::Custom { dir }) = (option.choice, &mode) {
                let dir = display_path(dir, &model.paths.home_dir);
                option.row.set_subtitle(&dir);
                subtitle = format!("{subtitle} · {dir}");
            }
        }
        let is_current = model
            .installed_counterpart(item)
            .is_some_and(|app| app.record.install_mode == mode);
        if is_current {
            subtitle = format!("{subtitle} · {}", t("install_method_current"));
        }
        self.row.set_subtitle(&subtitle);
        self.fuse_note
            .set_visible(!model.has_fuse() && !mode.is_extracted());
    }

    /// Shown below the picker, so it is visible while the picker is collapsed.
    pub const fn fuse_note(&self) -> &adw::ActionRow {
        &self.fuse_note
    }
}

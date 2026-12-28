use super::{close_button, dialog_page};
use crate::pages::detail::checksum_row;
use crate::state::error_text::ErrorText;
use crate::state::install::{ItemId, ItemStatus, QueueItem, UpgradeKind};
use crate::state::model::Model;
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::{
    display_path, format_bytes, install_action_label, install_block_text, superseded_text,
};
use crate::widgets::mode_picker::ModePicker;
use crate::widgets::upgrade_card::upgrade_card;
use crate::widgets::{
    centered_label, clamped_page, embedded_icon, error_explanation, property_row, wrapped_label,
};
use aim_core::i18n::{t, tf};
use aim_core::model::{AppImageFormat, AppImageMetadata, AppRecord};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

/// What is inside a file, and how it should be installed.
#[derive(Debug)]
pub struct ReviewPage {
    page: adw::NavigationPage,
    body: adw::Bin,
    cancel: gtk4::Button,
    install: gtk4::Button,
    picker: Option<ModePicker>,
    tx: Tx,
}

impl ReviewPage {
    pub fn new(dialog: &adw::Dialog, item: ItemId, tx: &Tx) -> Self {
        let body = adw::Bin::new();
        let (page, header) = dialog_page(&t("install_title"), "review", &body);
        let cancel = close_button(dialog, "btn_cancel");
        header.pack_start(&cancel);
        let install = gtk4::Button::builder()
            .css_classes(["suggested-action"])
            .build();
        let sender = tx.clone();
        install.connect_clicked(move |_| sender.send(Msg::InstallItem(item)));
        header.pack_end(&install);
        Self {
            page,
            body,
            cancel,
            install,
            picker: None,
            tx: tx.clone(),
        }
    }

    pub const fn page(&self) -> &adw::NavigationPage {
        &self.page
    }

    /// Shows the current state of `item`. As part of a queue, the page only edits the item;
    /// the queue installs it.
    pub fn sync(&mut self, model: &Model, item: &QueueItem, in_queue: bool) {
        let expanded = self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.row.is_expanded());
        self.cancel.set_visible(!in_queue);
        self.install.set_visible(!in_queue);
        self.install.set_sensitive(model.is_installable(item));
        // Comparing versions of two different apps would only confuse.
        let kind = match model.mismatched_target(item) {
            Some(_) => UpgradeKind::New,
            None => model.upgrade_kind(item),
        };
        self.install.set_label(&install_action_label(kind));
        self.picker = None;

        match (&item.status, &item.meta) {
            (ItemStatus::Inspecting, _) => self.body.set_child(Some(&inspecting(item))),
            (ItemStatus::Invalid(e), _) => {
                self.install.set_visible(false);
                self.body.set_child(Some(&invalid(item, e)));
            }
            (_, Some(meta)) => {
                let picker = ModePicker::new(model, item, &self.tx);
                picker.row.set_expanded(expanded);
                let content = ready(model, item, meta, &picker, &self.tx);
                self.body.set_child(Some(&content));
                self.picker = Some(picker);
            }
            _ => {}
        }
    }

    pub fn sync_mode(&self, model: &Model, item: &QueueItem) {
        if let Some(picker) = &self.picker {
            picker.sync(model, item);
        }
    }
}

fn inspecting(item: &QueueItem) -> gtk4::Box {
    let content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .vexpand(true)
        .margin_start(24)
        .margin_end(24)
        .build();
    let spinner = gtk4::Spinner::builder()
        .spinning(true)
        .width_request(32)
        .height_request(32)
        .build();
    let name = gtk4::Label::builder()
        .label(item.file_name())
        .ellipsize(gtk4::pango::EllipsizeMode::Middle)
        .css_classes(["dim-label"])
        .build();
    content.append(&spinner);
    content.append(&gtk4::Label::new(Some(&t("status_inspecting"))));
    content.append(&name);
    content
}

fn invalid(item: &QueueItem, reason: &ErrorText) -> gtk4::ScrolledWindow {
    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    let icon = gtk4::Image::builder()
        .icon_name("dialog-error-symbolic")
        .pixel_size(64)
        .css_classes(["error"])
        .build();
    let title = centered_label(&t("install_invalid"), &["title-2"]);
    content.append(&icon);
    content.append(&title);
    content.append(&centered_label(&item.file_name(), &["dim-label"]));
    content.append(&error_explanation(reason));
    clamped_page(&content, 460)
}

fn ready(
    model: &Model,
    item: &QueueItem,
    meta: &AppImageMetadata,
    picker: &ModePicker,
    tx: &Tx,
) -> gtk4::ScrolledWindow {
    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 18);
    content.append(&identity(meta));
    if let Some(expected) = model.mismatched_target(item) {
        content.append(&mismatch(item, meta, expected, tx));
    } else {
        if let Some(reason) = blocking_reason(model, item, meta) {
            content.append(&caution(&reason));
        }
        if let Some(card) = upgrade_card(model, item) {
            content.append(&card);
        }
    }

    let group = adw::PreferencesGroup::new();
    group.add(&picker.row);
    group.add(picker.fuse_note());
    let details = adw::ExpanderRow::builder()
        .use_markup(false)
        .title(t("install_details"))
        .build();
    let path = display_path(&item.path, &model.paths.home_dir);
    details.add_row(&property_row(&t("install_file"), &path));
    let missing = t("version_unknown");
    let version = meta.version.as_deref().unwrap_or(&missing);
    details.add_row(&property_row(&t("detail_version"), version));
    if !meta.categories.is_empty() {
        let categories = meta.categories.join(", ");
        details.add_row(&property_row(&t("detail_categories"), &categories));
    }
    details.add_row(&checksum_row(&meta.sha256, tx));
    group.add(&details);
    content.append(&group);
    clamped_page(&content, 520)
}

fn identity(meta: &AppImageMetadata) -> gtk4::Box {
    let texts = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .build();
    texts.append(&wrapped_label(&meta.name, &["title-2"]));
    if let Some(comment) = meta
        .comment
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        texts.append(&wrapped_label(comment.trim(), &[]));
    }
    let format = match meta.format {
        AppImageFormat::Type2ElfSquashFs => "Type 2",
        AppImageFormat::Type1Iso9660 => "Type 1",
    };
    let trust = format!(
        "{} · {format} · {}",
        t("trust_inspected"),
        format_bytes(meta.file_size)
    );
    let trust = wrapped_label(&trust, &["caption", "dim-label"]);
    trust.set_tooltip_text(Some(&t("trust_inspected_desc")));
    texts.append(&trust);

    let identity = gtk4::Box::new(gtk4::Orientation::Horizontal, 18);
    identity.append(&embedded_icon(meta, 64));
    identity.append(&texts);
    identity
}

/// Why the file is not going to be installed although nothing is wrong with it.
fn blocking_reason(model: &Model, item: &QueueItem, meta: &AppImageMetadata) -> Option<String> {
    model
        .install_block(item)
        .map(|block| install_block_text(&block, meta))
        .or_else(|| model.superseded_by(item).map(superseded_text))
}

fn caution(text: &str) -> gtk4::Box {
    let card = gtk4::Box::builder()
        .spacing(12)
        .css_classes(["card", "notice", "caution"])
        .build();
    let icon = gtk4::Image::from_icon_name("dialog-warning-symbolic");
    icon.add_css_class("warning");
    card.append(&icon);
    card.append(&wrapped_label(text, &[]));
    card
}

/// The chosen file is a different app than the one being upgraded.
fn mismatch(item: &QueueItem, meta: &AppImageMetadata, expected: &AppRecord, tx: &Tx) -> gtk4::Box {
    let card = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .css_classes(["card", "notice", "caution"])
        .build();
    let text = tf(
        "install_mismatch",
        &[("expected", &expected.name), ("found", &meta.name)],
    );
    card.append(&wrapped_label(&text, &["heading"]));
    card.append(&wrapped_label(&t("install_mismatch_desc"), &[]));
    let id = item.id;
    let replace = tf("btn_force_upgrade", &[("name", &expected.name)]);
    for (label, msg) in [
        (t("btn_install_separately"), Msg::DropTarget as fn(_) -> _),
        (replace, Msg::ForceTarget as fn(_) -> _),
    ] {
        let content = gtk4::Label::builder().label(label).wrap(true).build();
        let button = gtk4::Button::builder().child(&content).build();
        let tx = tx.clone();
        button.connect_clicked(move |_| tx.send(msg(id)));
        card.append(&button);
    }
    card
}

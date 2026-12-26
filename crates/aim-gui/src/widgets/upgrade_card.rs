use super::centered_label;
use crate::state::install::{QueueItem, UpgradeKind};
use crate::state::model::Model;
use crate::state::view_model::display_version;
use aim_core::i18n::t;
use gtk4::prelude::*;

/// Compares the file with the installed version. `None` when the app is not installed.
pub fn upgrade_card(model: &Model, item: &QueueItem) -> Option<gtk4::Box> {
    let installed = &model.installed_counterpart(item)?.record;
    let kind = model.upgrade_kind(item);
    let card = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .css_classes(["card", "upgrade-card"])
        .build();

    let new_version = item.meta.as_ref().and_then(|meta| meta.version.as_deref());
    let versions = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(18)
        .halign(gtk4::Align::Center)
        .build();
    let unknown = t("version_unknown");
    versions.append(&version_column(
        "upgrade_installed",
        display_version(&installed.version).unwrap_or(&unknown),
    ));
    let arrow = gtk4::Image::from_icon_name("go-next-symbolic");
    arrow.add_css_class("dim-label");
    versions.append(&arrow);
    versions.append(&version_column(
        "upgrade_new",
        new_version.unwrap_or(&unknown),
    ));
    card.append(&versions);

    let status = match kind {
        UpgradeKind::Identical => Some(("upgrade_identical", "dim-label")),
        UpgradeKind::Older => Some(("upgrade_older", "warning")),
        UpgradeKind::SameVersion => Some(("upgrade_same_version", "dim-label")),
        UpgradeKind::Unknown => Some(("upgrade_unknown", "dim-label")),
        UpgradeKind::New | UpgradeKind::Newer => None,
    };
    for (key, class) in status
        .into_iter()
        .chain([("upgrade_keeps_settings", "dim-label")])
    {
        card.append(&centered_label(&t(key), &[class]));
    }
    Some(card)
}

fn version_column(caption: &str, version: &str) -> gtk4::Box {
    let column = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    let caption = gtk4::Label::builder()
        .label(t(caption))
        .css_classes(["caption", "dim-label"])
        .build();
    let version = gtk4::Label::builder()
        .label(version)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(16)
        .tooltip_text(version)
        .css_classes(["title-3", "numeric"])
        .build();
    column.append(&caption);
    column.append(&version);
    column
}

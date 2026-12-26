//! Reusable widgets. They display values and send messages; none of them keeps state.
//!
//! Names, comments and paths come from AppImages, so every row is built with markup disabled.

pub mod accordion;
pub mod app_card;
pub mod app_row;
pub mod args_row;
pub mod command_preview;
pub mod env_editor;
pub mod filter_bar;
pub mod mode_picker;
pub mod path_list_editor;
pub mod recent_list;
pub mod stage_list;
pub mod status_badge;
pub mod storage_bar;
pub mod upgrade_card;

use crate::state::error_text::ErrorText;
use crate::state::view_model::{IconSource, SystemTool};
use aim_core::model::{APP_ID, AppImageMetadata};
use gtk4::prelude::*;
use gtk4::{accessible, gdk, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

const GENERIC_ICON: &str = "application-x-executable";

pub fn icon_image(source: &IconSource, size: i32) -> gtk4::Image {
    let image = match source {
        IconSource::File(path) => gtk4::Image::from_file(path),
        IconSource::Name(name) => gtk4::Image::from_icon_name(name),
        IconSource::Generic => gtk4::Image::from_icon_name(GENERIC_ICON),
    };
    image.set_pixel_size(size);
    image.set_accessible_role(gtk4::AccessibleRole::Presentation);
    image
}

/// The icon embedded in an AppImage that is not installed yet.
pub fn embedded_icon(meta: &AppImageMetadata, size: i32) -> gtk4::Image {
    let texture = meta
        .best_preview_icon()
        .and_then(|icon| gdk::Texture::from_bytes(&glib::Bytes::from(&icon.data)).ok());
    let image = match texture {
        Some(texture) => gtk4::Image::from_paintable(Some(&texture)),
        None => gtk4::Image::from_icon_name(GENERIC_ICON),
    };
    image.set_pixel_size(size);
    image
}

/// A flat icon button. The tooltip doubles as its accessible name.
pub fn icon_button(icon: &str, label: &str) -> gtk4::Button {
    let button = gtk4::Button::builder()
        .icon_name(icon)
        .tooltip_text(label)
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    set_accessible_label(&button, label);
    button
}

pub fn set_accessible_label(widget: &impl IsA<gtk4::Accessible>, label: &str) {
    widget.update_property(&[accessible::Property::Label(label)]);
}

/// An action row that shows its texts literally.
pub fn action_row(title: &str, subtitle: &str) -> adw::ActionRow {
    // A row under construction still parses markup, so the texts have to come afterwards.
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(subtitle);
    row
}

/// A read-only name and value, with the value in the prominent position.
pub fn property_row(name: &str, value: &str) -> adw::ActionRow {
    let row = action_row(name, value);
    row.add_css_class("property");
    row.set_subtitle_selectable(true);
    row
}

pub fn switch_row(title: &str, subtitle: &str, active: bool) -> adw::SwitchRow {
    adw::SwitchRow::builder()
        .use_markup(false)
        .title(title)
        .subtitle(subtitle)
        .active(active)
        .build()
}

/// A row with a warning or information icon and wrapped text.
pub fn note_row(icon: &str, text: &str) -> adw::ActionRow {
    let row = action_row(text, "");
    row.add_prefix(&gtk4::Image::from_icon_name(icon));
    row
}

/// A check mark, or a warning sign for a missing program.
pub fn tool_icon(tool: SystemTool) -> gtk4::Image {
    let (icon, class) = if tool.available {
        ("object-select-symbolic", "success")
    } else {
        ("dialog-warning-symbolic", "warning")
    };
    gtk4::Image::builder()
        .icon_name(icon)
        .css_classes([class])
        .build()
}

pub fn wrapped_label(text: &str, classes: &[&str]) -> gtk4::Label {
    gtk4::Label::builder()
        .label(text)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .xalign(0.0)
        .css_classes(classes.to_vec())
        .build()
}

pub fn centered_label(text: &str, classes: &[&str]) -> gtk4::Label {
    let label = wrapped_label(text, classes);
    label.set_xalign(0.5);
    label.set_justify(gtk4::Justification::Center);
    label
}

/// Explains a failure, with the technical detail below in smaller print.
pub fn error_explanation(error: &ErrorText) -> gtk4::Box {
    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    let detail = error.detail_line();
    let labels = [
        Some(centered_label(&error.message, &[])),
        detail.map(|detail| centered_label(&detail, &["caption", "dim-label"])),
    ];
    for label in labels.into_iter().flatten() {
        label.set_selectable(true);
        label.set_focusable(false);
        content.append(&label);
    }
    content
}

pub fn remove_children(list: &gtk4::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

/// Scrollable page body that is centred and limited to `width`.
pub fn clamped_page(content: &impl IsA<gtk4::Widget>, width: i32) -> gtk4::ScrolledWindow {
    let clamp = adw::Clamp::builder()
        .maximum_size(width)
        .tightening_threshold(width * 3 / 4)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .child(content)
        .build();
    gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .child(&clamp)
        .build()
}

/// Shows a fraction, or a moving block while the duration is unknown.
pub fn set_progress(bar: &gtk4::ProgressBar, fraction: Option<f64>) {
    const PULSING: &str = "pulsing";
    if let Some(fraction) = fraction {
        bar.remove_css_class(PULSING);
        bar.set_fraction(fraction);
        return;
    }
    if bar.has_css_class(PULSING) {
        return;
    }
    bar.add_css_class(PULSING);
    let bar = bar.downgrade();
    glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
        match bar.upgrade().filter(|bar| bar.has_css_class(PULSING)) {
            Some(bar) => {
                bar.pulse();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        }
    });
}

/// Scrolls a new page to `position` as soon as its content has been laid out.
pub fn restore_scroll(adjustment: &gtk4::Adjustment, position: f64) {
    if position <= 0.0 {
        return;
    }
    let restored = std::cell::Cell::new(false);
    adjustment.connect_changed(move |adjustment| {
        if !restored.get() && adjustment.upper() - adjustment.page_size() >= position {
            restored.set(true);
            // This runs in the middle of the layout, where a new position would be ignored.
            let adjustment = adjustment.clone();
            glib::idle_add_local_once(move || adjustment.set_value(position));
        }
    });
}

/// Our own icon, or a generic one when the app runs without being installed.
pub fn app_icon_name() -> &'static str {
    let installed = gdk::Display::default()
        .is_some_and(|display| gtk4::IconTheme::for_display(&display).has_icon(APP_ID));
    if installed {
        APP_ID
    } else {
        "package-x-generic-symbolic"
    }
}

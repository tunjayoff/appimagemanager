use crate::state::view_model::{StorageUsage, format_bytes};
use aim_core::i18n::t;
use gtk4::prelude::*;

const COLUMNS: i32 = 100;

/// Total disk usage with one segment per storage type.
///
/// A homogeneous grid does the drawing: each segment spans as many columns as its percentage.
pub fn storage_bar(usage: StorageUsage) -> gtk4::Box {
    let root = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .css_classes(["card", "storage-card"])
        .build();
    let total = gtk4::Label::builder()
        .label(format_bytes(usage.total()))
        .xalign(0.0)
        .css_classes(["title-1", "numeric"])
        .build();
    root.append(&total);

    let bar = gtk4::Grid::builder()
        .column_homogeneous(true)
        .overflow(gtk4::Overflow::Hidden)
        .css_classes(["storage-bar"])
        .accessible_role(gtk4::AccessibleRole::Presentation)
        .build();
    let legend = gtk4::FlowBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .column_spacing(12)
        .row_spacing(6)
        .max_children_per_line(3)
        .build();
    let segments = [
        ("library", "filter_library", usage.library),
        ("extracted", "filter_extracted", usage.extracted),
        ("system", "filter_system", usage.system),
    ];
    let mut column = 0;
    for ((class, label, size), width) in segments.into_iter().zip(usage.to_columns(COLUMNS)) {
        if width == 0 {
            continue;
        }
        let segment = gtk4::Box::builder()
            .hexpand(true)
            .css_classes(["seg", class])
            .build();
        bar.attach(&segment, column, 0, width, 1);
        column += width;

        let entry = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let swatch = gtk4::Box::builder()
            .valign(gtk4::Align::Center)
            .css_classes(["swatch", class])
            .build();
        entry.append(&swatch);
        entry.append(&gtk4::Label::new(Some(&t(label))));
        let value = gtk4::Label::builder()
            .label(format_bytes(size))
            .css_classes(["dim-label", "numeric"])
            .build();
        entry.append(&value);
        let cell = gtk4::FlowBoxChild::builder()
            .child(&entry)
            .focusable(false)
            .build();
        legend.append(&cell);
    }
    if column == 0 {
        let empty = gtk4::Box::builder()
            .hexpand(true)
            .css_classes(["seg"])
            .build();
        bar.attach(&empty, 0, 0, COLUMNS, 1);
    }
    root.append(&bar);
    if column > 0 {
        root.append(&legend);
    }
    root
}

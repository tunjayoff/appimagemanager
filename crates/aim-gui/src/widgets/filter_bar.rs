use crate::state::model::Filter;
use crate::state::msg::{Msg, Tx};
use crate::widgets::set_accessible_label;
use aim_core::i18n::t;
use gtk4::prelude::*;

/// Horizontally scrolling filter pills with live counts.
#[derive(Debug)]
pub struct FilterBar {
    pub root: gtk4::ScrolledWindow,
    pills: Vec<Pill>,
    /// Between the status filters and the storage types.
    separator: gtk4::Separator,
}

#[derive(Debug)]
struct Pill {
    filter: Filter,
    button: gtk4::ToggleButton,
    count: gtk4::Label,
}

impl FilterBar {
    pub fn new(tx: &Tx) -> Self {
        let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let separator = gtk4::Separator::builder()
            .orientation(gtk4::Orientation::Vertical)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        let mut pills: Vec<Pill> = Vec::new();
        for filter in Filter::ALL {
            if filter == Filter::Library {
                bar.append(&separator);
            }
            let count = gtk4::Label::builder().css_classes(["count"]).build();
            let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            content.append(&gtk4::Label::new(Some(&t(filter.label_key()))));
            content.append(&count);
            let button = gtk4::ToggleButton::builder()
                .child(&content)
                .css_classes(["flat", "filter-pill"])
                .build();
            button.set_group(pills.first().map(|pill| &pill.button));
            let tx = tx.clone();
            // Not when toggled: `sync` toggles too, and a filter also leads back to the library.
            button.connect_clicked(move |_| tx.send(Msg::SetFilter(filter)));
            bar.append(&button);
            pills.push(Pill {
                filter,
                button,
                count,
            });
        }
        let root = gtk4::ScrolledWindow::builder()
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .hscrollbar_policy(gtk4::PolicyType::External)
            .hexpand(true)
            .child(&bar)
            .build();
        Self {
            root,
            pills,
            separator,
        }
    }

    /// Hides empty filters, except for the active one.
    pub fn sync(&self, counts: &[usize; Filter::ALL.len()], active: Filter) {
        let mut has_groups = false;
        for (pill, count) in self.pills.iter().zip(counts) {
            let visible = *count > 0 || pill.filter == active || pill.filter == Filter::All;
            pill.count.set_label(&count.to_string());
            // Buttons take their name from a plain label only, not from a box of two.
            let name = format!("{} ({count})", t(pill.filter.label_key()));
            set_accessible_label(&pill.button, &name);
            pill.button.set_visible(visible);
            if pill.filter == active && !pill.button.is_active() {
                pill.button.set_active(true);
            }
            let is_group = !matches!(pill.filter, Filter::All | Filter::Updates | Filter::Issues);
            has_groups |= visible && is_group;
        }
        self.separator.set_visible(has_groups);
    }
}

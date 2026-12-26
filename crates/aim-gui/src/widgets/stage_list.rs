use crate::state::model::JobProgress;
use crate::state::view_model::{known_fraction, stage_label};
use aim_core::model::ProgressStage;
use gtk4::prelude::*;

/// The steps of an installation, with a tick for each finished one.
#[derive(Debug)]
pub struct StageList {
    pub root: gtk4::Box,
    rows: Vec<StageRow>,
}

#[derive(Debug)]
struct StageRow {
    stage: ProgressStage,
    icon: gtk4::Stack,
    label: gtk4::Label,
    percent: gtk4::Label,
}

impl StageList {
    pub fn new(stages: &[ProgressStage]) -> Self {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        let rows = stages
            .iter()
            .map(|stage| {
                let icon = gtk4::Stack::new();
                let pending = gtk4::Label::builder()
                    .label("○")
                    .css_classes(["dim-label"])
                    .build();
                let done = gtk4::Image::from_icon_name("object-select-symbolic");
                done.add_css_class("success");
                icon.add_named(&pending, Some("pending"));
                icon.add_named(&gtk4::Spinner::new(), Some("active"));
                icon.add_named(&done, Some("done"));
                let label = gtk4::Label::builder()
                    .label(stage_label(*stage))
                    .xalign(0.0)
                    .hexpand(true)
                    .wrap(true)
                    .build();
                let percent = gtk4::Label::builder()
                    .css_classes(["dim-label", "numeric"])
                    .build();
                let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
                row.append(&icon);
                row.append(&label);
                row.append(&percent);
                root.append(&row);
                StageRow {
                    stage: *stage,
                    icon,
                    label,
                    percent,
                }
            })
            .collect();
        Self { root, rows }
    }

    pub fn sync(&self, progress: Option<JobProgress>) {
        let current = progress.and_then(|progress| {
            if progress.stage == ProgressStage::Done {
                return Some(self.rows.len());
            }
            self.rows.iter().position(|row| row.stage == progress.stage)
        });
        for (index, row) in self.rows.iter().enumerate() {
            let state = match current {
                Some(current) if index < current => "done",
                Some(current) if index == current => "active",
                _ => "pending",
            };
            if row.icon.visible_child_name().as_deref() != Some(state) {
                row.icon.set_visible_child_name(state);
                if let Some(spinner) = row
                    .icon
                    .child_by_name("active")
                    .and_downcast::<gtk4::Spinner>()
                {
                    spinner.set_spinning(state == "active");
                }
                if state == "pending" {
                    row.label.add_css_class("dim-label");
                } else {
                    row.label.remove_css_class("dim-label");
                }
            }
            // Only copying and extracting take long enough for a percentage to be useful.
            let percent = progress
                .filter(|_| state == "active")
                .filter(|progress| {
                    matches!(progress.stage, ProgressStage::Copy | ProgressStage::Extract)
                })
                .and_then(known_fraction)
                .map(|fraction| format!("{:.0}%", fraction * 100.0))
                .unwrap_or_default();
            row.percent.set_label(&percent);
        }
    }
}

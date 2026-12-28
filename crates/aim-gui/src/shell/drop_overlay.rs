use crate::dialogs::install::DIALOG_NAME;
use crate::state::model::Model;
use crate::state::msg::{DragInfo, Msg, Tx};
use crate::state::view_model::tn;
use aim_core::i18n::t;
use aim_core::paths::is_appimage_filename;
use gtk4::prelude::*;
use gtk4::{gdk, gio};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::path::{Path, PathBuf};

/// Covers the window while files are dragged over it.
#[derive(Debug)]
pub struct DropOverlay {
    pub root: gtk4::Revealer,
    frame: gtk4::Box,
    icon: gtk4::Image,
    title: gtk4::Label,
    count: gtk4::Label,
}

impl DropOverlay {
    pub fn new() -> Self {
        let icon = gtk4::Image::builder().pixel_size(48).build();
        let title = gtk4::Label::builder().css_classes(["title-2"]).build();
        let count = gtk4::Label::builder()
            .css_classes(["dim-label", "numeric"])
            .build();
        let plate = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["drop-plate"])
            .build();
        plate.append(&icon);
        plate.append(&title);
        plate.append(&count);
        let frame = gtk4::Box::builder().css_classes(["drop-frame"]).build();
        frame.append(&plate);
        let scrim = gtk4::Box::builder().css_classes(["drop-scrim"]).build();
        scrim.append(&frame);
        let root = gtk4::Revealer::builder()
            .transition_type(gtk4::RevealerTransitionType::Crossfade)
            .transition_duration(180)
            .can_target(false)
            .child(&scrim)
            .build();
        frame.set_hexpand(true);
        Self {
            root,
            frame,
            icon,
            title,
            count,
        }
    }

    pub fn sync(&self, model: &Model) {
        let Some(info) = model.ui.drag else {
            self.root.set_reveal_child(false);
            return;
        };
        let (icon, title, count) = match info {
            DragInfo::Unsupported => ("action-unavailable-symbolic", t("drop_unsupported"), None),
            DragInfo::Reading => ("document-save-symbolic", t("drop_title"), None),
            DragInfo::AppImages(count) => (
                "document-save-symbolic",
                t("drop_title"),
                Some(tn("drop_count", count)),
            ),
        };
        // Dashes are hard to make out, so high contrast gets a solid border.
        if adw::StyleManager::default().is_high_contrast() {
            self.frame.add_css_class("solid");
        } else {
            self.frame.remove_css_class("solid");
        }
        self.icon.set_icon_name(Some(icon));
        self.title.set_label(&title);
        self.count.set_visible(count.is_some());
        self.count.set_label(&count.unwrap_or_default());
        self.root.set_reveal_child(true);
    }
}

/// Accepts AppImages anywhere on the window. The capture phase keeps text fields from taking
/// the files, and preloading makes their number known before they are dropped.
pub fn connect_drop_target(window: &adw::ApplicationWindow, tx: &Tx) {
    let target = gtk4::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    target.set_propagation_phase(gtk4::PropagationPhase::Capture);
    target.set_preload(true);

    let weak = window.downgrade();
    target.connect_accept(move |_, drop| {
        // An open install dialog queues the files; any other dialog has to be finished first.
        let free = weak.upgrade().is_some_and(|window| {
            window
                .visible_dialog()
                .is_none_or(|dialog| dialog.widget_name() == DIALOG_NAME)
        });
        free && drop.formats().contains_type(gdk::FileList::static_type())
    });
    let sender = tx.clone();
    target.connect_enter(move |target, _, _| {
        sender.send(Msg::Drag(Some(inspect(target))));
        allowed_action(target)
    });
    target.connect_motion(|target, _, _| allowed_action(target));
    let sender = tx.clone();
    target.connect_value_notify(move |target| {
        if target.current_drop().is_some() {
            sender.send(Msg::Drag(Some(inspect(target))));
        }
    });
    let sender = tx.clone();
    target.connect_leave(move |_| sender.send(Msg::Drag(None)));
    let sender = tx.clone();
    target.connect_drop(move |_, value, _, _| {
        sender.send(Msg::Drag(None));
        let files = value
            .get::<gdk::FileList>()
            .map(|list| appimages(&list))
            .unwrap_or_default();
        let accepted = !files.is_empty();
        if accepted {
            sender.send(Msg::FilesOffered(files));
        }
        accepted
    });
    window.add_controller(target);
}

fn inspect(target: &gtk4::DropTarget) -> DragInfo {
    match target.value_as::<gdk::FileList>() {
        None => DragInfo::Reading,
        Some(list) => match appimages(&list).len() {
            0 => DragInfo::Unsupported,
            count => DragInfo::AppImages(count),
        },
    }
}

fn allowed_action(target: &gtk4::DropTarget) -> gdk::DragAction {
    if inspect(target) == DragInfo::Unsupported {
        gdk::DragAction::empty()
    } else {
        gdk::DragAction::COPY
    }
}

/// Files without an extension may be AppImages too, and `App-1.2` only looks like it had one. What
/// they really are turns out when they are inspected.
fn may_be_appimage(path: &Path) -> bool {
    is_appimage_filename(path)
        || path.extension().is_none_or(|extension| {
            let first = extension.as_encoded_bytes().first();
            first.is_none_or(u8::is_ascii_digit)
        })
}

fn appimages(list: &gdk::FileList) -> Vec<PathBuf> {
    list.files()
        .iter()
        .filter_map(gio::File::path)
        .filter(|path| may_be_appimage(path))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_without_an_extension_can_be_dropped() {
        for name in ["a.AppImage", "a.appimage", "krita", "Krita-5.2.1", "a."] {
            assert!(may_be_appimage(Path::new(name)), "{name}");
        }
        for name in ["notes.txt", "a.AppImage.part", "photo.jpg"] {
            assert!(!may_be_appimage(Path::new(name)), "{name}");
        }
    }
}

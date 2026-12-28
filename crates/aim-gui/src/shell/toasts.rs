//! Shows toasts where the user can see and click them.

use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Routes toasts to the topmost dialog, because it covers the overlay of the window.
///
/// A dialog without an overlay of its own, such as a question, delays them until it is closed.
#[derive(Debug)]
pub struct Toasts {
    /// Holds the content of the window.
    pub overlay: adw::ToastOverlay,
    delayed: Rc<RefCell<Vec<adw::Toast>>>,
}

impl Toasts {
    pub fn new(window: &adw::ApplicationWindow) -> Self {
        let overlay = adw::ToastOverlay::new();
        let delayed: Rc<RefCell<Vec<adw::Toast>>> = Rc::default();
        let (target, waiting) = (overlay.downgrade(), delayed.clone());
        window.connect_visible_dialog_notify(move |window| {
            if let Some(overlay) = target.upgrade() {
                for toast in waiting.take() {
                    route(window, &overlay, &waiting, toast);
                }
            }
        });
        Self { overlay, delayed }
    }

    pub fn show(&self, window: &adw::ApplicationWindow, toast: adw::Toast) {
        route(window, &self.overlay, &self.delayed, toast);
    }
}

fn route(
    window: &adw::ApplicationWindow,
    overlay: &adw::ToastOverlay,
    delayed: &RefCell<Vec<adw::Toast>>,
    toast: adw::Toast,
) {
    let Some(dialog) = window.visible_dialog() else {
        overlay.add_toast(toast);
        return;
    };
    if let Some(preferences) = dialog.downcast_ref::<adw::PreferencesDialog>() {
        preferences.add_toast(toast);
    } else if let Some(overlay) = dialog.child().and_downcast::<adw::ToastOverlay>() {
        overlay.add_toast(toast);
    } else {
        delayed.borrow_mut().push(toast);
    }
}

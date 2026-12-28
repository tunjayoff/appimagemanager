use crate::state::error_text::ErrorText;
use crate::widgets::{centered_label, clamped_page, error_explanation};
use aim_core::i18n::t;
use aim_core::model::APP_NAME;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::path::Path;

/// Takes the place of the main window when our own data cannot be used.
///
/// There is no model and no main loop here, so the buttons act by themselves.
pub fn window(
    app: &adw::Application,
    error: &ErrorText,
    data_dir: Option<&Path>,
) -> adw::ApplicationWindow {
    let toasts = adw::ToastOverlay::new();
    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 18);
    let icon = gtk4::Image::builder()
        .icon_name("dialog-error-symbolic")
        .pixel_size(64)
        .css_classes(["error"])
        .build();
    content.append(&icon);
    content.append(&centered_label(&t("startup_title"), &["title-1"]));
    content.append(&error_explanation(error));
    content.append(&centered_label(&t("startup_hint"), &[]));

    let buttons = gtk4::Box::builder()
        .spacing(12)
        .halign(gtk4::Align::Center)
        .build();
    let copy = pill_button("btn_copy");
    let (overlay, text) = (toasts.clone(), error.to_string());
    copy.connect_clicked(move |button| {
        button.clipboard().set_text(&text);
        overlay.add_toast(adw::Toast::new(&t("toast_copied")));
    });
    buttons.append(&copy);

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(APP_NAME)
        .default_width(560)
        .default_height(520)
        .width_request(360)
        .build();
    if let Some(dir) = data_dir.and_then(existing_folder) {
        let open = pill_button("btn_open_data_folder");
        open.add_css_class("suggested-action");
        let launcher = gtk4::FileLauncher::new(Some(&gio::File::for_path(dir)));
        let (overlay, parent) = (toasts.downgrade(), window.downgrade());
        open.connect_clicked(move |_| {
            let overlay = overlay.clone();
            launcher.launch(
                parent.upgrade().as_ref(),
                gio::Cancellable::NONE,
                move |result| {
                    if let (Err(e), Some(overlay)) = (result, overlay.upgrade()) {
                        overlay.add_toast(failure_toast(&e));
                    }
                },
            );
        });
        buttons.append(&open);
    }
    content.append(&buttons);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&clamped_page(&content, 460)));
    toasts.set_child(Some(&toolbar));
    window.set_content(Some(&toasts));
    window
}

fn pill_button(label: &str) -> gtk4::Button {
    gtk4::Button::builder()
        .label(t(label))
        .css_classes(["pill"])
        .build()
}

fn failure_toast(error: &glib::Error) -> adw::Toast {
    adw::Toast::builder()
        .use_markup(false)
        .title(format!("{}: {}", t("error_dialog"), error.message()))
        .build()
}

/// The folder itself, or the closest one above it if it could not even be created.
fn existing_folder(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|dir| dir.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_data_folder_leads_to_the_closest_one() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        assert_eq!(existing_folder(dir.path()), Some(dir.path()));
        let missing = dir.path().join("share/appimage-manager");
        assert_eq!(existing_folder(&missing), Some(dir.path()));
    }
}

//! `win.*` actions. Menus, buttons and keyboard shortcuts all go through them.

use crate::pages::library::{parse_sort, sort_name};
use crate::state::model::{Model, RootPage};
use crate::state::msg::{Msg, ProfileEdit, Tx};
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use uuid::Uuid;

const SORT: &str = "library-sort";
const SIDEBAR: &str = "toggle-sidebar";
/// Notifications can only trigger actions of the application, not of the window.
pub const INSPECT: &str = "inspect";

type MakeMsg = fn() -> Msg;
type MakeAppMsg = fn(Uuid) -> Msg;

/// Action name, shortcuts and message.
const ACTIONS: [(&str, &[&str], MakeMsg); 10] = [
    ("open", &["<Control>o"], || Msg::PickFiles),
    ("search", &["<Control>f"], || Msg::SetSearchOpen(true)),
    ("check-updates", &["<Control>u"], || Msg::CheckAllUpdates {
        silent: false,
    }),
    ("refresh", &["<Control>r", "F5"], || Msg::Refresh),
    ("preferences", &["<Control>comma"], || Msg::ShowPreferences),
    ("show-library", &["<Control>1"], || {
        Msg::ShowPage(RootPage::Library)
    }),
    ("show-maintenance", &["<Control>2"], || {
        Msg::ShowPage(RootPage::Maintenance)
    }),
    ("shortcuts", &["<Control>question"], || Msg::ShowShortcuts),
    ("about", &[], || Msg::ShowAbout),
    ("update-all", &[], || Msg::UpdateAll),
];

/// Actions on one app, which take its ID as the target.
const APP_ACTIONS: [(&str, MakeAppMsg); 8] = [
    ("app-launch", Msg::Launch),
    ("app-update", Msg::ApplyUpdate),
    ("app-folder", Msg::OpenFolder),
    ("app-details", Msg::OpenApp),
    ("app-uninstall", Msg::RequestUninstall),
    ("app-upgrade-file", Msg::PickUpgradeFile),
    ("app-check-update", Msg::CheckUpdate),
    ("app-reset-profile", |id| {
        Msg::EditProfile(id, ProfileEdit::Reset)
    }),
];

pub fn install(app: &adw::Application, window: &adw::ApplicationWindow, model: &Model, tx: &Tx) {
    for (name, accels, msg) in ACTIONS {
        let action = gio::SimpleAction::new(name, None);
        let tx = tx.clone();
        action.connect_activate(move |_, _| tx.send(msg()));
        window.add_action(&action);
        app.set_accels_for_action(&format!("win.{name}"), accels);
    }
    app.set_accels_for_action("window.close", &["<Control>w", "<Control>q"]);

    for (name, msg) in APP_ACTIONS {
        let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
        let tx = tx.clone();
        action.connect_activate(move |_, target| {
            if let Some(id) = target
                .and_then(glib::Variant::str)
                .and_then(|id| Uuid::parse_str(id).ok())
            {
                tx.send(msg(id));
            }
        });
        window.add_action(&action);
    }

    let sort = gio::SimpleAction::new_stateful(
        SORT,
        Some(glib::VariantTy::STRING),
        &sort_name(model.settings.library_sort).to_variant(),
    );
    let sender = tx.clone();
    sort.connect_activate(move |_, target| {
        if let Some(name) = target.and_then(glib::Variant::str) {
            sender.send(Msg::SetSort(parse_sort(name)));
        }
    });
    window.add_action(&sort);

    let sidebar =
        gio::SimpleAction::new_stateful(SIDEBAR, None, &model.sidebar_visible().to_variant());
    let sender = tx.clone();
    sidebar.connect_activate(move |_, _| sender.send(Msg::ToggleSidebar));
    window.add_action(&sidebar);
    app.set_accels_for_action("win.toggle-sidebar", &["F9", "<Control>b"]);
    install_back(window, tx);

    let inspect = gio::SimpleAction::new(INSPECT, Some(glib::VariantTy::STRING));
    let (weak, tx) = (window.downgrade(), tx.clone());
    inspect.connect_activate(move |_, uri| {
        let path = uri
            .and_then(glib::Variant::str)
            .and_then(|uri| gio::File::for_uri(uri).path());
        if let (Some(window), Some(path)) = (weak.upgrade(), path) {
            window.present();
            tx.send(Msg::FilesOffered(vec![path]));
        }
    });
    app.add_action(&inspect);
}

/// Moves the radio mark in the sort menu.
pub fn sync_sort(window: &adw::ApplicationWindow, model: &Model) {
    set_state(
        window,
        SORT,
        &sort_name(model.settings.library_sort).to_variant(),
    );
}

/// Presses or releases the sidebar button.
pub fn sync_sidebar(window: &adw::ApplicationWindow, model: &Model) {
    set_state(window, SIDEBAR, &model.sidebar_visible().to_variant());
}

fn set_state(window: &adw::ApplicationWindow, name: &str, state: &glib::Variant) {
    if let Some(action) = window
        .lookup_action(name)
        .and_downcast::<gio::SimpleAction>()
    {
        action.set_state(state);
    }
}

/// `Escape` leaves the topmost thing: a dialog, the floating sidebar, the detail page, then the
/// search.
///
/// Application accelerators run before any widget sees the key, so `Escape` as one of them could
/// no longer close popovers or menus. In the bubble phase it reaches us only when nobody else
/// wanted it.
fn install_back(window: &adw::ApplicationWindow, tx: &Tx) {
    let back = gio::SimpleAction::new("back", None);
    let (weak, tx) = (window.downgrade(), tx.clone());
    back.connect_activate(move |_, _| {
        // A dialog handles the key itself, but only while the focus is inside it.
        match weak.upgrade().and_then(|window| window.visible_dialog()) {
            Some(dialog) => {
                dialog.close();
            }
            None => tx.send(Msg::Back),
        }
    });
    window.add_action(&back);

    let controller = gtk4::ShortcutController::new();
    controller.set_propagation_phase(gtk4::PropagationPhase::Bubble);
    controller.add_shortcut(gtk4::Shortcut::new(
        Some(gtk4::KeyvalTrigger::new(
            gdk::Key::Escape,
            gdk::ModifierType::empty(),
        )),
        Some(gtk4::NamedAction::new("win.back")),
    ));
    window.add_controller(controller);
}

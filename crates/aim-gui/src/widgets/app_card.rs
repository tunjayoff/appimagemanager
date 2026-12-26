use super::status_badge::status_badge;
use super::{icon_button, icon_image, set_accessible_label};
use crate::state::msg::{Msg, Tx};
use crate::state::view_model::{AppVm, Badge};
use aim_core::i18n::{t, tf};
use gtk4::gio;
use gtk4::prelude::*;

/// The grid fits as many columns of this width as it can and shares out the rest.
const MIN_CARD_WIDTH: i32 = 196;

/// One app in the grid.
pub fn app_card(vm: &AppVm, tx: &Tx) -> gtk4::Box {
    let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    top.append(&icon_image(&vm.icon, 48));
    let spacer = gtk4::Box::builder().hexpand(true).build();
    top.append(&spacer);
    if let Some(badge) = status_badge(&vm.badge) {
        badge.set_valign(gtk4::Align::Start);
        top.append(&badge);
    }
    let menu = menu_button(vm);
    menu.set_valign(gtk4::Align::Start);
    top.append(&menu);

    let name = gtk4::Label::builder()
        .label(&vm.name)
        .tooltip_text(&vm.name)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(1)
        .xalign(0.0)
        .margin_top(10)
        .css_classes(["app-name"])
        .build();
    let summary = gtk4::Label::builder()
        .label(&vm.summary)
        .tooltip_text(&vm.summary)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(1)
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["caption", "dim-label", "numeric"])
        .build();
    let bottom = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    bottom.append(&summary);
    bottom.append(&launch_control(vm, tx));

    let card = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .width_request(MIN_CARD_WIDTH)
        .css_classes(["card", "app-card"])
        .build();
    card.append(&top);
    card.append(&name);
    card.append(&bottom);

    add_context_menu(&card, &menu);
    card
}

/// The play button, or a spinner while the app is being changed.
pub fn launch_control(vm: &AppVm, tx: &Tx) -> gtk4::Widget {
    if vm.busy {
        let spinner = gtk4::Spinner::builder()
            .spinning(true)
            .valign(gtk4::Align::Center)
            .margin_start(9)
            .margin_end(9)
            .margin_top(9)
            .margin_bottom(9)
            .build();
        set_accessible_label(&spinner, &t("status_working"));
        return spinner.upcast();
    }
    let label = tf("launch_named", &[("name", &vm.name)]);
    let button = icon_button("media-playback-start-symbolic", &label);
    button.add_css_class("circular");
    button.set_sensitive(vm.launchable);
    let (tx, id) = (tx.clone(), vm.id);
    button.connect_clicked(move |_| tx.send(Msg::Launch(id)));
    button.upcast()
}

/// The `⋮` button. Its popover is created on first use, not once per card.
pub fn menu_button(vm: &AppVm) -> gtk4::MenuButton {
    let label = tf("menu_named", &[("name", &vm.name)]);
    let button = gtk4::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .tooltip_text(&label)
        .valign(gtk4::Align::Center)
        .css_classes(["flat", "circular"])
        .build();
    set_accessible_label(&button, &label);
    let vm = vm.clone();
    button.set_create_popup_func(move |button| {
        if button.menu_model().is_none() {
            button.set_menu_model(Some(&app_menu(&vm)));
        }
    });
    button
}

fn app_menu(vm: &AppVm) -> gio::Menu {
    let target = vm.id.to_string().to_variant();
    let item = |label: &str, action: &str| {
        let item = gio::MenuItem::new(Some(&t(label)), None);
        item.set_action_and_target_value(Some(action), Some(&target));
        item
    };
    let main = gio::Menu::new();
    if !vm.busy && vm.launchable {
        main.append_item(&item("btn_launch", "win.app-launch"));
    }
    if !vm.busy && matches!(vm.badge, Badge::Update(_)) {
        main.append_item(&item("btn_update", "win.app-update"));
    }
    main.append_item(&item("btn_open_folder", "win.app-folder"));
    main.append_item(&item("menu_app_settings", "win.app-details"));
    let menu = gio::Menu::new();
    menu.append_section(None, &main);
    if !vm.busy {
        let danger = gio::Menu::new();
        danger.append_item(&item("btn_uninstall_ellipsis", "win.app-uninstall"));
        menu.append_section(None, &danger);
    }
    menu
}

/// Opens the same menu on right click and long press.
pub fn add_context_menu(widget: &impl IsA<gtk4::Widget>, menu: &gtk4::MenuButton) {
    let click = gtk4::GestureClick::builder().button(3).build();
    let button = menu.clone();
    click.connect_pressed(move |gesture, _, _, _| {
        gesture.set_state(gtk4::EventSequenceState::Claimed);
        button.popup();
    });
    widget.add_controller(click);

    let press = gtk4::GestureLongPress::builder().touch_only(true).build();
    let button = menu.clone();
    press.connect_pressed(move |gesture, _, _| {
        gesture.set_state(gtk4::EventSequenceState::Claimed);
        button.popup();
    });
    widget.add_controller(press);
}

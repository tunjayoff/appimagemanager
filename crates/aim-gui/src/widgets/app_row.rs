use super::app_card::{add_context_menu, launch_control, menu_button};
use super::status_badge::status_badge;
use super::{action_row, icon_image};
use crate::state::msg::Tx;
use crate::state::view_model::AppVm;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

/// One app in the list view, which is also used on narrow windows.
pub fn app_row(vm: &AppVm, tx: &Tx) -> adw::ActionRow {
    let row = action_row(&vm.name, &vm.summary);
    row.set_title_lines(1);
    row.set_subtitle_lines(1);
    row.set_activatable(true);
    row.add_prefix(&icon_image(&vm.icon, 40));
    if let Some(badge) = status_badge(&vm.badge) {
        row.add_suffix(&badge);
    }
    row.add_suffix(&launch_control(vm, tx));
    let menu = menu_button(vm);
    row.add_suffix(&menu);
    add_context_menu(&row, &menu);
    row
}

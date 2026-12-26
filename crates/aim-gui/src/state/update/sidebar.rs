//! Showing and hiding the sidebar and its sections.

use super::Out;
use crate::state::model::{Layout, Model, SidebarSection};
use crate::state::msg::{Change, Msg};

impl Model {
    /// Opens or closes the docked sidebar for good, or the floating one for the moment.
    pub(super) fn set_sidebar_open(&mut self, open: bool, out: &mut Out) {
        if self.sidebar_visible() == open {
            return;
        }
        if self.ui.layout.is_floating() {
            self.ui.overlay_open = open;
        } else {
            self.edit_settings(out, |s| s.sidebar_open = open);
        }
        out.change(Change::Sidebar);
    }

    pub(super) fn close_overlay(&mut self, out: &mut Out) {
        if self.ui.overlay_open {
            self.ui.overlay_open = false;
            out.change(Change::Sidebar);
        }
    }

    pub(super) fn toggle_accordion(&mut self, section: SidebarSection, out: &mut Out) {
        let expanded = self.is_expanded(section);
        self.ui.sections.insert(section, !expanded);
        out.change(Change::Sidebar);
    }

    pub(super) fn set_layout(&mut self, layout: Layout, out: &mut Out) {
        let before = std::mem::replace(&mut self.ui.layout, layout);
        if before == layout {
            return;
        }
        self.ui.overlay_open &= layout.is_floating();
        out.change(Change::Sidebar);
        if before == Layout::Narrow {
            // There is room for the chosen view again, instead of always the list.
            out.change(Change::LibraryView);
        }
    }
}

/// Whether the floating sidebar would cover what the user has just asked for.
pub(super) const fn leads_to_content(msg: &Msg) -> bool {
    matches!(
        msg,
        Msg::ShowPage(_)
            | Msg::SetFilter(_)
            | Msg::SetSearchOpen(true)
            | Msg::PickFiles
            | Msg::FilesOffered(_)
            | Msg::CheckAllUpdates { silent: false }
            | Msg::ShowPreferences
            | Msg::ShowShortcuts
            | Msg::ShowAbout
    )
}

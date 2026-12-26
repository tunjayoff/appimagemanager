//! The breakpoints of the window, and the widgets that change with its width.

use crate::state::model::Layout;
use crate::state::msg::{Msg, Tx};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

/// Up to this width the sidebar floats above the content. It docks from 720 sp on.
const MEDIUM_WIDTH_SP: f64 = 719.0;
/// Up to this width the view switcher moves to the bottom and the grid becomes a list.
const NARROW_WIDTH_SP: f64 = 560.0;

/// Holds the window content and knows which layout fits the current width.
///
/// One bin serves the window for its whole life, and a change of language only replaces the child.
/// It must outlive every widget that was ever in it: since version 1.7, Libadwaita gives the
/// focused widget a weak pointer into the bin at each change of breakpoint and never takes it
/// back. If the bin is freed first, freeing the widget writes to memory that is no longer ours.
#[derive(Debug)]
pub struct LayoutBin {
    bin: adw::BreakpointBin,
    narrow: adw::Breakpoint,
    handler: Option<glib::SignalHandlerId>,
}

impl LayoutBin {
    pub fn new(window: &adw::ApplicationWindow) -> Self {
        let bin = adw::BreakpointBin::builder()
            .width_request(360)
            .height_request(480)
            .build();
        let narrow = max_width_breakpoint(NARROW_WIDTH_SP);
        // Of several matching breakpoints the last one applies.
        bin.add_breakpoint(max_width_breakpoint(MEDIUM_WIDTH_SP));
        bin.add_breakpoint(narrow.clone());
        window.set_content(Some(&bin));
        Self {
            bin,
            narrow,
            handler: None,
        }
    }

    /// Replaces the content of the window. From now on `widgets` follow the width.
    pub fn show(&mut self, content: &impl IsA<gtk4::Widget>, widgets: AdaptiveWidgets, tx: &Tx) {
        if let Some(handler) = self.handler.take() {
            self.bin.disconnect(handler);
        }
        widgets.apply(current_layout(&self.bin, &self.narrow));
        let (tx, narrow) = (tx.clone(), self.narrow.clone());
        self.handler = Some(self.bin.connect_current_breakpoint_notify(move |bin| {
            let layout = current_layout(bin, &narrow);
            // First the message, so that the model knows why the sidebar appears or disappears.
            tx.send(Msg::LayoutChanged(layout));
            // At once and not after `update`, because the content is laid out right after this.
            widgets.apply(layout);
        }));
        self.bin.set_child(Some(content));
    }
}

/// The parts of the content that have to fit before the next frame is laid out.
#[derive(Debug)]
pub struct AdaptiveWidgets {
    pub split: adw::OverlaySplitView,
    /// The title in the header bar, with a page "app" that is narrower than the page switcher.
    pub title: gtk4::Stack,
    pub switcher_bar: adw::ViewSwitcherBar,
    /// "grid" or "list"
    pub views: gtk4::Stack,
    pub view_switch: gtk4::Box,
    pub row_buttons: gtk4::Box,
}

impl AdaptiveWidgets {
    /// Wider layouts get their title and library view from the model, which hears of the change.
    fn apply(&self, layout: Layout) {
        let narrow = layout == Layout::Narrow;
        self.split.set_collapsed(layout.is_floating());
        self.switcher_bar.set_reveal(narrow);
        self.view_switch.set_visible(!narrow);
        self.row_buttons.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        if narrow {
            self.title.set_visible_child_name("app");
            self.views.set_visible_child_name("list");
        }
    }
}

fn current_layout(bin: &adw::BreakpointBin, narrow: &adw::Breakpoint) -> Layout {
    match bin.current_breakpoint() {
        None => Layout::Wide,
        Some(breakpoint) if breakpoint == *narrow => Layout::Narrow,
        Some(_) => Layout::Medium,
    }
}

fn max_width_breakpoint(width_sp: f64) -> adw::Breakpoint {
    adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        width_sp,
        adw::LengthUnit::Sp,
    ))
}

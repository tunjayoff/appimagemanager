use gtk4::accessible;
use gtk4::prelude::*;

const EXPANDED: &str = "expanded";

/// A section whose content slides in and out below its header.
#[derive(Debug)]
pub struct Accordion {
    pub root: gtk4::Box,
    header: gtk4::Button,
    revealer: gtk4::Revealer,
}

impl Accordion {
    /// `on_toggle` only asks for the change, which [`Self::sync`] then makes.
    pub fn new(
        title: &str,
        content: &impl IsA<gtk4::Widget>,
        on_toggle: impl Fn() + 'static,
    ) -> Self {
        let label = gtk4::Label::builder()
            .label(title)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        let chevron = gtk4::Image::builder()
            .icon_name("pan-down-symbolic")
            .accessible_role(gtk4::AccessibleRole::Presentation)
            .css_classes(["chevron"])
            .build();
        let line = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        line.append(&label);
        line.append(&chevron);
        let header = gtk4::Button::builder()
            .child(&line)
            .css_classes(["flat", "accordion-header"])
            .build();
        header.connect_clicked(move |_| on_toggle());
        let revealer = gtk4::Revealer::builder()
            .transition_type(gtk4::RevealerTransitionType::SlideDown)
            .transition_duration(200)
            .child(content)
            .build();
        header.update_relation(&[accessible::Relation::Controls(&[revealer.upcast_ref()])]);

        let root = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .css_classes(["accordion"])
            .build();
        root.append(&header);
        root.append(&revealer);
        Self {
            root,
            header,
            revealer,
        }
    }

    pub fn sync(&self, expanded: bool) {
        if expanded {
            self.header.add_css_class(EXPANDED);
        } else {
            self.header.remove_css_class(EXPANDED);
        }
        self.header
            .update_state(&[accessible::State::Expanded(Some(expanded))]);
        self.revealer.set_reveal_child(expanded);
    }
}

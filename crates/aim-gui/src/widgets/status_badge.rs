use super::set_accessible_label;
use crate::state::view_model::Badge;
use aim_core::i18n::{t, tf};

/// A pill for apps that need attention. Healthy, current apps have none.
pub fn status_badge(badge: &Badge) -> Option<gtk4::Label> {
    let (text, description, classes) = match badge {
        Badge::None => return None,
        Badge::Issue => (
            t("badge_issue"),
            t("badge_issue_desc"),
            ["pill-status", "issue", "error"],
        ),
        Badge::Update(version) => (
            format!("↑ {version}"),
            tf("badge_update_desc", &[("version", version)]),
            ["pill-status", "update", "accent"],
        ),
    };
    let label = gtk4::Label::builder()
        .label(&text)
        .tooltip_text(&description)
        .valign(gtk4::Align::Center)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(12)
        .css_classes(classes)
        .build();
    set_accessible_label(&label, &description);
    Some(label)
}

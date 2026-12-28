use super::{icon_button, wrapped_label};
use crate::state::error_text::ErrorText;
use crate::state::msg::{Msg, Tx};
use aim_core::i18n::t;
use gtk4::pango;
use gtk4::prelude::*;

const MAX_UNSCROLLED_LEN: usize = 200;

/// The exact command that "Launch" runs.
#[derive(Debug)]
pub struct CommandPreview {
    pub root: gtk4::Box,
    scroller: gtk4::ScrolledWindow,
    text: gtk4::Label,
    copy: gtk4::Button,
}

impl CommandPreview {
    pub fn new(tx: &Tx) -> Self {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let title = gtk4::Label::builder()
            .label(t("detail_command"))
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build();
        let copy = icon_button("edit-copy-symbolic", &t("btn_copy_command"));
        header.append(&title);
        header.append(&copy);

        let text = wrapped_label("", &["monospace"]);
        text.set_selectable(true);
        // Selectable labels would otherwise be the first thing focused on the page.
        text.set_focusable(false);
        text.set_valign(gtk4::Align::Start);
        // A sandboxed command is long; it scrolls instead of pushing the settings away.
        let scroller = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(150)
            .css_classes(["command-preview"])
            .child(&text)
            .build();
        root.append(&header);
        root.append(&scroller);

        let (tx, label) = (tx.clone(), text.clone());
        copy.connect_clicked(move |_| tx.send(Msg::CopyText(label.text().to_string())));
        Self {
            root,
            scroller,
            text,
            copy,
        }
    }

    pub fn sync(&self, preview: &Result<String, ErrorText>) {
        let (text, valid) = match preview {
            Ok(command) => (command, true),
            Err(reason) => (&reason.message, false),
        };
        let details = preview.as_ref().err().map(ToString::to_string);
        self.text.set_tooltip_text(details.as_deref());
        self.text.set_text(text);
        self.text
            .set_attributes(valid.then(|| unbroken_flags(text)).as_ref());
        // Reserving room for a scrollbar would leave a gap below a short command.
        let (policy, height) = if text.len() > MAX_UNSCROLLED_LEN {
            (gtk4::PolicyType::Automatic, 110)
        } else {
            (gtk4::PolicyType::Never, -1)
        };
        self.scroller.set_vscrollbar_policy(policy);
        self.scroller.set_min_content_height(height);
        self.copy.set_sensitive(valid);
        super::args_row::set_error(&self.text, !valid);
    }
}

/// Pango also wraps after hyphens and slashes, which would tear `--ro-bind /sys` apart.
fn unbroken_flags(command: &str) -> pango::AttrList {
    let attributes = pango::AttrList::new();
    for (start, end) in unbreakable(command) {
        let mut attribute = pango::AttrInt::new_allow_breaks(false);
        attribute.set_start_index(start);
        attribute.set_end_index(end);
        attributes.insert(attribute);
    }
    attributes
}

/// Byte ranges of the character pairs that must stay on one line: a hyphen, or the first slash of
/// a path, with whatever follows it. Long paths may still wrap at their other slashes.
fn unbreakable(command: &str) -> Vec<(u32, u32)> {
    let mut ranges = Vec::new();
    let mut previous = ' ';
    let mut chars = command.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if let Some(&(next, following)) = chars.peek()
            && !following.is_whitespace()
            && (c == '-' || (c == '/' && previous.is_whitespace()))
            && let (Ok(start), Ok(end)) = (
                u32::try_from(start),
                u32::try_from(next + following.len_utf8()),
            )
        {
            ranges.push((start, end));
        }
        previous = c;
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_and_the_start_of_paths_stay_on_one_line() {
        let command = "app --ro-bind /sys/dev - -é";
        let pairs: Vec<&str> = unbreakable(command)
            .into_iter()
            .map(|(start, end)| &command[start as usize..end as usize])
            .collect();
        assert_eq!(pairs, ["--", "-r", "-b", "/s", "-é"]);
    }
}

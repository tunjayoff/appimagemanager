//! The install dialog: queue, review of one file, and progress.

mod progress;
mod queue;
mod review;

use crate::state::install::{InstallView, ItemId};
use crate::state::model::Model;
use crate::state::msg::{Msg, Tx};
use aim_core::i18n::t;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use progress::ProgressPage;
use queue::QueuePage;
use review::ReviewPage;
use std::slice;

/// Lets the window's drop target recognise this dialog.
pub const DIALOG_NAME: &str = "install-dialog";

#[derive(Debug)]
pub struct InstallDialog {
    pub dialog: adw::Dialog,
    nav: adw::NavigationView,
    queue: QueuePage,
    review: Option<(ItemId, ReviewPage)>,
    progress: ProgressPage,
    shown: Option<InstallView>,
    tx: Tx,
}

impl InstallDialog {
    pub fn new(session: u64, model: &Model, tx: &Tx) -> Self {
        let nav = adw::NavigationView::new();
        // The shell looks for this overlay, because the dialog covers the one in the window.
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&nav));
        let dialog = adw::Dialog::builder()
            .name(DIALOG_NAME)
            .title(t("install_title"))
            .content_width(560)
            .content_height(600)
            .child(&toasts)
            .build();
        let sender = tx.clone();
        dialog.connect_closed(move |_| sender.send(Msg::InstallClosed(session)));
        // Going back from a review to the queue.
        let sender = tx.clone();
        nav.connect_popped(move |_, _| sender.send(Msg::ShowQueue));

        let mut this = Self {
            queue: QueuePage::new(&dialog, tx),
            progress: ProgressPage::new(&dialog, tx),
            dialog,
            nav,
            review: None,
            shown: None,
            tx: tx.clone(),
        };
        this.sync(model);
        this
    }

    pub fn sync(&mut self, model: &Model) {
        let Some(session) = &model.install else {
            return;
        };
        let view = session.view;
        let is_multi = session.items.len() > 1;
        self.queue.sync(model, session);
        self.progress.sync(model, session);
        self.review = match (view, self.review.take()) {
            (InstallView::Review(id), Some((shown, page))) if shown == id => Some((id, page)),
            (InstallView::Review(id), _) => Some((id, ReviewPage::new(&self.dialog, id, &self.tx))),
            _ => None,
        };
        if let Some((id, page)) = &mut self.review
            && let Some(item) = session.item(*id)
        {
            page.sync(model, item, is_multi);
        }
        if self.shown != Some(view) {
            self.navigate(view, is_multi);
            self.shown = Some(view);
        }
    }

    pub fn sync_mode(&self, model: &Model) {
        if let (Some(session), Some((id, page))) = (&model.install, &self.review)
            && let Some(item) = session.item(*id)
        {
            page.sync_mode(model, item);
        }
    }

    pub fn sync_progress(&self, model: &Model) {
        if let Some(session) = &model.install {
            self.progress.sync_progress(model, session);
            self.queue.sync_progress(session);
        }
    }

    /// Recreates the pages after the language changed.
    pub fn retranslate(&mut self, model: &Model) {
        self.dialog.set_title(&t("install_title"));
        self.queue = QueuePage::new(&self.dialog, &self.tx);
        self.progress = ProgressPage::new(&self.dialog, &self.tx);
        self.review = None;
        self.shown = None;
        self.sync(model);
    }

    fn navigate(&self, view: InstallView, is_multi: bool) {
        let review = self.review.as_ref().map(|(_, page)| page.page());
        match (view, review) {
            (InstallView::Queue, _) => {
                let on_queue = self.nav.visible_page().as_ref() == Some(&self.queue.page);
                if self
                    .shown
                    .is_some_and(|view| matches!(view, InstallView::Review(_)))
                    && self.nav.find_page("queue").is_some()
                    && !on_queue
                {
                    self.nav.pop_to_page(&self.queue.page);
                } else if !on_queue {
                    self.nav.replace(slice::from_ref(&self.queue.page));
                }
            }
            (InstallView::Review(_), Some(review)) if is_multi => {
                if self.nav.visible_page().as_ref() == Some(&self.queue.page) {
                    self.nav.push(review);
                } else {
                    self.nav.replace(&[self.queue.page.clone(), review.clone()]);
                }
            }
            (InstallView::Review(_), Some(review)) => self.nav.replace(slice::from_ref(review)),
            (InstallView::Review(_), None) => {}
            (InstallView::Progress, _) => self.nav.replace(slice::from_ref(&self.progress.page)),
        }
    }
}

/// A page with explicit buttons instead of window controls.
fn dialog_page(
    title: &str,
    tag: &str,
    content: &impl IsA<gtk4::Widget>,
) -> (adw::NavigationPage, adw::HeaderBar) {
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(content));
    let page = adw::NavigationPage::builder()
        .title(title)
        .tag(tag)
        .child(&toolbar)
        .build();
    (page, header)
}

fn close_button(dialog: &adw::Dialog, label: &str) -> gtk4::Button {
    let button = gtk4::Button::with_label(&t(label));
    let dialog = dialog.downgrade();
    button.connect_clicked(move |_| {
        if let Some(dialog) = dialog.upgrade() {
            dialog.close();
        }
    });
    button
}

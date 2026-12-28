//! Changing preferences, and closing the window once everything is written.

use super::Out;
use crate::state::error_text::ErrorText;
use crate::state::model::Model;
use crate::state::msg::{Change, Effect, UnsavedEdits};
use aim_core::i18n::t;
use aim_core::model::Settings;
use std::path::PathBuf;
use uuid::Uuid;

impl Model {
    /// Changes the settings and saves them. Returns `false` when nothing changed.
    pub(super) fn edit_settings(
        &mut self,
        out: &mut Out,
        edit: impl FnOnce(&mut Settings),
    ) -> bool {
        let before = self.settings.clone();
        edit(&mut self.settings);
        if self.settings == before {
            return false;
        }
        self.settings_writes += 1;
        out.effect(Effect::SaveSettings(self.settings.clone()));
        true
    }

    #[must_use]
    pub fn watch_dir(&self) -> PathBuf {
        self.settings
            .watch_folder_path
            .clone()
            .unwrap_or_else(|| self.paths.default_watch_dir.clone())
    }

    /// The folder that is being watched, if any.
    pub(super) fn watched_dir(&self) -> Option<PathBuf> {
        self.settings.watch_folder_enabled.then(|| self.watch_dir())
    }

    /// Files in the watched folder are listed too, so they can be found after the toast is gone.
    pub(super) fn discover_recent(&self, out: &mut Out) {
        out.effect(Effect::DiscoverRecent(self.watched_dir()));
    }

    pub(super) fn set_watch_enabled(&mut self, on: bool, out: &mut Out) {
        if self.edit_settings(out, |s| s.watch_folder_enabled = on) {
            out.effect(Effect::Watch(self.watched_dir()));
            self.discover_recent(out);
            out.change(Change::Preferences);
        }
    }

    pub(super) fn set_watch_folder(&mut self, folder: Option<PathBuf>, out: &mut Out) {
        if self.edit_settings(out, |s| s.watch_folder_path = folder) {
            if self.settings.watch_folder_enabled {
                out.effect(Effect::Watch(self.watched_dir()));
                self.discover_recent(out);
            }
            out.change(Change::Preferences);
        }
    }

    pub(super) fn settings_saved(&mut self, result: Result<(), ErrorText>, out: &mut Out) {
        self.settings_writes = self.settings_writes.saturating_sub(1);
        if let Err(e) = result {
            self.keep_open(out);
            out.error(t("toast_settings_failed"), e);
        }
        self.close_if_ready(out);
    }

    pub(super) fn close_requested(&mut self, out: &mut Out) {
        // Another process, such as the command line, can hold up the edits as well.
        let stuck = self.closing && self.has_unsaved_edits();
        if self.jobs.is_idle() && !stuck {
            self.begin_close(out);
        } else {
            let edits = if !self.has_unsaved_edits() {
                UnsavedEdits::None
            } else if self.closing {
                UnsavedEdits::Lost
            } else {
                UnsavedEdits::SavedFirst
            };
            out.change(Change::ConfirmClose {
                jobs: self.jobs.count(),
                edits,
            });
        }
    }

    pub(super) fn close_confirmed(&mut self, out: &mut Out) {
        if self.closing {
            // Asked again while a running operation still holds up the edits. Enough waiting.
            out.change(Change::CloseWindow);
            return;
        }
        self.begin_close(out);
        if self.drafts.values().any(|draft| draft.saving.is_some()) {
            out.toast(t("toast_closing"));
        }
    }

    /// Something could not be saved, so the window stays and the waiting jobs go on.
    pub(super) fn keep_open(&mut self, out: &mut Out) {
        if std::mem::take(&mut self.closing) {
            self.start_next_job(out);
        }
    }

    fn begin_close(&mut self, out: &mut Out) {
        self.closing = true;
        // Failed drafts are not tried again, or a full disk would keep the window open forever.
        let ids: Vec<Uuid> = self
            .drafts
            .iter()
            .filter(|(_, draft)| draft.is_dirty())
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.save_draft(id, out);
        }
        self.close_if_ready(out);
    }

    pub(super) fn close_if_ready(&self, out: &mut Out) {
        let saving = self.drafts.values().any(|draft| draft.saving.is_some());
        if self.closing && !saving && self.settings_writes == 0 {
            out.change(Change::CloseWindow);
        }
    }
}

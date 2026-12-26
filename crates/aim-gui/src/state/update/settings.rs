//! Changing preferences, and closing the window once everything is written.

use super::Out;
use crate::state::error_text::ErrorText;
use crate::state::model::Model;
use crate::state::msg::{Change, Effect};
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

    pub(super) fn set_watch_enabled(&mut self, on: bool, out: &mut Out) {
        if self.edit_settings(out, |s| s.watch_folder_enabled = on) {
            out.effect(Effect::Watch(on.then(|| self.watch_dir())));
            out.change(Change::Preferences);
        }
    }

    pub(super) fn set_watch_folder(&mut self, folder: Option<PathBuf>, out: &mut Out) {
        if self.edit_settings(out, |s| s.watch_folder_path = folder) {
            if self.settings.watch_folder_enabled {
                out.effect(Effect::Watch(Some(self.watch_dir())));
            }
            out.change(Change::Preferences);
        }
    }

    pub(super) fn settings_saved(&mut self, result: Result<(), ErrorText>, out: &mut Out) {
        self.settings_writes = self.settings_writes.saturating_sub(1);
        if let Err(e) = result {
            self.closing = false;
            out.error(t("toast_settings_failed"), e);
        }
        self.close_if_ready(out);
    }

    pub(super) fn close_requested(&mut self, out: &mut Out) {
        if self.jobs.is_idle() {
            self.begin_close(out);
        } else {
            out.change(Change::ConfirmClose(self.jobs.count()));
        }
    }

    pub(super) fn begin_close(&mut self, out: &mut Out) {
        self.closing = true;
        let ids: Vec<Uuid> = self.drafts.keys().copied().collect();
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

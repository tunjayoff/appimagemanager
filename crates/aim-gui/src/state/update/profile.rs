//! Editing the launch profile of an app and saving it in the background.

use super::Out;
use crate::state::draft::{DraftChange, ProfileDraft};
use crate::state::error_text::ErrorText;
use crate::state::model::{Model, UpdateState};
use crate::state::msg::{Change, Effect, ProfileEdit, ToastAction, UndoEdit};
use aim_core::i18n::t;
use aim_core::model::{AppRecord, LeftoverItem};
use uuid::Uuid;

impl Model {
    pub(super) fn edit_profile(&mut self, id: Uuid, edit: ProfileEdit, out: &mut Out) {
        let sandbox_by_default = self.settings.default_sandbox && self.system.has_bwrap;
        let undo_text = match &edit {
            ProfileEdit::EnvRemove(_) => "toast_env_removed",
            ProfileEdit::RemoveFolder(_) => "toast_folder_removed",
            _ => "toast_profile_reset",
        };
        let Some(draft) = self.drafts.get_mut(&id) else {
            return;
        };
        let rev = draft.rev;
        let (change, undo) = draft.apply(edit, sandbox_by_default);
        if draft.rev != rev {
            out.effect(Effect::DebounceProfile(id, draft.rev));
            out.change(Change::DetailDraft);
        }
        draft_changed(change, out);
        if let Some(undo) = undo {
            out.toast_with(t(undo_text), ToastAction::Undo(id, undo));
        }
    }

    /// Saves a draft once it has not been edited for a moment.
    pub(super) fn flush_profile(&mut self, id: Uuid, rev: u64, out: &mut Out) {
        if self.drafts.get(&id).is_some_and(|draft| draft.rev == rev) {
            self.save_draft(id, out);
        }
    }

    pub(super) fn undo_edit(&mut self, id: Uuid, undo: UndoEdit, out: &mut Out) {
        let Some(app) = self.app(id) else { return };
        // The page may have been closed since, which also dropped the draft.
        let fresh = ProfileDraft::new(&app.record);
        let draft = self.drafts.entry(id).or_insert(fresh);
        let change = draft.undo(undo);
        out.effect(Effect::DebounceProfile(id, draft.rev));
        out.change(Change::DetailDraft);
        draft_changed(change, out);
    }

    /// Writes the valid part of a draft unless something else is writing the same record.
    pub(super) fn save_draft(&mut self, id: Uuid, out: &mut Out) {
        let busy = self.jobs.busy(id).is_some();
        let Some(record) = self.effective_record(id) else {
            return;
        };
        let unchanged = self.app(id).is_some_and(|app| {
            app.record.launch_profile == record.launch_profile
                && app.record.custom_update_repo == record.custom_update_repo
        });
        let Some(draft) = self.drafts.get_mut(&id) else {
            return;
        };
        if !draft.is_dirty() {
            return;
        }
        if busy || draft.saving.is_some() {
            draft.flush_pending = true;
        } else if unchanged {
            draft.saved_rev = draft.rev;
        } else {
            draft.saving = Some(draft.rev);
            out.effect(Effect::SaveProfile {
                app: id,
                rev: draft.rev,
                profile: Box::new(record.launch_profile),
                repo: record.custom_update_repo,
            });
        }
    }

    pub(super) fn profile_saved(
        &mut self,
        id: Uuid,
        rev: u64,
        result: Result<Box<AppRecord>, ErrorText>,
        out: &mut Out,
    ) {
        if let Some(draft) = self.drafts.get_mut(&id) {
            draft.saving = None;
            // A failed revision is given up as well; retrying forever would block closing.
            draft.saved_rev = rev;
        }
        match result {
            Ok(record) => {
                if let Some(app) = self.app_mut(id) {
                    let new_source = app.record.custom_update_repo != record.custom_update_repo;
                    if new_source && app.update != UpdateState::Checking {
                        app.update = UpdateState::Unknown;
                    }
                    app.record = *record;
                }
                // A load that started before the write would bring the old profile back.
                if self.loaded_seq != self.load_seq {
                    self.reload(out);
                }
                out.change(Change::DetailStatus);
                out.change(Change::Library);
            }
            Err(e) => {
                self.closing = false;
                out.error(t("toast_profile_failed"), e);
            }
        }
        self.flush_pending(id, out);
        self.forget_draft_if_done(id);
        self.close_if_ready(out);
    }

    pub(super) fn flush_pending(&mut self, id: Uuid, out: &mut Out) {
        if let Some(draft) = self.drafts.get_mut(&id)
            && std::mem::take(&mut draft.flush_pending)
        {
            self.save_draft(id, out);
        }
    }

    /// Keeps drafts with invalid rows, so they are still there when the page is reopened.
    pub(super) fn forget_draft_if_done(&mut self, id: Uuid) {
        if self.ui.detail != Some(id)
            && self.drafts.get(&id).is_some_and(|draft| {
                !draft.is_dirty() && draft.saving.is_none() && draft.is_valid()
            })
        {
            self.drafts.remove(&id);
        }
    }

    /// Picks up profile changes made outside the GUI without touching unsaved edits.
    pub(super) fn sync_clean_drafts(&mut self, out: &mut Out) {
        let ids: Vec<Uuid> = self.drafts.keys().copied().collect();
        for id in ids {
            let Some(record) = self.app(id).map(|app| app.record.clone()) else {
                self.drafts.remove(&id);
                continue;
            };
            let Some(draft) = self.drafts.get(&id) else {
                continue;
            };
            let clean = !draft.is_dirty() && draft.saving.is_none() && draft.is_valid();
            let outdated = draft.build_profile(&record.launch_profile) != record.launch_profile
                || draft.build_repo(None) != record.custom_update_repo;
            if clean && outdated {
                self.drafts.insert(id, ProfileDraft::new(&record));
                if self.ui.detail == Some(id) {
                    out.change(Change::DetailRebuild);
                }
            }
        }
    }

    pub(super) fn user_data_found(&mut self, id: Uuid, items: Vec<LeftoverItem>, out: &mut Out) {
        self.user_data.insert(id, items);
        out.change(Change::DetailFolders);
        out.change(Change::Uninstall);
    }
}

fn draft_changed(change: DraftChange, out: &mut Out) {
    match change {
        DraftChange::None | DraftChange::InPlace => {}
        DraftChange::EnvRows(focus) => out.change(Change::DetailEnvRows(focus)),
        DraftChange::Folders => out.change(Change::DetailFolders),
        DraftChange::All => out.change(Change::DetailRebuild),
    }
}

pub(super) fn discover_user_data(record: &AppRecord) -> Effect {
    Effect::DiscoverUserData {
        app: record.id,
        name: record.name.clone(),
        slug: record.slug.clone(),
    }
}

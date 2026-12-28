//! Checking for updates, applying them and repairing broken apps.

use super::{Out, failure_details};
use crate::state::error_text::ErrorText;
use crate::state::model::{Model, UpdateBatch, UpdateCheckRun, UpdateState};
use crate::state::msg::{
    Change, Effect, JobKind, PickFiles, RenamedUpdate, ToastAction, UpdateStamp,
};
use crate::state::view_model::{display_version, tn};
use aim_core::i18n::{t, tf};
use aim_core::model::{AppRecord, UpdateStatus};
use aim_core::ops::InstallResult;
use uuid::Uuid;

impl Model {
    pub(super) fn check_all_updates(&mut self, silent: bool, out: &mut Out) {
        if let Some(run) = &mut self.check {
            run.silent &= silent;
            return;
        }
        let records: Vec<AppRecord> = self
            .apps
            .iter()
            .filter(|app| self.jobs.busy(app.record.id).is_none())
            .filter_map(|app| self.effective_record(app.record.id))
            .collect();
        if records.is_empty() {
            if !silent {
                out.toast(t("toast_no_updates"));
            }
            return;
        }
        self.check = Some(UpdateCheckRun {
            pending: records.iter().map(|record| record.id).collect(),
            silent,
            ..UpdateCheckRun::default()
        });
        self.start_check(records, out);
    }

    pub(super) fn check_update(&mut self, id: Uuid, out: &mut Out) {
        let checking = self
            .app(id)
            .is_none_or(|app| app.update == UpdateState::Checking);
        if checking || self.jobs.busy(id).is_some() {
            return;
        }
        self.save_draft(id, out);
        if let Some(record) = self.effective_record(id) {
            self.start_check(vec![record], out);
        }
    }

    fn start_check(&mut self, records: Vec<AppRecord>, out: &mut Out) {
        for record in &records {
            if let Some(app) = self.app_mut(record.id) {
                app.check_error = None;
                // A known update stays usable while a background check runs.
                if app.candidate().is_none() {
                    app.update = UpdateState::Checking;
                }
            }
        }
        out.change(Change::Library);
        out.change(Change::DetailStatus);
        out.effect(Effect::CheckUpdates(records));
    }

    pub(super) fn update_checked(
        &mut self,
        stamp: &UpdateStamp,
        result: Result<UpdateStatus, ErrorText>,
        out: &mut Out,
    ) {
        let current = self
            .effective_record(stamp.app)
            .is_some_and(|record| UpdateStamp::of(&record) == *stamp);
        let name = self
            .app(stamp.app)
            .map(|app| app.record.name.clone())
            .unwrap_or_default();
        let result = result.map(|status| match status {
            UpdateStatus::NoSource => UpdateState::NoSource,
            UpdateStatus::UpToDate => UpdateState::UpToDate,
            UpdateStatus::Available(candidate) => UpdateState::Available(Box::new(candidate)),
        });

        if let Some(run) = &mut self.check
            && run.pending.remove(&stamp.app)
        {
            run.with_source += usize::from(result != Ok(UpdateState::NoSource));
            match &result {
                Ok(UpdateState::Available(_)) if current => run.found += 1,
                Ok(_) => {}
                Err(e) => run.failed.push((name, e.clone())),
            }
            if run.pending.is_empty()
                && let Some(run) = self.check.take()
            {
                report_check(&run, out);
            }
        }

        if let Some(app) = self.app_mut(stamp.app) {
            if app.update == UpdateState::Checking {
                app.update = UpdateState::Unknown;
            }
            if current {
                match result {
                    Ok(state) => app.update = state,
                    // Being offline for a moment does not make a known update go away.
                    Err(e) => app.check_error = Some(e),
                }
            }
        }
        out.change(Change::Library);
        out.change(Change::DetailStatus);
    }

    pub(super) fn enqueue_update(&mut self, id: Uuid, out: &mut Out) -> bool {
        if self.jobs.busy(id).is_some() {
            return false;
        }
        let Some(app) = self.app(id) else {
            return false;
        };
        let Some(candidate) = app.candidate() else {
            return false;
        };
        let kind = JobKind::Update {
            app: Box::new(app.record.clone()),
            candidate: Box::new(candidate.clone()),
        };
        self.enqueue(kind, Some(id), None, out);
        true
    }

    pub(super) fn update_all(&mut self, out: &mut Out) {
        if self.batch.is_some() {
            return;
        }
        let ids: Vec<Uuid> = self
            .apps
            .iter()
            .filter(|app| app.candidate().is_some())
            .map(|app| app.record.id)
            .collect();
        let mut batch = UpdateBatch::default();
        for id in ids {
            if self.enqueue_update(id, out) {
                batch.pending.insert(id);
            }
        }
        if !batch.pending.is_empty() {
            self.batch = Some(batch);
        }
    }

    /// Records a result of "Update All". Returns `false` when `id` is not part of a batch.
    pub(super) fn batch_result(
        &mut self,
        id: Uuid,
        name: &str,
        result: &Result<Box<InstallResult>, ErrorText>,
        out: &mut Out,
    ) -> bool {
        let Some(batch) = &mut self.batch else {
            return false;
        };
        if !batch.pending.remove(&id) {
            return false;
        }
        match result {
            Ok(done) => batch
                .updated
                .push(format!("{} {}", done.record.name, done.record.version)),
            Err(e) => batch.failed.push((name.to_owned(), e.clone())),
        }
        self.report_batch(out);
        true
    }

    /// Like [`Self::batch_result`], for an update that the user took back.
    pub(super) fn batch_cancelled(&mut self, id: Uuid, out: &mut Out) -> bool {
        let Some(batch) = &mut self.batch else {
            return false;
        };
        if !batch.pending.remove(&id) {
            return false;
        }
        batch.cancelled += 1;
        self.report_batch(out);
        true
    }

    /// Sums up "Update All" once its last app is done.
    fn report_batch(&mut self, out: &mut Out) {
        let Some(batch) = self.batch.take_if(|batch| batch.pending.is_empty()) else {
            return;
        };
        let updated = tn("summary_updated", batch.updated.len());
        let mut parts = vec![updated.clone()];
        for (key, count) in [
            ("summary_failed", batch.failed.len()),
            ("summary_cancelled", batch.cancelled),
        ] {
            if count > 0 {
                parts.push(tn(key, count));
            }
        }
        let summary = parts.join(", ");
        match failure_details(batch.failed.into_iter()) {
            None => out.toast(summary),
            Some(mut details) => {
                if !batch.updated.is_empty() {
                    details = format!("{updated}: {}\n\n{details}", batch.updated.join(", "));
                }
                out.error(summary, details);
            }
        }
    }

    /// Asks whether the downloaded app is the installed one under a new name.
    pub(super) fn update_renamed(&mut self, app: &AppRecord, update: RenamedUpdate, out: &mut Out) {
        // "Update All" does not wait for the answer and counts the app as not updated.
        self.batch_result(app.id, &app.name, &Err(update.reason.clone()), out);
        out.change(Change::ConfirmRename {
            app: app.id,
            name: app.name.clone(),
            found: update.found.clone(),
        });
        if let Some(previous) = self.renamed.insert(app.id, update) {
            out.effect(Effect::DiscardDownload(previous.file));
        }
    }

    pub(super) fn rename_answered(&mut self, id: Uuid, same_app: bool, out: &mut Out) {
        let Some(RenamedUpdate { file, .. }) = self.renamed.remove(&id) else {
            return;
        };
        match self.app(id) {
            Some(app) if same_app => {
                let app = Box::new(app.record.clone());
                self.enqueue(JobKind::Renamed { app, file }, Some(id), None, out);
            }
            _ => out.effect(Effect::DiscardDownload(file)),
        }
    }

    pub(super) fn repair(&mut self, id: Uuid, out: &mut Out) {
        let Some(app) = self.app(id) else { return };
        if app.health.is_ok() || self.jobs.busy(id).is_some() {
            return;
        }
        if app.can_self_repair() {
            let kind = JobKind::Repair(Box::new(app.record.clone()));
            self.enqueue(kind, Some(id), None, out);
        } else {
            out.change(Change::PickFiles(PickFiles::Upgrade(id)));
        }
    }
}

pub(super) fn upgrade_text(record: &AppRecord) -> String {
    match display_version(&record.version) {
        Some(version) => tf(
            "toast_upgraded",
            &[("name", &record.name), ("version", version)],
        ),
        None => tf("toast_updated", &[("name", &record.name)]),
    }
}

fn report_check(run: &UpdateCheckRun, out: &mut Out) {
    if run.silent {
        return;
    }
    if let Some(details) = failure_details(run.failed.iter().cloned()) {
        out.error(tn("toast_check_failed", run.failed.len()), details);
    } else if run.found > 0 {
        out.toast_with(
            tn("toast_updates_found", run.found),
            ToastAction::ShowUpdates,
        );
    } else if run.with_source == 0 {
        out.toast(t("toast_no_update_source"));
    } else {
        out.toast(t("toast_no_updates"));
    }
}

//! Background jobs: queueing them, following their progress and handling their results.

use super::Out;
use super::maintenance::removal_toast;
use super::updates::upgrade_text;
use crate::state::error_text::ErrorText;
use crate::state::install::{ItemId, ItemStatus};
use crate::state::model::{AppEntry, JobProgress, Model, RunningJob};
use crate::state::msg::{Change, Effect, Job, JobId, JobKind, JobOutcome};
use aim_core::i18n::tf;
use aim_core::model::{AppHealth, AppRecord, ProgressEvent};
use aim_core::ops::InstallResult;
use uuid::Uuid;

impl Model {
    pub(super) fn enqueue(
        &mut self,
        kind: JobKind,
        app_id: Option<Uuid>,
        item: Option<ItemId>,
        out: &mut Out,
    ) {
        let id = JobId(self.fresh_id());
        let job = Job {
            id,
            kind,
            app_id,
            item,
        };
        if job.kind.is_exclusive() {
            self.jobs.queue.push_back(job);
            self.start_next_job(out);
        } else {
            self.start_job(job, out);
        }
        self.job_state_changed(out);
    }

    /// Runs installations one at a time, so password prompts and disk writes never overlap.
    ///
    /// Nothing new starts while the window is closing, as it would only be interrupted.
    pub(super) fn start_next_job(&mut self, out: &mut Out) {
        let occupied = self
            .jobs
            .running
            .values()
            .any(|running| running.job.kind.is_exclusive());
        if !occupied
            && !self.closing
            && let Some(job) = self.jobs.queue.pop_front()
        {
            self.start_job(job, out);
        }
    }

    fn start_job(&mut self, mut job: Job, out: &mut Out) {
        if let Some(item) = job
            .item
            .and_then(|id| self.install.as_mut().and_then(|s| s.item_mut(id)))
        {
            item.status = ItemStatus::Installing;
        }
        // The app may have been changed by a job that ran since this one was queued.
        if let Some(current) = job.app_id.and_then(|id| self.app(id))
            && let JobKind::Update { app, .. } | JobKind::Renamed { app, .. } | JobKind::Repair(app) =
                &mut job.kind
        {
            **app = current.record.clone();
        }
        let id = job.id;
        out.effect(Effect::Run(id, job.kind.clone()));
        self.jobs.running.insert(
            id,
            RunningJob {
                job,
                progress: None,
                cancelling: false,
            },
        );
    }

    /// Takes back a job that has not changed any file yet.
    pub(super) fn cancel_job(&mut self, id: JobId, out: &mut Out) {
        if let Some(running) = self.jobs.running.get_mut(&id) {
            if running.is_cancellable() {
                running.cancelling = true;
                // `JobDone` follows, also if the download was faster.
                out.effect(Effect::AbortDownload(id));
                out.change(Change::DetailStatus);
            }
            return;
        }
        let Some(index) = self.jobs.queue.iter().position(|job| job.id == id) else {
            return;
        };
        let Some(job) = self.jobs.queue.remove(index) else {
            return;
        };
        if let Some(item) = job
            .item
            .and_then(|id| self.install.as_mut().and_then(|s| s.item_mut(id)))
        {
            item.status = ItemStatus::Skipped;
            self.report_session(out);
        }
        if let JobKind::Renamed { file, .. } = &job.kind {
            out.effect(Effect::DiscardDownload(file.clone()));
        }
        self.cancelled(&job, out);
        self.after_job(&job, out);
    }

    fn cancelled(&mut self, job: &Job, out: &mut Out) {
        let (Some(id), JobKind::Update { app, .. }) = (job.app_id, &job.kind) else {
            return;
        };
        if !self.batch_cancelled(id, out) {
            out.toast(tf("toast_update_cancelled", &[("name", &app.name)]));
        }
    }

    fn job_state_changed(&self, out: &mut Out) {
        out.change(Change::Library);
        out.change(Change::DetailStatus);
        out.change(Change::Maintenance);
        if self.install.is_some() {
            out.change(Change::Install);
        }
    }

    pub(super) fn job_progress(&mut self, id: JobId, event: &ProgressEvent, out: &mut Out) {
        let Some(running) = self.jobs.running.get_mut(&id) else {
            return;
        };
        running.progress = Some(JobProgress {
            stage: event.stage,
            fraction: event.fraction.clamp(0.0, 1.0),
        });
        if running.job.item.is_some() {
            out.change(Change::InstallProgress);
        }
        if running.job.app_id.is_some() && running.job.app_id == self.ui.detail {
            out.change(Change::DetailStatus);
        }
    }

    pub(super) fn job_done(&mut self, id: JobId, outcome: JobOutcome, out: &mut Out) {
        let Some(RunningJob { job, .. }) = self.jobs.running.remove(&id) else {
            return;
        };
        match outcome {
            JobOutcome::Installed(result) => self.installed(&job, result, out),
            JobOutcome::Uninstalled(result) => self.uninstalled(&job, result, out),
            JobOutcome::Cleaned(report) => {
                removal_toast("toast_cleaned", "toast_cleaned_partly", None, report, out);
            }
            JobOutcome::Renamed(update) => {
                if let JobKind::Update { app, .. } = &job.kind {
                    self.update_renamed(app, update, out);
                }
            }
            JobOutcome::Cancelled => self.cancelled(&job, out),
        }
        self.after_job(&job, out);
        self.reload(out);
        self.maintenance.stale = true;
        if self.jobs.is_idle() {
            self.scan_if_stale(out);
        }
    }

    /// Continues with whatever had to wait for `job`.
    fn after_job(&mut self, job: &Job, out: &mut Out) {
        if let Some(app) = job.app_id {
            self.flush_pending(app, out);
        }
        self.start_next_job(out);
        self.job_state_changed(out);
    }

    fn installed(
        &mut self,
        job: &Job,
        result: Result<Box<InstallResult>, ErrorText>,
        out: &mut Out,
    ) {
        if let Ok(done) = &result {
            self.adopt_record(&done.record);
        }
        if let Some(item) = job.item {
            self.item_installed(item, result, out);
            return;
        }
        let name = match &job.kind {
            JobKind::Update { app, .. } | JobKind::Renamed { app, .. } | JobKind::Repair(app) => {
                app.name.clone()
            }
            _ => String::new(),
        };
        if job
            .app_id
            .is_some_and(|id| self.batch_result(id, &name, &result, out))
        {
            return;
        }
        let repaired = matches!(job.kind, JobKind::Repair(_));
        match result {
            Ok(_) if repaired => out.toast(tf("toast_repaired", &[("name", &name)])),
            Ok(done) => out.toast(upgrade_text(&done.record)),
            Err(e) if repaired => out.error(tf("toast_repair_failed", &[("name", &name)]), e),
            Err(e) => out.error(tf("toast_update_failed", &[("name", &name)]), e),
        }
    }

    /// Shows the new version right away; the reload that follows checks its files.
    fn adopt_record(&mut self, record: &AppRecord) {
        let mut entry = AppEntry::new(record.clone(), AppHealth::Ok);
        if let Some(app) = self.app_mut(record.id) {
            if app.record.source_sha256 == record.source_sha256 {
                entry.update = std::mem::take(&mut app.update);
                entry.check_error = app.check_error.take();
            }
            *app = entry;
        } else {
            self.apps.push(entry);
        }
    }
}

//! Uninstalling apps, and finding and removing leftovers.

use super::Out;
use super::profile::discover_user_data;
use crate::state::error_text::ErrorText;
use crate::state::model::{Model, RootPage, ScanState, UninstallPrompt};
use crate::state::msg::{Change, Effect, Job, JobKind, RemovalReport};
use crate::state::view_model::tn;
use aim_core::i18n::tf;
use aim_core::model::LeftoverItem;
use std::collections::BTreeSet;
use std::path::PathBuf;
use uuid::Uuid;

impl Model {
    pub(super) fn request_uninstall(&mut self, id: Uuid, out: &mut Out) {
        if self.jobs.busy(id).is_none()
            && let Some(app) = self.app(id)
        {
            out.effect(discover_user_data(&app.record));
            self.user_data.remove(&id);
            self.uninstall = Some(UninstallPrompt {
                app_id: id,
                selected: BTreeSet::new(),
            });
            out.change(Change::Uninstall);
        }
    }

    pub(super) fn toggle_purge(&mut self, path: PathBuf, on: bool) {
        if let Some(prompt) = &mut self.uninstall {
            set_member(&mut prompt.selected, path, on);
        }
    }

    pub(super) fn uninstall_cancelled(&mut self, out: &mut Out) {
        self.uninstall = None;
        out.change(Change::Uninstall);
    }

    pub(super) fn uninstall_confirmed(&mut self, out: &mut Out) {
        let Some(prompt) = self.uninstall.take() else {
            return;
        };
        out.change(Change::Uninstall);
        let id = prompt.app_id;
        if self.jobs.busy(id).is_some() {
            return;
        }
        let Some(app) = self.app(id) else { return };
        let purge = self
            .user_data
            .get(&id)
            .into_iter()
            .flatten()
            .filter(|item| prompt.selected.contains(&item.path))
            .cloned()
            .collect();
        let kind = JobKind::Uninstall {
            app: Box::new(app.record.clone()),
            purge,
        };
        self.enqueue(kind, Some(id), None, out);
    }

    pub(super) fn uninstalled(
        &mut self,
        job: &Job,
        result: Result<RemovalReport, ErrorText>,
        out: &mut Out,
    ) {
        let JobKind::Uninstall { app, .. } = &job.kind else {
            return;
        };
        let report = match result {
            Ok(report) => report,
            Err(e) => {
                out.error(tf("toast_uninstall_failed", &[("name", &app.name)]), e);
                return;
            }
        };
        self.apps.retain(|entry| entry.record.id != app.id);
        out.change(Change::Recent);
        self.drafts.remove(&app.id);
        self.user_data.remove(&app.id);
        if self.ui.detail == Some(app.id) {
            self.ui.detail = None;
            out.change(Change::Route);
        }
        if report.removed == report.requested {
            out.toast(tf("toast_uninstalled", &[("name", &app.name)]));
        } else {
            removal_toast(
                "toast_uninstalled",
                "toast_uninstalled_partly",
                Some(&app.name),
                report,
                out,
            );
        }
    }

    pub(super) fn scan_if_stale(&mut self, out: &mut Out) {
        let never = matches!(self.maintenance.scan, ScanState::Idle);
        if self.ui.page == RootPage::Maintenance && (never || self.maintenance.stale) {
            self.scan(out);
        }
    }

    pub(super) fn scan(&mut self, out: &mut Out) {
        // Files of a running installation have no record yet and would look like leftovers.
        if !self.jobs.is_idle() {
            self.maintenance.stale = true;
            return;
        }
        self.scan_seq += 1;
        self.maintenance.scan = ScanState::Scanning;
        self.maintenance.stale = false;
        out.effect(Effect::Scan(self.scan_seq));
        out.change(Change::Maintenance);
    }

    pub(super) fn scanned(
        &mut self,
        seq: u64,
        result: Result<Vec<LeftoverItem>, ErrorText>,
        out: &mut Out,
    ) {
        if seq != self.scan_seq {
            return;
        }
        // A job that started during the scan may have created half of what was found.
        if !self.jobs.is_idle() {
            self.maintenance.stale = true;
            self.maintenance.scan = ScanState::Ready;
            out.change(Change::Maintenance);
            return;
        }
        let maintenance = &mut self.maintenance;
        match result {
            Ok(items) => {
                let known: BTreeSet<PathBuf> = maintenance
                    .items
                    .iter()
                    .map(|item| item.path.clone())
                    .collect();
                // New items get the safe default; known ones keep the user's choice.
                let checked = items
                    .iter()
                    .filter(|item| {
                        if known.contains(&item.path) {
                            maintenance.checked.contains(&item.path)
                        } else {
                            item.is_auto_cleanable()
                        }
                    })
                    .map(|item| item.path.clone())
                    .collect();
                maintenance.checked = checked;
                maintenance.items = items;
                maintenance.scan = ScanState::Ready;
            }
            Err(e) => maintenance.scan = ScanState::Failed(e),
        }
        out.change(Change::Maintenance);
    }

    pub(super) fn toggle_leftover(&mut self, path: PathBuf, on: bool, out: &mut Out) {
        set_member(&mut self.maintenance.checked, path, on);
        out.change(Change::MaintenanceSelection);
    }

    pub(super) fn request_cleanup(&self, out: &mut Out) {
        let selected = self.maintenance.selected();
        if !selected.is_empty() && self.jobs.is_idle() {
            out.change(Change::ConfirmCleanup(selected));
        }
    }

    pub(super) fn cleanup_confirmed(&mut self, paths: &[PathBuf], out: &mut Out) {
        // Exactly what the dialog listed, even if a rescan changed the selection since.
        let items: Vec<LeftoverItem> = self
            .maintenance
            .items
            .iter()
            .filter(|item| paths.contains(&item.path))
            .cloned()
            .collect();
        if !items.is_empty() && self.jobs.is_idle() {
            self.enqueue(JobKind::Cleanup(items), None, None, out);
        }
    }
}

fn set_member(set: &mut BTreeSet<PathBuf>, path: PathBuf, member: bool) {
    if member {
        set.insert(path);
    } else {
        set.remove(&path);
    }
}

pub(super) fn removal_toast(
    complete: &str,
    partial: &str,
    name: Option<&str>,
    report: RemovalReport,
    out: &mut Out,
) {
    let name = name.unwrap_or_default();
    if report.removed == report.requested {
        out.toast(tn(complete, report.removed));
        return;
    }
    let text = tf(
        partial,
        &[
            ("name", name),
            ("removed", &report.removed.to_string()),
            ("total", &report.requested.to_string()),
        ],
    );
    match report.error {
        Some(e) => out.error(text, e),
        None => out.toast(text),
    }
}

//! The install dialog: choosing files, reviewing them and showing the results.

use super::{Out, failure_details};
use crate::state::error_text::ErrorText;
use crate::state::install::{
    InstallSession, InstallView, InstalledItem, ItemId, ItemStatus, ModeChoice, Original, QueueItem,
};
use crate::state::model::Model;
use crate::state::msg::{Change, DragInfo, Effect, JobKind, ToastAction};
use crate::state::view_model::tn;
use aim_core::i18n::{t, tf};
use aim_core::model::{AppImageMetadata, InstallMode};
use aim_core::ops::{InstallOptions, InstallResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

impl Model {
    pub(super) fn drag(&mut self, info: Option<DragInfo>, out: &mut Out) {
        if self.ui.drag != info {
            self.ui.drag = info;
            out.change(Change::Drag);
        }
    }

    pub(super) fn offer_files(&mut self, paths: Vec<PathBuf>, target: Option<Uuid>, out: &mut Out) {
        let mut session = match self.install.take() {
            Some(session) if session.is_running() || session.needs_decision() => session,
            finished => InstallSession {
                // An open dialog is reused, and it reports being closed under its first ID.
                id: match finished {
                    Some(session) if session.visible => session.id,
                    _ => self.fresh_id(),
                },
                items: Vec::new(),
                view: InstallView::Queue,
                visible: true,
            },
        };

        let mut added = None;
        for path in paths {
            let known = session.items.iter().any(|item| {
                item.path == path && (!item.status.was_started() || item.status.is_pending())
            });
            if known {
                continue;
            }
            let id = ItemId(self.fresh_id());
            session.items.push(QueueItem {
                id,
                path: path.clone(),
                status: ItemStatus::Inspecting,
                meta: None,
                mode: None,
                target,
                force_target: false,
            });
            out.effect(Effect::Inspect(id, path));
            added = Some(id);
        }

        if session.items.is_empty() {
            return;
        }
        if !session.is_running() {
            session.view = match (session.items.len(), added) {
                (1, Some(id)) => InstallView::Review(id),
                (1, None) => session.view,
                _ => InstallView::Queue,
            };
        }
        session.visible = true;
        self.install = Some(session);
        out.change(Change::Install);
    }

    pub(super) fn inspected(
        &mut self,
        id: ItemId,
        result: Result<Arc<AppImageMetadata>, ErrorText>,
        out: &mut Out,
    ) {
        let Some(item) = self.install.as_mut().and_then(|s| s.item_mut(id)) else {
            return;
        };
        if item.status != ItemStatus::Inspecting {
            return;
        }
        match result {
            Ok(meta) => {
                item.status = ItemStatus::Ready;
                item.meta = Some(meta);
            }
            Err(e) => item.status = ItemStatus::Invalid(e),
        }
        out.change(Change::Install);
    }

    pub(super) fn review_item(&mut self, id: ItemId, out: &mut Out) {
        if let Some(session) = &mut self.install
            && !session.is_running()
            && session
                .item(id)
                .is_some_and(|item| item.status == ItemStatus::Ready)
        {
            session.view = InstallView::Review(id);
            out.change(Change::Install);
        }
    }

    pub(super) fn show_queue(&mut self, out: &mut Out) {
        if let Some(session) = &mut self.install
            && matches!(session.view, InstallView::Review(_))
            && session.items.len() > 1
        {
            session.view = InstallView::Queue;
            out.change(Change::Install);
        }
    }

    pub(super) fn remove_item(&mut self, id: ItemId, out: &mut Out) {
        if let Some(session) = &mut self.install {
            session
                .items
                .retain(|item| item.id != id || item.status.was_started());
            out.change(Change::Install);
        }
    }

    pub(super) fn set_item_mode(&mut self, id: ItemId, mode: InstallMode, out: &mut Out) {
        let has_pkexec = self.system.has_pkexec;
        if let Some(item) = self.install.as_mut().and_then(|s| s.item_mut(id))
            && item.status == ItemStatus::Ready
            && let Some(meta) = &item.meta
            && ModeChoice::of(&mode)
                .blocked(meta.format, has_pkexec)
                .is_none()
        {
            item.mode = Some(mode);
            out.change(Change::InstallMode);
        }
    }

    pub(super) fn edit_item(
        &mut self,
        id: ItemId,
        out: &mut Out,
        edit: impl FnOnce(&mut QueueItem),
    ) {
        if let Some(item) = self.install.as_mut().and_then(|s| s.item_mut(id))
            && item.status == ItemStatus::Ready
        {
            edit(item);
            out.change(Change::Install);
        }
    }

    pub(super) fn install_items(&mut self, ids: &[ItemId], out: &mut Out) {
        let mut jobs = Vec::new();
        for id in ids {
            let Some(item) = self.install.as_ref().and_then(|s| s.item(*id)) else {
                continue;
            };
            if !self.is_installable(item) {
                continue;
            }
            let existing = self.installed_counterpart(item).map(|app| app.record.id);
            let options = InstallOptions {
                enable_default_sandbox: self.settings.default_sandbox && self.system.has_bwrap,
                force_target: item.force_target,
                mode: self.item_mode(item),
                ..item.target.and_then(|target| self.app(target)).map_or_else(
                    || InstallOptions::new(InstallMode::Library),
                    |app| InstallOptions::for_upgrade(&app.record),
                )
            };
            let source = item.path.clone();
            jobs.push((*id, JobKind::Install { source, options }, existing));
        }
        if jobs.is_empty() {
            return;
        }
        if let Some(session) = &mut self.install {
            session.view = InstallView::Progress;
            for (id, ..) in &jobs {
                if let Some(item) = session.item_mut(*id) {
                    item.status = ItemStatus::Waiting;
                }
            }
        }
        for (id, kind, existing) in jobs {
            self.enqueue(kind, existing, Some(id), out);
        }
        out.change(Change::Install);
    }

    /// Installs every file that is ready, but of several versions of one app only the newest.
    pub(super) fn install_all(&mut self, out: &mut Out) {
        let superseded: Vec<ItemId> = self
            .install
            .iter()
            .flat_map(|session| &session.items)
            .filter(|item| self.superseded_by(item).is_some())
            .map(|item| item.id)
            .collect();
        let ids: Vec<ItemId> = self
            .install
            .iter()
            .flat_map(|session| &session.items)
            .filter(|item| self.is_installable(item))
            .map(|item| item.id)
            .filter(|id| !superseded.contains(id))
            .collect();
        // Otherwise the queue would offer them again after the newer version is installed.
        for id in superseded {
            if let Some(item) = self.install.as_mut().and_then(|s| s.item_mut(id)) {
                item.status = ItemStatus::Skipped;
            }
        }
        self.install_items(&ids, out);
    }

    pub(super) fn skip_remaining(&mut self, out: &mut Out) {
        self.jobs.queue.retain(|job| job.item.is_none());
        if let Some(session) = &mut self.install {
            for item in &mut session.items {
                if item.status == ItemStatus::Waiting {
                    item.status = ItemStatus::Skipped;
                }
            }
        }
        out.change(Change::Install);
        out.change(Change::Library);
    }

    pub(super) fn install_closed(&mut self, session_id: u64, out: &mut Out) {
        if let Some(session) = &mut self.install
            && session.id == session_id
        {
            if session.is_running() {
                session.visible = false;
            } else {
                self.install = None;
            }
            out.change(Change::Install);
        }
    }

    pub(super) fn item_installed(
        &mut self,
        id: ItemId,
        result: Result<Box<InstallResult>, ErrorText>,
        out: &mut Out,
    ) {
        let library_dir = self.paths.library_dir.clone();
        let Some(session) = &mut self.install else {
            return;
        };
        if let Some(item) = session.item_mut(id) {
            item.status = match result {
                Ok(done) => {
                    let copied = !matches!(done.record.install_mode, InstallMode::RegisterInPlace)
                        && !item.path.starts_with(&library_dir)
                        && item.path != done.record.install_path;
                    ItemStatus::Installed(InstalledItem {
                        app_id: done.record.id,
                        name: done.record.name,
                        version: done.record.version,
                        was_upgrade: done.was_upgrade,
                        original: if copied {
                            Original::Removable
                        } else {
                            Original::InUse
                        },
                    })
                }
                Err(e) => ItemStatus::Failed(e),
            };
        }
        self.report_session(out);
    }

    /// Sums up the installation once its last file is done.
    pub(super) fn report_session(&mut self, out: &mut Out) {
        let Some(session) = self.install.as_mut().filter(|s| !s.is_running()) else {
            return;
        };
        out.change(Change::Announce(install_summary(session)));
        if session.visible {
            // Files that were added meanwhile still need a decision.
            if session.needs_decision() {
                session.view = InstallView::Queue;
            }
        } else if let Some(session) = self.install.take() {
            let failures =
                failure_details(session.items.iter().filter_map(|item| match &item.status {
                    ItemStatus::Failed(e) => Some((item.title(), e.clone())),
                    _ => None,
                }));
            let summary = install_summary(&session);
            match failures {
                Some(details) => out.error(summary, details),
                None => out.toast(summary),
            }
        }
    }

    pub(super) fn trash_original(&mut self, id: ItemId, out: &mut Out) {
        if let Some(item) = self.install.as_mut().and_then(|s| s.item_mut(id))
            && let ItemStatus::Installed(done) = &mut item.status
            && done.original == Original::Removable
        {
            done.original = Original::Trashing;
            out.effect(Effect::Trash(id, item.path.clone()));
            out.change(Change::Install);
        }
    }

    pub(super) fn trashed(&mut self, id: ItemId, result: Result<(), String>, out: &mut Out) {
        if let Some(item) = self.install.as_mut().and_then(|s| s.item_mut(id))
            && let ItemStatus::Installed(done) = &mut item.status
        {
            done.original = if result.is_ok() {
                Original::Trashed
            } else {
                Original::Removable
            };
            out.change(Change::Install);
        }
        match result {
            Ok(()) => {
                out.toast(t("toast_trashed"));
                self.discover_recent(out);
            }
            Err(e) => out.error(t("toast_trash_failed"), e),
        }
    }

    /// Offers to install a file that appeared in the watched folder.
    pub(super) fn watch_detected(&self, path: PathBuf, out: &mut Out) {
        self.discover_recent(out);
        // Updating an app that was left in place replaces its file, and so does the library.
        let is_ours = path.starts_with(&self.paths.library_dir)
            || self.apps.iter().any(|app| app.record.install_path == path);
        if is_ours {
            return;
        }
        out.change(Change::NotifyNewFile(path.clone()));
        let name = file_name(&path);
        out.toast_with(
            tf("toast_watch_detected", &[("name", &name)]),
            ToastAction::Install(path),
        );
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// "2 installed, 1 failed", or a sentence with the name when it was a single app.
#[must_use]
pub fn install_summary(session: &InstallSession) -> String {
    let started: Vec<&QueueItem> = session
        .items
        .iter()
        .filter(|item| item.status.was_started())
        .collect();
    if let [item] = started.as_slice() {
        return match &item.status {
            ItemStatus::Installed(done) if done.was_upgrade => {
                tf("toast_updated", &[("name", &done.name)])
            }
            ItemStatus::Installed(done) => tf("toast_installed", &[("name", &done.name)]),
            _ => tf("toast_install_failed", &[("name", &item.title())]),
        };
    }
    let count = |matches: fn(&ItemStatus) -> bool| {
        started.iter().filter(|item| matches(&item.status)).count()
    };
    let installed = count(|status| matches!(status, ItemStatus::Installed(_)));
    let failed = count(|status| matches!(status, ItemStatus::Failed(_)));
    let skipped = count(|status| *status == ItemStatus::Skipped);
    let mut parts = vec![tn("summary_installed", installed)];
    if failed > 0 {
        parts.push(tn("summary_failed", failed));
    }
    if skipped > 0 {
        parts.push(tn("summary_skipped", skipped));
    }
    parts.join(", ")
}

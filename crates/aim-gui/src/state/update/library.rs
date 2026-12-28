//! Loading, browsing and launching apps.

use super::Out;
use super::profile::discover_user_data;
use crate::state::draft::ProfileDraft;
use crate::state::error_text::ErrorText;
use crate::state::model::{AppEntry, Filter, Model, RecentFile, RootPage};
use crate::state::msg::{Change, Effect};
use crate::state::view_model::tn;
use aim_core::i18n::{t, tf};
use aim_core::model::{AppHealth, AppRecord, SystemDiagnostics};
use std::collections::HashMap;
use uuid::Uuid;

impl Model {
    pub(super) fn started(&mut self, out: &mut Out) {
        self.reload(out);
        self.discover_recent(out);
        if self.settings.watch_folder_enabled {
            out.effect(Effect::Watch(self.watched_dir()));
        }
        match self.migration.take() {
            None | Some(Ok(0)) => {}
            Some(Ok(count)) => out.toast(tn("toast_migrated", count)),
            Some(Err(e)) => out.error(t("toast_migration_failed"), e),
        }
    }

    pub(super) fn window_focused(&mut self, out: &mut Out) {
        if self.loaded {
            self.reload(out);
            self.discover_recent(out);
            out.effect(Effect::Diagnose);
        }
    }

    /// Installing e.g. Bubblewrap takes effect without a restart.
    pub(super) fn diagnosed(&mut self, system: SystemDiagnostics, out: &mut Out) {
        let tools = |system: &SystemDiagnostics| {
            [
                system.has_fuse2,
                system.has_fuse3,
                system.has_bwrap,
                system.has_pkexec,
                system.has_update_desktop_db,
                system.has_icon_cache_tool,
            ]
        };
        let changed = tools(&self.system) != tools(&system);
        self.system = system;
        if changed {
            out.change(Change::System);
        }
    }

    pub(super) fn reload(&mut self, out: &mut Out) {
        self.load_seq += 1;
        out.effect(Effect::LoadApps(self.load_seq));
    }

    pub(super) fn refresh(&mut self, out: &mut Out) {
        self.reload(out);
        out.effect(Effect::Diagnose);
        match self.ui.page {
            RootPage::Library => self.discover_recent(out),
            RootPage::Maintenance => self.scan(out),
        }
    }

    pub(super) fn apps_loaded(
        &mut self,
        seq: u64,
        result: Result<Vec<(AppRecord, AppHealth)>, ErrorText>,
        out: &mut Out,
    ) {
        if seq != self.load_seq {
            return;
        }
        self.loaded_seq = seq;
        let first = !self.loaded;
        self.loaded = true;
        let loaded = match result {
            Ok(loaded) => loaded,
            Err(e) => {
                out.change(Change::Library);
                out.error(t("toast_load_failed"), e);
                return;
            }
        };

        let mut known: HashMap<Uuid, AppEntry> = self
            .apps
            .drain(..)
            .map(|app| (app.record.id, app))
            .collect();
        let mut changed = first || known.len() != loaded.len();
        let mut to_measure = Vec::new();
        for (record, health) in loaded {
            let mut entry = AppEntry::new(record, health);
            match known.remove(&entry.record.id) {
                Some(old) if old.record.updated_at == entry.record.updated_at => {
                    entry.update = old.update;
                    entry.check_error = old.check_error;
                    entry.disk_usage = old.disk_usage;
                    changed |= old.record != entry.record || old.health != entry.health;
                }
                _ => changed = true,
            }
            if entry.disk_usage.is_none() {
                to_measure.push(entry.record.clone());
            }
            self.apps.push(entry);
        }

        self.sync_clean_drafts(out);
        if self.ui.detail.is_some_and(|id| self.app(id).is_none()) {
            self.ui.detail = None;
            out.change(Change::Route);
        }
        if changed {
            out.change(Change::Library);
            out.change(Change::DetailStatus);
            out.change(Change::Install);
            // Files that are registered in place are not offered again.
            out.change(Change::Recent);
            // Only changed records can create or resolve leftovers.
            self.maintenance.stale = true;
            out.change(Change::Maintenance);
        }
        if !to_measure.is_empty() {
            out.effect(Effect::MeasureDisk(to_measure));
        }
        if self.ui.page == RootPage::Maintenance {
            self.scan_if_stale(out);
        }
        if first && self.settings.auto_check_updates && !self.apps.is_empty() {
            self.check_all_updates(true, out);
        }
    }

    pub(super) fn disk_measured(&mut self, sizes: &[(Uuid, u64)], out: &mut Out) {
        for (id, size) in sizes {
            if let Some(app) = self.app_mut(*id) {
                app.disk_usage = Some(*size);
            }
        }
        out.change(Change::Library);
        out.change(Change::DetailStatus);
        out.change(Change::Maintenance);
    }

    pub(super) fn recent_found(&mut self, files: Vec<RecentFile>, out: &mut Out) {
        if self.recent != files {
            self.recent = files;
            out.change(Change::Recent);
        }
    }

    pub(super) fn show_page(&mut self, page: RootPage, out: &mut Out) {
        if self.ui.detail.is_some() {
            self.close_detail(out);
        }
        if self.ui.page != page {
            self.ui.page = page;
            out.change(Change::Route);
        }
        if page == RootPage::Maintenance {
            self.scan_if_stale(out);
        }
    }

    pub(super) fn set_search_open(&mut self, open: bool, out: &mut Out) {
        // `Ctrl+F` works from everywhere but always searches the library.
        if open {
            self.show_page(RootPage::Library, out);
        }
        if self.ui.search_open != open {
            self.ui.search_open = open;
            out.change(Change::Search);
        }
        if !open && !self.ui.query.is_empty() {
            self.ui.query.clear();
            out.change(Change::LibraryQuery);
        }
    }

    /// The sidebar offers the filters on every page, but they always apply to the library.
    pub(super) fn set_filter(&mut self, filter: Filter, out: &mut Out) {
        self.show_page(RootPage::Library, out);
        if self.ui.filter != filter {
            self.ui.filter = filter;
            out.change(Change::LibraryQuery);
        }
    }

    pub(super) fn set_query(&mut self, query: String, out: &mut Out) {
        if self.ui.query != query {
            self.ui.query = query;
            out.change(Change::LibraryQuery);
        }
    }

    pub(super) fn open_app(&mut self, id: Uuid, out: &mut Out) {
        if self.ui.detail == Some(id) {
            return;
        }
        let Some(app) = self.app(id) else { return };
        let effect = discover_user_data(&app.record);
        let draft = ProfileDraft::new(&app.record);
        if self.ui.detail.is_some() {
            self.close_detail(out);
        }
        self.drafts.entry(id).or_insert(draft);
        self.ui.detail = Some(id);
        out.effect(effect);
        out.change(Change::Route);
    }

    fn close_detail(&mut self, out: &mut Out) {
        if let Some(id) = self.ui.detail.take() {
            self.save_draft(id, out);
            self.forget_draft_if_done(id);
        }
        out.change(Change::Route);
    }

    pub(super) fn detail_closed(&mut self, id: Uuid, out: &mut Out) {
        if self.ui.detail == Some(id) {
            self.close_detail(out);
        }
    }

    pub(super) fn back(&mut self, out: &mut Out) {
        if self.ui.overlay_open {
            self.close_overlay(out);
        } else if self.ui.detail.is_some() {
            self.close_detail(out);
        } else if self.ui.search_open {
            self.set_search_open(false, out);
        }
    }

    pub(super) fn launch(&self, id: Uuid, out: &mut Out) {
        if self.jobs.busy(id).is_none()
            && self.app(id).is_some_and(AppEntry::is_launchable)
            && let Some(record) = self.effective_record(id)
        {
            out.effect(Effect::Launch(Box::new(record)));
        }
    }

    pub(super) fn open_folder(&self, id: Uuid, out: &mut Out) {
        if let Some(app) = self.app(id) {
            out.change(Change::OpenFolder(app.record.install_path.clone()));
        }
    }

    pub(super) fn open_release_page(&self, id: Uuid, out: &mut Out) {
        let url = self
            .app(id)
            .and_then(AppEntry::candidate)
            .and_then(|candidate| candidate.release_url.clone());
        // The address comes from the network, so only web pages may be opened.
        if let Some(url) = url.filter(|url| url.starts_with("https://")) {
            out.change(Change::OpenUri(url));
        }
    }
}

pub(super) fn launched(name: &str, result: Result<(), ErrorText>, out: &mut Out) {
    match result {
        Ok(()) => out.toast(tf("toast_launched", &[("name", name)])),
        Err(e) => out.error(tf("toast_launch_failed", &[("name", name)]), e),
    }
}

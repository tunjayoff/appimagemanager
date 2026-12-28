//! The pure state transition function. No GTK, no I/O.
//!
//! [`Model::update`] hands every message to the submodule that owns that part of the state.

mod install;
mod jobs;
mod library;
mod maintenance;
mod profile;
mod settings;
mod sidebar;
mod updates;

pub use install::{file_name, install_summary};

use super::error_text::ErrorText;
use super::model::Model;
use super::msg::{Change, Effect, Msg, PickFiles, PickFolder, Toast, ToastAction};
use aim_core::i18n::t;
use std::fmt::Display;

/// Collects the results of one update.
#[derive(Debug, Default)]
struct Out {
    changes: Vec<Change>,
    effects: Vec<Effect>,
}

impl Out {
    fn change(&mut self, change: Change) {
        if !self.changes.contains(&change) {
            self.changes.push(change);
        }
    }

    fn effect(&mut self, effect: Effect) {
        self.effects.push(effect);
    }

    fn toast(&mut self, text: String) {
        self.change(Change::Toast(Toast { text, action: None }));
    }

    fn toast_with(&mut self, text: String, action: ToastAction) {
        self.change(Change::Toast(Toast {
            text,
            action: Some(action),
        }));
    }

    /// A short message whose technical reason is one click away.
    fn error(&mut self, text: String, reason: impl Display) {
        self.toast_with(
            text.clone(),
            ToastAction::Details {
                heading: text,
                body: reason.to_string(),
            },
        );
    }
}

impl Model {
    /// Applies `msg` and returns what to redraw and what to run in the background.
    pub fn update(&mut self, msg: Msg) -> (Vec<Change>, Vec<Effect>) {
        let mut out = Out::default();
        self.dispatch(msg, &mut out);
        (out.changes, out.effects)
    }

    fn dispatch(&mut self, msg: Msg, out: &mut Out) {
        if sidebar::leads_to_content(&msg) {
            self.close_overlay(out);
        }
        match msg {
            Msg::Started => self.started(out),
            Msg::Refresh => self.refresh(out),
            Msg::WindowFocused => self.window_focused(out),
            Msg::AppsLoaded(seq, result) => self.apps_loaded(seq, result, out),
            Msg::DiskMeasured(sizes) => self.disk_measured(&sizes, out),
            Msg::RecentFound(files) => self.recent_found(files, out),
            Msg::Diagnosed(system) => self.diagnosed(*system, out),

            Msg::ShowPage(page) => self.show_page(page, out),
            Msg::OpenApp(id) => self.open_app(id, out),
            Msg::DetailClosed(id) => self.detail_closed(id, out),
            Msg::Back => self.back(out),
            Msg::SetFilter(filter) => self.set_filter(filter, out),
            Msg::SetQuery(query) => self.set_query(query, out),
            Msg::SetSearchOpen(open) => self.set_search_open(open, out),
            Msg::ToggleSidebar => self.set_sidebar_open(!self.sidebar_visible(), out),
            Msg::SetSidebarOpen(open) => self.set_sidebar_open(open, out),
            Msg::ToggleAccordion(section) => self.toggle_accordion(section, out),
            Msg::LayoutChanged(layout) => self.set_layout(layout, out),
            Msg::SetSort(sort) => {
                if self.edit_settings(out, |s| s.library_sort = sort) {
                    out.change(Change::LibraryQuery);
                }
            }
            Msg::SetViewMode(view) => {
                if self.edit_settings(out, |s| s.library_view = view) {
                    out.change(Change::LibraryView);
                }
            }

            Msg::Launch(id) => self.launch(id, out),
            Msg::Launched { name, result } => library::launched(&name, result, out),
            Msg::OpenFolder(id) => self.open_folder(id, out),
            Msg::OpenReleasePage(id) => self.open_release_page(id, out),
            Msg::Repair(id) => self.repair(id, out),

            Msg::PickFiles => out.change(Change::PickFiles(PickFiles::Install)),
            Msg::PickUpgradeFile(id) => out.change(Change::PickFiles(PickFiles::Upgrade(id))),
            Msg::Drag(info) => self.drag(info, out),
            Msg::FilesOffered(paths) => self.offer_files(paths, None, out),
            Msg::UpgradeFileChosen(id, path) => self.offer_files(vec![path], Some(id), out),
            Msg::WatchDetected(path) => self.watch_detected(path, out),
            Msg::WatchFailed(e) => out.error(t("toast_watch_failed"), e),

            Msg::Inspected(id, result) => self.inspected(id, result, out),
            Msg::ReviewItem(id) => self.review_item(id, out),
            Msg::ShowQueue => self.show_queue(out),
            Msg::RemoveItem(id) => self.remove_item(id, out),
            Msg::SetItemMode(id, mode) => self.set_item_mode(id, mode, out),
            Msg::PickCustomDir(id) => out.change(Change::PickFolder(PickFolder::CustomDir(id))),
            Msg::ForceTarget(id) => self.edit_item(id, out, |item| item.force_target = true),
            Msg::DropTarget(id) => self.edit_item(id, out, |item| item.target = None),
            Msg::InstallItem(id) => self.install_items(&[id], out),
            Msg::InstallAll => self.install_all(out),
            Msg::SkipRemaining => self.skip_remaining(out),
            Msg::InstallClosed(session_id) => self.install_closed(session_id, out),
            Msg::TrashOriginal(id) => self.trash_original(id, out),
            Msg::Trashed(id, result) => self.trashed(id, result, out),

            Msg::JobProgress(id, event) => self.job_progress(id, &event, out),
            Msg::JobDone(id, outcome) => self.job_done(id, outcome, out),
            Msg::CancelJob(id) => self.cancel_job(id, out),

            Msg::CheckAllUpdates { silent } => self.check_all_updates(silent, out),
            Msg::CheckUpdate(id) => self.check_update(id, out),
            Msg::UpdateChecked(stamp, result) => self.update_checked(&stamp, result, out),
            Msg::ApplyUpdate(id) => {
                self.enqueue_update(id, out);
            }
            Msg::UpdateAll => self.update_all(out),
            Msg::RenameAnswered { app, same_app } => self.rename_answered(app, same_app, out),

            Msg::EditProfile(id, edit) => self.edit_profile(id, edit, out),
            Msg::FlushProfile(id, rev) => self.flush_profile(id, rev, out),
            Msg::ProfileSaved { app, rev, result } => self.profile_saved(app, rev, result, out),
            Msg::UndoEdit(id, undo) => self.undo_edit(id, undo, out),
            Msg::PickRwFolders(id) => out.change(Change::PickFolder(PickFolder::Writable(id))),
            Msg::UserDataFound(id, items) => self.user_data_found(id, items, out),

            Msg::RequestUninstall(id) => self.request_uninstall(id, out),
            Msg::TogglePurge(path, on) => self.toggle_purge(path, on),
            Msg::UninstallCancelled => self.uninstall_cancelled(out),
            Msg::UninstallConfirmed => self.uninstall_confirmed(out),

            Msg::Rescan => self.scan(out),
            Msg::Scanned(seq, result) => self.scanned(seq, result, out),
            Msg::ToggleLeftover(path, on) => self.toggle_leftover(path, on, out),
            Msg::RequestCleanup => self.request_cleanup(out),
            Msg::CleanupConfirmed(paths) => self.cleanup_confirmed(&paths, out),

            Msg::ShowPreferences => out.change(Change::ShowPreferences),
            Msg::ShowAbout => out.change(Change::ShowAbout),
            Msg::ShowShortcuts => out.change(Change::ShowShortcuts),
            Msg::PreferencesClosed => out.change(Change::PreferencesClosed),
            Msg::SetLanguage(language) => {
                if self.edit_settings(out, |s| s.language = language) {
                    out.change(Change::Language);
                }
            }
            Msg::SetTheme(theme) => {
                if self.edit_settings(out, |s| s.theme = theme) {
                    out.change(Change::Theme);
                }
            }
            Msg::SetDefaultMode(mode) => {
                self.edit_settings(out, |s| s.default_install_mode = mode);
            }
            Msg::SetDefaultSandbox(on) => {
                self.edit_settings(out, |s| s.default_sandbox = on);
            }
            Msg::SetAutoUpdates(on) => {
                self.edit_settings(out, |s| s.auto_check_updates = on);
            }
            Msg::SetWatchEnabled(on) => self.set_watch_enabled(on, out),
            Msg::PickWatchFolder => out.change(Change::PickFolder(PickFolder::Watch)),
            Msg::SetWatchFolder(folder) => self.set_watch_folder(folder, out),
            Msg::SettingsSaved(result) => self.settings_saved(result, out),

            Msg::CopyText(text) => {
                out.change(Change::Copy(text));
                out.toast(t("toast_copied"));
            }
            Msg::ShowDetails { heading, body } => out.change(Change::ShowDetails { heading, body }),
            Msg::CloseRequested => self.close_requested(out),
            Msg::CloseConfirmed => self.close_confirmed(out),
        }
    }
}

/// One paragraph per failure, or `None` when everything succeeded.
fn failure_details(failures: impl Iterator<Item = (String, ErrorText)>) -> Option<String> {
    let lines: Vec<String> = failures
        .map(|(name, reason)| format!("{name}: {reason}"))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n\n"))
}

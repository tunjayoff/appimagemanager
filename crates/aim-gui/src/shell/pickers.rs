//! File and folder choosers, and opening things in other applications.

use crate::state::install::ItemId;
use crate::state::msg::{Msg, PickFiles, PickFolder, ProfileEdit, Tx};
use aim_core::i18n::t;
use aim_core::model::InstallMode;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use std::path::{Path, PathBuf};

pub fn pick_files(window: &adw::ApplicationWindow, purpose: PickFiles, tx: &Tx) {
    let filter = gtk4::FileFilter::new();
    filter.set_name(Some("AppImage"));
    // Suffixes match regardless of case.
    filter.add_suffix("AppImage");
    let filters = gio::ListStore::new::<gtk4::FileFilter>();
    filters.append(&filter);
    // The extension is only a convention; the file itself is inspected either way.
    let all = gtk4::FileFilter::new();
    all.set_name(Some(&t("picker_all_files")));
    all.add_pattern("*");
    filters.append(&all);
    let dialog = gtk4::FileDialog::builder()
        .filters(&filters)
        .default_filter(&filter)
        .build();
    let tx = tx.clone();
    match purpose {
        PickFiles::Install => {
            dialog.set_title(&t("btn_choose_appimage"));
            dialog.open_multiple(Some(window), gio::Cancellable::NONE, move |result| {
                let files = paths(result, &tx);
                if !files.is_empty() {
                    tx.send(Msg::FilesOffered(files));
                }
            });
        }
        PickFiles::Upgrade(app) => {
            dialog.set_title(&t("btn_upgrade_from_file"));
            dialog.open(Some(window), gio::Cancellable::NONE, move |result| {
                if let Some(path) = path(result, &tx) {
                    tx.send(Msg::UpgradeFileChosen(app, path));
                }
            });
        }
    }
}

pub fn pick_folder(window: &adw::ApplicationWindow, purpose: PickFolder, tx: &Tx) {
    let title = match purpose {
        PickFolder::CustomDir(_) => "mode_custom_title",
        PickFolder::Writable(_) => "sandbox_folder_add",
        PickFolder::Watch => "prefs_watch_folder",
    };
    let dialog = gtk4::FileDialog::builder().title(t(title)).build();
    let tx = tx.clone();
    match purpose {
        PickFolder::CustomDir(item) => {
            dialog.select_folder(Some(window), gio::Cancellable::NONE, move |result| {
                if let Some(dir) = path(result, &tx) {
                    set_custom_dir(item, dir, &tx);
                }
            });
        }
        PickFolder::Watch => {
            dialog.select_folder(Some(window), gio::Cancellable::NONE, move |result| {
                if let Some(dir) = path(result, &tx) {
                    tx.send(Msg::SetWatchFolder(Some(dir)));
                }
            });
        }
        PickFolder::Writable(app) => {
            dialog.select_multiple_folders(Some(window), gio::Cancellable::NONE, move |result| {
                let folders = paths(result, &tx);
                if !folders.is_empty() {
                    tx.send(Msg::EditProfile(app, ProfileEdit::AddFolders(folders)));
                }
            });
        }
    }
}

fn set_custom_dir(item: ItemId, dir: PathBuf, tx: &Tx) {
    tx.send(Msg::SetItemMode(item, InstallMode::Custom { dir }));
}

fn path(result: Result<gio::File, glib::Error>, tx: &Tx) -> Option<PathBuf> {
    match result {
        Ok(file) => file.path(),
        Err(e) => {
            report(&e, tx);
            None
        }
    }
}

fn paths(result: Result<gio::ListModel, glib::Error>, tx: &Tx) -> Vec<PathBuf> {
    match result {
        Ok(files) => files
            .iter::<gio::File>()
            .filter_map(|file| file.ok().and_then(|file| file.path()))
            .collect(),
        Err(e) => {
            report(&e, tx);
            Vec::new()
        }
    }
}

/// Dismissing a dialog is reported as an error too, but it is not one.
fn report(error: &glib::Error, tx: &Tx) {
    let dismissed = error.matches(gtk4::DialogError::Dismissed)
        || error.matches(gtk4::DialogError::Cancelled)
        || error.matches(gio::IOErrorEnum::Cancelled);
    if !dismissed {
        tx.send(Msg::ShowDetails {
            heading: t("error_dialog"),
            body: error.message().to_owned(),
        });
    }
}

/// Opens a directory, or the directory that contains a file.
pub fn open_folder(window: &adw::ApplicationWindow, path: &Path, tx: &Tx) {
    let tx = tx.clone();
    let done = move |result: Result<(), glib::Error>| {
        if let Err(e) = result {
            report(&e, &tx);
        }
    };
    let launcher = gtk4::FileLauncher::new(Some(&gio::File::for_path(path)));
    if path.is_dir() {
        launcher.launch(Some(window), gio::Cancellable::NONE, done);
    } else {
        launcher.open_containing_folder(Some(window), gio::Cancellable::NONE, done);
    }
}

pub fn open_uri(window: &adw::ApplicationWindow, uri: &str, tx: &Tx) {
    let tx = tx.clone();
    gtk4::UriLauncher::new(uri).launch(Some(window), gio::Cancellable::NONE, move |result| {
        if let Err(e) = result {
            report(&e, &tx);
        }
    });
}

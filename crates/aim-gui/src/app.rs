use crate::shell;
use crate::state::model::Model;
use crate::state::msg::{Msg, Tx};
use aim_core::model::{APP_ID, APP_NAME};
use aim_core::ops::remove_stale_downloads;
use aim_core::{
    AppPaths, Database, collect_diagnostics, i18n, load_settings, migrate_v1_if_present,
};
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use std::path::PathBuf;
use std::process::ExitCode;
use tracing::{error, info, warn};

const STYLE_CSS: &str = include_str!("style.css");

/// Launches the native GTK4 + Libadwaita GUI application.
pub fn run(initial_files: &[PathBuf]) -> ExitCode {
    let paths = match prepare() {
        Ok(paths) => paths,
        Err(e) => {
            error!("Failed to start: {e}");
            return ExitCode::FAILURE;
        }
    };
    glib::set_application_name(APP_NAME);

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    app.connect_startup(|_| {
        load_css();
        gtk4::Window::set_default_icon_name(APP_ID);
    });

    let (tx, messages) = Tx::channel();
    let present = {
        let tx = tx.clone();
        move |app: &adw::Application| {
            let window = app
                .windows()
                .into_iter()
                .find_map(|window| window.downcast::<adw::ApplicationWindow>().ok())
                .unwrap_or_else(|| {
                    let settings = load_settings(&paths.settings_file).unwrap_or_else(|e| {
                        warn!("Using default settings: {e}");
                        aim_core::Settings::default()
                    });
                    i18n::set_language_from_setting(&settings.language);
                    let model = Model::new(paths.clone(), settings, collect_diagnostics());
                    shell::start(app, model, &tx, messages.clone())
                });
            window.present();
        }
    };
    app.connect_activate(present.clone());
    // Files from the command line, the file manager or a second instance.
    app.connect_open(move |app, files, _| {
        present(app);
        let files: Vec<PathBuf> = files.iter().filter_map(gio::File::path).collect();
        if !files.is_empty() {
            tx.send(Msg::FilesOffered(files));
        }
    });

    if app.run_with_args(&arguments(initial_files)) == glib::ExitCode::SUCCESS {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Creates our directories and opens the database once, migrating data of v1.
fn prepare() -> aim_core::Result<AppPaths> {
    let paths = AppPaths::resolve()?;
    paths.ensure_base_dirs()?;
    remove_stale_downloads(&paths);
    let db = Database::open(&paths.database_file)?;
    match migrate_v1_if_present(&paths, &db) {
        Ok(0) => {}
        Ok(count) => info!("Migrated {count} application(s) from v1"),
        Err(e) => warn!("Could not migrate data of v1: {e}"),
    }
    Ok(paths)
}

/// Passes files as URIs, which cannot be mistaken for options and survive any encoding.
fn arguments(files: &[PathBuf]) -> Vec<String> {
    let uri = |path: &PathBuf| {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.clone());
        gio::File::for_path(&path).uri().to_string()
    };
    std::iter::once("appimagemanager".to_owned())
        .chain(files.iter().map(uri))
        .collect()
}

fn load_css() {
    let provider = gtk4::CssProvider::new();
    provider.connect_parsing_error(|_, section, e| {
        warn!("style.css:{}: {e}", section.to_str());
    });
    provider.load_from_string(STYLE_CSS);
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

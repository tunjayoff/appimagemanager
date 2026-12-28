use crate::dialogs::startup_error;
use crate::shell;
use crate::state::error_text::ErrorText;
use crate::state::model::Model;
use crate::state::msg::{Msg, Tx};
use aim_core::model::{APP_ID, APP_NAME};
use aim_core::ops::remove_stale_downloads;
use aim_core::{
    AimError, AppPaths, Database, Settings, collect_diagnostics, i18n, load_settings,
    migrate_v1_if_present,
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
    let prepared = AppPaths::resolve()
        .map_err(|e| StartError::new(e, None))
        .and_then(prepare);
    let failed = prepared.is_err();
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
                .unwrap_or_else(|| match &prepared {
                    Ok(Prepared { paths, migration }) => {
                        let settings = load_language(paths);
                        let mut model = Model::new(paths.clone(), settings, collect_diagnostics());
                        model.migration = Some(migration.clone());
                        shell::start(app, model, &tx, messages.clone())
                    }
                    Err(StartError { text, data_dir }) => {
                        startup_error::window(app, text, data_dir.as_deref())
                    }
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

    let code = app.run_with_args(&arguments(initial_files));
    if code == glib::ExitCode::SUCCESS && !failed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// What the window needs before it can open.
#[derive(Debug, Clone)]
struct Prepared {
    paths: AppPaths,
    /// Number of apps imported from v1.
    migration: Result<usize, ErrorText>,
}

/// Why the app cannot work, for the window that then opens instead.
#[derive(Debug, Clone)]
struct StartError {
    text: ErrorText,
    /// Unknown only if there is no home directory.
    data_dir: Option<PathBuf>,
}

impl StartError {
    fn new(error: AimError, paths: Option<&AppPaths>) -> Self {
        error!("Failed to start: {error}");
        // Loading would create missing settings, and then those of v1 are never imported.
        if let Some(paths) = paths.filter(|paths| paths.settings_file.is_file()) {
            load_language(paths);
        }
        Self {
            text: error.into(),
            data_dir: paths.map(|paths| paths.data_dir.clone()),
        }
    }
}

/// Creates our directories and opens the database once, migrating data of v1.
fn prepare(paths: AppPaths) -> Result<Prepared, StartError> {
    paths
        .ensure_base_dirs()
        .map_err(|e| StartError::new(e, Some(&paths)))?;
    remove_stale_downloads(&paths);
    let db = Database::open(&paths.database_file).map_err(|e| StartError::new(e, Some(&paths)))?;
    let migration = migrate_v1_if_present(&paths, &db);
    match &migration {
        Ok(0) => {}
        Ok(count) => info!("Migrated {count} application(s) from v1"),
        Err(e) => warn!("Could not migrate data of v1: {e}"),
    }
    // The text of an error depends on the language, which the import may just have set.
    load_language(&paths);
    let migration = migration.map_err(ErrorText::from);
    Ok(Prepared { paths, migration })
}

/// Reads the settings, or the defaults if that fails, and applies their language.
fn load_language(paths: &AppPaths) -> Settings {
    let settings = load_settings(&paths.settings_file).unwrap_or_else(|e| {
        warn!("Using default settings: {e}");
        Settings::default()
    });
    i18n::set_language_from_setting(&settings.language);
    settings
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn paths() -> (TempDir, AppPaths) {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let root = dir.path();
        let paths = AppPaths::from_roots(
            root.join("home"),
            &root.join("config"),
            &root.join("data"),
            &root.join("cache"),
        );
        (dir, paths)
    }

    #[test]
    fn a_damaged_database_is_explained_instead_of_just_quitting() {
        let (_dir, paths) = paths();
        assert!(paths.ensure_base_dirs().is_ok());
        assert!(std::fs::write(&paths.database_file, [b'x'; 4096]).is_ok());
        let v1_settings = paths.v1_settings_json.clone();
        assert!(std::fs::write(&v1_settings, "{}").is_ok());

        let (settings, data) = (paths.settings_file.clone(), paths.data_dir.clone());
        let Err(error) = prepare(paths) else {
            panic!("a damaged database must not be accepted");
        };
        assert!(!error.text.message.is_empty());
        assert!(error.text.detail.is_some());
        assert_eq!(error.data_dir, Some(data));
        // Default settings would keep those of v1 from being imported later.
        assert!(!settings.exists());
    }

    #[test]
    fn a_folder_that_cannot_be_created_is_explained() {
        let (dir, paths) = paths();
        assert!(std::fs::write(dir.path().join("data"), "a file is in the way").is_ok());
        assert!(prepare(paths).is_err_and(|error| error.data_dir.is_some()));
    }

    #[test]
    fn a_fresh_start_has_nothing_to_import() {
        let (_dir, paths) = paths();
        assert!(prepare(paths).is_ok_and(|prepared| prepared.migration == Ok(0)));
    }
}

//! Runs core operations in the background and reports back with messages.

use super::error_text::ErrorText;
use super::install::ItemId;
use super::model::RecentFile;
use super::msg::{Effect, JobId, JobKind, JobOutcome, Msg, RemovalReport, Tx, UpdateStamp};
use crate::runtime::tokio_runtime;
use aim_core::appimage::inspect_appimage;
use aim_core::integration::desktop::update_desktop_exec_in_place;
use aim_core::integration::launcher::launch_app;
use aim_core::model::{
    AppHealth, AppRecord, LaunchProfile, LeftoverItem, ProgressEvent, ProgressStage, Settings,
    UpdateCandidate,
};
use aim_core::ops::{
    InstallOptions, InstallResult, check_app_health, check_app_update, disk_usage,
    download_update_asset, find_user_data_leftovers, install_appimage, remove_leftovers,
    remove_stale_downloads, scan_maintenance, start_folder_watcher, uninstall_app,
};
use aim_core::paths::is_appimage_filename;
use aim_core::{AimError, AppPaths, Database, save_settings};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use uuid::Uuid;

const AUTOSAVE_DELAY: Duration = Duration::from_millis(600);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
const MAX_RECENT_FILES: usize = 6;

/// Owned by the main loop, next to the model.
#[derive(Debug)]
pub struct EffectRunner {
    paths: AppPaths,
    tx: Tx,
    /// One writer thread keeps settings in the order they were changed.
    settings: async_channel::Sender<Settings>,
    /// Owns the folder watcher; aborting the task stops it.
    watcher: Option<JoinHandle<()>>,
}

impl EffectRunner {
    #[must_use]
    pub fn new(paths: AppPaths, tx: Tx) -> Self {
        let (settings, queue) = async_channel::unbounded::<Settings>();
        let (file, reply) = (paths.settings_file.clone(), tx.clone());
        tokio_runtime().spawn_blocking(move || {
            while let Ok(settings) = queue.recv_blocking() {
                let result = save_settings(&file, &settings).map_err(ErrorText::from);
                reply.send(Msg::SettingsSaved(result));
            }
        });
        Self {
            paths,
            tx,
            settings,
            watcher: None,
        }
    }

    pub fn run(&mut self, effect: Effect) {
        match effect {
            Effect::LoadApps(seq) => self.blocking(move |paths, tx| {
                tx.send(Msg::AppsLoaded(seq, load_apps(paths)));
            }),
            Effect::MeasureDisk(apps) => self.blocking(move |_, tx| {
                let sizes = apps.iter().map(|app| (app.id, disk_usage(app))).collect();
                tx.send(Msg::DiskMeasured(sizes));
            }),
            Effect::DiscoverRecent => self.blocking(|paths, tx| {
                tx.send(Msg::RecentFound(recent_files(
                    &paths.recent_appimage_dirs(),
                )));
            }),
            Effect::Inspect(item, path) => self.blocking(move |_, tx| {
                let result = inspect_appimage(&path)
                    .map(Arc::new)
                    .map_err(ErrorText::from);
                tx.send(Msg::Inspected(item, result));
            }),
            Effect::Run(id, kind) => self.run_job(id, kind),
            Effect::Launch(app) => self.blocking(move |paths, tx| {
                let result = launch_app(&app, paths, &[]).map_err(ErrorText::from);
                tx.send(Msg::Launched {
                    name: app.name,
                    result,
                });
            }),
            Effect::CheckUpdates(apps) => {
                let tx = self.tx.clone();
                tokio_runtime().spawn(async move {
                    for app in apps {
                        let result = check_app_update(&app).await.map_err(ErrorText::from);
                        tx.send(Msg::UpdateChecked(UpdateStamp::of(&app), result));
                    }
                });
            }
            Effect::DebounceProfile(app, rev) => {
                let tx = self.tx.clone();
                tokio_runtime().spawn(async move {
                    tokio::time::sleep(AUTOSAVE_DELAY).await;
                    tx.send(Msg::FlushProfile(app, rev));
                });
            }
            Effect::SaveProfile {
                app,
                rev,
                profile,
                repo,
            } => self.blocking(move |paths, tx| {
                let result = save_profile(paths, app, *profile, repo)
                    .map(Box::new)
                    .map_err(ErrorText::from);
                tx.send(Msg::ProfileSaved { app, rev, result });
            }),
            Effect::DiscoverUserData { app, name, slug } => self.blocking(move |paths, tx| {
                let items = find_user_data_leftovers(paths, &name, &slug);
                tx.send(Msg::UserDataFound(app, items));
            }),
            Effect::SaveSettings(settings) => {
                let _ = self.settings.try_send(settings);
            }
            Effect::Watch(folder) => self.watch(folder),
            Effect::Scan(seq) => self.blocking(move |paths, tx| {
                let result = Database::open(&paths.database_file)
                    .and_then(|db| scan_maintenance(paths, &db))
                    .map_err(ErrorText::from);
                tx.send(Msg::Scanned(seq, result));
            }),
            Effect::Trash(item, path) => self.trash(item, &path),
        }
    }

    fn blocking(&self, work: impl FnOnce(&AppPaths, &Tx) + Send + 'static) {
        let (paths, tx) = (self.paths.clone(), self.tx.clone());
        tokio_runtime().spawn_blocking(move || work(&paths, &tx));
    }

    fn run_job(&self, id: JobId, kind: JobKind) {
        match kind {
            JobKind::Install { source, options } => self.blocking(move |paths, tx| {
                let result = install(paths, &source, &options, reporter(id, tx));
                tx.send(Msg::JobDone(id, installed(result)));
            }),
            JobKind::Repair(app) => self.blocking(move |paths, tx| {
                // It is the app's own file, so a renamed app must not count as a mismatch.
                let options = InstallOptions {
                    force_target: true,
                    ..InstallOptions::for_upgrade(&app)
                };
                let result = install(paths, &app.install_path, &options, reporter(id, tx));
                tx.send(Msg::JobDone(id, installed(result)));
            }),
            JobKind::Update { app, candidate } => {
                let (paths, tx) = (self.paths.clone(), self.tx.clone());
                tokio_runtime().spawn(async move {
                    let result = update(id, paths, *app, &candidate, &tx).await;
                    tx.send(Msg::JobDone(id, installed(result)));
                });
            }
            JobKind::Uninstall { app, purge } => self.blocking(move |paths, tx| {
                let result = Database::open(&paths.database_file)
                    .and_then(|db| uninstall_app(paths, &db, &app, false))
                    .map(|_| remove_and_verify(paths, &purge))
                    .map_err(ErrorText::from);
                tx.send(Msg::JobDone(id, JobOutcome::Uninstalled(result)));
            }),
            JobKind::Cleanup(items) => self.blocking(move |paths, tx| {
                let report = remove_and_verify(paths, &items);
                tx.send(Msg::JobDone(id, JobOutcome::Cleaned(report)));
            }),
        }
    }

    fn watch(&mut self, folder: Option<PathBuf>) {
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
        let Some(folder) = folder else { return };
        let tx = self.tx.clone();
        self.watcher = Some(tokio_runtime().spawn(async move {
            match start_folder_watcher(&folder) {
                Ok((_watcher, mut files)) => {
                    while let Some(path) = files.recv().await {
                        tx.send(Msg::WatchDetected(path));
                    }
                }
                Err(e) => tx.send(Msg::WatchFailed(e.into())),
            }
        }));
    }

    fn trash(&self, item: ItemId, path: &Path) {
        let (tx, file) = (self.tx.clone(), gio::File::for_path(path));
        glib::MainContext::default().spawn_local(async move {
            let result = file
                .trash_future(glib::Priority::DEFAULT)
                .await
                .map_err(|e| e.message().to_owned());
            tx.send(Msg::Trashed(item, result));
        });
    }
}

fn load_apps(paths: &AppPaths) -> Result<Vec<(AppRecord, AppHealth)>, ErrorText> {
    let apps = Database::open(&paths.database_file)
        .and_then(|db| db.list_apps())
        .map_err(ErrorText::from)?;
    Ok(apps
        .into_iter()
        .map(|app| {
            let health = check_app_health(&app);
            (app, health)
        })
        .collect())
}

/// Lists the newest AppImages in `dirs` without opening them.
fn recent_files(dirs: &[PathBuf]) -> Vec<RecentFile> {
    let mut files: Vec<RecentFile> = dirs
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flat_map(Iterator::flatten)
        .filter(|entry| is_appimage_filename(&entry.path()))
        .filter_map(|entry| {
            let meta = std::fs::metadata(entry.path()).ok()?;
            // Browsers reserve the final name with an empty file.
            (meta.is_file() && meta.len() > 0).then(|| RecentFile {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: entry.path(),
                size: meta.len(),
                modified: meta.modified().unwrap_or(std::time::UNIX_EPOCH),
            })
        })
        .collect();
    files.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    files.dedup_by(|a, b| a.path == b.path);
    files.truncate(MAX_RECENT_FILES);
    files
}

fn install(
    paths: &AppPaths,
    source: &Path,
    options: &InstallOptions,
    on_progress: impl FnMut(ProgressEvent),
) -> aim_core::Result<InstallResult> {
    let db = Database::open(&paths.database_file)?;
    install_appimage(paths, &db, source, options, on_progress)
}

async fn update(
    id: JobId,
    paths: AppPaths,
    app: AppRecord,
    candidate: &UpdateCandidate,
    tx: &Tx,
) -> aim_core::Result<InstallResult> {
    remove_stale_downloads(&paths);
    let file = download_update_asset(candidate, &paths.downloads_dir(), reporter(id, tx)).await?;
    let progress = reporter(id, tx);
    tokio::task::spawn_blocking(move || {
        let result = install(&paths, &file, &InstallOptions::for_upgrade(&app), progress);
        let _ = std::fs::remove_file(&file);
        result
    })
    .await
    .map_err(|e| AimError::Operation(e.to_string()))?
}

/// Forwards progress, but at most every 50 ms within one stage.
fn reporter(id: JobId, tx: &Tx) -> impl FnMut(ProgressEvent) + Send + 'static {
    let tx = tx.clone();
    let mut last: Option<(ProgressStage, Instant)> = None;
    move |event| {
        let due = last.is_none_or(|(stage, sent)| {
            stage != event.stage || sent.elapsed() >= PROGRESS_INTERVAL
        });
        if due {
            last = Some((event.stage, Instant::now()));
            tx.send(Msg::JobProgress(id, event));
        }
    }
}

fn installed(result: aim_core::Result<InstallResult>) -> JobOutcome {
    JobOutcome::Installed(result.map(Box::new).map_err(ErrorText::from))
}

/// Updates only the profile, because an update may have changed the rest of the record.
fn save_profile(
    paths: &AppPaths,
    id: Uuid,
    profile: LaunchProfile,
    repo: Option<String>,
) -> aim_core::Result<AppRecord> {
    let db = Database::open(&paths.database_file)?;
    let mut record = db
        .get_by_id(id)?
        .ok_or_else(|| AimError::NotFound(id.to_string()))?;
    let exec_changed = record.launch_profile != profile;
    record.launch_profile = profile;
    record.custom_update_repo = repo;
    db.upsert_app(&record)?;

    // The menu entry has to follow, or it would e.g. keep starting the app without its sandbox.
    // System-wide entries are shared by all users and stay as they are.
    if exec_changed
        && !record.install_mode.requires_root()
        && let Some(entry) = record.desktop_file.as_deref().filter(|path| path.is_file())
    {
        let target = record
            .bin_symlink
            .as_deref()
            .unwrap_or(&record.executable_path);
        update_desktop_exec_in_place(entry, &record.slug, target, &record.launch_profile)?;
    }
    Ok(record)
}

/// Removes `items` and then checks what is really gone, because a cancelled password prompt
/// fails the whole call although the user's own files were already deleted.
fn remove_and_verify(paths: &AppPaths, items: &[LeftoverItem]) -> RemovalReport {
    let (system, own): (Vec<LeftoverItem>, Vec<LeftoverItem>) =
        items.iter().cloned().partition(|item| item.requires_root);
    let mut error = None;
    for batch in [own, system] {
        let result = Database::open(&paths.database_file)
            .and_then(|db| remove_leftovers(paths, &db, &batch));
        if let Err(e) = result {
            error = Some(ErrorText::from(e));
        }
    }

    let remaining: Vec<String> = items
        .iter()
        .filter(|item| item.path.symlink_metadata().is_ok())
        .map(|item| item.path.display().to_string())
        .collect();
    let details = (!remaining.is_empty()).then(|| {
        let paths = remaining.join("\n");
        error.map_or_else(|| paths.clone(), |e| format!("{e}\n\n{paths}"))
    });
    RemovalReport {
        removed: items.len() - remaining.len(),
        requested: items.len(),
        error: details,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aim_core::model::LeftoverKind;

    fn leftover(path: PathBuf) -> LeftoverItem {
        LeftoverItem {
            label: String::new(),
            path,
            kind: LeftoverKind::MarkedInstallDir,
            requires_root: false,
            size_bytes: 0,
            may_belong_to_other_user: false,
        }
    }

    #[test]
    fn removal_report_counts_what_is_really_gone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let free = dir.path().join("free");
        let locked_parent = dir.path().join("locked");
        let locked = locked_parent.join("item");
        assert!(std::fs::create_dir(&free).is_ok());
        assert!(std::fs::create_dir_all(&locked).is_ok());
        let set_mode = |mode| {
            std::fs::set_permissions(&locked_parent, std::fs::Permissions::from_mode(mode)).is_ok()
        };
        assert!(set_mode(0o555));
        let data = dir.path().join("data");
        let paths = AppPaths::from_roots(data.clone(), &data, &data, &data);
        let report = remove_and_verify(&paths, &[leftover(free), leftover(locked.clone())]);
        assert!(set_mode(0o755));

        // Root ignores directory permissions.
        if locked.exists() {
            assert_eq!((report.removed, report.requested), (1, 2));
            assert!(report.error.is_some_and(|e| e.contains("locked")));
        } else {
            assert_eq!((report.removed, report.requested), (2, 2));
        }
    }

    #[test]
    fn recent_files_are_sorted_by_date_and_skip_unfinished_downloads() {
        let downloads = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        for (name, content, age) in [
            ("old.AppImage", "x", 100),
            ("new.appimage", "x", 1),
            ("empty.AppImage", "", 0),
            ("notes.txt", "x", 0),
        ] {
            let path = downloads.path().join(name);
            assert!(std::fs::write(&path, content).is_ok());
            let time = std::time::SystemTime::now() - Duration::from_secs(age);
            let file = std::fs::File::options().write(true).open(&path);
            assert!(file.and_then(|f| f.set_modified(time)).is_ok());
        }
        let names: Vec<String> = recent_files(&[
            downloads.path().to_path_buf(),
            downloads.path().join("does-not-exist"),
        ])
        .into_iter()
        .map(|file| file.name)
        .collect();
        assert_eq!(names, ["new.appimage", "old.AppImage"]);
    }
}

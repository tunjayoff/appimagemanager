//! Runs core operations in the background and reports back with messages.

use super::error_text::ErrorText;
use super::install::ItemId;
use super::model::RecentFile;
use super::msg::{
    Effect, JobId, JobKind, JobOutcome, Msg, RemovalReport, RenamedUpdate, Tx, UpdateStamp,
};
use crate::runtime::tokio_runtime;
use aim_core::appimage::inspect_appimage;
use aim_core::integration::launcher::launch_app;
use aim_core::model::{AppHealth, AppRecord, LeftoverItem, ProgressEvent, ProgressStage, Settings};
use aim_core::ops::{
    InstallOptions, InstallResult, check_app_health, check_app_update, disk_usage,
    download_update_asset, find_user_data_leftovers, install_appimage, remove_leftovers,
    remove_stale_downloads, save_launch_profile, scan_maintenance, start_folder_watcher,
    uninstall_app,
};
use aim_core::paths::is_appimage_filename;
use aim_core::{AimError, AppPaths, Database, collect_diagnostics, save_settings};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::{AbortHandle, JoinError, JoinHandle};
use tracing::warn;
use uuid::Uuid;

const AUTOSAVE_DELAY: Duration = Duration::from_millis(600);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
const MAX_RECENT_FILES: usize = 6;

/// Prefix of the folders in our download cache that hold an update while the user is asked about its
/// new name.
const RENAMED_PREFIX: &str = "renamed-";

/// Owned by the main loop, next to the model.
#[derive(Debug)]
pub struct EffectRunner {
    paths: AppPaths,
    tx: Tx,
    /// One writer keeps settings in the order they were changed.
    settings: async_channel::Sender<Settings>,
    /// Owns the folder watcher; aborting the task stops it.
    watcher: Option<JoinHandle<()>>,
    downloads: HashMap<JobId, AbortHandle>,
}

impl EffectRunner {
    #[must_use]
    pub fn new(paths: AppPaths, tx: Tx) -> Self {
        let (settings, queue) = async_channel::unbounded::<Settings>();
        let (file, reply) = (paths.settings_file.clone(), tx.clone());
        tokio_runtime().spawn(async move {
            while let Ok(settings) = queue.recv().await {
                let file = file.clone();
                let result = tokio::task::spawn_blocking(move || save_settings(&file, &settings))
                    .await
                    .map_err(|e| crashed(&e))
                    .and_then(|saved| saved.map_err(ErrorText::from));
                reply.send(Msg::SettingsSaved(result));
            }
        });
        // Only this process creates them, so whatever is there belongs to an earlier one.
        discard_all_renamed(&paths.downloads_dir());
        Self {
            paths,
            tx,
            settings,
            watcher: None,
            downloads: HashMap::new(),
        }
    }

    pub fn run(&mut self, effect: Effect) {
        match effect {
            Effect::LoadApps(seq) => self.blocking(
                move |paths| Msg::AppsLoaded(seq, load_apps(paths)),
                move |e| Msg::AppsLoaded(seq, Err(e)),
            ),
            Effect::MeasureDisk(apps) => self.blocking(
                move |_| {
                    Msg::DiskMeasured(apps.iter().map(|app| (app.id, disk_usage(app))).collect())
                },
                |_| Msg::DiskMeasured(Vec::new()),
            ),
            Effect::DiscoverRecent(watched) => self.blocking(
                move |paths| {
                    let mut dirs = paths.recent_appimage_dirs();
                    dirs.extend(watched);
                    Msg::RecentFound(recent_files(&dirs))
                },
                |_| Msg::RecentFound(Vec::new()),
            ),
            Effect::Diagnose => {
                let tx = self.tx.clone();
                // Without an answer the tools simply stay as they were.
                tokio_runtime().spawn_blocking(move || {
                    tx.send(Msg::Diagnosed(Box::new(collect_diagnostics())));
                });
            }
            Effect::Inspect(item, path) => self.blocking(
                move |_| {
                    let result = inspect_appimage(&path).map(Arc::new);
                    Msg::Inspected(item, result.map_err(ErrorText::from))
                },
                move |e| Msg::Inspected(item, Err(e)),
            ),
            Effect::Run(id, kind) => self.run_job(id, kind),
            Effect::AbortDownload(id) => {
                if let Some(download) = self.downloads.remove(&id) {
                    download.abort();
                }
            }
            Effect::DiscardDownload(file) => {
                tokio_runtime().spawn_blocking(move || discard_renamed(&file));
            }
            Effect::Launch(app) => {
                let name = app.name.clone();
                self.blocking(
                    move |paths| Msg::Launched {
                        result: launch_app(&app, paths, &[]).map_err(ErrorText::from),
                        name: app.name,
                    },
                    move |e| Msg::Launched {
                        name,
                        result: Err(e),
                    },
                );
            }
            Effect::CheckUpdates(apps) => {
                let tx = self.tx.clone();
                tokio_runtime().spawn(async move {
                    for app in apps {
                        let stamp = UpdateStamp::of(&app);
                        let result = tokio::spawn(async move { check_app_update(&app).await })
                            .await
                            .map_err(|e| crashed(&e))
                            .and_then(|checked| checked.map_err(ErrorText::from));
                        tx.send(Msg::UpdateChecked(stamp, result));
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
            } => self.blocking(
                move |paths| {
                    // Changes the menu entry, the launcher and the database together or not at all.
                    let result = Database::open(&paths.database_file)
                        .and_then(|db| save_launch_profile(paths, &db, app, *profile, repo))
                        .map(Box::new)
                        .map_err(ErrorText::from);
                    Msg::ProfileSaved { app, rev, result }
                },
                move |e| Msg::ProfileSaved {
                    app,
                    rev,
                    result: Err(e),
                },
            ),
            Effect::DiscoverUserData { app, name, slug } => self.blocking(
                move |paths| Msg::UserDataFound(app, find_user_data_leftovers(paths, &name, &slug)),
                move |_| Msg::UserDataFound(app, Vec::new()),
            ),
            Effect::SaveSettings(settings) => {
                let _ = self.settings.try_send(settings);
            }
            Effect::Watch(folder) => self.watch(folder),
            Effect::Scan(seq) => self.blocking(
                move |paths| {
                    let result = Database::open(&paths.database_file)
                        .and_then(|db| scan_maintenance(paths, &db))
                        .map_err(ErrorText::from);
                    Msg::Scanned(seq, result)
                },
                move |e| Msg::Scanned(seq, Err(e)),
            ),
            Effect::Trash(item, path) => self.trash(item, &path),
        }
    }

    fn blocking(
        &self,
        work: impl FnOnce(&AppPaths) -> Msg + Send + 'static,
        failed: impl FnOnce(ErrorText) -> Msg + Send + 'static,
    ) {
        let paths = self.paths.clone();
        supervise(&self.tx, move || work(&paths), failed);
    }

    fn run_job(&mut self, id: JobId, kind: JobKind) {
        let on_progress = reporter(id, &self.tx);
        let install_failed = move |e| Msg::JobDone(id, JobOutcome::Installed(Err(e)));
        match kind {
            JobKind::Install { source, options } => self.blocking(
                move |paths| {
                    let result = install(paths, &source, &options, on_progress);
                    Msg::JobDone(id, installed(result))
                },
                install_failed,
            ),
            JobKind::Repair(app) => self.blocking(
                move |paths| {
                    // It is the app's own file, so a renamed app must not count as a mismatch.
                    let options = forced_upgrade(&app);
                    let result = install(paths, &app.install_path, &options, on_progress);
                    Msg::JobDone(id, installed(result))
                },
                install_failed,
            ),
            JobKind::Renamed { app, file } => self.blocking(
                move |paths| {
                    let result = install(paths, &file, &forced_upgrade(&app), on_progress);
                    discard_renamed(&file);
                    Msg::JobDone(id, installed(result))
                },
                install_failed,
            ),
            JobKind::Update { app, candidate } => {
                let (cache, paths) = (self.paths.clone(), self.paths.clone());
                let install_progress = reporter(id, &self.tx);
                self.update(
                    id,
                    async move {
                        remove_stale_downloads(&cache);
                        download_update_asset(&candidate, &cache.downloads_dir(), on_progress).await
                    },
                    move |file| install_download(&paths, &file, &app, install_progress),
                );
            }
            JobKind::Uninstall { app, purge } => self.blocking(
                move |paths| {
                    let result = Database::open(&paths.database_file)
                        .and_then(|db| uninstall_app(paths, &db, &app, false))
                        .map(|_| remove_and_verify(paths, &purge))
                        .map_err(ErrorText::from);
                    Msg::JobDone(id, JobOutcome::Uninstalled(result))
                },
                move |e| Msg::JobDone(id, JobOutcome::Uninstalled(Err(e))),
            ),
            JobKind::Cleanup(items) => {
                let requested = items.clone();
                self.blocking(
                    move |paths| {
                        let report = remove_and_verify(paths, &items);
                        Msg::JobDone(id, JobOutcome::Cleaned(report))
                    },
                    move |e| {
                        let report = removal_report(&requested, Some(e));
                        Msg::JobDone(id, JobOutcome::Cleaned(report))
                    },
                );
            }
        }
    }

    /// Only the download can be aborted. The installation that follows runs to its end, so that a
    /// late [`Effect::AbortDownload`] never leaves an app half replaced.
    fn update(
        &mut self,
        id: JobId,
        download: impl Future<Output = aim_core::Result<PathBuf>> + Send + 'static,
        install: impl FnOnce(PathBuf) -> JobOutcome + Send + 'static,
    ) {
        let tx = self.tx.clone();
        let download = tokio_runtime().spawn(download);
        self.downloads.retain(|_, download| !download.is_finished());
        self.downloads.insert(id, download.abort_handle());
        tokio_runtime().spawn(async move {
            let outcome = match download.await {
                Ok(Ok(file)) => tokio::task::spawn_blocking(move || install(file))
                    .await
                    .unwrap_or_else(|e| JobOutcome::Installed(Err(crashed(&e)))),
                Ok(Err(e)) => JobOutcome::Installed(Err(e.into())),
                Err(e) if e.is_cancelled() => JobOutcome::Cancelled,
                Err(e) => JobOutcome::Installed(Err(crashed(&e))),
            };
            tx.send(Msg::JobDone(id, outcome));
        });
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

/// Runs `work` in the background and sends the message it returns, or the one from `failed` if it
/// panics. Otherwise whatever waits for the result would wait forever.
fn supervise(
    tx: &Tx,
    work: impl FnOnce() -> Msg + Send + 'static,
    failed: impl FnOnce(ErrorText) -> Msg + Send + 'static,
) {
    let tx = tx.clone();
    let task = tokio_runtime().spawn_blocking(work);
    tokio_runtime().spawn(async move {
        tx.send(task.await.unwrap_or_else(|e| failed(crashed(&e))));
    });
}

fn crashed(error: &JoinError) -> ErrorText {
    AimError::Operation(error.to_string()).into()
}

fn forced_upgrade(app: &AppRecord) -> InstallOptions {
    InstallOptions {
        force_target: true,
        ..InstallOptions::for_upgrade(app)
    }
}

/// Installs a downloaded update and deletes the download, unless the user has to decide first
/// whether it is still the same app.
fn install_download(
    paths: &AppPaths,
    file: &Path,
    app: &AppRecord,
    on_progress: impl FnMut(ProgressEvent),
) -> JobOutcome {
    let result = install(paths, file, &InstallOptions::for_upgrade(app), on_progress);
    let kept = match &result {
        Err(AimError::AppMismatch { found_name, .. }) => keep_renamed(file)
            .inspect_err(|e| warn!("Could not keep {}: {e}", file.display()))
            .ok()
            .map(|file| (file, found_name.clone())),
        _ => None,
    };
    match (result, kept) {
        (Err(e), Some((file, found))) => JobOutcome::Renamed(RenamedUpdate {
            file,
            found,
            reason: e.into(),
        }),
        (result, _) => {
            let _ = std::fs::remove_file(file);
            installed(result)
        }
    }
}

/// Moves a download into a folder of its own, where no other download can replace it.
fn keep_renamed(file: &Path) -> std::io::Result<PathBuf> {
    let name = file.file_name().unwrap_or_default();
    let dir = file.with_file_name(format!("{RENAMED_PREFIX}{}", Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    let kept = dir.join(name);
    std::fs::rename(file, &kept)?;
    Ok(kept)
}

/// Undoes [`keep_renamed`].
fn discard_renamed(file: &Path) {
    if let Some(dir) = file.parent().filter(|dir| is_renamed_dir(dir))
        && let Err(e) = std::fs::remove_dir_all(dir)
    {
        warn!("Could not remove {}: {e}", dir.display());
    }
}

fn discard_all_renamed(downloads: &Path) {
    for entry in std::fs::read_dir(downloads).into_iter().flatten().flatten() {
        discard_renamed(&entry.path().join("any"));
    }
}

fn is_renamed_dir(dir: &Path) -> bool {
    let name = dir.file_name().unwrap_or_default();
    name.to_string_lossy().starts_with(RENAMED_PREFIX)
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
    removal_report(items, error)
}

fn removal_report(items: &[LeftoverItem], error: Option<ErrorText>) -> RemovalReport {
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

    fn receive(messages: &async_channel::Receiver<Msg>) -> Msg {
        messages
            .recv_blocking()
            .unwrap_or_else(|e| panic!("no message: {e}"))
    }

    fn test_paths(dir: &Path) -> AppPaths {
        let sub = |name: &str| dir.join(name);
        AppPaths::from_roots(sub("home"), &sub("config"), &sub("data"), &sub("cache"))
    }

    #[test]
    fn a_crashing_task_still_answers() {
        let (tx, messages) = Tx::channel();
        let failed = |e| Msg::JobDone(JobId(7), JobOutcome::Installed(Err(e)));
        supervise(&tx, || panic!("broken file"), failed);
        assert!(matches!(
            receive(&messages),
            Msg::JobDone(JobId(7), JobOutcome::Installed(Err(e))) if e.message.contains("broken file")
        ));

        supervise(&tx, || Msg::Refresh, failed);
        assert!(matches!(receive(&messages), Msg::Refresh));
    }

    fn runner(paths: &AppPaths) -> (EffectRunner, async_channel::Receiver<Msg>) {
        let (tx, messages) = Tx::channel();
        (EffectRunner::new(paths.clone(), tx), messages)
    }

    fn outcome(messages: &async_channel::Receiver<Msg>) -> JobOutcome {
        match receive(messages) {
            Msg::JobDone(JobId(1), outcome) => outcome,
            other => panic!("expected the end of the job, got {other:?}"),
        }
    }

    #[test]
    fn an_aborted_download_is_cleaned_up_and_not_installed() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let (mut runner, messages) = runner(&test_paths(dir.path()));
        let partial = tempfile::NamedTempFile::new_in(dir.path())
            .unwrap_or_else(|e| panic!("partial file: {e}"));
        let path = partial.path().to_path_buf();
        let endless = async move {
            let _partial = partial;
            std::future::pending().await
        };
        runner.update(JobId(1), endless, |_| panic!("must not be installed"));
        assert!(path.exists());
        runner.run(Effect::AbortDownload(JobId(1)));
        assert!(matches!(outcome(&messages), JobOutcome::Cancelled));
        assert!(!path.exists());
    }

    #[test]
    fn aborting_after_the_download_does_not_interrupt_the_installation() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let (mut runner, messages) = runner(&test_paths(dir.path()));
        let (started, has_started) = std::sync::mpsc::channel();
        let (resume, resumed) = std::sync::mpsc::channel::<()>();
        let install = move |_| {
            let _ = started.send(());
            let _ = resumed.recv();
            JobOutcome::Installed(Err(ErrorText::from(AimError::Operation("end".to_owned()))))
        };
        runner.update(JobId(1), async { Ok(PathBuf::from("a")) }, install);
        assert!(has_started.recv().is_ok());
        runner.run(Effect::AbortDownload(JobId(1)));
        assert!(resume.send(()).is_ok());
        assert!(matches!(outcome(&messages), JobOutcome::Installed(Err(_))));
    }

    #[test]
    fn crashes_during_an_update_end_the_job() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let (mut runner, messages) = runner(&test_paths(dir.path()));
        runner.update(JobId(1), async { panic!("download") }, |_| {
            JobOutcome::Cancelled
        });
        assert!(matches!(outcome(&messages), JobOutcome::Installed(Err(_))));
        let file = async { Ok(PathBuf::from("a")) };
        runner.update(JobId(1), file, |_| panic!("install"));
        assert!(matches!(outcome(&messages), JobOutcome::Installed(Err(_))));
    }

    /// The smallest file that counts as an AppImage. Type 1 images are not opened, so the app is
    /// called like the file.
    fn write_type1_appimage(path: &Path, content: u8) {
        let mut image = vec![0_u8; 128];
        image[..11].copy_from_slice(b"\x7fELF\x02\x01\x01\x00AI\x01");
        image[16] = 2; // e_type: executable
        image[18] = 62; // e_machine: x86-64
        image[20] = 1; // e_version
        image[52] = 64; // e_ehsize
        image[127] = content;
        assert!(std::fs::write(path, image).is_ok());
    }

    #[test]
    fn an_update_with_another_name_waits_for_the_user() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let paths = test_paths(dir.path());
        let (mut runner, messages) = runner(&paths);
        let old = dir.path().join("Painter.AppImage");
        write_type1_appimage(&old, 1);
        let options = InstallOptions::new(aim_core::model::InstallMode::Library);
        let app = install(&paths, &old, &options, |_| {})
            .unwrap_or_else(|e| panic!("install: {e}"))
            .record;

        let downloads = paths.downloads_dir();
        assert!(std::fs::create_dir_all(&downloads).is_ok());
        let download = downloads.join("Sketcher.AppImage");
        write_type1_appimage(&download, 2);
        let JobOutcome::Renamed(update) = install_download(&paths, &download, &app, |_| {}) else {
            panic!("another name must not be accepted silently");
        };
        assert_eq!(update.found, "Sketcher");
        assert!(update.file.exists() && !download.exists());

        let kind = JobKind::Renamed {
            app: Box::new(app.clone()),
            file: update.file.clone(),
        };
        runner.run(Effect::Run(JobId(1), kind));
        let done = loop {
            match receive(&messages) {
                Msg::JobProgress(..) => {}
                Msg::JobDone(_, JobOutcome::Installed(Ok(done))) => break done,
                other => panic!("not installed: {other:?}"),
            }
        };
        assert_eq!(done.record.id, app.id);
        assert!(done.was_upgrade);
        assert_ne!(done.record.source_sha256, app.source_sha256);
        assert_eq!(std::fs::read_dir(&downloads).map_or(1, Iterator::count), 0);
    }

    #[test]
    fn a_renamed_download_is_kept_apart_until_it_is_discarded() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let kept: Vec<PathBuf> = ["first", "second"]
            .into_iter()
            .map(|content| {
                let file = dir.path().join("app.AppImage");
                assert!(std::fs::write(&file, content).is_ok());
                keep_renamed(&file).unwrap_or_else(|e| panic!("keep: {e}"))
            })
            .collect();
        let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
        // Both had the same name, which also decides what some apps are called.
        assert_eq!([read(&kept[0]), read(&kept[1])], ["first", "second"]);
        assert!(kept.iter().all(|path| path.ends_with("app.AppImage")));

        discard_renamed(&kept[0]);
        assert!(!kept[0].exists() && kept[1].exists());
        let other = dir.path().join("other.AppImage");
        assert!(std::fs::write(&other, "x").is_ok());
        discard_renamed(&other);
        discard_all_renamed(dir.path());
        assert!(other.exists() && !kept[1].exists());
    }

    /// The program that the menu entry starts, with its arguments.
    fn menu_command(app: &AppRecord) -> String {
        let entry = app.desktop_file.as_deref().map(std::fs::read_to_string);
        let entry = entry.and_then(Result::ok).unwrap_or_default();
        let exec = entry.lines().find_map(|line| line.strip_prefix("Exec="));
        exec.unwrap_or_default().to_owned()
    }

    #[test]
    fn a_profile_is_saved_everywhere_or_nowhere() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let paths = test_paths(dir.path());
        let (mut runner, messages) = runner(&paths);
        let image = dir.path().join("Painter.AppImage");
        write_type1_appimage(&image, 1);
        let options = InstallOptions::new(aim_core::model::InstallMode::Library);
        let app = install(&paths, &image, &options, |_| {})
            .unwrap_or_else(|e| panic!("install: {e}"))
            .record;
        let launcher = app.bin_symlink.clone().unwrap_or_default();
        let is_link = || launcher.symlink_metadata().is_ok_and(|m| m.is_symlink());
        let stored = || {
            Database::open(&paths.database_file)
                .and_then(|db| db.get_by_id(app.id))
                .ok()
                .flatten()
                .map(|app| app.launch_profile)
        };
        let original = menu_command(&app);
        assert!(is_link() && !original.is_empty());

        let mut profile = app.launch_profile.clone();
        profile.sandbox.enabled = true;
        profile.extra_args = vec!["--mine".to_owned()];
        let mut save = || {
            runner.run(Effect::SaveProfile {
                app: app.id,
                rev: 1,
                profile: Box::new(profile.clone()),
                repo: Some("owner/painter".to_owned()),
            });
            match receive(&messages) {
                Msg::ProfileSaved { result, .. } => result,
                other => panic!("expected the saved profile, got {other:?}"),
            }
        };
        let set_mode = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&paths.user_desktop_dir, mode).is_ok()
        };
        assert!(set_mode(0o555));
        // Root ignores directory permissions.
        let is_locked = tempfile::NamedTempFile::new_in(&paths.user_desktop_dir).is_err();
        if is_locked {
            assert!(save().is_err());
            assert_eq!(menu_command(&app), original);
            assert!(is_link(), "the launcher must be rolled back");
            assert_eq!(stored().as_ref(), Some(&app.launch_profile));
        }
        assert!(set_mode(0o755));

        // The same profile again: nothing may claim that it was already saved.
        let saved = save().unwrap_or_else(|e| panic!("save: {e}"));
        assert_eq!(saved.launch_profile, profile);
        assert_eq!(saved.custom_update_repo.as_deref(), Some("owner/painter"));
        assert_eq!(stored().as_ref(), Some(&profile));
        // Our own `run` starts the sandbox and adds the arguments of the profile.
        let command = menu_command(&app);
        assert!(command.contains(" run painter -- "), "{command}");
        let script = std::fs::read_to_string(&launcher).unwrap_or_default();
        assert!(!is_link() && script.contains(" run 'painter' "), "{script}");
    }

    #[test]
    fn saving_a_profile_leaves_a_newer_installation_alone() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let paths = test_paths(dir.path());
        let (mut runner, messages) = runner(&paths);
        let image = dir.path().join("Painter.AppImage");
        let options = InstallOptions::new(aim_core::model::InstallMode::Library);
        let install_version = |content| {
            write_type1_appimage(&image, content);
            install(&paths, &image, &options, |_| {})
                .unwrap_or_else(|e| panic!("install: {e}"))
                .record
        };
        let old = install_version(1);
        // As if another process had updated the app since the window read it.
        let new = install_version(2);
        assert_ne!(old.source_sha256, new.source_sha256);
        let mut profile = old.launch_profile.clone();
        profile.extra_args = vec!["--mine".to_owned()];
        runner.run(Effect::SaveProfile {
            app: old.id,
            rev: 1,
            profile: Box::new(profile.clone()),
            repo: None,
        });
        let Msg::ProfileSaved {
            result: Ok(saved), ..
        } = receive(&messages)
        else {
            panic!("not saved");
        };
        let expected = AppRecord {
            launch_profile: profile,
            ..new
        };
        assert_eq!(*saved, expected);
    }
}

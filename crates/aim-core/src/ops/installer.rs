use crate::appimage::inspect::hash_slug;
use crate::appimage::{extract_squashfs_to, inspect_appimage};
use crate::error::{AimError, Result};
use crate::integration::bin_entry::{
    build_sandbox_wrapper_script, build_wrapper_script, ensure_bin_entry_available,
    is_managed_bin_entry, managed_roots, resolve_bin_command_name, system_managed_roots,
    write_bin_symlink, write_bin_wrapper,
};
use crate::integration::desktop::{
    UpstreamCommand, desktop_filename_for_slug, parse_exec, remove_user_desktop_entry,
    render_desktop_entry, update_desktop_exec_in_place, write_user_desktop_entry,
};
use crate::integration::icons::{
    icon_name_for_slug, icon_relative_path, install_user_icons, remove_user_icons,
};
use crate::model::{
    AppImageFormat, AppImageMetadata, AppRecord, InstallMode, LaunchProfile, ProgressEvent,
    ProgressStage,
};
use crate::ops::transaction::{InstallTransaction, remove_abandoned_staging, remove_any};
use crate::paths::{
    AppPaths, MANAGED_MARKER_FILE, SYSTEM_APPS_DIR, SYSTEM_BIN_DIR, SYSTEM_DESKTOP_DIR,
    SYSTEM_HICOLOR_DIR, normalize_path, sanitize_slug, validate_archive_relative_path,
    write_managed_marker,
};
use crate::privilege::{PrivilegedPlan, run_privileged_plan};
use crate::storage::{Database, OperationLock};
use chrono::{DateTime, Utc};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tracing::{info, warn};
use uuid::Uuid;

const GENERIC_ICON: &str = "application-x-executable";

/// Options controlling an installation or upgrade operation.
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub mode: InstallMode,
    pub enable_default_sandbox: bool,
    /// The app this file is meant to upgrade. A file that contains a different app is rejected
    /// with [`AimError::AppMismatch`] instead of being installed next to it.
    pub target_app_id: Option<Uuid>,
    /// Accept a file whose name does not match `target_app_id`, e.g. after an app was renamed.
    pub force_target: bool,
}

impl InstallOptions {
    /// Options for a plain install, which upgrades any app with the same slug.
    #[must_use]
    pub const fn new(mode: InstallMode) -> Self {
        Self {
            mode,
            enable_default_sandbox: false,
            target_app_id: None,
            force_target: false,
        }
    }

    /// Options for upgrading exactly `app`, keeping its current install mode.
    #[must_use]
    pub fn for_upgrade(app: &AppRecord) -> Self {
        Self {
            target_app_id: Some(app.id),
            ..Self::new(app.install_mode.clone())
        }
    }
}

/// Outcome of a successful install or upgrade.
#[derive(Debug, Clone)]
pub struct InstallResult {
    pub record: AppRecord,
    pub was_upgrade: bool,
    pub previous_version: Option<String>,
}

type Progress<'a> = &'a mut dyn FnMut(ProgressEvent);

/// Everything the mode-specific installers share.
struct InstallContext<'a> {
    paths: &'a AppPaths,
    meta: &'a AppImageMetadata,
    existing: Option<&'a AppRecord>,
    app_id: Uuid,
    installed_at: DateTime<Utc>,
    launch_profile: LaunchProfile,
    /// The caller is upgrading a known app rather than registering a file of its own.
    replaces_registered_file: bool,
}

/// Where an app ended up on disk.
struct InstalledFiles {
    install_path: PathBuf,
    executable_path: PathBuf,
    bin_entry: PathBuf,
    desktop_file: PathBuf,
    icons: Vec<PathBuf>,
}

/// Installs (or upgrades in-place) an `.AppImage` according to `options`.
///
/// On failure the previous version, if any, is restored. Waits for other installs, uninstalls
/// and cleanups to finish, including those of other processes.
///
/// When a `RegisterInPlace` app is upgraded through [`InstallOptions::target_app_id`], or from a
/// file in our own cache, the registered file itself is replaced and keeps its location. A plain
/// install in that mode registers the given file and leaves the earlier one untouched.
pub fn install_appimage<F>(
    paths: &AppPaths,
    db: &Database,
    source_path: &Path,
    options: &InstallOptions,
    mut on_progress: F,
) -> Result<InstallResult>
where
    F: FnMut(ProgressEvent),
{
    let on_progress: Progress<'_> = &mut on_progress;
    paths.ensure_base_dirs()?;

    report(
        on_progress,
        ProgressStage::Inspect,
        0.05,
        "Inspecting AppImage metadata…",
    );
    let lock = OperationLock::acquire(paths)?;
    remove_abandoned_staging(paths, &lock);
    let mut meta = inspect_appimage(source_path)?;
    let existing = resolve_existing(db, &mut meta, options)?;
    let mode = resolve_mode(&options.mode)?;

    let launch_profile = if let Some(prev) = &existing {
        prev.launch_profile.clone()
    } else {
        let mut profile = default_profile(&meta);
        profile.sandbox.enabled = options.enable_default_sandbox;
        profile
    };
    let ctx = InstallContext {
        paths,
        meta: &meta,
        existing: existing.as_ref(),
        app_id: existing.as_ref().map_or_else(Uuid::new_v4, |e| e.id),
        installed_at: existing.as_ref().map_or_else(Utc::now, |e| e.installed_at),
        launch_profile,
        replaces_registered_file: options.target_app_id.is_some()
            || normalize_path(source_path).starts_with(normalize_path(&paths.cache_dir)),
    };

    let mut txn = InstallTransaction::default();
    let files = match &mode {
        InstallMode::Library => ctx.install_library(&mut txn, on_progress)?,
        InstallMode::RegisterInPlace => ctx.install_registered(&mut txn, on_progress)?,
        InstallMode::ExtractUser => {
            ctx.install_extracted(&paths.user_apps_dir, &mut txn, on_progress)?
        }
        InstallMode::Custom { dir } => ctx.install_extracted(dir, &mut txn, on_progress)?,
        InstallMode::ExtractSystem => ctx.install_system(on_progress)?,
    };
    let record = ctx.into_record(mode, files);

    report(
        on_progress,
        ProgressStage::Save,
        0.95,
        "Saving to database…",
    );
    db.upsert_app(&record)?;

    // Remove the replaced system-wide installation only after the new record is persisted, so
    // a database failure never destroys the previous working system installation. If PolicyKit
    // is cancelled here, restore the old record and let `txn` roll back the new user files.
    if let Some(prev) = &existing
        && let Err(e) = remove_replaced_system_install(prev, &record, on_progress)
    {
        if let Err(restore_err) = db.upsert_app(prev) {
            warn!("Could not restore previous database record after rollback: {restore_err}");
        }
        return Err(e);
    }

    txn.commit();
    if let Some(prev) = &existing {
        cleanup_stale_upgrade_artifacts(paths, prev, &record);
    }
    report(on_progress, ProgressStage::Done, 1.0, "Done");

    let was_upgrade = existing.is_some();
    info!(
        "{} '{}' v{} ({})",
        if was_upgrade { "Upgraded" } else { "Installed" },
        record.name,
        record.version,
        record.install_mode
    );
    Ok(InstallResult {
        record,
        was_upgrade,
        previous_version: existing.map(|e| e.version),
    })
}

/// Atomically updates an app's `LaunchProfile` and `custom_update_repo` under [`OperationLock`],
/// synchronizing the user's `.desktop` entry and managed `bin` launcher and rolling them back on
/// failure.
///
/// Only the `launch_profile_json` and `custom_update_repo` columns are modified in SQLite; install
/// metadata and `updated_at` are preserved. If the user replaced `~/.local/bin/<slug>` with a
/// foreign script, it is left untouched with a warning rather than blocking the profile save.
pub fn save_launch_profile(
    paths: &AppPaths,
    db: &Database,
    id: Uuid,
    profile: LaunchProfile,
    custom_update_repo: Option<String>,
) -> Result<AppRecord> {
    let _lock = OperationLock::acquire(paths)?;
    let mut record = db
        .get_by_id(id)?
        .ok_or_else(|| AimError::NotFound(id.to_string()))?;

    let mut txn = InstallTransaction::default();
    if !record.install_mode.requires_root() {
        let mut bin_is_managed = false;
        if let Some(bin_entry) = &record.bin_symlink {
            let roots = managed_roots(paths);
            let targets = known_targets(&record);
            if bin_entry.symlink_metadata().is_err()
                || is_managed_bin_entry(bin_entry, &roots, &targets)
            {
                txn.protect(bin_entry)?;
                sync_user_bin_entry(bin_entry, &record, &profile)?;
                bin_is_managed = true;
            } else {
                warn!(
                    "Keeping {}: it was not created by AppImage Manager; launcher script was not updated",
                    bin_entry.display()
                );
            }
        }
        if let Some(desktop) = record.desktop_file.as_deref().filter(|p| p.is_file()) {
            txn.protect(desktop)?;
            let exec_target = if bin_is_managed {
                record
                    .bin_symlink
                    .as_deref()
                    .unwrap_or(&record.executable_path)
            } else {
                &record.executable_path
            };
            update_desktop_exec_in_place(desktop, &record.slug, exec_target, &profile)?;
        }
    }

    let updated = db.update_launch_profile(id, &profile, custom_update_repo.as_deref())?;
    if !updated {
        return Err(AimError::NotFound(id.to_string()));
    }

    txn.commit();
    record.launch_profile = profile;
    record.custom_update_repo = custom_update_repo;
    Ok(record)
}

fn sync_user_bin_entry(
    bin_entry: &Path,
    record: &AppRecord,
    profile: &LaunchProfile,
) -> Result<()> {
    if profile.sandbox.enabled {
        let script = build_sandbox_wrapper_script(&record.name, &record.slug);
        write_bin_wrapper(bin_entry, &script)
    } else if record.install_mode.is_extracted() {
        if let Ok(rel_exec) = record.executable_path.strip_prefix(&record.install_path) {
            let script = build_wrapper_script(&record.name, &record.install_path, rel_exec);
            write_bin_wrapper(bin_entry, &script)
        } else {
            write_bin_symlink(bin_entry, &record.executable_path)
        }
    } else {
        write_bin_symlink(bin_entry, &record.executable_path)
    }
}

/// The profile of an app that no user has customized yet.
fn default_profile(meta: &AppImageMetadata) -> LaunchProfile {
    LaunchProfile {
        force_qt_xcb: meta.qt5_needs_xcb_fallback,
        ..LaunchProfile::default()
    }
}

fn report(on_progress: Progress<'_>, stage: ProgressStage, fraction: f64, message: &str) {
    on_progress(ProgressEvent {
        stage,
        fraction,
        message: message.to_owned(),
    });
}

/// Finds the record that `meta` replaces and makes `meta` use that record's slug.
fn resolve_existing(
    db: &Database,
    meta: &mut AppImageMetadata,
    options: &InstallOptions,
) -> Result<Option<AppRecord>> {
    let existing = if let Some(id) = options.target_app_id {
        let target = db
            .get_by_id(id)?
            .ok_or_else(|| AimError::NotFound(id.to_string()))?;
        let matches = meta.slug == target.slug || same_name(&meta.name, &target.name);
        if !matches && !options.force_target {
            return Err(AimError::AppMismatch {
                expected_name: target.name,
                expected_slug: target.slug,
                found_name: meta.name.clone(),
                found_slug: meta.slug.clone(),
            });
        }
        Some(target)
    } else if sanitize_slug(&meta.name).is_ok() {
        db.get_by_slug(&meta.slug)?
    } else {
        // The slug came from the file name or hash, so only the app name identifies the app.
        let same_app = db
            .list_apps()?
            .into_iter()
            .find(|app| same_name(&app.name, &meta.name));
        if same_app.is_none() && db.get_by_slug(&meta.slug)?.is_some() {
            meta.slug = hash_slug(&meta.sha256);
        }
        same_app
    };
    if let Some(app) = &existing {
        meta.slug.clone_from(&app.slug);
    }
    Ok(existing)
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Makes a custom directory absolute, so the stored paths do not depend on the working directory.
fn resolve_mode(mode: &InstallMode) -> Result<InstallMode> {
    let InstallMode::Custom { dir } = mode else {
        return Ok(mode.clone());
    };
    match fs::canonicalize(dir) {
        Ok(dir) if dir.is_dir() => Ok(InstallMode::Custom { dir }),
        Ok(_) => Err(AimError::Operation(format!(
            "custom installation path is not a directory: {}",
            dir.display()
        ))),
        Err(e) => Err(AimError::Operation(format!(
            "cannot use custom installation directory {}: {e}",
            dir.display()
        ))),
    }
}

impl InstallContext<'_> {
    fn install_library(
        &self,
        txn: &mut InstallTransaction,
        on_progress: Progress<'_>,
    ) -> Result<InstalledFiles> {
        let dest = self
            .paths
            .library_dir
            .join(format!("{}.AppImage", self.meta.slug));
        let bin_entry = self.resolve_user_bin_entry(&[])?;
        self.place_appimage(&dest, 0o755, txn, on_progress)?;
        self.integrate(txn, dest.clone(), dest, bin_entry, None, on_progress)
    }

    fn install_registered(
        &self,
        txn: &mut InstallTransaction,
        on_progress: Progress<'_>,
    ) -> Result<InstalledFiles> {
        let source = fs::canonicalize(&self.meta.source_path)?;
        let registered = self
            .existing
            .filter(|prev| {
                self.replaces_registered_file && prev.install_mode == InstallMode::RegisterInPlace
            })
            .map(|prev| normalize_path(&prev.install_path))
            .filter(|path| *path != source);

        let (file, bin_entry) = if let Some(path) = registered {
            let bin_entry = self.resolve_user_bin_entry(&[&path])?;
            let mode = fs::metadata(&path).map_or(0o755, |m| m.permissions().mode() & 0o777);
            self.place_appimage(&path, mode | 0o100, txn, on_progress)?;
            (path, bin_entry)
        } else {
            let bin_entry = self.resolve_user_bin_entry(&[&source])?;
            let mode = fs::metadata(&source)?.permissions().mode();
            if mode & 0o111 == 0 {
                fs::set_permissions(&source, fs::Permissions::from_mode(mode | 0o100))?;
            }
            (source, bin_entry)
        };
        self.integrate(txn, file.clone(), file, bin_entry, None, on_progress)
    }

    fn install_extracted(
        &self,
        base_dir: &Path,
        txn: &mut InstallTransaction,
        on_progress: Progress<'_>,
    ) -> Result<InstalledFiles> {
        let offset = require_squashfs_offset(self.meta)?;
        let final_dir = base_dir.join(&self.meta.slug);
        self.ensure_replaceable(&final_dir)?;
        let bin_entry = self.resolve_user_bin_entry(&[])?;

        fs::create_dir_all(base_dir)?;
        let staging = TempDir::new_in(base_dir)?;
        let payload = staging.path().join("payload");
        extract_squashfs_to(&self.meta.source_path, offset, &payload, |ev| {
            on_progress(ProgressEvent {
                fraction: 0.10 + ev.fraction * 0.65,
                ..ev
            });
        })?;
        let rel_exec = resolve_extracted_entrypoint(&payload, self.meta, false)?;
        write_managed_marker(&payload)?;
        txn.swap_payload(staging, &payload, &final_dir)?;

        let wrapper = build_wrapper_script(&self.meta.name, &final_dir, &rel_exec);
        let executable = final_dir.join(rel_exec);
        self.integrate(
            txn,
            final_dir,
            executable,
            bin_entry,
            Some(&wrapper),
            on_progress,
        )
    }

    fn install_system(&self, on_progress: Progress<'_>) -> Result<InstalledFiles> {
        let meta = self.meta;
        let offset = require_squashfs_offset(meta)?;
        let sys_roots = system_managed_roots();
        let bin_name =
            resolve_bin_command_name(&meta.slug, Path::new(SYSTEM_BIN_DIR), &sys_roots, &[]);
        let bin_target = Path::new(SYSTEM_BIN_DIR).join(&bin_name);
        // Checked again by the root helper; failing here avoids a pointless password prompt.
        ensure_bin_entry_available(&bin_target, &sys_roots, &[])?;

        let staging = TempDir::new()?;
        let staging_dir = staging.path().join("payload");
        extract_squashfs_to(&meta.source_path, offset, &staging_dir, |ev| {
            on_progress(ProgressEvent {
                fraction: 0.10 + ev.fraction * 0.60,
                ..ev
            });
        })?;
        let rel_exec = resolve_extracted_entrypoint(&staging_dir, meta, true)?;
        let install_dir = Path::new(SYSTEM_APPS_DIR).join(&meta.slug);

        let wrapper_source = staging.path().join("wrapper.sh");
        fs::write(
            &wrapper_source,
            build_wrapper_script(&meta.name, &install_dir, &rel_exec),
        )?;

        let mut icons = Vec::new();
        for (idx, icon) in meta.icons.iter().enumerate() {
            let source = staging.path().join(format!("icon_{idx}"));
            fs::write(&source, &icon.data)?;
            let target = Path::new(SYSTEM_HICOLOR_DIR).join(icon_relative_path(&meta.slug, icon));
            icons.push((source, target));
        }

        let desktop_source = staging.path().join("entry.desktop");
        fs::write(&desktop_source, self.shared_desktop_entry(&bin_target))?;
        let desktop_target =
            Path::new(SYSTEM_DESKTOP_DIR).join(desktop_filename_for_slug(&meta.slug));

        report(
            on_progress,
            ProgressStage::Authorize,
            0.78,
            "Requesting system authorization (PolicyKit)…",
        );
        run_privileged_plan(&PrivilegedPlan::InstallSystem {
            staging_dir,
            install_dir: install_dir.clone(),
            wrapper_source,
            bin_target: bin_target.clone(),
            desktop_source,
            desktop_target: desktop_target.clone(),
            icons: icons.clone(),
        })?;

        Ok(InstalledFiles {
            executable_path: install_dir.join(rel_exec),
            install_path: install_dir,
            bin_entry: bin_target,
            desktop_file: desktop_target,
            icons: icons.into_iter().map(|(_, target)| target).collect(),
        })
    }

    /// Copies the source AppImage to `dest`, replacing an existing file atomically.
    fn place_appimage(
        &self,
        dest: &Path,
        mode: u32,
        txn: &mut InstallTransaction,
        on_progress: Progress<'_>,
    ) -> Result<()> {
        let dir = dest
            .parent()
            .ok_or_else(|| AimError::Operation("destination has no parent directory".into()))?;
        fs::create_dir_all(dir)?;
        let staging = TempDir::new_in(dir)?;
        let payload = staging.path().join("payload");
        copy_with_progress(&self.meta.source_path, &payload, |copied| {
            report(
                on_progress,
                ProgressStage::Copy,
                0.10 + copied * 0.65,
                "Copying AppImage…",
            );
        })?;
        fs::set_permissions(&payload, fs::Permissions::from_mode(mode))?;
        txn.swap_payload(staging, &payload, dest)
    }

    /// Creates the per-user launcher, icons and desktop entry.
    fn integrate(
        &self,
        txn: &mut InstallTransaction,
        install_path: PathBuf,
        executable_path: PathBuf,
        bin_entry: PathBuf,
        wrapper: Option<&str>,
        on_progress: Progress<'_>,
    ) -> Result<InstalledFiles> {
        report(
            on_progress,
            ProgressStage::Integrate,
            0.82,
            "Creating launcher and desktop integration…",
        );
        let (paths, slug) = (self.paths, &self.meta.slug);

        txn.protect(&bin_entry)?;
        if self.launch_profile.sandbox.enabled {
            let script = build_sandbox_wrapper_script(&self.meta.name, slug);
            write_bin_wrapper(&bin_entry, &script)?;
        } else {
            match wrapper {
                Some(script) => write_bin_wrapper(&bin_entry, script)?,
                None => write_bin_symlink(&bin_entry, &executable_path)?,
            }
        }

        for icon in &self.meta.icons {
            txn.protect(&paths.user_hicolor_dir.join(icon_relative_path(slug, icon)))?;
        }
        let (_, icons) = install_user_icons(&paths.user_hicolor_dir, slug, &self.meta.icons)?;

        txn.protect(&paths.user_desktop_dir.join(desktop_filename_for_slug(slug)))?;
        let desktop_file = write_user_desktop_entry(
            &paths.user_desktop_dir,
            slug,
            &self.desktop_entry(&bin_entry, &self.launch_profile),
        )?;

        Ok(InstalledFiles {
            install_path,
            executable_path,
            bin_entry,
            desktop_file,
            icons,
        })
    }

    /// The entry in the system-wide menu, which every user of the machine sees.
    ///
    /// It ignores this user's profile: a sandboxed entry runs `appimagemanager run <slug>`, which
    /// looks the app up in the database of whoever clicks it and finds it only for this user.
    fn shared_desktop_entry(&self, exec_target: &Path) -> String {
        self.desktop_entry(exec_target, &default_profile(self.meta))
    }

    fn desktop_entry(&self, exec_target: &Path, profile: &LaunchProfile) -> String {
        let icon = if self.meta.icons.is_empty() {
            GENERIC_ICON.to_owned()
        } else {
            icon_name_for_slug(&self.meta.slug)
        };
        render_desktop_entry(self.app_id, self.meta, exec_target, &icon, profile)
    }

    /// Resolves the per-user launcher path (avoiding system command shadowing) and refuses to
    /// overwrite a foreign script owned by the user.
    fn resolve_user_bin_entry(&self, extra_targets: &[&Path]) -> Result<PathBuf> {
        let mut known = extra_targets.to_vec();
        known.extend(self.existing.iter().flat_map(|prev| known_targets(prev)));
        let roots = managed_roots(self.paths);
        let command_name =
            resolve_bin_command_name(&self.meta.slug, &self.paths.user_bin_dir, &roots, &known);
        let bin_entry = self.paths.user_bin_dir.join(command_name);
        ensure_bin_entry_available(&bin_entry, &roots, &known)?;
        Ok(bin_entry)
    }

    /// Refuses to replace a directory that this app does not own.
    fn ensure_replaceable(&self, final_dir: &Path) -> Result<()> {
        let previous = self.existing.map(|prev| normalize_path(&prev.install_path));
        let target = normalize_path(final_dir);
        if final_dir.symlink_metadata().is_ok() {
            let owned = final_dir
                .join(MANAGED_MARKER_FILE)
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
                || previous.as_ref() == Some(&target);
            return if owned {
                Ok(())
            } else {
                Err(AimError::Operation(format!(
                    "'{}' already exists and was not created by AppImage Manager. Choose another directory, or move it away first.",
                    final_dir.display()
                )))
            };
        }
        // Installing into the old version's directory would delete the new one during cleanup.
        if previous.is_some_and(|prev| prev.is_dir() && target.starts_with(prev)) {
            return Err(AimError::Operation(format!(
                "'{}' is inside the app's current installation. Choose another directory.",
                final_dir.display()
            )));
        }
        Ok(())
    }

    fn into_record(self, install_mode: InstallMode, files: InstalledFiles) -> AppRecord {
        let meta = self.meta;
        let upstream = meta
            .exec_template
            .as_deref()
            .map(UpstreamCommand::from_exec)
            .unwrap_or_default();
        AppRecord {
            id: self.app_id,
            slug: meta.slug.clone(),
            name: meta.name.clone(),
            version: meta.version.clone().unwrap_or_else(|| "unknown".to_owned()),
            comment: meta.comment.clone().unwrap_or_default(),
            categories: meta.categories.clone(),
            install_mode,
            install_path: files.install_path,
            executable_path: files.executable_path,
            bin_symlink: Some(files.bin_entry),
            desktop_file: Some(files.desktop_file),
            icon_name: (!files.icons.is_empty()).then(|| icon_name_for_slug(&meta.slug)),
            installed_icons: files.icons,
            source_sha256: Some(meta.sha256.clone()),
            file_size: meta.file_size,
            update_info: meta.update_info.clone(),
            custom_update_repo: self.existing.and_then(|e| e.custom_update_repo.clone()),
            exec_args: upstream.args,
            exec_env: upstream.env,
            recommended_qt_xcb: meta.qt5_needs_xcb_fallback,
            launch_profile: self.launch_profile,
            installed_at: self.installed_at,
            updated_at: Utc::now(),
        }
    }
}

/// Paths a launcher of `app` may legitimately point to.
pub(crate) fn known_targets(app: &AppRecord) -> [&Path; 2] {
    [&app.install_path, &app.executable_path]
}

fn require_squashfs_offset(meta: &AppImageMetadata) -> Result<u64> {
    match (meta.format, meta.squashfs_offset) {
        (AppImageFormat::Type2ElfSquashFs, Some(offset)) => Ok(offset),
        (AppImageFormat::Type1Iso9660, _) => Err(AimError::UnsupportedFormat {
            format: "Type 1 ISO9660 AppImage".into(),
            details: "Extraction requires Type 2 SquashFS AppImages. Use 'Library' or 'Register In-Place' mode for legacy Type 1 AppImages.".into(),
        }),
        _ => Err(AimError::InvalidAppImage {
            path: meta.source_path.clone(),
            reason: "SquashFS payload offset missing".into(),
        }),
    }
}

fn resolve_extracted_entrypoint(
    extracted_root: &Path,
    meta: &AppImageMetadata,
    shared: bool,
) -> Result<PathBuf> {
    // `is_file` follows symlinks to regular files and rejects directories or broken links.
    if extracted_root.join("AppRun").is_file() {
        let entry = PathBuf::from("AppRun");
        ensure_entrypoint_executable(&extracted_root.join(&entry), shared)?;
        return Ok(entry);
    }

    let program = meta
        .exec_template
        .as_deref()
        .map(|exec| parse_exec(exec).program)
        .filter(|program| !program.is_empty());
    if let Some(program) = program {
        let trimmed = program.trim_start_matches('/');
        if let Ok(rel_prog) = validate_archive_relative_path(Path::new(trimmed))
            && !rel_prog.as_os_str().is_empty()
        {
            let mut candidates = vec![
                rel_prog.clone(),
                Path::new("usr/bin").join(&rel_prog),
                Path::new("bin").join(&rel_prog),
            ];
            if let Some(fname) = rel_prog.file_name() {
                let fname_path = Path::new(fname);
                candidates.push(Path::new("usr/bin").join(fname_path));
                candidates.push(Path::new("bin").join(fname_path));
            }
            for candidate in candidates {
                let full = extracted_root.join(&candidate);
                if full.is_file() {
                    ensure_entrypoint_executable(&full, shared)?;
                    return Ok(candidate);
                }
            }
        }
    }

    Err(AimError::InvalidAppImage {
        path: meta.source_path.clone(),
        reason: "no AppRun or executable entrypoint found inside extracted AppImage".into(),
    })
}

/// Ensures the extracted entrypoint can be executed: `0o755` for system-wide (`shared`) installs
/// where files are owned by root, or owner `+x` (`mode | 0o100`) for per-user installs.
fn ensure_entrypoint_executable(path: &Path, shared: bool) -> Result<()> {
    let meta = fs::metadata(path)?;
    let mode = meta.permissions().mode();
    let desired = if shared {
        (mode & 0o755) | 0o755
    } else {
        mode | 0o100
    };
    if mode & 0o777 != desired & 0o777 {
        fs::set_permissions(path, fs::Permissions::from_mode(desired))?;
    }
    Ok(())
}

fn copy_with_progress(src: &Path, dst: &Path, mut on_progress: impl FnMut(f64)) -> Result<()> {
    let total = src.metadata()?.len().max(1);
    let mut reader = File::open(src)?;
    let mut writer = File::create(dst)?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut copied = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        copied += n as u64;
        #[allow(clippy::cast_precision_loss)]
        on_progress((copied as f64 / total as f64).min(1.0));
    }
    writer.sync_all()?;
    Ok(())
}

/// Removes the root-owned files of `prev` that `next` no longer uses.
fn remove_replaced_system_install(
    prev: &AppRecord,
    next: &AppRecord,
    on_progress: Progress<'_>,
) -> Result<()> {
    let Some(plan) = stale_system_plan(prev, next) else {
        return Ok(());
    };
    report(
        on_progress,
        ProgressStage::Authorize,
        0.90,
        "Requesting authorization to remove the system-wide version…",
    );
    match run_privileged_plan(&plan) {
        // The new system-wide version already works; leftovers are found by the scanner.
        Err(e) if next.install_mode.requires_root() => {
            warn!("Could not remove the previous system-wide files: {e}");
            Ok(())
        }
        result => result,
    }
}

fn stale_system_plan(prev: &AppRecord, next: &AppRecord) -> Option<PrivilegedPlan> {
    if !prev.install_mode.requires_root() {
        return None;
    }
    let install_dir = (prev.install_path != next.install_path).then(|| prev.install_path.clone());
    let bin_target = prev
        .bin_symlink
        .clone()
        .filter(|p| next.bin_symlink.as_ref() != Some(p));
    let desktop_target = prev
        .desktop_file
        .clone()
        .filter(|p| next.desktop_file.as_ref() != Some(p));
    let icons: Vec<PathBuf> = prev
        .installed_icons
        .iter()
        .filter(|p| !next.installed_icons.contains(p))
        .cloned()
        .collect();
    if install_dir.is_none() && bin_target.is_none() && desktop_target.is_none() && icons.is_empty()
    {
        return None;
    }
    Some(PrivilegedPlan::UninstallSystem {
        install_dir,
        bin_target,
        desktop_target,
        icons,
    })
}

/// Removes user-owned files of `prev` that `next` no longer uses.
fn cleanup_stale_upgrade_artifacts(paths: &AppPaths, prev: &AppRecord, next: &AppRecord) {
    // System-wide files were already handled by `remove_replaced_system_install`.
    if prev.install_mode.requires_root() {
        return;
    }
    let old_path = &prev.install_path;
    let still_used = normalize_path(&next.install_path).starts_with(normalize_path(old_path));
    // A registered file belongs to the user, so it is never deleted.
    if prev.install_mode != InstallMode::RegisterInPlace
        && !still_used
        && let Err(e) = remove_any(old_path)
    {
        warn!("Could not remove old version {}: {e}", old_path.display());
    }
    if prev.desktop_file != next.desktop_file
        && let Some(old_desktop) = &prev.desktop_file
        && let Err(e) = remove_user_desktop_entry(old_desktop)
    {
        warn!("Could not remove old entry {}: {e}", old_desktop.display());
    }
    let stale_icons: Vec<PathBuf> = prev
        .installed_icons
        .iter()
        .filter(|p| !next.installed_icons.contains(p))
        .cloned()
        .collect();
    if !stale_icons.is_empty() {
        remove_user_icons(&paths.user_hicolor_dir, &stale_icons);
    }
    if prev.bin_symlink != next.bin_symlink
        && let Some(old_link) = &prev.bin_symlink
        && is_managed_bin_entry(old_link, &managed_roots(paths), &known_targets(prev))
        && let Err(e) = fs::remove_file(old_link)
    {
        warn!("Could not remove old symlink {}: {e}", old_link.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn shared_menu_entry_ignores_the_profile_of_the_installing_user() {
        let raw = "[Desktop Entry]\nType=Application\nName=Demo\nExec=demo --no-sandbox %U\n\
            [Desktop Action new]\nName=New\nExec=demo --new\n";
        let mut meta = AppImageMetadata {
            source_path: "/x/demo.AppImage".into(),
            file_size: 0,
            sha256: String::new(),
            format: AppImageFormat::Type2ElfSquashFs,
            squashfs_offset: Some(0),
            name: "Demo".into(),
            slug: "demo".into(),
            version: None,
            comment: None,
            generic_name: None,
            categories: Vec::new(),
            mime_types: Vec::new(),
            keywords: Vec::new(),
            startup_wm_class: None,
            exec_template: Some("demo --no-sandbox %U".into()),
            terminal: false,
            icon_name: None,
            raw_desktop_entry: Some(raw.into()),
            icons: Vec::new(),
            update_info: None,
            qt5_needs_xcb_fallback: true,
        };
        let mut launch_profile = LaunchProfile {
            extra_args: vec!["--mine".into()],
            ..LaunchProfile::default()
        };
        launch_profile.sandbox.enabled = true;
        let paths = AppPaths::from_roots("/h".into(), "/c".as_ref(), "/d".as_ref(), "/k".as_ref());

        for raw_entry in [Some(raw.to_owned()), None] {
            meta.raw_desktop_entry = raw_entry;
            let ctx = InstallContext {
                paths: &paths,
                meta: &meta,
                existing: None,
                app_id: Uuid::nil(),
                installed_at: Utc::now(),
                launch_profile: launch_profile.clone(),
                replaces_registered_file: false,
            };
            let entry = ctx.shared_desktop_entry(Path::new("/usr/local/bin/demo"));
            assert!(!entry.contains(" run demo"), "{entry}");
            assert!(!entry.contains("--mine"), "{entry}");
            assert!(
                entry.contains(
                    "\nExec=env QT_QPA_PLATFORM=xcb /usr/local/bin/demo --no-sandbox %U\n"
                ),
                "{entry}"
            );
        }
    }

    fn record(mode: InstallMode, root: &str) -> AppRecord {
        AppRecord {
            id: Uuid::nil(),
            slug: "demo".into(),
            name: "Demo".into(),
            version: "1".into(),
            comment: String::new(),
            categories: Vec::new(),
            install_mode: mode,
            install_path: format!("{root}/demo").into(),
            executable_path: format!("{root}/demo/AppRun").into(),
            bin_symlink: Some("/usr/local/bin/demo".into()),
            desktop_file: Some("/usr/local/share/applications/appimagekit_demo.desktop".into()),
            icon_name: None,
            installed_icons: Vec::new(),
            source_sha256: None,
            file_size: 0,
            update_info: None,
            custom_update_repo: None,
            exec_args: Vec::new(),
            exec_env: BTreeMap::new(),
            recommended_qt_xcb: false,
            launch_profile: LaunchProfile::default(),
            installed_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn leaving_system_mode_removes_every_root_owned_file() {
        let old = record(InstallMode::ExtractSystem, SYSTEM_APPS_DIR);
        let mut new = record(InstallMode::Library, "/home/u/library");
        new.bin_symlink = Some("/home/u/.local/bin/demo".into());
        new.desktop_file = Some("/home/u/applications/demo.desktop".into());
        let Some(PrivilegedPlan::UninstallSystem {
            install_dir,
            bin_target,
            desktop_target,
            ..
        }) = stale_system_plan(&old, &new)
        else {
            panic!("expected an uninstall plan");
        };
        assert_eq!(install_dir.as_ref(), Some(&old.install_path));
        assert_eq!(bin_target, old.bin_symlink);
        assert_eq!(desktop_target, old.desktop_file);

        assert!(stale_system_plan(&old, &old).is_none());
        assert!(stale_system_plan(&new, &old).is_none());
    }

    #[test]
    fn upgrading_a_v1_system_app_keeps_the_shared_launcher() {
        let old = record(InstallMode::ExtractSystem, "/opt/appimage-manager-apps");
        let new = record(InstallMode::ExtractSystem, SYSTEM_APPS_DIR);
        assert!(matches!(
            stale_system_plan(&old, &new),
            Some(PrivilegedPlan::UninstallSystem {
                install_dir: Some(_),
                bin_target: None,
                desktop_target: None,
                ..
            })
        ));
    }

    #[test]
    fn shared_entrypoint_gets_world_execute_while_user_keeps_owner_only() {
        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let user_file = tmp.path().join("user_apprun");
        let sys_file = tmp.path().join("sys_apprun");
        for path in [&user_file, &sys_file] {
            assert!(fs::write(path, "#!/bin/sh\n").is_ok());
            assert!(fs::set_permissions(path, fs::Permissions::from_mode(0o644)).is_ok());
        }
        assert!(ensure_entrypoint_executable(&user_file, false).is_ok());
        assert!(ensure_entrypoint_executable(&sys_file, true).is_ok());
        assert_eq!(
            fs::metadata(&user_file)
                .map(|m| m.permissions().mode() & 0o777)
                .ok(),
            Some(0o744)
        );
        assert_eq!(
            fs::metadata(&sys_file)
                .map(|m| m.permissions().mode() & 0o777)
                .ok(),
            Some(0o755)
        );
    }
}

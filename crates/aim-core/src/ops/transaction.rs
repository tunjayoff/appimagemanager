//! Undo support for installs: until [`InstallTransaction::commit`] is called, dropping the
//! transaction puts every touched file back the way it was.

use crate::error::{AimError, Result};
use crate::paths::AppPaths;
use crate::storage::OperationLock;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tracing::{info, warn};

/// Prefix that [`TempDir`] gives every staging directory. No app slug starts with a dot.
const STAGING_PREFIX: &str = ".tmp";
/// Directory inside a staging directory that holds the replaced version under its own name.
const BACKUP_DIR: &str = "previous";

#[derive(Debug, Default)]
pub(crate) struct InstallTransaction {
    snapshots: Vec<FileSnapshot>,
    swap: Option<PayloadSwap>,
}

#[derive(Debug)]
struct FileSnapshot {
    path: PathBuf,
    previous: PreviousFile,
}

#[derive(Debug)]
enum PreviousFile {
    Absent,
    Regular { content: Vec<u8>, mode: u32 },
    Symlink(PathBuf),
}

#[derive(Debug)]
struct PayloadSwap {
    dest: PathBuf,
    backup: Option<PathBuf>,
    /// Holds the backup; deleting it on drop is what finally discards the old version.
    _staging: TempDir,
}

impl InstallTransaction {
    /// Remembers the current state of a small file (launcher, desktop entry or icon) that is
    /// about to be replaced.
    pub(crate) fn protect(&mut self, path: &Path) -> Result<()> {
        let previous = match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => PreviousFile::Absent,
            Err(e) => return Err(e.into()),
            Ok(meta) if meta.is_symlink() => PreviousFile::Symlink(fs::read_link(path)?),
            Ok(meta) if meta.is_file() => PreviousFile::Regular {
                content: fs::read(path)?,
                mode: meta.permissions().mode(),
            },
            Ok(_) => {
                return Err(AimError::Operation(format!(
                    "expected a file at {}",
                    path.display()
                )));
            }
        };
        self.snapshots.push(FileSnapshot {
            path: path.to_path_buf(),
            previous,
        });
        Ok(())
    }

    /// Moves `payload` (a file or directory inside `staging`) to `dest`, keeping the previous
    /// contents until commit. `staging` must be on the same filesystem as `dest`.
    pub(crate) fn swap_payload(
        &mut self,
        staging: TempDir,
        payload: &Path,
        dest: &Path,
    ) -> Result<()> {
        let backup = match dest.symlink_metadata() {
            Err(_) => None,
            Ok(meta) => {
                let backup_dir = staging.path().join(BACKUP_DIR);
                fs::create_dir(&backup_dir)?;
                let backup = backup_dir.join(dest.file_name().unwrap_or_default());
                // A hard link leaves `dest` in place, so the rename below replaces the file
                // atomically. Directories and filesystems without hard links need two steps.
                if !meta.is_file() || fs::hard_link(dest, &backup).is_err() {
                    fs::rename(dest, &backup)?;
                }
                Some(backup)
            }
        };
        let swap = PayloadSwap {
            dest: dest.to_path_buf(),
            backup,
            _staging: staging,
        };
        if let Err(e) = fs::rename(payload, dest) {
            swap.restore();
            return Err(e.into());
        }
        self.swap = Some(swap);
        Ok(())
    }

    pub(crate) fn commit(mut self) {
        self.snapshots.clear();
        self.swap = None;
    }
}

impl Drop for InstallTransaction {
    fn drop(&mut self) {
        for snapshot in self.snapshots.drain(..).rev() {
            if let Err(e) = snapshot.restore() {
                warn!("Could not restore {}: {e}", snapshot.path.display());
            }
        }
        if let Some(swap) = self.swap.take() {
            swap.restore();
        }
    }
}

impl FileSnapshot {
    fn restore(&self) -> io::Result<()> {
        remove_any(&self.path)?;
        match &self.previous {
            PreviousFile::Absent => Ok(()),
            PreviousFile::Symlink(target) => symlink(target, &self.path),
            PreviousFile::Regular { content, mode } => {
                fs::write(&self.path, content)?;
                fs::set_permissions(&self.path, fs::Permissions::from_mode(*mode))
            }
        }
    }
}

impl PayloadSwap {
    fn restore(&self) {
        let result = remove_any(&self.dest).and_then(|()| match &self.backup {
            Some(backup) => fs::rename(backup, &self.dest),
            None => Ok(()),
        });
        if let Err(e) = result {
            warn!("Could not restore {}: {e}", self.dest.display());
        }
    }
}

pub(crate) fn is_staging_name(name: &OsStr) -> bool {
    name.as_encoded_bytes()
        .starts_with(STAGING_PREFIX.as_bytes())
}

/// Deletes the staging directories of installs that were killed before they could clean up.
///
/// Every install creates them while it holds the lock, so none of them is in use once `lock` is
/// ours. Directories chosen by the user are not searched.
pub(crate) fn remove_abandoned_staging(paths: &AppPaths, lock: &OperationLock) {
    if !lock.is_exclusive() {
        return;
    }
    for root in [&paths.user_apps_dir, &paths.library_dir] {
        cleanup_abandoned_staging_in(root);
    }
}

/// Restores any interrupted backup inside `.tmp*` staging directories under `root` and deletes
/// the abandoned staging directories.
pub(crate) fn cleanup_abandoned_staging_in(root: &Path) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        if !is_staging_name(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        match restore_backup(&path, root).and_then(|()| remove_any(&path)) {
            Ok(()) => info!(
                "Removed the remains of an interrupted install: {}",
                path.display()
            ),
            Err(e) => warn!("Could not remove {}: {e}", path.display()),
        }
    }
}

/// Puts the old version back if the install was killed right between moving it away and moving
/// the new one in. Otherwise its only copy would be deleted.
fn restore_backup(staging: &Path, root: &Path) -> io::Result<()> {
    for backup in fs::read_dir(staging.join(BACKUP_DIR))
        .into_iter()
        .flatten()
        .flatten()
    {
        let dest = root.join(backup.file_name());
        if dest.symlink_metadata().is_err() {
            fs::rename(backup.path(), &dest)?;
            info!("Restored {} after an interrupted upgrade", dest.display());
        }
    }
    Ok(())
}

/// Deletes a file, symlink or directory tree. A missing path is not an error.
pub(crate) fn remove_any(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Err(_) => Ok(()),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    fn staged(dir: &Path, content: &str) -> (TempDir, PathBuf) {
        let staging = TempDir::new_in(dir).unwrap_or_else(|e| panic!("staging: {e}"));
        let payload = staging.path().join("payload");
        assert!(fs::write(&payload, content).is_ok());
        (staging, payload)
    }

    #[test]
    fn drop_restores_and_commit_keeps() {
        let tmp = TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let app = tmp.path().join("app");
        let link = tmp.path().join("link");
        let fresh = tmp.path().join("fresh");
        assert!(fs::write(&app, "old").is_ok());
        assert!(symlink("elsewhere", &link).is_ok());

        for commit in [false, true] {
            let mut txn = InstallTransaction::default();
            let (staging, payload) = staged(tmp.path(), "new");
            assert!(txn.protect(&link).is_ok());
            assert!(txn.protect(&fresh).is_ok());
            assert!(txn.swap_payload(staging, &payload, &app).is_ok());
            assert!(fs::remove_file(&link).is_ok());
            assert!(fs::write(&link, "wrapper").is_ok());
            assert!(fs::write(&fresh, "x").is_ok());
            assert_eq!(read(&app), "new");

            if commit {
                txn.commit();
                assert_eq!(read(&app), "new");
                assert_eq!(read(&link), "wrapper");
                assert!(fresh.exists());
            } else {
                drop(txn);
                assert_eq!(read(&app), "old");
                assert_eq!(fs::read_link(&link).ok(), Some("elsewhere".into()));
                assert!(!fresh.exists());
            }
        }
        // Only app, link and fresh remain: no staging directories leak.
        assert_eq!(fs::read_dir(tmp.path()).map(Iterator::count).ok(), Some(3));
    }
}

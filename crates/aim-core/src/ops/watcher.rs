use crate::error::{AimError, Result};
use crate::paths::is_appimage_filename;
use notify::event::{AccessKind, AccessMode, ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// Active filesystem watcher handle; stops watching when dropped.
#[derive(Debug)]
pub struct FolderWatcher {
    _watcher: RecommendedWatcher,
}

/// Watches `watch_dir` (non-recursively) for `.AppImage` files that are completely written or
/// moved into place.
pub fn start_folder_watcher(
    watch_dir: &Path,
) -> Result<(FolderWatcher, mpsc::UnboundedReceiver<PathBuf>)> {
    std::fs::create_dir_all(watch_dir)?;
    let (tx, rx) = mpsc::unbounded_channel();

    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
        Ok(event) => {
            // `Create` fires while a download is still being written. Within one directory a
            // rename also produces a `Both` event, which would report the file twice.
            if matches!(
                event.kind,
                EventKind::Access(AccessKind::Close(AccessMode::Write))
                    | EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Any))
            ) {
                for path in event.paths {
                    // Browsers reserve the final name with an empty file.
                    let has_content = path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0);
                    if is_appimage_filename(&path) && has_content {
                        debug!("Watcher detected AppImage: {}", path.display());
                        let _ = tx.send(path);
                    }
                }
            }
        }
        Err(e) => warn!("Watch folder error: {e}"),
    })
    .map_err(|e| AimError::Operation(format!("failed to initialize folder watcher: {e}")))?;

    watcher
        .watch(watch_dir, RecursiveMode::NonRecursive)
        .map_err(|e| {
            AimError::Operation(format!("failed to watch {}: {e}", watch_dir.display()))
        })?;

    Ok((FolderWatcher { _watcher: watcher }, rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;
    use std::time::Duration;

    #[tokio::test]
    async fn reports_files_only_when_they_are_complete() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let (_watcher, mut rx) =
            start_folder_watcher(tmp.path()).unwrap_or_else(|e| panic!("watcher: {e}"));
        let quiet = Duration::from_millis(200);
        let soon = Duration::from_secs(5);

        let slow = tmp.path().join("slow.AppImage");
        let mut file = File::create(&slow).unwrap_or_else(|e| panic!("create: {e}"));
        assert!(file.write_all(b"half").is_ok());
        assert!(tokio::time::timeout(quiet, rx.recv()).await.is_err());
        drop(file);
        assert_eq!(
            tokio::time::timeout(soon, rx.recv()).await.ok(),
            Some(Some(slow))
        );

        let partial = tmp.path().join("moved.AppImage.part");
        let moved = tmp.path().join("moved.AppImage");
        assert!(fs::write(&partial, "x").is_ok());
        assert!(fs::rename(&partial, &moved).is_ok());
        assert_eq!(
            tokio::time::timeout(soon, rx.recv()).await.ok(),
            Some(Some(moved))
        );
        assert!(tokio::time::timeout(quiet, rx.recv()).await.is_err());
    }
}

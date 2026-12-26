use crate::error::Result;
use crate::paths::AppPaths;
use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind};
use std::sync::OnceLock;
use tracing::{info, warn};

const WAIT_NOTICE: &str = "Waiting for another AppImage Manager operation to finish…";

static WAIT_HANDLER: OnceLock<fn(&str)> = OnceLock::new();

/// Sets what happens when an operation has to wait for another one, which is only logged
/// otherwise. `handler` receives one line of text. Only the first call has an effect.
pub fn set_wait_handler(handler: fn(&str)) {
    let _ = WAIT_HANDLER.set(handler);
}

/// Serializes everything that changes managed files, across threads and processes.
///
/// Installing touches several files and the database, which no single transaction can cover. The
/// lock is advisory and tied to an open file, so the kernel releases it even after a crash.
///
/// It is not reentrant: acquiring it twice on one call path would wait forever.
#[derive(Debug)]
pub(crate) struct OperationLock {
    file: File,
    exclusive: bool,
}

impl OperationLock {
    /// Waits until no other operation is running.
    pub(crate) fn acquire(paths: &AppPaths) -> Result<Self> {
        let file = open_lock_file(paths)?;
        let mut result = match file.try_lock() {
            Ok(()) => Ok(()),
            Err(TryLockError::Error(e)) => Err(e),
            Err(TryLockError::WouldBlock) => {
                if let Some(handler) = WAIT_HANDLER.get() {
                    handler(WAIT_NOTICE);
                } else {
                    info!("{WAIT_NOTICE}");
                }
                file.lock()
            }
        };
        while matches!(&result, Err(e) if e.kind() == ErrorKind::Interrupted) {
            result = file.lock();
        }
        let exclusive = match result {
            Ok(()) => true,
            // Some network filesystems cannot lock. Working unprotected beats not working.
            Err(e) if e.kind() == ErrorKind::Unsupported => {
                warn!("Continuing without a lock: {e}");
                false
            }
            Err(e) => return Err(e.into()),
        };
        Ok(Self { file, exclusive })
    }

    /// Takes the lock only if that is possible right now.
    pub(crate) fn try_acquire(paths: &AppPaths) -> Option<Self> {
        let file = open_lock_file(paths).ok()?;
        file.try_lock().ok()?;
        Some(Self {
            file,
            exclusive: true,
        })
    }

    /// `false` on filesystems without locks, where another operation may be running after all.
    pub(crate) const fn is_exclusive(&self) -> bool {
        self.exclusive
    }
}

impl Drop for OperationLock {
    /// Closing the file is not enough: a process that another thread is just starting holds a
    /// copy of it until it runs its own program, and would keep the lock until then.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn open_lock_file(paths: &AppPaths) -> io::Result<File> {
    fs::create_dir_all(&paths.data_dir)?;
    File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(paths.data_dir.join(".aim.lock"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn only_one_holder_at_a_time() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let root = tmp.path();
        let paths = AppPaths::from_roots(root.into(), root, root, root);
        let busy = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let lock = OperationLock::acquire(&paths);
                    assert!(lock.is_ok(), "{lock:?}");
                    assert!(!busy.swap(true, Ordering::SeqCst), "two holders");
                    std::thread::sleep(Duration::from_millis(5));
                    busy.store(false, Ordering::SeqCst);
                });
            }
        });

        let held = OperationLock::try_acquire(&paths);
        assert!(held.is_some_and(|lock| {
            lock.is_exclusive() && OperationLock::try_acquire(&paths).is_none()
        }));
        assert!(OperationLock::try_acquire(&paths).is_some());
    }
}

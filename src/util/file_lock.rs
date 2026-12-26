//! Exclusion between Bonsai processes through a lock the OS keeps on a file.
//! It ends with its owner, even after a crash.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result};

/// Holds a file's lock until dropped.
#[derive(Debug)]
pub(crate) struct FileLock {
    file: File,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // A forked child can temporarily retain a duplicate descriptor even
        // when the file is close-on-exec. Unlock the shared file description
        // before closing so the next owner can take it immediately.
        if let Err(error) = self.file.unlock() {
            tracing::warn!(%error, "failed to unlock a lock file");
        }
    }
}

impl FileLock {
    /// Take the lock at `path`, or return `None` while another owner has it.
    /// The folder must exist; the file is created when it is missing.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be opened or locked.
    pub(crate) fn try_acquire(path: &Path) -> Result<Option<Self>> {
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        loop {
            let file = options
                .open(path)
                .with_context(|| format!("Failed to open lock file {}", path.display()))?;
            match file.try_lock() {
                Ok(()) if lock_matches_path(&file, path)? => return Ok(Some(Self { file })),
                // A cleanup may have unlinked the inode between open and lock.
                // Retry using the live name instead of owning a private inode.
                Ok(()) => continue,
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) => {
                    return Err(error)
                        .with_context(|| format!("Failed to lock {}", path.display()));
                }
            }
        }
    }

    /// Whether some owner has the lock at `path`. Never creates the file.
    pub(crate) fn is_held(path: &Path) -> bool {
        let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else {
            return false;
        };
        match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Error(_)) => false,
        }
    }

    /// Remove the lock file while still holding the lock, then let go of it.
    pub(crate) fn remove(self, path: &Path) {
        if let Err(error) = std::fs::remove_file(path)
            && error.kind() != ErrorKind::NotFound
        {
            tracing::warn!(%error, path = %path.display(), "failed to remove a lock file");
        }
    }
}

/// Whether `path` still names the file that was locked.
pub(crate) fn lock_matches_path(file: &File, path: &Path) -> std::io::Result<bool> {
    let opened = same_file::Handle::from_file(file.try_clone()?)?;
    match same_file::Handle::from_path(path) {
        Ok(on_disk) => Ok(opened == on_disk),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_owner_at_a_time_until_it_lets_go() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.lock");
        assert!(!FileLock::is_held(&path));
        assert!(!path.exists());
        let owner = FileLock::try_acquire(&path).unwrap().unwrap();
        assert!(FileLock::is_held(&path));
        assert!(FileLock::try_acquire(&path).unwrap().is_none());
        owner.remove(&path);
        assert!(!path.exists() && !FileLock::is_held(&path));
        assert!(FileLock::try_acquire(&path).unwrap().is_some());
    }

    #[test]
    fn a_released_lock_is_free_even_if_its_descriptor_was_duplicated() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.lock");
        let owner = FileLock::try_acquire(&path).unwrap().unwrap();
        let duplicate = owner.file.try_clone().unwrap();
        drop(owner);
        assert!(FileLock::try_acquire(&path).unwrap().is_some());
        drop(duplicate);
    }
}

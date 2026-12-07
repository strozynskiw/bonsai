//! Non-expiring exclusion for a server-owned session. Every resume path probes
//! the same OS lock; stale heartbeat is never permission to steal a live owner.
use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result};

use super::{SessionId, Storage};

#[derive(Debug)]
pub(crate) struct SessionOwnerGuard {
    _file: File,
    pub(super) session_id: SessionId,
}

impl Drop for SessionOwnerGuard {
    fn drop(&mut self) {
        // A forked child can temporarily retain a duplicate descriptor even
        // when the file is close-on-exec. Unlock the shared file description
        // before closing so a drained session is immediately reclaimable.
        if let Err(error) = self._file.unlock() {
            tracing::warn!(%error, "failed to unlock session owner guard");
        }
    }
}

impl Storage {
    pub(crate) fn try_session_owner(
        &self,
        session_id: SessionId,
    ) -> Result<Option<SessionOwnerGuard>> {
        let database = self.paths.db_path().canonicalize()?;
        let path =
            super::sidecar_path(&database, &format!(".session-{}.lock", session_id.as_i64()));
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        loop {
            let file = options
                .open(&path)
                .context("Failed to open session owner lock")?;
            match file.try_lock() {
                Ok(()) if lock_matches_path(&file, &path)? => {
                    return Ok(Some(SessionOwnerGuard {
                        _file: file,
                        session_id,
                    }));
                }
                // A cleanup may have unlinked the inode between open and lock.
                // Retry using the live name instead of owning a private inode.
                Ok(()) => continue,
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) => {
                    return Err(error).context("Failed to lock session owner");
                }
            }
        }
    }
}

fn lock_matches_path(file: &File, path: &Path) -> std::io::Result<bool> {
    let opened = same_file::Handle::from_file(file.try_clone()?)?;
    match same_file::Handle::from_path(path) {
        Ok(on_disk) => Ok(opened == on_disk),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Remove owner locks whose paths still name an unlocked file. A kernel lock
/// ends with its owner even after an unclean exit or PID reuse.
pub(super) fn remove_stale_session_owner_locks(database: &Path) -> Result<u64> {
    let database = database.canonicalize()?;
    let Some((parent, name)) = database.parent().zip(database.file_name()) else {
        return Ok(0);
    };
    let prefix = format!("{}.session-", name.to_string_lossy());
    let mut removed = 0;
    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        if !entry.file_type()?.is_file()
            || !entry
                .file_name()
                .to_str()
                .and_then(|name| {
                    name.strip_prefix(&prefix)?
                        .strip_suffix(".lock")?
                        .parse::<i64>()
                        .ok()
                })
                .is_some_and(|id| id > 0)
        {
            continue;
        }
        let path = entry.path();
        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("Open session owner lock {path:?}"));
            }
        };
        match file.try_lock() {
            Ok(()) if lock_matches_path(&file, &path)? => {
                std::fs::remove_file(&path)
                    .with_context(|| format!("Remove stale session owner lock {path:?}"))?;
                removed += 1;
            }
            Ok(()) | Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => {
                return Err(error).context("Inspect session owner lock");
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn stale_lock_cleanup_preserves_live_owners_and_allows_reacquisition() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session = fixture.start_session().await;
        let storage = &fixture.storage;
        let owner = storage.try_session_owner(session).unwrap().unwrap();
        assert_eq!(
            super::remove_stale_session_owner_locks(storage.db_path()).unwrap(),
            0
        );
        drop(owner);
        assert_eq!(
            super::remove_stale_session_owner_locks(storage.db_path()).unwrap(),
            1
        );
        assert!(storage.try_session_owner(session).unwrap().is_some());
    }

    #[tokio::test]
    async fn released_owner_unlocks_even_if_descriptor_was_duplicated() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let guard = fixture
            .storage
            .try_session_owner(session_id)
            .unwrap()
            .unwrap();
        let duplicate = guard._file.try_clone().unwrap();
        assert!(
            fixture
                .storage
                .try_session_owner(session_id)
                .unwrap()
                .is_none()
        );
        drop(guard);
        let next = fixture.storage.try_session_owner(session_id).unwrap();
        assert!(
            next.is_some(),
            "released owner must not be held by a duplicate descriptor"
        );
        drop(next);
        drop(duplicate);
    }
}

//! Non-expiring exclusion for a server-owned session. Every resume path probes
//! the same OS lock; stale heartbeat is never permission to steal a live owner.
use std::fs::{OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result};

use super::{SessionId, Storage};
use crate::util::file_lock::{FileLock, lock_matches_path};

#[derive(Debug)]
pub(crate) struct SessionOwnerGuard {
    _lock: FileLock,
    pub(super) session_id: SessionId,
}

impl Storage {
    pub(crate) fn try_session_owner(
        &self,
        session_id: SessionId,
    ) -> Result<Option<SessionOwnerGuard>> {
        let database = self.paths.db_path().canonicalize()?;
        let path =
            super::sidecar_path(&database, &format!(".session-{}.lock", session_id.as_i64()));
        let lock = FileLock::try_acquire(&path).context("Failed to lock session owner")?;
        Ok(lock.map(|lock| SessionOwnerGuard {
            _lock: lock,
            session_id,
        }))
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
}

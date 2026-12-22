//! Exclusive private copies and the rows that make them downloadable.
use super::Storage;
use anyhow::{Result, ensure};
use nix::{
    fcntl::{OFlag, open, openat},
    sys::stat::Mode,
};
use serde::Serialize;
use sqlx::Row;
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    sync::Arc,
};

const DIR: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_DIRECTORY)
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC);
const READ: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_NONBLOCK)
    .union(OFlag::O_CLOEXEC);
#[derive(Clone, Debug)]
pub(crate) struct ArtifactFiles {
    directory: Arc<File>,
}
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Artifact {
    pub id: String,
    pub size: u64,
    pub digest: String,
    pub name: String,
}
impl ArtifactFiles {
    pub fn new(home: &Path) -> Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let path = home.join("server-artifacts");
        match std::fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let directory = File::from(open(&path, DIR, Mode::empty())?);
        let meta = directory.metadata()?;
        ensure!(
            meta.uid() == nix::unistd::geteuid().as_raw() && meta.mode() & 0o077 == 0,
            "Artifact store must be private"
        );
        Ok(Self {
            directory: Arc::new(directory),
        })
    }

    pub(crate) fn validate_id(id: &str) -> Result<()> {
        ensure!(
            id.len() == 43
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "Invalid artifact ID"
        );
        Ok(())
    }

    pub(crate) fn open(&self, id: &str) -> Result<File> {
        Self::validate_id(id)?;
        Ok(File::from(openat(
            &*self.directory,
            id,
            READ,
            Mode::empty(),
        )?))
    }

    fn remove_one(&self, id: &str) -> Result<()> {
        Self::validate_id(id)?;
        match nix::unistd::unlinkat(
            &*self.directory,
            id,
            nix::unistd::UnlinkatFlags::NoRemoveDir,
        ) {
            Ok(()) | Err(nix::errno::Errno::ENOENT) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Remove files only after the transaction deleting their rows commits.
    pub(crate) fn remove(&self, ids: &[String]) -> Result<()> {
        for id in ids {
            self.remove_one(id)?;
        }
        Ok(())
    }

    fn stage(
        &self,
        record: &Artifact,
        mut source: impl Read,
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<PendingFile> {
        Self::validate_id(&record.id)?;
        let mut target = File::from(openat(
            &*self.directory,
            record.id.as_str(),
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::from_bits_truncate(0o400),
        )?);
        // Only a successful exclusive create transfers ownership to this guard.
        let guard = PendingFile {
            store: self.clone(),
            id: record.id.clone(),
            cleanup: true,
        };
        ensure!(
            io::copy(&mut source, &mut target)? == record.size,
            "Artifact size changed"
        );
        sync(&target)?;
        Ok(guard)
    }

    pub(crate) async fn publish(
        &self,
        storage: &Storage,
        workspace: &str,
        session: i64,
        record: Artifact,
        source: impl Read + Send + 'static,
    ) -> Result<Artifact> {
        let files = self.clone();
        let (guard, record) = tokio::task::spawn_blocking(move || {
            files
                .stage(&record, source, File::sync_all)
                .map(|pending| (pending, record))
        })
        .await??;
        let mut tx = storage.begin_write().await?;
        sqlx::query("INSERT INTO server_artifacts(id,workspace,session_id,size,digest,name) VALUES(?,?,?,?,?,?)")
            .bind(&record.id).bind(workspace).bind(session).bind(i64::try_from(record.size)?)
            .bind(&record.digest).bind(&record.name).execute(&mut *tx).await?;
        // A dropped request may stop waiting but must not interrupt reconciliation.
        tokio::spawn(guard.commit(storage.clone(), tx)).await??;
        Ok(record)
    }
}

struct PendingFile {
    store: ArtifactFiles,
    id: String,
    cleanup: bool,
}

impl PendingFile {
    async fn commit(
        mut self,
        storage: Storage,
        tx: sqlx::Transaction<'static, sqlx::Sqlite>,
    ) -> Result<()> {
        // Shutdown during COMMIT leaves its outcome unknown. Keep the bytes.
        self.cleanup = false;
        if let Err(error) = tx.commit().await {
            // BEGIN IMMEDIATE waits behind the original SQLite writer. A failed
            // lookup is still ambiguous, so only a confirmed absence permits unlink.
            self.cleanup = matches!(storage.artifact_exists(&self.id).await, Ok(false));
            return Err(error.into());
        }
        Ok(())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if self.cleanup
            && let Err(error) = self.store.remove_one(&self.id)
        {
            tracing::warn!(%error, "failed to remove unpublished artifact");
        }
    }
}

impl Storage {
    async fn artifact_exists(&self, id: &str) -> Result<bool> {
        let mut tx = self.begin_write().await?;
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM server_artifacts WHERE id=?)")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?,
        )
    }
    pub(crate) async fn api_artifacts(
        &self,
        workspace: &str,
        session: i64,
        id: Option<&str>,
    ) -> Result<Vec<Artifact>> {
        let rows=sqlx::query("SELECT id,size,digest,name FROM server_artifacts WHERE workspace=? AND session_id=? AND (? IS NULL OR id=?) ORDER BY id LIMIT 100")
            .bind(workspace).bind(session).bind(id).bind(id).fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|row| {
                Ok(Artifact {
                    id: row.try_get("id")?,
                    size: row.try_get::<i64, _>("size")? as u64,
                    digest: row.try_get("digest")?,
                    name: row.try_get("name")?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_utils::TestStorage;
    use std::os::unix::fs::MetadataExt;

    fn record() -> Artifact {
        Artifact {
            id: "x".repeat(43),
            name: "file.txt".into(),
            size: 3,
            digest: blake3::hash(b"abc").to_hex().to_string(),
        }
    }

    #[test]
    fn staging_owns_only_new_files_and_cleans_up_io_errors() -> Result<()> {
        let home = tempfile::tempdir()?;
        let files = ArtifactFiles::new(home.path())?;
        let record = record();
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("copy failed"))
            }
        }
        assert!(files.stage(&record, Broken, File::sync_all).is_err());
        assert!(files.open(&record.id).is_err());
        assert!(
            files
                .stage(&record, &b"abc"[..], |_| Err(io::Error::other(
                    "sync failed"
                )))
                .is_err()
        );
        assert!(files.open(&record.id).is_err());
        let pending = files.stage(&record, &b"abc"[..], File::sync_all)?;
        assert!(files.stage(&record, &b"xyz"[..], File::sync_all).is_err());
        let file = files.open(&record.id)?;
        assert_eq!(file.metadata()?.mode() & 0o777, 0o400);
        assert_eq!(io::read_to_string(file)?, "abc");
        drop(pending);
        assert!(files.open(&record.id).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn reconcile_failed_commit_and_keep_bytes_when_waiter_leaves() -> Result<()> {
        let fixture = TestStorage::new().await;
        let storage = &fixture.storage;
        let session = fixture.start_session().await.as_i64();
        let files = ArtifactFiles::new(storage.home_dir())?;
        let record = record();
        for session in [-1, session] {
            let pending = files.stage(&record, &b"abc"[..], File::sync_all)?;
            let mut tx = storage.begin_write().await?;
            sqlx::query("PRAGMA defer_foreign_keys=ON")
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO server_artifacts VALUES(?,'project',?,3,'hash','file')")
                .bind(&record.id)
                .bind(session)
                .execute(&mut *tx)
                .await?;
            let task = tokio::spawn(pending.commit(storage.clone(), tx));
            if session < 0 {
                assert!(task.await?.is_err());
                assert!(!storage.artifact_exists(&record.id).await?);
                assert!(files.open(&record.id).is_err());
            } else {
                drop(task);
                assert!(storage.artifact_exists(&record.id).await?);
                assert_eq!(io::read_to_string(files.open(&record.id)?)?, "abc");
            }
        }
        Ok(())
    }
}

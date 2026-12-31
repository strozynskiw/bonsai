//! Exclusive private copies and the rows that make them downloadable.
use super::Storage;
use anyhow::{Result, ensure};
use serde::Serialize;
use sqlx::Row;
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug)]
pub(crate) struct ArtifactFiles {
    directory: Arc<Directory>,
}
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Artifact {
    pub id: String,
    pub size: u64,
    pub digest: String,
    pub name: String,
}

/// The private directory, held open so its files are reached without looking
/// up the path again.
#[cfg(unix)]
#[derive(Debug)]
struct Directory(File);

#[cfg(unix)]
impl Directory {
    fn open(path: PathBuf) -> Result<Self> {
        use nix::{
            fcntl::{OFlag, open},
            sys::stat::Mode,
        };
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        match std::fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let directory = File::from(open(
            &path,
            OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::empty(),
        )?);
        let meta = directory.metadata()?;
        ensure!(
            meta.uid() == nix::unistd::geteuid().as_raw() && meta.mode() & 0o077 == 0,
            "Artifact store must be private"
        );
        Ok(Self(directory))
    }

    fn at(
        &self,
        name: &str,
        flags: nix::fcntl::OFlag,
        mode: nix::sys::stat::Mode,
    ) -> io::Result<File> {
        use nix::fcntl::OFlag;
        let flags = flags | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        Ok(File::from(nix::fcntl::openat(&self.0, name, flags, mode)?))
    }

    fn read(&self, name: &str) -> io::Result<File> {
        use nix::{fcntl::OFlag, sys::stat::Mode};
        self.at(name, OFlag::O_RDONLY | OFlag::O_NONBLOCK, Mode::empty())
    }

    fn create(&self, name: &str) -> io::Result<File> {
        use nix::{fcntl::OFlag, sys::stat::Mode};
        self.at(
            name,
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL,
            Mode::S_IRUSR,
        )
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        use nix::unistd::{UnlinkatFlags, unlinkat};
        Ok(unlinkat(&self.0, name, UnlinkatFlags::NoRemoveDir)?)
    }
}

/// The directory sits in the user's profile, whose access list keeps other
/// accounts out. The open handle keeps the name from being replaced.
#[cfg(windows)]
#[derive(Debug)]
struct Directory {
    path: PathBuf,
    _held: File,
}

#[cfg(windows)]
impl Directory {
    fn open(path: PathBuf) -> Result<Self> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        match std::fs::create_dir(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let held = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&path)?;
        let meta = held.metadata()?;
        ensure!(
            meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Artifact store must be a real directory"
        );
        Ok(Self { path, _held: held })
    }

    /// Nobody can change the file while the returned handle is open.
    fn read(&self, name: &str) -> io::Result<File> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
            FILE_SHARE_READ,
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(self.path.join(name))?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("Artifact is a link"));
        }
        Ok(file)
    }

    fn create(&self, name: &str) -> io::Result<File> {
        File::create_new(self.path.join(name))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        std::fs::remove_file(self.path.join(name))
    }
}

impl ArtifactFiles {
    pub fn new(home: &Path) -> Result<Self> {
        Ok(Self {
            directory: Arc::new(Directory::open(home.join("server-artifacts"))?),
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
        Ok(self.directory.read(id)?)
    }

    fn remove_one(&self, id: &str) -> Result<()> {
        Self::validate_id(id)?;
        match self.directory.remove(id) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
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
        let mut target = self.directory.create(&record.id)?;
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(file.metadata()?.mode() & 0o777, 0o400);
        }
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

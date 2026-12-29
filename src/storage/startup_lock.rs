use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};

/// Serializes startup snapshots and migrations across processes. The file must
/// remain so waiters share one inode.
#[derive(Debug)]
pub(super) struct StartupLock {
    _file: File,
}

impl Drop for StartupLock {
    fn drop(&mut self) {
        if let Err(error) = self._file.unlock() {
            tracing::warn!(%error, "failed to unlock SQLite startup guard");
        }
    }
}

impl StartupLock {
    pub(super) async fn acquire(database: &Path) -> Result<Self> {
        Self::acquire_with_timeout(database, Duration::from_secs(30)).await
    }

    async fn acquire_with_timeout(database: &Path, timeout: Duration) -> Result<Self> {
        let path = lock_path(database)?;
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&path)
            .with_context(|| format!("Failed to open SQLite startup lock {path:?}"))?;
        #[cfg(unix)]
        super::set_unix_mode(&path, 0o600)?;

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(TryLockError::Error(error)) => {
                    return Err(error).with_context(|| {
                        format!("Failed to acquire SQLite startup lock {path:?}")
                    });
                }
                Err(TryLockError::WouldBlock) => {
                    if tokio::time::Instant::now() >= deadline {
                        anyhow::bail!("Timed out waiting for SQLite startup lock {path:?}");
                    }
                    tokio::time::sleep_until(
                        deadline.min(tokio::time::Instant::now() + Duration::from_millis(25)),
                    )
                    .await;
                }
            }
        }
    }
}

fn lock_path(database: &Path) -> Result<PathBuf> {
    let canonical = match std::fs::canonicalize(database) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = database
                .parent()
                .filter(|path| !path.as_os_str().is_empty());
            let parent = parent.unwrap_or_else(|| Path::new("."));
            let name = database
                .file_name()
                .context("SQLite database has no filename")?;
            std::fs::canonicalize(parent)
                .with_context(|| format!("Failed to resolve SQLite directory {parent:?}"))?
                .join(name)
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to resolve SQLite path {database:?}"));
        }
    };
    Ok(super::sidecar_path(&canonical, ".startup.lock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn startup_lock_releases_with_duplicate_descriptor_open() {
        let home = tempfile::tempdir().unwrap();
        let database = home.path().join("state.db");
        let guard = StartupLock::acquire(&database).await.unwrap();
        let duplicate = guard._file.try_clone().unwrap();
        assert!(
            StartupLock::acquire_with_timeout(&database, Duration::from_millis(50))
                .await
                .is_err()
        );
        drop(guard);
        let next = StartupLock::acquire_with_timeout(&database, Duration::from_secs(1))
            .await
            .unwrap();
        drop(next);
        drop(duplicate);
    }

    #[tokio::test]
    async fn startup_lock_serializes_aliases_and_releases_on_drop() {
        let home = tempfile::tempdir().unwrap();
        let database = home.path().join("state.db");
        let guard = StartupLock::acquire(&database).await.unwrap();
        let alias = home.path().join(".").join("state.db");
        let error = StartupLock::acquire_with_timeout(&alias, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Timed out waiting"));
        let independent = StartupLock::acquire(&home.path().join("other.db"))
            .await
            .unwrap();
        drop(independent);
        drop(guard);
        let _reopened = StartupLock::acquire(&alias).await.unwrap();
        assert!(lock_path(&database).unwrap().exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(lock_path(&database).unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[tokio::test]
    async fn cancelled_startup_waiter_does_not_keep_lock() {
        let home = tempfile::tempdir().unwrap();
        let database = home.path().join("state.db");
        let guard = StartupLock::acquire(&database).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), StartupLock::acquire(&database))
                .await
                .is_err()
        );
        drop(guard);
        let _reopened = StartupLock::acquire(&database).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn startup_lock_resolves_existing_symlinks() {
        let home = tempfile::tempdir().unwrap();
        let database = home.path().join("state.db");
        std::fs::write(&database, []).unwrap();
        let alias = home.path().join("alias.db");
        std::os::unix::fs::symlink(&database, &alias).unwrap();
        let _guard = StartupLock::acquire(&database).await.unwrap();
        assert!(
            StartupLock::acquire_with_timeout(&alias, Duration::from_millis(50))
                .await
                .is_err()
        );
    }

    const LOCKED: &[u8] = b"locked\n";

    #[tokio::test]
    #[ignore = "child process used by startup_lock_excludes_other_processes"]
    async fn startup_lock_child() {
        use std::io::{Read, Write};

        let database = std::env::var_os("BONSAI_TEST_STARTUP_LOCK_DB").unwrap();
        let _guard = StartupLock::acquire(Path::new(&database)).await.unwrap();
        std::io::stderr().write_all(LOCKED).unwrap();
        // Keep the lock until killed. If the parent dies first, EOF releases us.
        assert_eq!(std::io::stdin().read(&mut [0]).unwrap(), 0);
    }

    #[tokio::test]
    async fn startup_lock_excludes_other_processes() {
        use std::process::Stdio;

        use tokio::io::AsyncReadExt;

        let home = tempfile::tempdir().unwrap();
        let database = home.path().join("state.db");
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::startup_lock::tests::startup_lock_child",
                "--ignored",
            ])
            .env("BONSAI_TEST_STARTUP_LOCK_DB", &database)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();

        // Child::wait closes stdin. Keep it open through the forced exit so
        // only the OS can release the lock, even if the parent is descheduled.
        let _keep_alive = child.stdin.take().unwrap();
        let mut signal = [0; LOCKED.len()];
        let ready = tokio::time::timeout(
            Duration::from_secs(30),
            child.stderr.take().unwrap().read_exact(&mut signal),
        )
        .await;
        if !matches!(ready, Ok(Ok(_))) || signal.as_slice() != LOCKED {
            let _ = child.kill().await;
            panic!("startup lock child did not signal ownership: {ready:?}, {signal:?}");
        }

        let blocked = StartupLock::acquire_with_timeout(&database, Duration::from_millis(50)).await;
        assert!(
            child.try_wait().unwrap().is_none(),
            "lock child exited early"
        );
        child.start_kill().unwrap();
        assert!(!child.wait().await.unwrap().success());
        assert!(
            blocked
                .unwrap_err()
                .to_string()
                .contains("Timed out waiting")
        );
        let _reopened = StartupLock::acquire(&database).await.unwrap();
    }
}

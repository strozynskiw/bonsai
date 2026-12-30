use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};

use super::{BonsaiPaths, UPGRADE_BACKUP_DIR, session_owner, startup_lock};

const MIGRATION_BACKUPS_TO_KEEP: usize = 2;
const GC_MINIMUM_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Counts of Bonsai-generated files removed by explicit maintenance.
#[derive(Debug, serde::Serialize)]
pub(crate) struct GarbageCollection {
    pub(crate) session_locks: u64,
    pub(crate) migration_backups: u64,
    pub(crate) invalid_session_backups: u64,
    pub(crate) tool_outputs: u64,
    pub(crate) empty_legacy_database: bool,
}

pub(crate) async fn collect_garbage(project_root: &Path) -> Result<GarbageCollection> {
    let paths = BonsaiPaths::discover()?;
    fs::create_dir_all(paths.home_dir()).context("Create Bonsai maintenance directory")?;
    let _startup = startup_lock::StartupLock::acquire(paths.db_path()).await?;
    let migration_backups = prune_migration_backups(&paths, None).await?;
    let session_locks = if paths.db_path().is_file() {
        session_owner::remove_stale_session_owner_locks(paths.db_path())?
    } else {
        0
    };
    let invalid_session_backups = prune_aged_files(paths.home_dir(), |name| {
        name.strip_prefix("sessions.toml.invalid-")
            .and_then(|tail| tail.strip_suffix(".bak"))
            .is_some_and(|stamp| {
                !stamp.is_empty() && stamp.bytes().all(|byte| byte.is_ascii_digit())
            })
    })?;
    let output_directory = project_root.canonicalize()?.join(".bonsai/tool-output");
    let tool_outputs = if output_directory
        .canonicalize()
        .as_ref()
        .is_ok_and(|actual| *actual == output_directory)
    {
        prune_aged_files(&output_directory, is_bash_spool)?
    } else {
        0
    };
    let legacy = paths.home_dir().join("data.db");
    let empty_legacy_database = legacy
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == 0 && is_old(&metadata))
        && !super::sidecar_path(&legacy, "-wal").exists()
        && !super::sidecar_path(&legacy, "-shm").exists();
    if empty_legacy_database {
        fs::remove_file(&legacy).with_context(|| format!("Remove retired file {legacy:?}"))?;
    }

    Ok(GarbageCollection {
        session_locks,
        migration_backups,
        invalid_session_backups,
        tool_outputs,
        empty_legacy_database,
    })
}

fn is_bash_spool(name: &str) -> bool {
    let Some(stamp) = name
        .strip_prefix("bash_")
        .and_then(|name| name.strip_suffix(".txt"))
    else {
        return false;
    };
    let fields = stamp.split('_').collect::<Vec<_>>();
    (1..=3).contains(&fields.len())
        && fields
            .iter()
            .all(|field| !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit()))
}

pub(super) fn backup_summary(directory: &Path) -> Result<String> {
    let backups = generated_files(directory, is_migration_backup)?;
    let bytes = backups.iter().try_fold(0_u64, |sum, path| {
        path.symlink_metadata()
            .map(|meta| sum.saturating_add(meta.len()))
    })?;
    let count = backups.len();
    let plural = if count == 1 { "" } else { "s" };
    let mut summary = format!(
        "{count} upgrade backup{plural} ({}).",
        super::backup_size(bytes)
    );
    if count > MIGRATION_BACKUPS_TO_KEEP {
        summary.push_str(" Run `bonsai doctor --gc` to clean up older backups.");
    }
    Ok(summary)
}

async fn usable_backup(path: &Path) -> Result<bool> {
    if path.symlink_metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut db = super::inspect_database(path).await?;
    let populated: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table')")
            .fetch_one(&mut db)
            .await?;
    Ok(populated
        && sqlx::query_scalar::<_, String>("PRAGMA quick_check(1)")
            .fetch_one(&mut db)
            .await?
            == "ok")
}

/// Caller holds the startup lock. Explicit maintenance never starts an
/// upgrade or creates a replacement for a missing database.
pub(super) async fn prune_migration_backups(
    paths: &BonsaiPaths,
    created: Option<&Path>,
) -> Result<u64> {
    let directory = paths.home_dir().join(UPGRADE_BACKUP_DIR);
    let files = generated_files(&directory, is_migration_backup)?;
    let remove = files.len().saturating_sub(MIGRATION_BACKUPS_TO_KEEP);
    if remove == 0 {
        return Ok(0);
    }
    if created.is_none() {
        anyhow::ensure!(
            paths.db_path().is_file()
                && super::pending_upgrade(paths, &super::MIGRATOR)
                    .await?
                    .is_none(),
            "Open the session database and finish upgrading before cleaning up its backups."
        );
        let mut db = super::inspect_database(paths.db_path()).await?;
        let applied = sqlx::query_as::<_, (i64, Vec<u8>, bool)>(
            "SELECT version, checksum, success FROM _sqlx_migrations ORDER BY version",
        )
        .fetch_all(&mut db)
        .await?;
        let expected = super::MIGRATOR
            .iter()
            .filter(|m| m.migration_type.is_up_migration());
        anyhow::ensure!(
            expected
                .map(|m| (m.version, m.checksum.as_ref(), true))
                .eq(applied.iter().map(|(v, sum, ok)| (*v, sum.as_slice(), *ok)))
                && sqlx::query_scalar::<_, String>("PRAGMA quick_check(1)")
                    .fetch_one(&mut db)
                    .await?
                    == "ok",
            "The database did not pass its upgrade checks. Run `bonsai doctor` before cleanup."
        );
    }
    let mut backups = files
        .into_iter()
        .map(|path| Ok((path.symlink_metadata()?.modified()?, path)))
        .collect::<std::io::Result<Vec<_>>>()?;
    backups.sort_unstable();
    let (older, recent) = backups.split_at(remove);
    if created.is_some_and(|path| older.iter().any(|(_, file)| file == path)) {
        return Ok(0);
    }
    // A failed copy can leave a zero-length or damaged file with a recent
    // timestamp. Preserve all earlier copies if neither survivor is usable.
    let mut verified = false;
    for (_, path) in recent.iter().rev() {
        if usable_backup(path).await.unwrap_or(false) {
            verified = true;
            break;
        }
    }
    if !verified {
        return Ok(0);
    }
    for (_, path) in older {
        fs::remove_file(path)
            .with_context(|| format!("Remove outdated migration backup {path:?}"))?;
    }
    Ok(remove as u64)
}

pub(super) fn has_upgrade_backup(home: &Path, version: i64) -> bool {
    let target = format!("-before-v{version}-");
    generated_files(&home.join(UPGRADE_BACKUP_DIR), |name| {
        name.contains(&target) && is_migration_backup(name)
    })
    .is_ok_and(|files| !files.is_empty())
}

fn is_migration_backup(name: &str) -> bool {
    let Some((source, tail)) = name
        .strip_prefix("bonsai-")
        .and_then(|name| name.strip_suffix(".db"))
        .and_then(|name| name.split_once("-before-v"))
    else {
        return false;
    };
    let Some((target, rest)) = tail.split_once('-') else {
        return false;
    };
    let Some((millis, id)) = rest.split_once('-') else {
        return false;
    };
    (source == "unversioned"
        || source
            .strip_prefix('v')
            .is_some_and(|version| version.parse::<u64>().is_ok()))
        && target.parse::<u64>().is_ok()
        && millis.parse::<u64>().is_ok()
        && uuid::Uuid::parse_str(id).is_ok()
}

fn prune_aged_files(directory: &Path, generated: impl Fn(&str) -> bool) -> Result<u64> {
    let files = generated_files(directory, generated)?;
    let mut removed = 0;
    for path in files {
        if path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file() && is_old(&metadata))
        {
            fs::remove_file(&path)
                .with_context(|| format!("Remove old generated file {path:?}"))?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn is_old(metadata: &fs::Metadata) -> bool {
    metadata
        .modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age >= GC_MINIMUM_AGE)
}

fn generated_files(
    directory: &Path,
    generated: impl Fn(&str) -> bool,
) -> Result<Vec<std::path::PathBuf>> {
    match directory.symlink_metadata() {
        Ok(metadata) if !metadata.is_dir() => return Ok(Vec::new()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Inspect maintenance directory {directory:?}"));
        }
        Ok(_) => {}
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.file_name().to_str().is_some_and(&generated) {
            files.push(entry.path());
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migration_retention_protects_the_last_usable_snapshot() -> Result<()> {
        let home = tempfile::tempdir()?;
        let backups = home.path().join(UPGRADE_BACKUP_DIR);
        fs::create_dir(&backups)?;
        let path = |n| backups.join(format!("bonsai-v1-before-v2-{n}-{}.db", uuid::Uuid::nil()));
        let storage = super::super::Storage::open_at(home.path().join("bonsai.db")).await?;
        storage.close().await;
        fs::copy(storage.db_path(), path(1))?;
        fs::write(path(2), b"interrupted copy")?;
        fs::write(path(3), b"")?;
        for n in 1..=3 {
            fs::File::open(path(n))?
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(n))?;
        }
        assert_eq!(prune_migration_backups(&storage.paths, None).await?, 0);
        assert!(path(1).exists());
        Ok(())
    }

    #[tokio::test]
    async fn migration_retention_requires_a_current_database() -> Result<()> {
        let home = tempfile::tempdir()?;
        let storage = super::super::Storage::open_at(home.path().join("bonsai.db")).await?;
        let backups = storage.upgrade_backup_dir();
        fs::create_dir(&backups)?;
        sqlx::query("UPDATE _sqlx_migrations SET checksum = X'00'")
            .execute(&storage.pool)
            .await?;
        storage.close().await;
        for n in 1..=3 {
            let file = format!("bonsai-v1-before-v2-{n}-{}.db", uuid::Uuid::nil());
            fs::copy(storage.db_path(), backups.join(file))?;
        }
        assert!(prune_migration_backups(&storage.paths, None).await.is_err());
        fs::rename(storage.db_path(), home.path().join("saved.db"))?;
        assert!(prune_migration_backups(&storage.paths, None).await.is_err());
        assert!(!storage.db_path().exists());
        assert_eq!(fs::read_dir(backups)?.count(), 3);
        Ok(())
    }

    #[tokio::test]
    async fn migration_retention_keeps_the_two_newest_generated_backups() {
        let home = tempfile::tempdir().unwrap();
        let storage = super::super::Storage::open_at(home.path().join("bonsai.db"))
            .await
            .unwrap();
        storage.close().await;
        let backups = home.path().join(UPGRADE_BACKUP_DIR);
        fs::create_dir(&backups).unwrap();
        let backup = |n| {
            backups.join(format!(
                "bonsai-v1-before-v{n}-{n}-{}.db",
                uuid::Uuid::nil()
            ))
        };
        for n in 1..=4 {
            let path = backup(n);
            fs::copy(storage.db_path(), &path).unwrap();
            let file = fs::File::open(path).unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(n))
                .unwrap();
        }
        fs::write(backups.join("export.db"), "unrelated").unwrap();
        assert_eq!(
            prune_migration_backups(&storage.paths, None).await.unwrap(),
            2
        );
        assert!(!backup(1).exists());
        assert!(backup(3).exists());
        assert!(backup(4).exists());
        assert!(backups.join("export.db").exists());
    }
}

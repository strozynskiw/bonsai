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
    let session_locks = if paths.db_path().is_file() {
        session_owner::remove_stale_session_owner_locks(paths.db_path())?
    } else {
        0
    };
    let migration_backups = prune_migration_backups(paths.home_dir())?;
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

pub(super) fn prune_migration_backups(home: &Path) -> Result<u64> {
    let directory = home.join(UPGRADE_BACKUP_DIR);
    let mut backups = generated_files(&directory, is_migration_backup)?;
    backups.sort_unstable_by_key(|path| {
        (
            path.metadata().and_then(|meta| meta.modified()).ok(),
            path.clone(),
        )
    });
    let remove = backups.len().saturating_sub(MIGRATION_BACKUPS_TO_KEEP);
    for path in backups.into_iter().take(remove) {
        fs::remove_file(&path)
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

    #[test]
    fn migration_retention_keeps_the_two_newest_generated_backups() {
        let home = tempfile::tempdir().unwrap();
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
            let file = fs::File::create(path).unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(n))
                .unwrap();
        }
        fs::write(backups.join("export.db"), "unrelated").unwrap();
        assert_eq!(prune_migration_backups(home.path()).unwrap(), 2);
        assert!(!backup(1).exists());
        assert!(backup(3).exists());
        assert!(backup(4).exists());
        assert!(backups.join("export.db").exists());
    }
}

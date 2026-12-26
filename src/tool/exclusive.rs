//! Commands that must not run in two places at once, such as those that use
//! one device or one shared test database. The project names them in
//! `[worktree.exclusive]`, and an OS file lock keeps every Bonsai process of
//! the repository in line, whichever worktree it works in.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ::glob::Pattern;
use anyhow::{Context as _, Result};
use tokio::sync::OnceCell;

use crate::util::file_lock::FileLock;

const RETRY: Duration = Duration::from_millis(100);

/// The project's exclusive resources. Clones share one identity, so a
/// checkout waits for the same locks as the project it came from.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExclusiveResources(Option<Arc<Resources>>);

#[derive(Debug)]
struct Resources {
    /// Where the lock files go.
    folder: PathBuf,
    project_root: PathBuf,
    commands: Vec<(String, Vec<Pattern>)>,
    repository: OnceCell<PathBuf>,
}

impl ExclusiveResources {
    pub(crate) fn new(
        home_dir: &std::path::Path,
        project_root: PathBuf,
        config: &crate::config::WorktreeConfig,
    ) -> Self {
        if config.exclusive.is_empty() {
            return Self::default();
        }
        Self(Some(Arc::new(Resources {
            folder: home_dir.join("recovery").join("exclusive"),
            project_root,
            // Sorted by name. Everyone takes them in this order, so two
            // commands can never wait for each other.
            commands: config
                .exclusive
                .iter()
                .map(|(name, commands)| (name.clone(), commands.clone()))
                .collect(),
            repository: OnceCell::new(),
        })))
    }

    /// The resources a command uses, given each of its parts.
    pub(crate) fn needed_by<'a>(&'a self, parts: &[String]) -> Vec<&'a str> {
        let Some(resources) = &self.0 else {
            return Vec::new();
        };
        resources
            .commands
            .iter()
            .filter(|(_, patterns)| {
                patterns
                    .iter()
                    .any(|pattern| parts.iter().any(|part| pattern.matches(part.trim())))
            })
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Wait until this command is the only one using `names`, which must come
    /// from [`Self::needed_by`]. `busy` hears once about each one in use.
    ///
    /// # Errors
    ///
    /// Fails when a lock file cannot be used.
    pub(crate) async fn hold(&self, names: &[&str], busy: impl Fn(&str)) -> Result<Vec<FileLock>> {
        let Some(resources) = &self.0 else {
            return Ok(Vec::new());
        };
        let mut held = Vec::with_capacity(names.len());
        for name in names {
            let path = resources.lock_path(name).await?;
            let mut told = false;
            loop {
                if let Some(lock) = FileLock::try_acquire(&path)? {
                    held.push(lock);
                    break;
                }
                if !std::mem::replace(&mut told, true) {
                    busy(name);
                }
                tokio::time::sleep(RETRY).await;
            }
        }
        Ok(held)
    }
}

impl Resources {
    async fn lock_path(&self, name: &str) -> Result<PathBuf> {
        let repository = self
            .repository
            .get_or_init(|| async {
                // All worktrees of a repository share this folder.
                crate::util::git::common_dir(&self.project_root)
                    .await
                    .unwrap_or_else(|| self.project_root.clone())
            })
            .await;
        tokio::fs::create_dir_all(&self.folder)
            .await
            .with_context(|| format!("Failed to create {}", self.folder.display()))?;
        let mut hash = blake3::Hasher::new();
        hash.update(repository.as_os_str().as_encoded_bytes());
        hash.update(&[0]);
        hash.update(name.as_bytes());
        Ok(self
            .folder
            .join(format!("{}.lock", &hash.finalize().to_hex()[..32])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Mutex;

    fn resources(home: &Path, project: &Path) -> ExclusiveResources {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(folder.path().join(".bonsai")).unwrap();
        std::fs::write(
            folder.path().join(".bonsai/config.toml"),
            "[worktree.exclusive]\nphone = ['npm run e2e*']\ndb = ['*migrate*', 'npm run e2e']\n",
        )
        .unwrap();
        let config = crate::config::load(folder.path(), &folder.path().join("home"));
        ExclusiveResources::new(home, project.to_owned(), &config.worktree)
    }

    fn parts(command: &str) -> Vec<String> {
        vec![command.to_owned()]
    }

    #[test]
    fn a_command_needs_every_resource_that_names_it() {
        let home = tempfile::tempdir().unwrap();
        let resources = resources(home.path(), home.path());
        assert_eq!(resources.needed_by(&parts("npm run e2e")), ["db", "phone"]);
        assert_eq!(resources.needed_by(&parts("npm run e2e -- a/b")), ["phone"]);
        assert!(resources.needed_by(&parts("npm test")).is_empty());
        let compound = ["cd x && make migrate", "cd x", "make migrate"].map(str::to_owned);
        assert_eq!(resources.needed_by(&compound), ["db"]);
    }

    #[tokio::test]
    async fn only_one_holder_at_a_time_and_others_hear_what_they_wait_for() {
        let home = tempfile::tempdir().unwrap();
        // Two runtimes of one project, as in two processes.
        let one = resources(home.path(), home.path());
        let two = resources(home.path(), home.path());
        let held = one.hold(&["db", "phone"], |_| {}).await.unwrap();
        let busy = Mutex::new(Vec::new());
        let waiting = two.hold(&["phone"], |name| {
            busy.lock().unwrap().push(name.to_owned())
        });
        tokio::pin!(waiting);
        let early = tokio::time::timeout(RETRY * 3, &mut waiting).await;
        assert!(early.is_err());
        drop(held);
        assert_eq!(waiting.await.unwrap().len(), 1);
        assert_eq!(*busy.lock().unwrap(), ["phone"]);
    }
}

//! One worktree for each subagent that writes in a batch.
//!
//! The project's files are recorded once, when the batch starts. Every
//! worktree descends from that commit, so results can be compared and merged
//! by their real history. A checkout is an ordinary recovery point: its files
//! wait for `bonsai recovery merge`, `keep` or `discard`, also after a crash.

use std::collections::BTreeMap;

use super::*;
use crate::config::{WorktreeConfig, worktree::CheckoutPlace};
use crate::packages::{PackageBatch, PackageScope};
use crate::storage::{
    CheckoutCheck, CheckoutOutcome, CheckoutUsage, NewSubagentCheckout, SessionId, SetupState,
};
use crate::tool::write_scope::WriteScope;
use crate::util::file_lock::FileLock;

/// The project as it was when a batch started.
#[derive(Debug)]
pub(crate) struct BatchBaseline {
    storage: Storage,
    session: SessionId,
    batch: String,
    project_path: PathBuf,
    repository_path: PathBuf,
    /// The project's folder inside the repository.
    relative: PathBuf,
    source_index_tree: String,
    commit: String,
    config: WorktreeConfig,
    pub(crate) packages: PackageBatch,
}

/// Where the next task of a batch starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartingPoint {
    commit: String,
    /// The unapplied checkouts whose changes it holds.
    needs: Vec<RecoveryId>,
}

impl StartingPoint {
    pub(super) fn new(commit: String, needs: Vec<RecoveryId>) -> Self {
        Self { commit, needs }
    }

    pub(super) fn commit(&self) -> &str {
        &self.commit
    }
}

/// Who works in a new checkout.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CheckoutTask<'a> {
    pub id: &'a str,
    pub agent: &'a str,
    pub setup: SetupState,
    pub scope: Option<&'a PackageScope>,
}

/// A worktree in use. Dropping it only ends the lease: the files stay, and
/// `bonsai recovery` can pick them up.
#[derive(Debug)]
pub(crate) struct Checkout {
    storage: Storage,
    point: RecoveryPoint,
    lease: CheckoutLease,
    start: StartingPoint,
    /// Where the subagent's own changes begin: the start, plus what the setup
    /// commands changed.
    baseline: String,
    root: PathBuf,
    build: Option<PathBuf>,
    environment: BTreeMap<String, String>,
}

/// What a finished checkout holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SettledCheckout {
    /// `None` when nothing changed, so the worktree is gone.
    pub id: Option<RecoveryId>,
    /// The commit the subagent started from.
    pub baseline: String,
    /// Its changes, with paths inside the repository.
    pub changes: Vec<ChangedFile>,
    /// The project's files among them that the task was not allowed to change.
    pub outside: Vec<String>,
    /// New files among them where the task was not allowed to write. Checks
    /// and builds often leave some behind.
    pub left_behind: Vec<String>,
    /// What a task that builds on this one starts from.
    pub result: StartingPoint,
}

/// Shows other processes that a session or subagent still owns a checkout.
#[derive(Debug)]
pub(super) struct CheckoutLease {
    lock: Option<FileLock>,
    path: PathBuf,
}

impl CheckoutLease {
    fn path(home_dir: &Path, id: &RecoveryId) -> PathBuf {
        home_dir
            .join("recovery")
            .join("leases")
            .join(format!("{id}.lock"))
    }

    pub(super) fn take(home_dir: &Path, id: &RecoveryId) -> Result<Self> {
        let path = Self::path(home_dir, id);
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)
                .with_context(|| format!("Failed to create {}", folder.display()))?;
        }
        let lock = FileLock::try_acquire(&path)?
            .with_context(|| format!("Checkout {id} is already in use"))?;
        Ok(Self {
            lock: Some(lock),
            path,
        })
    }
}

impl Drop for CheckoutLease {
    fn drop(&mut self) {
        if let Some(lock) = self.lock.take() {
            lock.remove(&self.path);
        }
    }
}

/// Whether a session or subagent works in checkout `id` right now, in any process.
pub(super) fn checkout_in_use(home_dir: &Path, id: &RecoveryId) -> bool {
    FileLock::is_held(&CheckoutLease::path(home_dir, id))
}

/// The writable folder beside a worktree, for builds and caches.
pub(super) fn build_folder(worktree_path: &Path) -> PathBuf {
    let mut name = worktree_path.as_os_str().to_owned();
    name.push(".build");
    PathBuf::from(name)
}

impl BatchBaseline {
    /// Record the project's files, with everything not committed yet. Changes
    /// nothing in the project: only Git objects are written.
    ///
    /// The caller has checked that the project is trusted.
    ///
    /// # Errors
    ///
    /// Fails when separate worktrees cannot work here, saying why.
    #[cfg(test)]
    pub(crate) async fn record(
        storage: Storage,
        session: SessionId,
        batch: &str,
        project_path: &Path,
        config: &WorktreeConfig,
    ) -> Result<Self> {
        Self::record_scoped(
            storage,
            session,
            batch,
            project_path,
            config,
            PackageBatch::default(),
        )
        .await
    }

    /// Capture the working files selected by an approved batch, preserving
    /// committed versions of everything else.
    ///
    /// # Errors
    ///
    /// Fails if the baseline cannot be isolated or the project is not usable.
    pub(crate) async fn record_scoped(
        storage: Storage,
        session: SessionId,
        batch: &str,
        project_path: &Path,
        config: &WorktreeConfig,
        packages: PackageBatch,
    ) -> Result<Self> {
        anyhow::ensure!(
            packages.tasks.is_empty() || config.setup.is_empty(),
            "Package batches cannot run arbitrary workspace setup commands. Start these tasks separately."
        );
        if let Some(problem) = &config.problem {
            anyhow::bail!("[worktree] in .bonsai/config.toml is not usable: {problem}");
        }
        let project_path = canonical_path(project_path)?;
        let repository_path = repository_root(&project_path).await?;
        let relative = project_path
            .strip_prefix(&repository_path)
            .with_context(|| format!("{} is not inside its repository", project_path.display()))?
            .to_owned();
        let home_dir = canonical_path(storage.home_dir())?;
        anyhow::ensure!(
            !home_dir.starts_with(&repository_path),
            "Bonsai's folder {} is inside the repository. Move BONSAI_HOME out of it",
            home_dir.display()
        );
        let head =
            optional_git_stdout(&repository_path, &["rev-parse", "--verify", "HEAD"]).await?;
        // The index is private to this call. The commit needs no ref: every
        // worktree of the batch gets one before it is used, and Git keeps new
        // objects for days.
        let index = managed_index_path(
            storage.home_dir(),
            &generated_recovery_id(&repository_path),
            "batch",
        );
        let selected = packages
            .combined
            .as_ref()
            .map(|scope| sparse::selected(&relative, scope))
            .transpose()?;
        let source_index_tree = match &selected {
            Some(paths) => sparse::index_tree(&repository_path, &home_dir, paths).await,
            None => run_git_stdout(&repository_path, &["write-tree"]).await,
        }
        .context("Cannot snapshot the Git index. Check for unresolved conflicts")?;
        let tree = snapshot_paths(&repository_path, &index, selected).await?;
        let commit = commit_tree(
            &repository_path,
            tree,
            head.as_deref(),
            "Bonsai batch: baseline",
        )
        .await?;
        Ok(Self {
            storage,
            session,
            batch: batch.to_owned(),
            project_path,
            repository_path,
            relative,
            source_index_tree,
            commit,
            config: config.clone(),
            packages,
        })
    }

    /// Where a task starts that builds on `results`: the recorded files, or
    /// those results merged.
    ///
    /// # Errors
    ///
    /// Fails when Git cannot merge. Results that conflict are `Ok(Err(files))`.
    pub(crate) async fn start_from(
        &self,
        results: &[&StartingPoint],
    ) -> Result<std::result::Result<StartingPoint, Vec<String>>> {
        let mut start = StartingPoint {
            commit: self.commit.clone(),
            needs: Vec::new(),
        };
        for result in results {
            for id in &result.needs {
                if !start.needs.contains(id) {
                    start.needs.push(id.clone());
                }
            }
            // A review that changed nothing returns the writer's commit.
            if start.commit == result.commit {
                continue;
            }
            if start.commit == self.commit {
                start.commit.clone_from(&result.commit);
                continue;
            }
            match merge_commits(&self.repository_path, &start.commit, &result.commit).await? {
                Ok(commit) => start.commit = commit,
                Err(files) => return Ok(Err(files)),
            }
        }
        Ok(Ok(start))
    }

    /// What a task that builds on `settled` starts from, without the new files
    /// it left outside its paths.
    ///
    /// # Errors
    ///
    /// Fails when Git cannot write the commit.
    pub(crate) async fn tidy_result(&self, settled: &SettledCheckout) -> Result<StartingPoint> {
        let (Some(id), false) = (&settled.id, settled.left_behind.is_empty()) else {
            return Ok(settled.result.clone());
        };
        let commit = commit_without(
            &self.repository_path,
            &managed_index_path(self.storage.home_dir(), id, "tidy"),
            &settled.result.commit,
            &settled.baseline,
            &settled.left_behind,
        )
        .await?;
        Ok(StartingPoint {
            commit,
            needs: settled.result.needs.clone(),
        })
    }

    /// Files in which the results would conflict when applied one after the
    /// other, by the position of the later one.
    ///
    /// # Errors
    ///
    /// Fails when Git cannot compare them.
    pub(crate) async fn conflicts(
        &self,
        results: &[&StartingPoint],
    ) -> Result<Vec<(usize, Vec<String>)>> {
        let mut applied = self.commit.clone();
        let mut conflicts = Vec::new();
        for (index, result) in results.iter().enumerate() {
            match merge_commits(&self.repository_path, &applied, &result.commit).await? {
                Ok(commit) => applied = commit,
                Err(files) => conflicts.push((index, files)),
            }
        }
        Ok(conflicts)
    }

    /// Create the worktree for one task.
    ///
    /// Its record exists before its folder, so a crash in between leaves
    /// nothing that `bonsai recovery` does not know about.
    ///
    /// # Errors
    ///
    /// Fails, leaving nothing behind, when the worktree cannot be created.
    pub(crate) async fn open(
        &self,
        task: CheckoutTask<'_>,
        start: StartingPoint,
    ) -> Result<Checkout> {
        let scope = task.scope;
        let id = generated_recovery_id(&self.repository_path);
        let baseline_ref = format!("{RECOVERY_REF_ROOT}/{id}/baseline");
        let mut worktree_path =
            managed_worktree_path(self.storage.home_dir(), &self.repository_path, &id);
        if scope.is_some() {
            worktree_path.set_extension("packages");
        }
        let lease = CheckoutLease::take(self.storage.home_dir(), &id)?;
        let slot = self
            .storage
            .insert_subagent_checkout(
                NewRecoveryPoint {
                    id: &id,
                    project_path: &self.project_path,
                    repository_path: &self.repository_path,
                    worktree_path: &worktree_path,
                    baseline_ref: &baseline_ref,
                    source_index_tree: &self.source_index_tree,
                },
                NewSubagentCheckout {
                    session_id: self.session,
                    batch_id: &self.batch,
                    task_id: task.id,
                    agent: task.agent,
                    needs: &start.needs,
                    setup: task.setup,
                },
            )
            .await?;
        let point = self.storage.recovery_point(&id).await?;
        let prepared = self.fill(&point, &worktree_path, slot, &start, scope).await;
        let (root, build, environment) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                remove_checkout(&self.storage, &point, Some(&format!("{error:#}"))).await;
                return Err(error);
            }
        };
        Ok(Checkout {
            storage: self.storage.clone(),
            point,
            lease,
            baseline: start.commit.clone(),
            start,
            root,
            build,
            environment,
        })
    }

    async fn fill(
        &self,
        point: &RecoveryPoint,
        worktree_path: &Path,
        slot: u32,
        start: &StartingPoint,
        scope: Option<&PackageScope>,
    ) -> Result<(PathBuf, Option<PathBuf>, BTreeMap<String, String>)> {
        let root = project_in(worktree_path, &self.relative);
        let build = build_folder(worktree_path);
        let mut environment = self
            .config
            .environment(CheckoutPlace {
                slot,
                root: &root,
                build: &build,
            })
            .map_err(|problem| anyhow::anyhow!("[worktree] in .bonsai/config.toml: {problem}"))?;
        run_git(
            &self.repository_path,
            ["update-ref", &point.baseline_ref, &start.commit].map(OsString::from),
            &[],
        )
        .await?;
        RecoveryWorkspace::create_worktree(
            &self.repository_path,
            worktree_path,
            &start.commit,
            &point.baseline_ref,
        )
        .await?;
        if let Some(scope) = scope {
            sparse::populate(worktree_path, &self.relative, scope).await?;
            // No target directory or build lock shared with the source tree.
            environment.insert(
                "CARGO_TARGET_DIR".into(),
                build.to_string_lossy().into_owned(),
            );
        }
        tokio::fs::create_dir_all(&root)
            .await
            .with_context(|| format!("Failed to create {}", root.display()))?;
        let build = if scope.is_some() || self.config.uses_build_folder() {
            tokio::fs::create_dir_all(&build)
                .await
                .with_context(|| format!("Failed to create {}", build.display()))?;
            Some(build)
        } else {
            None
        };
        Ok((root, build, environment))
    }
}

impl Checkout {
    pub(crate) fn id(&self) -> &RecoveryId {
        &self.point.id
    }

    /// The project's folder in this worktree.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn build(&self) -> Option<&Path> {
        self.build.as_deref()
    }

    /// The commit its own changes are counted from.
    pub(super) fn baseline(&self) -> &str {
        &self.baseline
    }

    pub(super) fn repository(&self) -> &Path {
        &self.point.repository_path
    }

    pub(super) fn home_dir(&self) -> &Path {
        self.storage.home_dir()
    }

    /// Those of `changes` that `paths` does not cover.
    pub(super) fn outside(&self, changes: &[ChangedFile], paths: Option<&WriteScope>) -> Outside {
        Outside::of(changes, &project_folder(&self.point, &self.root), paths)
    }

    /// The top of the worktree, above the project's folder in it.
    pub(super) fn worktree(&self) -> Result<&Path> {
        self.point
            .worktree_path
            .as_deref()
            .context("The checkout has no worktree")
    }

    pub(crate) fn environment(&self) -> &BTreeMap<String, String> {
        &self.environment
    }

    /// Record how the setup commands went. Until then, a crash leaves the
    /// checkout marked as not set up. Files they changed become part of the
    /// baseline, so the result holds only the subagent's work.
    ///
    /// # Errors
    ///
    /// Fails when Git or storage cannot be written.
    pub(crate) async fn setup_ended(&mut self, result: Result<(), &str>) -> Result<()> {
        let (state, error) = match result {
            Ok(()) => {
                self.include_setup_in_baseline().await?;
                (SetupState::Ready, None)
            }
            Err(error) => (SetupState::Failed, Some(error)),
        };
        self.storage
            .set_checkout_setup(self.id(), state, error)
            .await
    }

    async fn include_setup_in_baseline(&mut self) -> Result<()> {
        let worktree = self.worktree()?;
        let index = managed_index_path(self.storage.home_dir(), &self.point.id, "setup");
        let after = commit_snapshot(
            worktree,
            &index,
            Some(&self.baseline),
            &format!("Bonsai recovery {}: after setup", self.point.id),
        )
        .await?;
        let changed =
            changed_files_between(&self.point.repository_path, &self.baseline, Some(&after))
                .await?;
        if changed.is_empty() {
            return Ok(());
        }
        run_git(
            &self.point.repository_path,
            ["update-ref", &self.point.baseline_ref, &after].map(OsString::from),
            &[],
        )
        .await?;
        self.baseline = after;
        Ok(())
    }

    /// Capture what the subagent left and record how it ended. A worktree
    /// without changes is removed. Changes outside `paths`, which a shell
    /// command can make, turn success into failure. Nothing may still write to
    /// the checkout.
    ///
    /// # Errors
    ///
    /// Fails when the files cannot be captured. They then stay where they are
    /// and `bonsai recovery inspect` tries again.
    pub(crate) async fn settle(
        self,
        outcome: CheckoutOutcome,
        checks: &[CheckoutCheck],
        usage: Option<CheckoutUsage>,
        paths: Option<&WriteScope>,
    ) -> Result<SettledCheckout> {
        let Self {
            storage,
            point,
            lease,
            start,
            baseline,
            root,
            ..
        } = self;
        let id = point.id.clone();
        let project = project_folder(&point, &root);
        storage
            .finish_subagent_checkout(&id, outcome, checks, usage)
            .await?;
        let mut workspace = RecoveryWorkspace {
            _lease: lease,
            storage: storage.clone(),
            execution_path: root,
            point,
        };
        workspace.finalize().await?;
        let changes = workspace.diff_summary().await?.changed_files;
        let point = workspace.point;
        let Outside {
            changed: outside,
            new: left_behind,
        } = Outside::of(&changes, &project, paths);
        if !outside.is_empty() && outcome == CheckoutOutcome::Succeeded {
            storage
                .finish_subagent_checkout(&id, CheckoutOutcome::Failed, checks, usage)
                .await?;
        }
        let settled = if changes.is_empty() {
            remove_checkout(&storage, &point, None).await;
            SettledCheckout {
                id: None,
                baseline,
                changes,
                outside,
                left_behind,
                result: start,
            }
        } else {
            let result_ref = point
                .result_ref
                .as_deref()
                .context("The checkout has no captured result")?;
            let commit = run_git_stdout(
                &point.repository_path,
                &["rev-parse", &format!("{result_ref}^{{commit}}")],
            )
            .await?;
            SettledCheckout {
                id: Some(id.clone()),
                baseline,
                changes,
                outside,
                left_behind,
                result: StartingPoint {
                    commit,
                    needs: vec![id],
                },
            }
        };
        Ok(settled)
    }
}

/// The project's folder inside the worktree of `point`.
fn project_folder(point: &RecoveryPoint, root: &Path) -> PathBuf {
    point
        .worktree_path
        .as_deref()
        .and_then(|worktree| root.strip_prefix(worktree).ok())
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// Changes where a task was not allowed to write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Outside {
    /// Files that were there before.
    pub(super) changed: Vec<String>,
    pub(super) new: Vec<String>,
}

impl Outside {
    fn of(changes: &[ChangedFile], project: &Path, paths: Option<&WriteScope>) -> Self {
        let Some(paths) = paths else {
            return Self::default();
        };
        let allowed = |path: &str| {
            Path::new(path)
                .strip_prefix(project)
                .ok()
                .and_then(Path::to_str)
                .is_some_and(|path| paths.allows_relative(path))
        };
        let (new, changed): (Vec<_>, Vec<_>) = changes
            .iter()
            .filter(|file| !allowed(&file.path))
            .partition(|file| file.kind == ChangeKind::Added);
        let names = |files: Vec<&ChangedFile>| files.iter().map(|file| file.path.clone()).collect();
        Self {
            changed: names(changed),
            new: names(new),
        }
    }
}

/// The files of `commit` without `files`, as a commit on top of `parent`.
/// Works through the private index at `index`.
pub(super) async fn commit_without(
    repository: &Path,
    index: &Path,
    commit: &str,
    parent: &str,
    files: &[String],
) -> Result<String> {
    let env = [("GIT_INDEX_FILE", index.as_os_str().to_owned())];
    let tree = async {
        remove_file_if_present(index).await?;
        run_git(repository, ["read-tree", commit].map(OsString::from), &env).await?;
        let mut names = files.join("\0");
        names.push('\0');
        let remove = ["update-index", "--force-remove", "-z", "--stdin"].map(OsString::from);
        let removed = git_output(repository, remove, &env, Some(names.as_bytes())).await?;
        ensure_git_success(&removed)?;
        run_git_stdout_os(repository, [OsString::from("write-tree")], &env).await
    }
    .await;
    if let Err(error) = remove_file_if_present(index).await {
        tracing::warn!(path = %index.display(), %error, "failed to remove a temporary index");
    }
    let args = [
        "commit-tree",
        &tree?,
        "-p",
        parent,
        "-m",
        "Bonsai batch: without new files outside its paths",
    ]
    .map(OsString::from);
    run_git_stdout_os(repository, args, &recovery_identity()).await
}

/// Remove a checkout that holds nothing worth keeping.
async fn remove_checkout(storage: &Storage, point: &RecoveryPoint, error: Option<&str>) {
    let removed = async {
        cleanup_managed_recovery(point).await?;
        storage
            .mark_recovery_state(&point.id, RecoveryState::Discarded, None, error, true)
            .await
    };
    if let Err(error) = removed.await {
        tracing::warn!(%error, id = %point.id, "failed to remove an unused checkout");
    }
}

/// Merge two results of a batch by their history. The inner error names the
/// files they changed incompatibly.
async fn merge_commits(
    repository: &Path,
    ours: &str,
    theirs: &str,
) -> Result<std::result::Result<String, Vec<String>>> {
    let (commit, conflicts) = merge_results(repository, ours, theirs).await?;
    Ok(if conflicts.is_empty() {
        Ok(commit)
    } else {
        Err(conflicts)
    })
}

/// The commit that merges two results of a batch by their history, and the
/// files they changed incompatibly. The commit holds those with conflict
/// markers.
pub(super) async fn merge_results(
    repository: &Path,
    ours: &str,
    theirs: &str,
) -> Result<(String, Vec<String>)> {
    let output = git_output(
        repository,
        [
            "-c",
            "merge.conflictStyle=zdiff3",
            "merge-tree",
            "--write-tree",
            "--name-only",
            ours,
            theirs,
        ]
        .into_iter()
        .map(OsString::from),
        &[],
        None,
    )
    .await?;
    let (tree, conflicts) = match read_merge_tree("this batch", &output)? {
        MergeTree::Merged(tree) => (tree, Vec::new()),
        MergeTree::Conflicts(files) => {
            let printed = String::from_utf8_lossy(&output.stdout);
            let tree = printed.lines().next().unwrap_or_default().trim().to_owned();
            // Git may name none, for example when only a file mode differs.
            let files = if files.is_empty() {
                vec!["files Git did not name".to_owned()]
            } else {
                files
            };
            (tree, files)
        }
    };
    let args = [
        "commit-tree",
        &tree,
        "-p",
        ours,
        "-p",
        theirs,
        "-m",
        "Bonsai batch: combined results",
    ];
    let commit =
        run_git_stdout_os(repository, args.map(OsString::from), &recovery_identity()).await?;
    Ok((commit, conflicts))
}

#[cfg(test)]
mod tests {
    use super::super::tests::recovery_fixture;
    use super::*;

    pub(in super::super) struct Bench {
        _root: tempfile::TempDir,
        pub(in super::super) storage: Storage,
        pub(in super::super) repository: PathBuf,
        pub(in super::super) base: BatchBaseline,
    }

    pub(in super::super) async fn bench(config: &str) -> Bench {
        let (root, storage, repository) = recovery_fixture().await;
        let session = storage
            .start_session(&repository, "test", "model", Default::default())
            .await
            .unwrap();
        let folder = root.path().join("settings");
        std::fs::create_dir_all(folder.join(".bonsai")).unwrap();
        std::fs::write(folder.join(".bonsai/config.toml"), config).unwrap();
        let config = crate::config::load(&folder, &folder.join("home")).worktree;
        let base = BatchBaseline::record(storage.clone(), session, "call-1", &repository, &config)
            .await
            .unwrap();
        Bench {
            _root: root,
            storage,
            repository,
            base,
        }
    }

    impl Bench {
        async fn open(&self, id: &str, after: &[&StartingPoint], setup: SetupState) -> Checkout {
            let start = self.base.start_from(after).await.unwrap().unwrap();
            let task = CheckoutTask {
                id,
                agent: "writer",
                setup,
                scope: None,
            };
            self.base.open(task, start).await.unwrap()
        }

        fn project_files(&self) -> Vec<(String, String)> {
            let mut files: Vec<_> = std::fs::read_dir(&self.repository)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.file_type().unwrap().is_file())
                .map(|entry| {
                    (
                        entry.file_name().into_string().unwrap(),
                        std::fs::read_to_string(entry.path()).unwrap(),
                    )
                })
                .collect();
            files.sort();
            files
        }
    }

    async fn done(checkout: Checkout) -> SettledCheckout {
        checkout
            .settle(CheckoutOutcome::Succeeded, &[], None, None)
            .await
            .unwrap()
    }

    fn read(checkout: &Checkout, name: &str) -> String {
        std::fs::read_to_string(checkout.root().join(name)).unwrap()
    }

    fn write(checkout: &Checkout, name: &str, text: &str) {
        std::fs::write(checkout.root().join(name), text).unwrap();
    }

    #[tokio::test]
    async fn batch_candidates_reach_disk_only_for_inspection_or_acceptance() {
        let bench = bench("").await;
        let before = bench.project_files();
        let combined = bench.open("combined", &[], SetupState::None).await;
        let mut combination = Combination::begin(&combined);
        let one = bench.open("one", &[], SetupState::None).await;
        let two = bench.open("two", &[], SetupState::None).await;
        let other = bench.open("other", &[], SetupState::None).await;
        write(&one, "tracked.txt", "one\n");
        write(&two, "tracked.txt", "two\n");
        write(&other, "other.txt", "three\n");
        let other = done(other).await;
        let (one, two) = (done(one).await, done(two).await);

        // A straight acceptance needs no intermediate checkout.
        let added = combination.add(&combined, &one.result).await.unwrap();
        assert!(added.unchanged);
        assert!(added.conflicts.is_empty());
        assert_eq!(read(&combined, "tracked.txt"), "working\n");
        combination
            .accept(&combined, &one.id.unwrap())
            .await
            .unwrap();
        assert_eq!(read(&combined, "tracked.txt"), "one\n");

        // A repair sees the markers, but only once it really needs the files.
        let added = combination.add(&combined, &two.result).await.unwrap();
        assert_eq!(added.conflicts, ["tracked.txt"]);
        assert!(!added.unchanged);
        assert_eq!(read(&combined, "tracked.txt"), "one\n");
        combination.tidy(&combined).await.unwrap();
        let conflict = read(&combined, "tracked.txt");
        assert!(conflict.contains("<<<<<<<") && conflict.contains(">>>>>>>"));
        combination.step_back(&combined).await.unwrap();
        assert_eq!(read(&combined, "tracked.txt"), "one\n");

        // A clean merge can still include files the incoming worker never
        // checked. Its own verification cannot cover that candidate.
        let added = combination.add(&combined, &other.result).await.unwrap();
        assert!(added.conflicts.is_empty());
        assert!(!added.unchanged);
        assert!(!combined.root().join("other.txt").exists());
        assert_eq!(bench.project_files(), before);
    }

    #[tokio::test]
    async fn two_writers_never_meet_and_conflicts_show_before_anything_is_applied() {
        let bench = bench("").await;
        let before = bench.project_files();
        let one = bench.open("one", &[], SetupState::None).await;
        let two = bench.open("two", &[], SetupState::None).await;
        for checkout in [&one, &two] {
            assert_eq!(read(checkout, "tracked.txt"), "working\n");
            assert_eq!(read(checkout, "untracked.txt"), "starting untracked\n");
        }
        write(&one, "tracked.txt", "one\n");
        write(&two, "tracked.txt", "two\ntwo\n");
        write(&two, "new.txt", "new\n");
        assert_eq!(read(&one, "tracked.txt"), "one\n");
        assert!(!one.root().join("new.txt").exists());

        let (one, two) = (done(one).await, done(two).await);
        assert_eq!(one.baseline, bench.base.commit);
        assert_eq!(two.baseline, bench.base.commit);
        let names: Vec<&str> = two.changes.iter().map(|file| &*file.path).collect();
        assert_eq!(names, ["new.txt", "tracked.txt"]);
        let conflicts = bench
            .base
            .conflicts(&[&one.result, &two.result])
            .await
            .unwrap();
        assert_eq!(conflicts, [(1, vec!["tracked.txt".to_owned()])]);
        assert_eq!(bench.project_files(), before);

        // Each result lands once, and a conflicting one changes nothing.
        let (one, two) = (one.id.unwrap(), two.id.unwrap());
        merge(&bench.storage, &one).await.unwrap();
        assert!(merge(&bench.storage, &one).await.is_err());
        let merged = bench.project_files();
        assert!(merge(&bench.storage, &two).await.is_err());
        assert_eq!(bench.project_files(), merged);
        keep(&bench.storage, &two, None).await.unwrap();
    }

    #[tokio::test]
    async fn a_crash_during_setup_keeps_the_files_and_says_setup_is_incomplete() {
        let bench = bench("").await;
        let checkout = bench.open("one", &[], SetupState::Incomplete).await;
        let id = checkout.id().clone();
        write(&checkout, "tracked.txt", "pending\n");
        let point = bench.storage.recovery_point(&id).await.unwrap();
        let activity = recovery_activity(&bench.storage, &point).await.unwrap();
        assert_eq!(activity, RecoveryActivity::Live);
        assert!(ensure_result(&bench.storage, &id).await.is_err());

        // The process is gone, and with it the lease.
        drop(checkout);
        let activity = recovery_activity(&bench.storage, &point).await.unwrap();
        assert_eq!(activity, RecoveryActivity::Stale);
        let record = bench.storage.subagent_checkout(&id).await.unwrap().unwrap();
        assert_eq!(
            (record.setup, record.outcome),
            (SetupState::Incomplete, None)
        );
        merge(&bench.storage, &id).await.unwrap();
        let tracked = std::fs::read_to_string(bench.repository.join("tracked.txt"));
        assert_eq!(tracked.unwrap(), "pending\n");
    }

    #[tokio::test]
    async fn a_result_that_builds_on_another_lands_after_it() {
        let bench = bench("").await;
        let first = bench.open("first", &[], SetupState::None).await;
        write(&first, "tracked.txt", "first\n");
        let first = done(first).await;
        let second = bench
            .open("second", &[&first.result], SetupState::None)
            .await;
        assert_eq!(read(&second, "tracked.txt"), "first\n");
        // The same line again: only real history keeps this from conflicting.
        write(&second, "tracked.txt", "second\n");
        let second = done(second).await;
        assert_eq!(second.changes.len(), 1);
        let order = [&first.result, &second.result];
        assert_eq!(bench.base.conflicts(&order).await.unwrap(), []);

        let (first, second) = (first.id.unwrap(), second.id.unwrap());
        let error = merge(&bench.storage, &second).await.unwrap_err();
        assert!(error.to_string().contains(first.as_str()), "{error:#}");
        merge(&bench.storage, &first).await.unwrap();
        merge(&bench.storage, &second).await.unwrap();
        let tracked = std::fs::read_to_string(bench.repository.join("tracked.txt"));
        assert_eq!(tracked.unwrap(), "second\n");
    }

    #[tokio::test]
    async fn a_writer_and_its_unchanged_review_share_one_starting_commit() {
        let bench = bench("").await;
        let writer = bench.open("writer", &[], SetupState::None).await;
        write(&writer, "tracked.txt", "ready\n");
        let writer = done(writer).await;
        let review = bench
            .open("review", &[&writer.result], SetupState::None)
            .await;
        let review = done(review).await;
        assert!(review.id.is_none());
        let start = bench
            .base
            .start_from(&[&writer.result, &review.result])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(start, writer.result);

        // Identical files from independent writers still need both histories.
        let other = bench.open("other", &[], SetupState::None).await;
        write(&other, "tracked.txt", "ready\n");
        let other = done(other).await;
        let start = bench
            .base
            .start_from(&[&writer.result, &other.result])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(start.needs, [writer.id.unwrap(), other.id.unwrap()]);
        assert_ne!(start.commit, writer.result.commit);
        assert_ne!(start.commit, other.result.commit);
    }

    #[tokio::test]
    async fn a_task_never_starts_on_results_that_conflict() {
        let bench = bench("").await;
        let mut results = Vec::new();
        for name in ["one", "two"] {
            let checkout = bench.open(name, &[], SetupState::None).await;
            write(&checkout, "tracked.txt", &format!("{name}\n"));
            results.push(done(checkout).await.result);
        }
        let start = bench.base.start_from(&[&results[0], &results[1]]).await;
        assert_eq!(start.unwrap(), Err(vec!["tracked.txt".to_owned()]));
    }

    #[tokio::test]
    async fn every_checkout_has_its_own_settings_and_an_unused_one_is_removed() {
        let bench = bench(
            "[worktree]\nfirst_port = 4100\n[worktree.env]\nDB = 'shop_{slot}'\n\
             PORT = '{port}'\nCARGO_TARGET_DIR = '{build}/target'\n",
        )
        .await;
        let one = bench.open("one", &[], SetupState::None).await;
        let two = bench.open("two", &[], SetupState::None).await;
        assert_eq!(
            (&*one.environment()["DB"], &*two.environment()["DB"]),
            ("shop_1", "shop_2")
        );
        assert_eq!(two.environment()["PORT"], "4110");
        let build = one.build().unwrap().to_owned();
        assert!(build.is_dir() && !build.starts_with(one.root()));
        assert_ne!(Some(&*build), two.build());

        let (root, id) = (one.root().to_owned(), one.id().clone());
        let settled = done(one).await;
        assert_eq!((settled.id, settled.changes.len()), (None, 0));
        assert_eq!(settled.result.commit, bench.base.commit);
        assert!(!root.exists() && !build.exists());
        let point = bench.storage.recovery_point(&id).await.unwrap();
        assert_eq!(point.state, RecoveryState::Discarded);
    }

    #[tokio::test]
    async fn a_run_in_its_own_worktree_waits_for_its_subagents_results() {
        let outer = bench("").await;
        let mut run = RecoveryWorkspace::prepare(
            outer.storage.clone(),
            &outer.repository,
            RecoveryMode::Worktree,
            ApprovalLevel::Ask,
        )
        .await
        .unwrap()
        .unwrap();
        let base = BatchBaseline::record(
            outer.storage.clone(),
            outer.base.session,
            "call-2",
            run.execution_path(),
            &WorktreeConfig::default(),
        )
        .await
        .unwrap();
        let inner = Bench {
            base,
            repository: run.execution_path().to_owned(),
            ..outer
        };
        let checkout = inner.open("one", &[], SetupState::None).await;
        write(&checkout, "new.txt", "from the subagent\n");
        let id = done(checkout).await.id.unwrap();
        run.finalize().await.unwrap();

        // Every way to finish the run would remove the files this applies to.
        for refused in [
            merge(&inner.storage, run.id()).await,
            keep(&inner.storage, run.id(), None).await,
            discard(&inner.storage, run.id()).await,
        ] {
            let error = refused.unwrap_err().to_string();
            assert!(error.contains(id.as_str()), "{error}");
        }
        merge(&inner.storage, &id).await.unwrap();
        merge(&inner.storage, run.id()).await.unwrap();
        let applied = run.source_path().join("new.txt");
        assert_eq!(
            std::fs::read_to_string(applied).unwrap(),
            "from the subagent\n"
        );
    }

    #[tokio::test]
    async fn settings_that_cannot_be_used_leave_no_worktree_behind() {
        let bench = bench("[worktree]\nfirst_port = 65535\nenv.PORT = '{port+1}'\n").await;
        let start = bench.base.start_from(&[]).await.unwrap().unwrap();
        let task = CheckoutTask {
            id: "one",
            agent: "writer",
            setup: SetupState::None,
            scope: None,
        };
        let error = bench.base.open(task, start).await.unwrap_err();
        assert!(error.to_string().contains("no ports are left"), "{error:#}");
        let points = bench.storage.list_recovery_points(10).await.unwrap();
        assert_eq!(points[0].state, RecoveryState::Discarded);
        assert_eq!(points[0].worktree_path, None);
    }
}

//! Bringing the results of one batch together, one after another, in a
//! worktree of their own. The project and the results themselves stay as they
//! are until everything that fits is in.

mod ignored;

use super::checkout::{Checkout, StartingPoint, commit_without, merge_results};
use super::finish::{show_in_worktree, tree_of};
use super::*;
use crate::tool::write_scope::WriteScope;

/// What adding a result did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Added {
    /// Files that now hold conflict markers.
    pub(crate) conflicts: Vec<String>,
    /// The candidate Git tree matches the tree of the incoming result.
    pub(crate) unchanged: bool,
}

/// What an agent left of a result it was asked to make fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Repaired {
    /// Conflicting files that still hold conflict markers.
    pub(crate) open: Vec<String>,
    /// Files it changed outside its paths.
    pub(crate) outside: Vec<String>,
}

/// The files a batch's results add up to so far, in the worktree of one
/// [`Checkout`].
#[derive(Debug)]
pub(crate) struct Combination {
    /// The commit of everything taken in so far.
    accepted: String,
    /// `accepted` with one more result, which is not taken in yet.
    candidate: Option<Candidate>,
    parts: Vec<RecoveryId>,
}

#[derive(Debug)]
struct Candidate {
    /// The result merged in, before anyone made it fit.
    merged: String,
    /// The same with what agents changed since.
    latest: String,
}

impl Combination {
    /// Start with the files `checkout` holds, before anything is added.
    pub(crate) fn begin(checkout: &Checkout) -> Self {
        Self {
            accepted: checkout.baseline().to_owned(),
            candidate: None,
            parts: Vec::new(),
        }
    }

    /// Merge `result` into a candidate without changing the worktree.
    /// Call `tidy` before inspecting it, or `accept` to install it directly.
    ///
    /// # Errors
    ///
    /// Fails when Git cannot merge or compare the trees.
    pub(crate) async fn add(
        &mut self,
        checkout: &Checkout,
        result: &StartingPoint,
    ) -> Result<Added> {
        let repository = checkout.repository();
        let (candidate, conflicts) =
            merge_results(repository, &self.accepted, result.commit()).await?;
        let unchanged = same_tree(repository, &candidate, result.commit()).await?;
        self.candidate = Some(Candidate {
            latest: candidate.clone(),
            merged: candidate,
        });
        Ok(Added {
            conflicts,
            unchanged,
        })
    }

    /// Show the candidate as uncommitted changes, including any conflict
    /// markers. Calling this again undoes what checks left behind.
    ///
    /// # Errors
    ///
    /// Fails when the files cannot be written.
    pub(crate) async fn tidy(&self, checkout: &Checkout) -> Result<()> {
        match &self.candidate {
            Some(candidate) => self.show(checkout, &candidate.latest).await.map(drop),
            None => Ok(()),
        }
    }

    /// Record what an agent, which may write `paths`, changed in the worktree
    /// to make the added result fit. `conflicts` had conflict markers. New
    /// files outside its paths are not part of the result.
    ///
    /// # Errors
    ///
    /// Fails when the files cannot be captured.
    pub(crate) async fn record_repair(
        &mut self,
        checkout: &Checkout,
        conflicts: &[String],
        paths: Option<&WriteScope>,
    ) -> Result<Repaired> {
        let candidate = self
            .candidate
            .as_mut()
            .context("No result was added that could be made to fit")?;
        let index = managed_index_path(checkout.home_dir(), checkout.id(), "combine");
        // What was taken in before stays part of the history, so the results
        // still to come merge against the right files.
        let mut repaired = commit_snapshot(
            checkout.worktree()?,
            &index,
            Some(&candidate.latest),
            "Bonsai batch: made a result fit",
        )
        .await?;
        let changes =
            changed_files_between(checkout.repository(), &candidate.merged, Some(&repaired))
                .await?;
        let outside = checkout.outside(&changes, paths);
        if !outside.new.is_empty() {
            let parent = &candidate.latest;
            repaired = commit_without(
                checkout.repository(),
                &index,
                &repaired,
                parent,
                &outside.new,
            )
            .await?;
        }
        candidate.latest = repaired;
        if !outside.new.is_empty() {
            // Checks must see the files that could land, even if a repair
            // created an extra file that was omitted from the snapshot.
            self.tidy(checkout).await?;
        }
        let mut open = Vec::new();
        for file in conflicts {
            let text = tokio::fs::read(checkout.worktree()?.join(file)).await;
            if text.is_ok_and(|text| has_conflict_markers(&text)) {
                open.push(file.clone());
            }
        }
        Ok(Repaired {
            open,
            outside: outside.changed,
        })
    }

    /// Take in the added result, which is that of `part`.
    ///
    /// # Errors
    ///
    /// Fails when the files cannot be written.
    pub(crate) async fn accept(&mut self, checkout: &Checkout, part: &RecoveryId) -> Result<()> {
        if let Some(candidate) = self.candidate.take() {
            self.accepted = candidate.latest;
        }
        self.parts.push(part.clone());
        self.step_back(checkout).await
    }

    /// Where a task starts that builds on everything taken in so far.
    pub(crate) fn starting_point(&self) -> StartingPoint {
        StartingPoint::new(self.accepted.clone(), self.parts.clone())
    }

    /// Return to the files taken in so far, without the added result and
    /// without what checks left behind.
    ///
    /// # Errors
    ///
    /// Fails when the files cannot be written.
    pub(crate) async fn step_back(&mut self, checkout: &Checkout) -> Result<()> {
        self.candidate = None;
        self.show(checkout, &self.accepted).await.map(drop)
    }

    /// Restore the candidate (or the final result) if an ordinary check
    /// changed non-ignored files. Compare before the next check can run on
    /// those changes or undo them. Sparse package checks have their own
    /// rules for lockfiles in [`Self::finish_package_check`].
    ///
    /// # Errors
    ///
    /// Fails if the checkout cannot be captured, compared or restored.
    pub(crate) async fn restore_changed_check(&self, checkout: &Checkout) -> Result<bool> {
        let worktree = checkout.worktree()?;
        let expected = self
            .candidate
            .as_ref()
            .map_or(&self.accepted, |c| &c.latest);
        let actual = snapshot_tree(worktree, &self.index(checkout)).await?;
        if actual == tree_of(worktree, expected).await? {
            return Ok(false);
        }
        show_in_worktree(worktree, &actual, &self.accepted, expected).await?;
        Ok(true)
    }

    /// Restore the accepted files after a successful Cargo check. A build
    /// script can rewrite or delete sources before the compiler sees them.
    /// A newly generated lockfile is normal for a library. Changes to a
    /// lockfile that was already present invalidate the check too.
    ///
    /// # Errors
    ///
    /// Fails if the checkout cannot be captured, compared or restored.
    pub(crate) async fn finish_package_check(&self, checkout: &Checkout) -> Result<bool> {
        let worktree = checkout.worktree()?;
        let actual = self.show(checkout, &self.accepted).await?;
        if actual == tree_of(worktree, &self.accepted).await? {
            return Ok(true);
        }
        let changes = changed_files_between(worktree, &self.accepted, Some(&actual)).await?;
        let lockfile = checkout.root().join("Cargo.lock");
        Ok(matches!(changes.as_slice(), [file]
            if file.kind == ChangeKind::Added && worktree.join(&file.path) == lockfile))
    }

    /// Mark the results taken in as parts of the finished `checkout`. Their
    /// worktrees go; their changes stay readable until it is applied.
    ///
    /// # Errors
    ///
    /// Fails when a worktree cannot be removed or storage cannot be written.
    pub(crate) async fn absorb(self, storage: &Storage, checkout: &RecoveryId) -> Result<()> {
        for part in &self.parts {
            let point = storage.recovery_point(part).await?;
            storage.set_part_of(part, checkout).await?;
            remove_managed_worktree(&point).await?;
            storage
                .mark_recovery_state(part, RecoveryState::Merged, None, None, true)
                .await?;
        }
        Ok(())
    }

    async fn show(&self, checkout: &Checkout, commit: &str) -> Result<String> {
        let worktree = checkout.worktree()?;
        let on_disk = snapshot_tree(worktree, &self.index(checkout)).await?;
        show_in_worktree(worktree, &on_disk, &self.accepted, commit).await?;
        Ok(on_disk)
    }

    fn index(&self, checkout: &Checkout) -> PathBuf {
        managed_index_path(checkout.home_dir(), checkout.id(), "combine")
    }
}

// Resolve both commits in one process. A replacement ref can make Git
// check out a different tree than the one printed by merge-tree.
async fn same_tree(repository: &Path, candidate: &str, incoming: &str) -> Result<bool> {
    let ids = run_git_stdout(
        repository,
        &[
            "rev-parse",
            &format!("{candidate}^{{tree}}"),
            &format!("{incoming}^{{tree}}"),
        ],
    )
    .await?;
    let valid = |id: &str| matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit());
    let mut lines = ids.lines();
    match (lines.next(), lines.next(), lines.next()) {
        (Some(a), Some(b), None) if valid(a) && valid(b) => Ok(a == b),
        _ => anyhow::bail!("Expected two Git tree IDs when combining batch results"),
    }
}

/// Delete what is left of the parts of a combined result once it is settled.
///
/// # Errors
///
/// Fails when Git or storage cannot be written.
pub(super) async fn release_parts(storage: &Storage, id: &RecoveryId) -> Result<()> {
    for part in storage.parts_of(id).await? {
        let point = storage.recovery_point(&part.recovery_id).await?;
        cleanup_managed_recovery(&point).await?;
    }
    Ok(())
}

fn has_conflict_markers(text: &[u8]) -> bool {
    text.split(|byte| *byte == b'\n')
        .any(|line| line.starts_with(b"<<<<<<< ") || line.starts_with(b">>>>>>> "))
}

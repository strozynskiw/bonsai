//! Branch a saved conversation into a session with its own worktree.

use std::path::Path;

use anyhow::{Context, Result};

use super::{RecoveryMode, RecoveryWorkspace};
use crate::protocol::TranscriptItem;
use crate::storage::{ForkAdmission, SessionId, Storage};

/// The history to copy: everything before `checkpoint` in `session`.
#[derive(Debug)]
pub(crate) struct ForkSource<'a> {
    pub(crate) session: SessionId,
    pub(crate) checkpoint: i64,
    pub(crate) transcript: &'a [TranscriptItem],
    /// The server's durable request, completed together with the fork.
    pub(crate) admission: Option<ForkAdmission<'a>>,
}

/// Callers report a missing worktree differently from a failed copy.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ForkError {
    #[error("Cannot create the fork worktree: {0:#}")]
    Worktree(anyhow::Error),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

/// Copy the history into a new, unopened session whose worktree is a snapshot
/// of the checkout at `project`. The source session and its files are only read.
///
/// The caller holds the source session idle and has checked workspace trust.
///
/// # Errors
///
/// Fails when the worktree cannot be created or the history is incomplete. An
/// unpublished worktree is discarded.
pub(crate) async fn fork_session(
    storage: &Storage,
    project: &Path,
    source: ForkSource<'_>,
) -> Result<SessionId, ForkError> {
    let mut tree = RecoveryWorkspace::prepare(
        storage.clone(),
        project,
        RecoveryMode::Worktree,
        crate::tool::ApprovalLevel::Ask,
    )
    .await
    .and_then(|tree| tree.context("Worktree isolation is off"))
    .map_err(ForkError::Worktree)?;
    let result = async {
        tree.finalize().await?;
        storage
            .fork_checkpoint(
                source.session,
                source.checkpoint,
                source.transcript,
                tree.id(),
                source.admission,
            )
            .await
    }
    .await;
    if result.is_err()
        && let Err(error) = super::discard(storage, tree.id()).await
    {
        tracing::warn!(%error, "Failed to clean up unpublished fork worktree");
    }
    Ok(result?)
}

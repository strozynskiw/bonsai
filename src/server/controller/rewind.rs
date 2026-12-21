use super::*;
use crate::recovery::rewind::{RewindCommitFailure, RewindMode, rewind_session};

/// Explicit operator intent; the revision comes from the checkpoint listing.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RewindRequest {
    pub(crate) request_id: String,
    pub(crate) checkpoint_id: i64,
    pub(crate) revision: String,
    pub(crate) mode: RewindMode,
}

/// Branch the conversation without changing the source session or its files.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ForkRequest {
    pub(crate) request_id: String,
    pub(crate) checkpoint_id: i64,
    pub(crate) revision: String,
}

/// Code eligibility is provisional until the exact postimages are checked.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum CodeState {
    ResumeRequired,
    PendingJournal,
    DifferentWorktree,
    CheckOnRestore,
}

#[derive(Debug, serde::Serialize)]
struct Checkpoint {
    id: i64,
    prompt: String,
    transcript_position: usize,
    code_state: CodeState,
}

/// Summaries only: never returns context messages, journals or file bytes.
#[derive(Debug, serde::Serialize)]
pub(crate) struct CheckpointList {
    session_id: i64,
    revision: Option<String>,
    ready: bool,
    reason: Option<&'static str>,
    checkpoints: Vec<Checkpoint>,
}

impl CheckpointList {
    /// Read bounded summaries without restoring a runtime or decoding payloads.
    ///
    /// # Errors
    /// Fails if stored metadata cannot be read.
    pub(crate) async fn read(
        storage: &Storage,
        id: SessionId,
        root: Option<&Path>,
    ) -> Result<Self> {
        let rows = storage.turn_checkpoint_summaries(id).await?;
        let mut pending = false;
        let mut different = false;
        let checkpoints = rows
            .into_iter()
            .map(|row| {
                pending |= !row.journal_ready;
                different |= root.is_some_and(|root| root != row.workspace);
                Checkpoint {
                    id: row.id,
                    prompt: row.prompt,
                    transcript_position: row.transcript_position,
                    code_state: if root.is_none() {
                        CodeState::ResumeRequired
                    } else if different {
                        CodeState::DifferentWorktree
                    } else if pending {
                        CodeState::PendingJournal
                    } else {
                        CodeState::CheckOnRestore
                    },
                }
            })
            .collect();
        Ok(Self {
            session_id: id.as_i64(),
            revision: None,
            ready: false,
            reason: Some("resume_required"),
            checkpoints,
        })
    }
}

/// Expected refusal codes are stable; local diagnostic details stay local.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RewindError {
    #[error("Resume the session before rewinding")]
    ResumeRequired,
    #[error("Stop foreground and background work before rewinding")]
    Busy,
    #[error("The checkpoint selection changed")]
    Changed,
    #[error("The checkpoint no longer exists")]
    NotFound,
    #[error("Rewind conflicts with newer edits or an unavailable checkpoint")]
    Conflict,
    #[error("Session requires local recovery")]
    RecoveryRequired,
    #[error("Code rewind requires saved workspace trust")]
    TrustRequired,
    #[error("Cannot create the fork worktree")]
    WorktreeUnavailable,
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl Controller {
    /// List checkpoints without waiting on a running engine or changing it.
    ///
    /// # Errors
    /// Fails if the runtime is unloaded or checkpoint storage is unavailable.
    pub(crate) async fn checkpoints(&self, id: SessionId) -> Result<CheckpointList> {
        let state = self.state.lock().await;
        let loaded = state
            .loaded
            .as_ref()
            .filter(|loaded| loaded.id == id)
            .context("Resume the session first")?;
        let mut list = CheckpointList::read(&self.storage, id, Some(&self.execution_root)).await?;
        list.revision = Some(loaded.sink.checkpoint_revision());
        let control = loaded.control.lock().await;
        list.reason = if state.closed || control.failure.is_some() {
            Some("recovery_required")
        } else if !control.pending.is_empty()
            || loaded
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_finished())
        {
            Some("session_busy")
        } else {
            match loaded.core.try_lock() {
                Ok(core) if core.agent.rewind_is_idle().await => None,
                _ => Some("session_busy"),
            }
        };
        list.ready = list.reason.is_none();
        Ok(list)
    }

    async fn checkpoint_owner<'a>(
        &self,
        state: &'a State,
        id: SessionId,
        revision: &str,
        checkpoint_id: i64,
    ) -> std::result::Result<
        (
            &'a Loaded,
            tokio::sync::MutexGuard<'a, RuntimeCore>,
            crate::workspace_trust::WorkspaceTrust,
        ),
        RewindError,
    > {
        let loaded = state
            .loaded
            .as_ref()
            .filter(|loaded| loaded.id == id)
            .ok_or(RewindError::ResumeRequired)?;
        if state.closed || loaded.control.lock().await.failure.is_some() {
            return Err(RewindError::RecoveryRequired);
        }
        if !loaded.control.lock().await.pending.is_empty() {
            return Err(RewindError::Busy);
        }
        if loaded
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            return Err(RewindError::Busy);
        }
        let core = loaded.core.try_lock().map_err(|_| RewindError::Busy)?;
        if !core.agent.rewind_is_idle().await {
            return Err(RewindError::Busy);
        }
        if loaded.sink.checkpoint_revision() != revision {
            return Err(RewindError::Changed);
        }
        if !self
            .storage
            .list_turn_checkpoints(id)
            .await?
            .iter()
            .any(|(checkpoint, _)| *checkpoint == checkpoint_id)
        {
            return Err(RewindError::NotFound);
        }
        let project = self.storage.ensure_project(&self.root).await?;
        let trust = crate::workspace_trust::WorkspaceTrustGate::load(self.storage.clone(), project)
            .await?
            .state();
        Ok((loaded, core, trust))
    }

    /// Create an unloaded branch in an independent snapshot of the checkout.
    ///
    /// # Errors
    /// Requires a trusted Git project and a stable, idle checkpoint owner.
    pub(crate) async fn fork(
        &self,
        id: SessionId,
        input: &ForkRequest,
        workspace: &str,
    ) -> std::result::Result<serde_json::Value, RewindError> {
        use crate::recovery::{RecoveryMode, RecoveryWorkspace};
        let state = self.state.lock().await;
        let (loaded, _core, trust) = self
            .checkpoint_owner(&state, id, &input.revision, input.checkpoint_id)
            .await?;
        if trust != crate::workspace_trust::WorkspaceTrust::Trusted {
            return Err(RewindError::TrustRequired);
        }
        let mut tree = RecoveryWorkspace::prepare(
            self.storage.clone(),
            &self.root,
            RecoveryMode::Worktree,
            crate::tool::ApprovalLevel::Ask,
        )
        .await
        .map_err(|_| RewindError::WorktreeUnavailable)?
        .ok_or(RewindError::WorktreeUnavailable)?;
        let result = async {
            tree.finalize().await?;
            self.storage
                .fork_checkpoint(
                    id,
                    input.checkpoint_id,
                    &loaded.sink.transcript(),
                    tree.id(),
                    workspace,
                    &input.request_id,
                )
                .await
        }
        .await;
        if result.is_err()
            && let Err(error) = crate::recovery::discard(&self.storage, tree.id()).await
        {
            tracing::warn!(%error, "Failed to clean up unpublished fork worktree");
        }
        Ok(result?)
    }

    /// Restore one checkpoint under the same command fence as a new run.
    ///
    /// # Errors
    /// Refuses stale selections, busy children, missing checkpoints and code
    /// conflicts. A failed file/state commit poisons execution until recovery.
    pub(crate) async fn rewind(
        &self,
        id: SessionId,
        input: &RewindRequest,
    ) -> std::result::Result<(), RewindError> {
        let state = self.state.lock().await;
        let (loaded, mut core, trust) = self
            .checkpoint_owner(&state, id, &input.revision, input.checkpoint_id)
            .await?;
        if input.mode != RewindMode::Conversation
            && trust != crate::workspace_trust::WorkspaceTrust::Trusted
        {
            return Err(RewindError::TrustRequired);
        }
        let transcript = loaded.sink.transcript();
        let result = rewind_session(
            &self.storage,
            id,
            input.checkpoint_id,
            &self.execution_root,
            &transcript,
            trust,
            input.mode,
        )
        .await;
        let rewound = match result {
            Ok(rewound) => rewound,
            Err(error) => {
                tracing::warn!(session = %id, error = %crate::redact::redact(&format!("{error:#}")), "server rewind failed");
                if error.downcast_ref::<RewindCommitFailure>().is_some() {
                    let mut control = loaded.control.lock().await;
                    control.failure = Some("Rewind requires local recovery".into());
                    control.state = "failed".into();
                    loaded.sink.publish(SessionEvent::Lifecycle {
                        run_id: control.run_id.clone(),
                        state: "failed".into(),
                    });
                    return Err(RewindError::RecoveryRequired);
                }
                return Err(RewindError::Conflict);
            }
        };
        if let Some(conversation) = rewound.conversation {
            core.agent
                .restore_checkpoint_conversation(conversation, rewound.episodes)
                .await;
        } else {
            core.agent.invalidate_after_code_rewind().await;
        }
        {
            let mut control = loaded.control.lock().await;
            control.run_id = None;
            control.last_finished = None;
            control.state = "idle".into();
            control.pending.clear();
        }
        loaded.sink.rewound(rewound.transcript);
        loaded.sink.context_updated(core.agent.context_report());
        Ok(())
    }
}

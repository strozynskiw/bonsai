//! Operator edits of what a loaded session sends to the model.
use anyhow::{Context, Result};

use super::{Controller, SessionBusy, SessionEvent};
use crate::agent::{CompactionReport, CompactionRequest};
use crate::context_view::ContextControlAction;
use crate::output::OutputSink;
use crate::storage::SessionId;

/// The lifecycle state while the operator's compaction runs.
pub(crate) const COMPACTING: &str = "compacting";

/// One change to one row, stated as the wanted outcome so a repeated request
/// never flips it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextEdit {
    Pin(bool),
    Shorten(bool),
    LeaveOut(bool),
    /// Put the originals behind a summary back.
    Restore,
}

impl ContextEdit {
    const fn action(self) -> ContextControlAction {
        match self {
            Self::Pin(_) => ContextControlAction::TogglePin,
            Self::Shorten(_) => ContextControlAction::ToggleStub,
            Self::LeaveOut(_) => ContextControlAction::ToggleDropNextTurn,
            Self::Restore => ContextControlAction::RestoreSummarySource,
        }
    }

    fn holds(self, control: crate::context_view::ContextControlState) -> bool {
        match self {
            Self::Pin(on) => control.pinned == on,
            Self::Shorten(on) => control.stubbed == on,
            Self::LeaveOut(on) => control.drop_next_turn == on,
            Self::Restore => false,
        }
    }
}

/// Whether an edit applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextEditOutcome {
    Applied,
    /// The row is gone or does not accept this change.
    Refused,
}

impl Controller {
    /// What the loaded session sends to the model, readable during a run.
    pub(crate) async fn context_view(
        &self,
        id: SessionId,
    ) -> Option<super::super::context::ContextView> {
        let state = self.state.lock().await;
        state
            .loaded
            .as_ref()
            .filter(|loaded| loaded.id == id)
            .map(|loaded| loaded.sink.context())
    }

    /// Change one row of an idle session's context and save it.
    ///
    /// # Errors
    ///
    /// [`SessionBusy`] while anything runs; otherwise fails when the session
    /// is not loaded or the change cannot be saved.
    pub(crate) async fn edit_context(
        &self,
        id: SessionId,
        item: &str,
        edit: ContextEdit,
    ) -> Result<ContextEditOutcome> {
        let state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        let loaded = state.loaded.as_ref().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        Self::ensure_idle(&state).await.map_err(|_| SessionBusy)?;
        let mut core = loaded.core.lock().await;
        if edit.holds(core.agent.context_report().control_for(item)) {
            return Ok(ContextEditOutcome::Applied);
        }
        if !core.agent.apply_context_control_action(item, edit.action()) {
            return Ok(ContextEditOutcome::Refused);
        }
        crate::runtime::session::persist(
            &self.storage,
            id,
            &core.agent,
            &core.todo_store,
            &core.plan_store,
            &loaded.sink.transcript(),
        )
        .await?;
        loaded.sink.context_updated(core.agent.context_report());
        Ok(ContextEditOutcome::Applied)
    }

    /// Start compacting an idle session and return at once. The summary is a
    /// model call, so it runs as the session's worker: other sessions stay
    /// responsive, new prompts see a busy session, and an interrupt cancels
    /// it. The outcome arrives as a notice in the conversation.
    ///
    /// # Errors
    ///
    /// [`SessionBusy`] while anything runs; otherwise fails when the session
    /// is not loaded.
    pub(crate) async fn compact(&self, id: SessionId) -> Result<()> {
        let mut state = self.state.lock().await;
        anyhow::ensure!(!state.closed, "Controller is shut down");
        Self::ensure_idle(&state).await.map_err(|_| SessionBusy)?;
        let loaded = state.loaded.as_mut().context("Resume the session first")?;
        anyhow::ensure!(loaded.id == id, "Another session owns the execution slot");
        loaded.cancellation = loaded.ownership.child_token();
        loaded
            .busy
            .store(true, std::sync::atomic::Ordering::Release);
        let previous = {
            let mut control = loaded.control.lock().await;
            std::mem::replace(&mut control.state, COMPACTING.into())
        };
        loaded.sink.publish(SessionEvent::Lifecycle {
            run_id: None,
            state: COMPACTING.into(),
        });
        let core = loaded.core.clone();
        let sink = loaded.sink.clone();
        let control = loaded.control.clone();
        let busy = loaded.busy.clone();
        let services = loaded.services.clone();
        let storage = self.storage.clone();
        let cancel = loaded.cancellation.clone();
        loaded.worker = Some(tokio::spawn(async move {
            let mut core = core.lock().await;
            let result = core
                .agent
                .compact_context(CompactionRequest::manual(false, cancel.clone()))
                .await;
            sink.status(&outcome(&result, cancel.is_cancelled()));
            if let Err(error) = crate::runtime::session::persist(
                &storage,
                id,
                &core.agent,
                &core.todo_store,
                &core.plan_store,
                &sink.transcript(),
            )
            .await
            {
                tracing::warn!(error = %format!("{error:#}"), "compacted context was not saved");
                sink.status("The shorter conversation is in use but could not be saved.");
            }
            sink.context_updated(core.agent.context_report());
            drop(core);
            busy.store(false, std::sync::atomic::Ordering::Release);
            let mut control = control.lock().await;
            // A lost heartbeat may have failed the session meanwhile.
            if control.state == COMPACTING {
                control.state = previous;
                sink.publish(SessionEvent::Lifecycle {
                    run_id: control.run_id.clone(),
                    state: control.state.clone(),
                });
            }
            drop(control);
            drop(services);
        }));
        Ok(())
    }
}

/// One line for the conversation on how a requested compaction ended.
fn outcome(result: &Result<CompactionReport>, cancelled: bool) -> String {
    match result {
        Ok(report) if report.has_changes() => format!(
            "Compacted the conversation: {} to {} tokens.",
            report.before_tokens, report.after_tokens
        ),
        Ok(_) => "Nothing to compact yet. The conversation is unchanged.".to_owned(),
        Err(_) if cancelled => "Compacting stopped. The conversation is unchanged.".to_owned(),
        Err(error) => {
            tracing::warn!(error = %crate::redact::redact(&format!("{error:#}")), "compaction failed");
            "Compacting failed. The conversation is unchanged.".to_owned()
        }
    }
}

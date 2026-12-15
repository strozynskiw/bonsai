//! Component-by-component state setup used by engine persistence tests.
use super::signatures::{agent_state_signatures, self_review_signature, verification_signature};
use super::{AgentStateSignatures, AgentStateSnapshot};
use crate::storage::{SessionId, Storage};

pub(crate) async fn persist_agent_state(
    storage: &Storage,
    session_id: SessionId,
    snapshot: &AgentStateSnapshot,
    signatures: &mut AgentStateSignatures,
) {
    let next = agent_state_signatures(snapshot);
    let mut writer = AgentStatePersistence {
        storage,
        session_id,
        snapshot,
        previous: signatures,
        next,
    };
    writer.context().await;
    writer.controls().await;
    writer.usage().await;
    writer.verification().await;
    writer.self_review().await;
    writer.episodes().await;
}

struct AgentStatePersistence<'a> {
    storage: &'a Storage,
    session_id: SessionId,
    snapshot: &'a AgentStateSnapshot,
    previous: &'a mut AgentStateSignatures,
    next: AgentStateSignatures,
}

impl AgentStatePersistence<'_> {
    async fn context(&mut self) {
        let session_id = self.session_id;
        let context_signature = self.next.context;
        if context_signature != self.previous.context
            || !self.snapshot.peer_delivery_receipts.is_empty()
        {
            match self
                .storage
                .replace_agent_context_snapshot(
                    session_id,
                    &self.snapshot.context,
                    &self.snapshot.read_evidence,
                    &self.snapshot.inspection_events,
                    &self.snapshot.peer_delivery_receipts,
                    (
                        &self.snapshot.tool_call_identities,
                        &self.snapshot.native_replay,
                    ),
                )
                .await
            {
                Ok(()) => self.previous.context = context_signature,
                Err(err) => tracing::warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to persist agent context snapshot"
                ),
            }
        }
    }
    async fn controls(&mut self) {
        let session_id = self.session_id;
        let context_control_signature = self.next.context_controls;
        if context_control_signature != self.previous.context_controls {
            match self
                .storage
                .replace_context_control_snapshot(
                    session_id,
                    &self.snapshot.controls,
                    &self.snapshot.sources,
                    &self.snapshot.source_stable_ids,
                )
                .await
            {
                Ok(()) => self.previous.context_controls = context_control_signature,
                Err(err) => tracing::warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to persist context controls"
                ),
            }
            if let Err(err) = self
                .storage
                .sync_compaction_events_ledger(session_id, &self.snapshot.compaction_events)
                .await
            {
                tracing::warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to persist compaction events"
                );
            }
        }
    }
    async fn usage(&mut self) {
        let session_id = self.session_id;
        let usage_signature = self.next.usage;
        if usage_signature != self.previous.usage {
            let usage_result = self
                .storage
                .update_session_usage_totals(session_id, &self.snapshot.usage)
                .await;
            let turns_result = self
                .storage
                .sync_usage_turns_snapshot(session_id, &self.snapshot.usage_turns)
                .await;
            match (usage_result, turns_result) {
                (Ok(()), Ok(())) => self.previous.usage = usage_signature,
                (Err(err), _) => tracing::warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to persist usage totals"
                ),
                (_, Err(err)) => tracing::warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to persist usage turns"
                ),
            }
        }
    }
    async fn verification(&mut self) {
        let session_id = self.session_id;
        let verification_signature = verification_signature(&self.snapshot.verification_runs);
        if verification_signature != self.previous.verification {
            match self
                .storage
                .replace_verification_runs_snapshot(session_id, &self.snapshot.verification_runs)
                .await
            {
                Ok(()) => self.previous.verification = verification_signature,
                Err(err) => tracing::warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to persist verification runs"
                ),
            }
        }
    }
    async fn self_review(&mut self) {
        let session_id = self.session_id;
        let self_review_signature = self_review_signature(&self.snapshot.self_review_runs);
        if self_review_signature != self.previous.self_review {
            match self
                .storage
                .replace_self_review_runs_snapshot(session_id, &self.snapshot.self_review_runs)
                .await
            {
                Ok(()) => self.previous.self_review = self_review_signature,
                Err(err) => tracing::warn!(
                    session_id = %session_id,
                    error = %err,
                    "failed to persist self-review runs"
                ),
            }
        }
    }
    async fn episodes(&mut self) {
        let session_id = self.session_id;
        // Episodes persist only when the feature is wired (`self.snapshot.episodes` is
        // `Some`); a disabled session leaves the episode tables entirely alone.
        if let Some(episodes) = self.snapshot.episodes.as_deref() {
            let episodes_signature = self.next.episodes;
            if episodes_signature != self.previous.episodes {
                match self
                    .storage
                    .replace_episodes_snapshot(session_id, episodes)
                    .await
                {
                    Ok(()) => self.previous.episodes = episodes_signature,
                    Err(err) => tracing::warn!(
                        session_id = %session_id,
                        error = %err,
                        "failed to persist episodes"
                    ),
                }
            }
        }
    }
}

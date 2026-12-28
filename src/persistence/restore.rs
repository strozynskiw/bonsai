//! Restore durable engine history, ledgers and episode identity in order.
use crate::agent::Agent;
use crate::storage::SessionSnapshot;

pub(crate) async fn restore_agent_state(agent: &mut Agent, snapshot: &SessionSnapshot) {
    agent.read_folders().restore(&snapshot.read_folders);
    if snapshot.context_messages.is_empty() {
        agent
            .restore_persisted_text_history(&snapshot.message_history)
            .await;
    } else {
        agent
            .restore_persisted_context_messages_with_ids(
                snapshot.context_messages.clone(),
                snapshot.context_message_ids.clone(),
            )
            .await;
    }
    agent.restore_context_controls(
        snapshot.context_controls.clone(),
        snapshot.context_sources.clone(),
        snapshot.context_source_stable_ids.clone(),
    );
    agent.restore_tool_call_identities(&snapshot.tool_call_identities);
    // Runtime snapshots are validated before a durable resume switch. Retain
    // parse/validation detail if an internally constructed snapshot is invalid;
    // absent native data remains absent rather than guessing by visible text.
    if let Err(error) = agent.restore_native_replay(&snapshot.native_replay) {
        tracing::error!(session_id = %snapshot.summary.id, error = %format!("{error:#}"),
            "failed to restore native response replay");
    }
    agent
        .restore_read_evidence(snapshot.read_evidence.clone())
        .await;
    agent.restore_inspection_events(snapshot.inspection_events.clone());
    agent.restore_compaction_events(snapshot.compaction_events.clone());
    agent.restore_usage_totals(
        snapshot.summary.prompt_token_count.max(0) as u64,
        snapshot.summary.completion_token_count.max(0) as u64,
        crate::storage::decode_cost_micros(snapshot.summary.cost_micros),
        crate::storage::decode_cost_micros(snapshot.summary.no_cache_cost_micros),
        crate::storage::decode_input_cache_usage(
            snapshot.summary.cache_read_input_token_count,
            snapshot.summary.cache_creation_input_token_count,
            snapshot.summary.cache_measured_input_token_count,
        ),
    );
    agent.restore_usage_turns(snapshot.usage_turns.clone());
    agent.restore_verification_runs(snapshot.verification_runs.clone());
    // The working tree may have changed while the session was offline.
    // Rebind only the latest verdict. Earlier runs are historical evidence.
    if let Some((index, run)) = snapshot.verification_runs.iter().enumerate().next_back()
        && matches!(
            run.status,
            crate::verification::VerificationRunStatus::Passed
                | crate::verification::VerificationRunStatus::Unstable
        )
    {
        agent.revalidate_verification_for_delivery(index).await;
    }
    agent.restore_self_review_runs(snapshot.self_review_runs.clone());
    // Start the restored request beyond all historical checks and reviews.
    if let Some(issue) = &snapshot.native_replay.pending_issue {
        agent.restore_pending_issue(issue);
    }
    // After context messages/ids and controls/sources, so active-span
    // validation can run against the restored stable ids.
    agent.restore_episodes(snapshot.episodes.clone());
}

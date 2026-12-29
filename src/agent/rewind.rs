use super::*;
use crate::recovery::rewind::RewindJournal;

#[derive(Debug, Default)]
pub(super) struct TurnCheckpointState {
    active: Option<(i64, RewindJournal)>,
}

impl Agent {
    pub(super) fn clear_active_checkpoint(&mut self) {
        self.rewind.active = None;
    }

    pub(super) async fn checkpoint_before_prompt(&mut self, input: &UserInput, sink: &SharedSink) {
        let Some(position) = input.checkpoint_position else {
            return;
        };
        let Some(storage) = self.session_storage.as_ref() else {
            return;
        };
        let Some(session) = self.parent_session_id() else {
            return;
        };
        let prompt = if input.text.trim().is_empty() && input.has_images() {
            "Image message"
        } else {
            &input.text
        };
        match storage
            .begin_turn_checkpoint(
                session,
                &self.project_root,
                position,
                prompt,
                &self.context_message_snapshot(),
                self.episodes_snapshot().as_deref(),
            )
            .await
        {
            Ok(id) => self.rewind.active = Some((id, RewindJournal::default())),
            Err(_) => {
                self.rewind.active = None;
                sink.status(
                    "Turn checkpoint not saved. This turn is unavailable in /rewind. Run /doctor.",
                );
            }
        }
    }

    pub(super) fn rewind_journal(&self) -> Option<RewindJournal> {
        self.rewind
            .active
            .as_ref()
            .map(|(_, journal)| journal.clone())
    }

    /// Chat and Run checks share the same rewind warning. Sinks can save
    /// status lines to the transcript, so never forward database diagnostics.
    pub(super) async fn persist_turn_checkpoint(&self, sink: &SharedSink) {
        let (Some(storage), Some((id, journal))) = (&self.session_storage, &self.rewind.active)
        else {
            return;
        };
        let Ok(snapshot) = journal.snapshot() else {
            sink.status("Code checkpoint not saved. The /rewind journal is unavailable. Review edits on disk.");
            return;
        };
        if storage
            .finish_turn_checkpoint(*id, &snapshot)
            .await
            .is_err()
        {
            sink.status("Code checkpoint not saved. Review edits on disk before using /rewind. Run /doctor.");
        }
    }

    pub(crate) async fn rewind_is_idle(&self) -> bool {
        !self.has_active_subagent_runs()
            && !self.background_tasks.has_running().await
            && !self.terminals.has_running().await
            && self.goal.active_run_lease().await.is_none()
    }

    pub(crate) async fn invalidate_after_code_rewind(&mut self) {
        self.forget_completion_effects();
        self.clear_rewind_read_state().await;
        self.push_harness_note("The operator rewound workspace files. Re-read files before relying on earlier observations or verification.");
    }

    async fn clear_rewind_read_state(&mut self) {
        self.rewind.active = None;
        self.read_tracker.clear().await;
        self.read_evidence.inspection_events.clear();
        self.read_evidence.mention_read_evidence.clear();
        self.read_evidence.delegated_read_evidence.clear();
        self.read_evidence.delegated_overlap_advised.clear();
        self.refresh_stale_read_advisory();
    }

    pub(crate) async fn restore_checkpoint_conversation(
        &mut self,
        checkpoint: ContextMessageSnapshot,
        episodes: crate::storage::CheckpointEpisodes,
    ) {
        self.rewind.active = None;
        // History changes are not a refund. Keep usage totals and task evidence
        // while clearing request-local state and provider replay bindings.
        self.reset_for_hard_boundary().await;
        self.tool_call_identities.clear();
        self.native_replay.clear();
        self.restore_context_messages_with_ids_inner(checkpoint.messages, checkpoint.ids);
        self.restore_context_controls(HashMap::new(), episodes.sources, episodes.source_ids);
        self.restore_episodes(episodes.ledger);
        self.restore_recall_pages();
        self.refresh_system_context_message();
        self.rebuild_recalled_memory_from_messages();
        self.clear_rewind_read_state().await;
        self.push_harness_note("The operator rewound the conversation. Re-read files before relying on earlier observations or verification.");
    }
}

//! Atomic snapshot transactions and ordered component writes.
use anyhow::Result;
use sqlx::{Sqlite, Transaction};

use super::signatures::{agent_state_signatures, usage_state_signature};
use super::{
    AgentStateSnapshot, SessionSnapshotData, SessionSnapshotSignatures, plan_signature,
    todo_signature, transcript_signature,
};
use crate::storage::{PeerDeliveryConsumer, SessionId, SessionKind, Storage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnapshotGroup {
    Transcript,
    Plan,
    Todos,
    Context,
    ContextControls,
    Usage,
    Verification,
    SelfReview,
    Episodes,
    ReadFolders,
}

const GROUP_ORDER: [SnapshotGroup; 10] = [
    SnapshotGroup::Transcript,
    SnapshotGroup::Plan,
    SnapshotGroup::Todos,
    SnapshotGroup::Context,
    SnapshotGroup::ContextControls,
    SnapshotGroup::Usage,
    SnapshotGroup::Verification,
    SnapshotGroup::SelfReview,
    SnapshotGroup::Episodes,
    SnapshotGroup::ReadFolders,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SnapshotWriteOutcome {
    pub(crate) signatures: SessionSnapshotSignatures,
    pub(crate) changed: bool,
}

#[derive(Debug)]
pub(crate) struct SessionSnapshotWriter<'a> {
    storage: &'a Storage,
    session_id: SessionId,
    terminal_verification: Option<u64>,
}

impl<'a> SessionSnapshotWriter<'a> {
    pub(crate) fn new(storage: &'a Storage, session_id: SessionId) -> Self {
        Self {
            storage,
            session_id,
            terminal_verification: None,
        }
    }

    pub(super) fn with_terminal_verification(mut self, signature: Option<u64>) -> Self {
        self.terminal_verification = signature;
        self
    }

    pub(crate) async fn persist(
        &self,
        snapshot: SessionSnapshotData<'_>,
        previous: SessionSnapshotSignatures,
    ) -> Result<SnapshotWriteOutcome> {
        self.persist_with_checkpoint(snapshot, previous, |_| Ok(()))
            .await
    }

    pub(super) async fn persist_with_checkpoint(
        &self,
        snapshot: SessionSnapshotData<'_>,
        previous: SessionSnapshotSignatures,
        mut checkpoint: impl FnMut(SnapshotGroup) -> Result<()>,
    ) -> Result<SnapshotWriteOutcome> {
        let Some(promotion) = self.classify(&snapshot).await? else {
            return Ok(SnapshotWriteOutcome {
                signatures: previous,
                changed: false,
            });
        };
        let mut changes = SnapshotChanges::new(&snapshot, previous);
        if let Some(signature) = self.terminal_verification {
            changes
                .groups
                .retain(|group| *group != SnapshotGroup::Verification);
            changes.next.verification = signature;
        }
        if changes.groups.is_empty() {
            return Ok(SnapshotWriteOutcome {
                signatures: changes.next,
                changed: false,
            });
        }
        let signatures = changes.next;
        self.storage
            .with_session_snapshot_tx("session snapshot batch", async move |tx, now| {
                if matches!(promotion, Promotion::Task) {
                    self.storage
                        .promote_task_session_in_tx(tx, self.session_id)
                        .await?;
                }
                let mut writer = SnapshotTransaction {
                    storage: self.storage,
                    session_id: self.session_id,
                    tx,
                    now,
                };
                for group in &changes.groups {
                    if matches!(
                        writer.persist_group(*group, &snapshot, &changes).await?,
                        GroupWrite::Applied
                    ) {
                        checkpoint(*group)?;
                    }
                }
                Ok(())
            })
            .await?;
        Ok(SnapshotWriteOutcome {
            signatures,
            changed: true,
        })
    }

    async fn classify(&self, snapshot: &SessionSnapshotData<'_>) -> Result<Option<Promotion>> {
        let kind = self.storage.session_kind(self.session_id).await?;
        if snapshot.meaningful_activity(kind) {
            return Ok(Some(Promotion::Task));
        }
        if kind == SessionKind::Task {
            return Ok(Some(Promotion::Preserve));
        }
        if let Some(diagnostic) = snapshot.latest_diagnostic() {
            self.storage
                .record_lifecycle_diagnostic(self.session_id, diagnostic)
                .await?;
        }
        Ok(None)
    }
}

#[derive(Debug, Clone, Copy)]
enum Promotion {
    Task,
    Preserve,
}

#[derive(Debug, Clone, Copy)]
enum GroupWrite {
    Applied,
    Skipped,
}

#[derive(Debug)]
struct SnapshotChanges {
    previous: SessionSnapshotSignatures,
    next: SessionSnapshotSignatures,
    groups: Vec<SnapshotGroup>,
}

impl SnapshotChanges {
    fn new(snapshot: &SessionSnapshotData<'_>, previous: SessionSnapshotSignatures) -> Self {
        let agent = snapshot.agent.map(agent_state_signatures);
        let fallback_usage = snapshot
            .fallback_usage
            .map(|usage| usage_state_signature(usage.usage, &usage.turns));
        let next = SessionSnapshotSignatures {
            transcript: transcript_signature(snapshot.transcript),
            plan: plan_signature(snapshot.plan),
            todo: todo_signature(snapshot.todos),
            context: agent.map_or(previous.context, |value| value.context),
            context_controls: agent
                .map_or(previous.context_controls, |value| value.context_controls),
            usage: agent
                .map(|value| value.usage)
                .or(fallback_usage)
                .unwrap_or(previous.usage),
            verification: agent.map_or(previous.verification, |value| value.verification),
            self_review: agent.map_or(previous.self_review, |value| value.self_review),
            read_folders: agent.map_or(previous.read_folders, |value| value.read_folders),
            episodes: if snapshot
                .agent
                .and_then(AgentStateSnapshot::episodes)
                .is_some()
            {
                agent.map_or(previous.episodes, |value| value.episodes)
            } else {
                previous.episodes
            },
        };
        let mut changes = Self {
            previous,
            next,
            groups: Vec::new(),
        };
        changes.groups = GROUP_ORDER
            .into_iter()
            .filter(|group| {
                changes.content_changed(*group)
                    || matches!(group, SnapshotGroup::Transcript)
                        && !snapshot.ui_peer_delivery_receipts.is_empty()
                    || matches!(group, SnapshotGroup::Context)
                        && !snapshot.agent_peer_delivery_receipts.is_empty()
            })
            .collect();
        changes
    }

    fn content_changed(&self, group: SnapshotGroup) -> bool {
        let (before, after) = (&self.previous, &self.next);
        match group {
            SnapshotGroup::Transcript => before.transcript != after.transcript,
            SnapshotGroup::Plan => before.plan != after.plan,
            SnapshotGroup::Todos => before.todo != after.todo,
            SnapshotGroup::Context => before.context != after.context,
            SnapshotGroup::ContextControls => before.context_controls != after.context_controls,
            SnapshotGroup::Usage => before.usage != after.usage,
            SnapshotGroup::Verification => before.verification != after.verification,
            SnapshotGroup::SelfReview => before.self_review != after.self_review,
            SnapshotGroup::Episodes => before.episodes != after.episodes,
            SnapshotGroup::ReadFolders => before.read_folders != after.read_folders,
        }
    }
}

struct SnapshotTransaction<'storage, 'tx, 'connection> {
    storage: &'storage Storage,
    session_id: SessionId,
    tx: &'tx mut Transaction<'connection, Sqlite>,
    now: i64,
}

impl SnapshotTransaction<'_, '_, '_> {
    async fn persist_group(
        &mut self,
        group: SnapshotGroup,
        snapshot: &SessionSnapshotData<'_>,
        changes: &SnapshotChanges,
    ) -> Result<GroupWrite> {
        match group {
            SnapshotGroup::Transcript => self.transcript(snapshot, changes).await?,
            SnapshotGroup::Plan => {
                self.storage
                    .replace_plan_snapshot_in_tx(self.tx, self.session_id, snapshot.plan, self.now)
                    .await?
            }
            SnapshotGroup::Todos => {
                self.storage
                    .replace_todos_snapshot_in_tx(
                        self.tx,
                        self.session_id,
                        snapshot.todos,
                        self.now,
                    )
                    .await?
            }
            SnapshotGroup::Usage => return self.usage(snapshot).await,
            SnapshotGroup::Context => return self.context(snapshot).await,
            SnapshotGroup::ContextControls => return self.controls(snapshot).await,
            SnapshotGroup::Verification => return self.verification(snapshot).await,
            SnapshotGroup::SelfReview => return self.self_review(snapshot).await,
            SnapshotGroup::Episodes => return self.episodes(snapshot).await,
            SnapshotGroup::ReadFolders => return self.read_folders(snapshot).await,
        }
        Ok(GroupWrite::Applied)
    }

    async fn transcript(
        &mut self,
        snapshot: &SessionSnapshotData<'_>,
        changes: &SnapshotChanges,
    ) -> Result<()> {
        if changes.content_changed(SnapshotGroup::Transcript) {
            self.storage
                .replace_transcript_snapshot_in_tx(
                    self.tx,
                    self.session_id,
                    snapshot.transcript,
                    self.now,
                )
                .await?;
        }
        if !snapshot.ui_peer_delivery_receipts.is_empty() {
            self.storage
                .acknowledge_peer_deliveries_in_tx(
                    self.tx,
                    self.session_id,
                    PeerDeliveryConsumer::Ui,
                    snapshot.ui_peer_delivery_receipts,
                    self.now,
                )
                .await?;
        }
        Ok(())
    }

    async fn context(&mut self, snapshot: &SessionSnapshotData<'_>) -> Result<GroupWrite> {
        let Some(agent) = snapshot.agent else {
            return Ok(GroupWrite::Skipped);
        };
        self.storage
            .replace_context_snapshot_in_tx(self.tx, self.session_id, agent.context(), self.now)
            .await?;
        self.storage
            .replace_tool_call_identities_in_tx(
                self.tx,
                self.session_id,
                agent.tool_call_identities(),
            )
            .await?;
        self.storage
            .replace_native_replay_in_tx(self.tx, self.session_id, agent.native_replay())
            .await?;
        self.storage
            .replace_read_evidence_snapshot_in_tx(
                self.tx,
                self.session_id,
                agent.read_evidence(),
                self.now,
            )
            .await?;
        self.storage
            .replace_inspection_events_snapshot_in_tx(
                self.tx,
                self.session_id,
                agent.inspection_events(),
                self.now,
            )
            .await?;
        if !snapshot.agent_peer_delivery_receipts.is_empty() {
            self.storage
                .acknowledge_peer_deliveries_in_tx(
                    self.tx,
                    self.session_id,
                    PeerDeliveryConsumer::Agent,
                    snapshot.agent_peer_delivery_receipts,
                    self.now,
                )
                .await?;
        }
        Ok(GroupWrite::Applied)
    }

    async fn controls(&mut self, snapshot: &SessionSnapshotData<'_>) -> Result<GroupWrite> {
        let Some(agent) = snapshot.agent else {
            return Ok(GroupWrite::Skipped);
        };
        self.storage
            .replace_context_control_snapshot_in_tx(
                self.tx,
                self.session_id,
                agent.controls(),
                agent.sources(),
                agent.source_stable_ids(),
                self.now,
            )
            .await?;
        self.storage
            .sync_compaction_events_ledger_in_tx(
                self.tx,
                self.session_id,
                agent.compaction_events(),
                self.now,
            )
            .await?;
        Ok(GroupWrite::Applied)
    }

    async fn usage(&mut self, snapshot: &SessionSnapshotData<'_>) -> Result<GroupWrite> {
        let (usage, turns) = if let Some(agent) = snapshot.agent {
            (agent.usage(), agent.usage_turns())
        } else if let Some(usage) = snapshot.fallback_usage {
            // A busy UI can still be showing the pre-delegation report when
            // the engine has already checkpointed a child's billed turns.
            let latest: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(seq), 0) FROM usage_turns WHERE session_id = ?",
            )
            .bind(self.session_id.as_i64())
            .fetch_one(&mut **self.tx)
            .await?;
            if latest > usage.turns.last().map_or(0, |turn| turn.seq as i64) {
                return Ok(GroupWrite::Skipped);
            }
            (&usage.usage, usage.turns.as_slice())
        } else {
            return Ok(GroupWrite::Skipped);
        };
        self.storage
            .update_session_usage_in_tx(self.tx, self.session_id, usage, self.now)
            .await?;
        self.storage
            .sync_usage_turns_snapshot_in_tx(self.tx, self.session_id, turns, self.now)
            .await?;
        Ok(GroupWrite::Applied)
    }

    async fn verification(&mut self, snapshot: &SessionSnapshotData<'_>) -> Result<GroupWrite> {
        let Some(agent) = snapshot.agent else {
            return Ok(GroupWrite::Skipped);
        };
        self.storage
            .replace_verification_runs_snapshot_in_tx(
                self.tx,
                self.session_id,
                agent.verification_runs(),
                self.now,
            )
            .await?;
        Ok(GroupWrite::Applied)
    }

    async fn self_review(&mut self, snapshot: &SessionSnapshotData<'_>) -> Result<GroupWrite> {
        let Some(agent) = snapshot.agent else {
            return Ok(GroupWrite::Skipped);
        };
        self.storage
            .replace_self_review_runs_snapshot_in_tx(
                self.tx,
                self.session_id,
                agent.self_review_runs(),
                self.now,
            )
            .await?;
        Ok(GroupWrite::Applied)
    }

    async fn read_folders(&mut self, snapshot: &SessionSnapshotData<'_>) -> Result<GroupWrite> {
        let Some(agent) = snapshot.agent else {
            return Ok(GroupWrite::Skipped);
        };
        self.storage
            .replace_read_folders_in_tx(self.tx, self.session_id, agent.read_folders(), self.now)
            .await?;
        Ok(GroupWrite::Applied)
    }

    async fn episodes(&mut self, snapshot: &SessionSnapshotData<'_>) -> Result<GroupWrite> {
        let Some(episodes) = snapshot.agent.and_then(AgentStateSnapshot::episodes) else {
            return Ok(GroupWrite::Skipped);
        };
        self.storage
            .replace_episodes_snapshot_in_tx(self.tx, self.session_id, episodes, self.now)
            .await?;
        Ok(GroupWrite::Applied)
    }
}

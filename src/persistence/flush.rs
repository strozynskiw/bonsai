//! Serialized, generation-checked snapshot writes shared by every surface.
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use tokio::sync::MutexGuard;

use super::writer::SessionSnapshotWriter;
use super::{SessionSnapshotData, SessionSnapshotSignatures, SnapshotWriteOutcome};
use crate::storage::{SessionId, Storage, TaskOutcome, TaskRun, TaskRunId, TaskTerminalReason};
use crate::util::sync::RecoverLock;

// Every optional snapshot acquires this write lock before reading the session's
// generation. A superseded worker can never land after a newer committed write.
static WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
type SnapshotKey = (PathBuf, SessionId);
#[derive(Debug, Default, Clone, Copy)]
struct Generation {
    number: u64,
    // A terminal task persists only verification. Its signature protects
    // that group on the current pending frame, including a late callback.
    terminal_verification: Option<u64>,
}

static GENERATIONS: LazyLock<Mutex<HashMap<SnapshotKey, Generation>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// A snapshot intent binds its database, session and generation before capture.
#[derive(Debug, Clone)]
pub(crate) struct SnapshotTicket {
    storage: Storage,
    stamp: SnapshotStamp,
}

/// Completion evidence carries only an epoch, without retaining write resources.
#[derive(Debug, Clone)]
pub(crate) struct SnapshotStamp {
    key: SnapshotKey,
    generation: u64,
}

impl SnapshotStamp {
    /// Whether a completion still belongs to the newest intent.
    pub(crate) fn is_current(&self) -> bool {
        self.current().is_some()
    }

    fn current(&self) -> Option<Generation> {
        GENERATIONS
            .lock()
            .recover()
            .get(&self.key)
            .copied()
            .filter(|current| current.number == self.generation)
    }

    /// The task may have committed between a frame write and its UI callback.
    pub(crate) fn terminal_verification(&self) -> Option<u64> {
        self.current()?.terminal_verification
    }
}

impl SnapshotTicket {
    /// Begin an intent, superseding older queued work for this session.
    pub(crate) fn new(storage: &Storage, session_id: SessionId) -> Self {
        let key = (storage.db_path().to_path_buf(), session_id);
        let generation = {
            let mut generations = GENERATIONS.lock().recover();
            let generation = generations.entry(key.clone()).or_default();
            generation.number = generation.number.saturating_add(1);
            generation.terminal_verification = None;
            generation.number
        };
        Self {
            storage: storage.clone(),
            stamp: SnapshotStamp { key, generation },
        }
    }

    /// The session this intent is allowed to write.
    pub(crate) fn session_id(&self) -> SessionId {
        self.stamp.key.1
    }

    /// Own completion evidence independently of the capture/write resources.
    pub(crate) fn stamp(&self) -> SnapshotStamp {
        self.stamp.clone()
    }

    /// Acquire the write lock, then check the per-session generation.
    /// A superseded intent returns without opening a snapshot transaction.
    pub(crate) async fn lock(&self) -> Option<SnapshotWriteGuard<'_>> {
        self.lock_frame()
            .await
            .filter(|guard| guard.terminal_verification.is_none())
    }

    /// A frame may still own the latest transcript, receipts and context even
    /// after a task committed more recent checks. Preserve only those checks.
    pub(crate) async fn lock_frame(&self) -> Option<SnapshotWriteGuard<'_>> {
        let mut guard = self.lock_required().await;
        guard.terminal_verification = self.stamp.current()?.terminal_verification;
        Some(guard)
    }

    /// Rewinds, terminal usage writes and foreground worker checkpoints
    /// must finish even when a newer periodic frame is queued. Their owners
    /// exclude another run for the session until the write returns.
    pub(crate) async fn lock_required(&self) -> SnapshotWriteGuard<'_> {
        SnapshotWriteGuard {
            storage: &self.storage,
            session_id: self.session_id(),
            _guard: WRITE_LOCK.lock().await,
            terminal_verification: None,
        }
    }

    /// Run off-frame capture and flushing with this exact intent owned by the task.
    ///
    /// # Panics
    /// Panics outside a Tokio runtime, matching `tokio::spawn`.
    pub(crate) fn spawn<F, Fut, T>(self, capture: F) -> tokio::task::JoinHandle<T>
    where
        F: FnOnce(Self) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        tokio::spawn(async move { capture(self).await })
    }
}

/// Serialize terminal evidence with periodic snapshots. Only a winning
/// transition protects the check rows, and only for the owning session.
/// A frame already holding the lock must finish before this transaction.
///
/// # Errors
/// Returns the task or verification error without advancing the generation.
pub(crate) async fn finish_task(
    storage: &Storage,
    session_id: SessionId,
    task: TaskRunId,
    outcome: TaskOutcome,
    reason: Option<&TaskTerminalReason>,
    runs: &[crate::verification::VerificationRunRecord],
) -> anyhow::Result<TaskRun> {
    let _guard = WRITE_LOCK.lock().await;
    let (stored, updated) = storage
        .finish_task_run_with_checks(task, outcome, reason, session_id, runs)
        .await?;
    if updated {
        // Keep the frame's other groups eligible for their original write.
        // Never hold the generation mutex across serialization or SQLite.
        let key = (storage.db_path().to_path_buf(), session_id);
        let signature = super::signatures::verification_signature(runs);
        if let Some(current) = GENERATIONS.lock().recover().get_mut(&key) {
            current.terminal_verification = Some(signature);
        }
    }
    Ok(stored)
}

/// A validated intent retains the write lock throughout its snapshot transaction.
#[derive(Debug)]
pub(crate) struct SnapshotWriteGuard<'a> {
    storage: &'a Storage,
    session_id: SessionId,
    _guard: MutexGuard<'static, ()>,
    terminal_verification: Option<u64>,
}

impl SnapshotWriteGuard<'_> {
    /// Persist usage without rewriting the transcript or agent context.
    pub(crate) async fn persist_usage_checkpoint(
        &self,
        totals: crate::agent::UsageTotals,
        turns: &[crate::agent::UsageTurn],
        stable_prefix: usize,
    ) -> anyhow::Result<()> {
        self.storage
            .with_session_snapshot_tx("usage checkpoint", async |tx, now| {
                self.storage
                    .update_session_usage_in_tx(tx, self.session_id, &totals, now)
                    .await?;
                self.storage
                    .sync_usage_checkpoint_in_tx(tx, self.session_id, turns, stable_prefix, now)
                    .await
            })
            .await
    }

    /// Save the engine and, when provided by the owning surface, its transcript.
    /// Foreground delegation progress leaves all surface groups untouched.
    pub(crate) async fn persist_agent_checkpoint(
        &self,
        agent: &super::AgentStateSnapshot,
        transcript: Option<&[crate::protocol::TranscriptItem]>,
    ) -> anyhow::Result<()> {
        let plan = crate::plan::PlanDoc::default();
        let data = SessionSnapshotData {
            transcript: transcript.unwrap_or_default(),
            plan: &plan,
            todos: &[],
            agent: Some(agent),
            fallback_usage: None,
            ui_peer_delivery_receipts: &[],
            agent_peer_delivery_receipts: agent.peer_delivery_receipts(),
        };
        let unchanged_surface = SessionSnapshotSignatures {
            transcript: if transcript.is_some() {
                SessionSnapshotSignatures::default().transcript
            } else {
                super::transcript_signature(data.transcript)
            },
            plan: super::plan_signature(data.plan),
            todo: super::todo_signature(data.todos),
            ..Default::default()
        };
        self.persist(data, unchanged_surface).await?;
        Ok(())
    }

    /// Persist the snapshot groups and matching delivery receipts atomically.
    ///
    /// # Errors
    /// Returns storage/serialization errors from the snapshot transaction.
    pub(crate) async fn persist(
        &self,
        snapshot: SessionSnapshotData<'_>,
        previous: SessionSnapshotSignatures,
    ) -> anyhow::Result<SnapshotWriteOutcome> {
        SessionSnapshotWriter::new(self.storage, self.session_id)
            .with_terminal_verification(self.terminal_verification)
            .persist(snapshot, previous)
            .await
    }
}

#[cfg(test)]
pub(crate) async fn write_lock_for_tests() -> MutexGuard<'static, ()> {
    WRITE_LOCK.lock().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn generations_are_scoped_to_both_database_and_session() {
        let project = tempfile::TempDir::new().unwrap();
        let first = Storage::open_at(project.path().join("first.db"))
            .await
            .unwrap();
        let second = Storage::open_at(project.path().join("second.db"))
            .await
            .unwrap();
        let session = SessionId::from_raw(17);
        let other_session = SessionId::from_raw(18);
        let older = SnapshotTicket::new(&first, session).stamp();
        let independent_session = SnapshotTicket::new(&first, other_session).stamp();
        let independent_database = SnapshotTicket::new(&second, session).stamp();
        let current = SnapshotTicket::new(&first, session).stamp();
        assert!(!older.is_current());
        assert!(current.is_current());
        assert!(independent_session.is_current());
        assert!(independent_database.is_current());
    }
}

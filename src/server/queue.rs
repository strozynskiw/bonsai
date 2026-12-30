//! Durable first-message scheduling on the same pool and controller as HTTP.
use super::{
    controller::{GoalControl, MessageIntent, SessionMode},
    pool::{AgentPool, Isolation, PoolError},
};
use crate::{
    storage::{QueuedStartRecord, SessionRunSelection},
    tool::ApprovalLevel,
    yolo::YoloMode,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Weak, atomic::Ordering},
    time::Duration,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub(super) const START_GOAL: &str = "Start working on the current goal.";

/// Immutable execution choices, persisted before a start is acknowledged.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StartSpec {
    pub text: String,
    // Preserve the serialized identity of older, text-only receipts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<crate::protocol::ImageReference>,
    pub goal: bool,
    pub mode: SessionMode,
    pub isolation: Isolation,
    pub max_autonomy: String,
    pub selection: SessionRunSelection,
}
impl StartSpec {
    fn prompt(&self) -> &str {
        if self.goal { START_GOAL } else { &self.text }
    }
    pub(crate) fn maximum(&self) -> Result<ApprovalLevel> {
        ApprovalLevel::parse(&self.max_autonomy)
            .filter(|level| level.label() == self.max_autonomy)
            .context("Unknown queued approval level")
    }
}

/// Public projection deliberately excludes the authorization reference.
pub(crate) fn project(entry: &QueuedStartRecord) -> Result<serde_json::Value> {
    let spec: StartSpec = serde_json::from_str(&entry.payload_json)?;
    let preview = if !spec.images.is_empty() && spec.text.trim().is_empty() {
        "Image message"
    } else {
        &spec.text
    };
    let text: String = preview.chars().take(1024).collect();
    let text_truncated = text.len() != preview.len();
    Ok(
        serde_json::json!({"id":entry.session_id.as_i64(),"queue_id":entry.id,
        "text":text,"text_truncated":text_truncated,"goal":spec.goal,"mode":spec.mode,"isolation":spec.isolation,
        "autonomy":spec.max_autonomy,"queued_at_ms":entry.queued_at_ms,
        "state":entry.state,"reason":entry.reason,"run_id":entry.run_id}),
    )
}

/// One supervisor per server, independent of browser lifetimes.
#[derive(Debug, Default)]
pub(crate) struct QueueSupervisor {
    pub(crate) wake: Arc<Notify>,
    stop: CancellationToken,
    task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}
impl QueueSupervisor {
    pub(crate) async fn stop(&self) {
        self.stop.cancel();
        let task = self
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}
impl Drop for QueueSupervisor {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(task) = self
            .task
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }
}

impl AgentPool {
    /// Recover pending intent without executing it, then supervise until shutdown.
    /// # Errors
    /// Fails if persisted queue state cannot be recovered.
    pub(crate) async fn start_queue(self: &Arc<Self>, default: YoloMode) -> Result<()> {
        {
            let task = self
                .queue
                .task
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ensure!(task.is_none(), "Start queue already supervised");
        }
        self.storage
            .hold_queued_starts(&self.root.to_string_lossy())
            .await?;
        let pool = Arc::downgrade(self);
        let wake = self.queue.wake.clone();
        let stop = self.queue.stop.clone();
        let mut task = self
            .queue
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *task = Some(tokio::spawn(supervise(pool, default, wake, stop)));
        Ok(())
    }

    async fn queue_actor_valid(&self, entry: &QueuedStartRecord) -> Result<bool> {
        Ok(self
            .storage
            .api_token(&entry.token_digest)
            .await?
            .is_some_and(|token| {
                token.workspace == self.root.to_string_lossy()
                    && token.scopes.iter().any(|scope| scope == "control")
                    && (token.sessions.is_empty()
                        || token.sessions.contains(&entry.session_id.as_i64()))
            }))
    }

    async fn hold_start(&self, entry: &QueuedStartRecord, reason: &str) -> Result<bool> {
        self.storage
            .set_queued_start_state(&entry.id, "held", Some(reason), None)
            .await?;
        Ok(false)
    }

    /// Called only under `commands`; returns whether capacity should be polled.
    async fn pump_start(&self, default: &YoloMode) -> Result<bool> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(false);
        }
        let root = self.root.to_string_lossy();
        let Some(entry) = self.storage.pending_starts(&root).await?.into_iter().next() else {
            return Ok(false);
        };
        if entry.state == "held" {
            return Ok(false);
        }
        let spec: StartSpec = serde_json::from_str(&entry.payload_json)?;
        let request = format!("queue:{}", entry.id);
        // A crash between command admission and the queue update must never replay.
        if let Some(command) = self
            .storage
            .server_command_with_images(entry.session_id, &request, spec.prompt(), &spec.images)
            .await?
        {
            self.storage
                .set_queued_start_state(&entry.id, "started", None, Some(&command.run_id))
                .await?;
            return Ok(true);
        }
        if !self.queue_actor_valid(&entry).await? {
            return self.hold_start(&entry, "authorization_changed").await;
        }
        let ceiling = self.storage.approval_level().await?.unwrap_or_default();
        let level = self
            .storage
            .session_approval_level(entry.session_id)
            .await?
            .unwrap_or(default.level())
            .min(ceiling);
        if level > spec.maximum()? {
            return self.hold_start(&entry, "autonomy_changed").await;
        }
        let summary = self
            .storage
            .session_summary(entry.session_id)
            .await?
            .context("Queued session disappeared")?;
        if summary.project_path != root
            || summary.provider_id != spec.selection.provider_id
            || summary.model != spec.selection.model
            || summary.reasoning != spec.selection.reasoning
            || !self.storage.start_queue_is_fresh(entry.session_id).await?
        {
            return self.hold_start(&entry, "session_changed").await;
        }
        // Placement, ownership, trust and engine construction remain the normal path.
        match self
            .resume_in(entry.session_id, &spec.selection, spec.isolation)
            .await
        {
            Ok(()) => {}
            Err(PoolError::Full | PoolError::CheckoutBusy | PoolError::SessionBusy) => {
                return Ok(true);
            }
            Err(_) if self.closed.load(Ordering::Acquire) => return Ok(false),
            Err(_) => return self.hold_start(&entry, "start_failed").await,
        }
        self.start_resumed(default, &entry, &spec, &request).await
    }
    async fn start_resumed(
        &self,
        default: &YoloMode,
        entry: &QueuedStartRecord,
        spec: &StartSpec,
        request: &str,
    ) -> Result<bool> {
        let controller = self
            .get(entry.session_id)
            .context("Queued controller disappeared")?;
        let ceiling = self.storage.approval_level().await?.unwrap_or_default();
        controller
            .refresh_autonomy(default.level(), ceiling)
            .await?;
        let maximum = spec.maximum()?;
        if controller
            .autonomy_level()
            .await
            .is_none_or(|level| level > maximum)
        {
            return self.hold_start(entry, "autonomy_changed").await;
        }
        if controller.is_busy().await {
            return self.hold_start(entry, "session_changed").await;
        }
        if !self.queue_actor_valid(entry).await? {
            return self.hold_start(entry, "authorization_changed").await;
        }
        if self.closed.load(Ordering::Acquire) {
            return Ok(false);
        }
        self.storage
            .set_queued_start_state(&entry.id, "starting", None, None)
            .await?;
        let start = self
            .issue_start(&controller, default, entry, spec, request, maximum)
            .await;
        match start {
            Ok(command) => {
                self.storage
                    .set_queued_start_state(&entry.id, "started", None, Some(&command.run_id))
                    .await?;
                Ok(true)
            }
            Err(_) if self.closed.load(Ordering::Acquire) => Ok(false),
            Err(_) => self.hold_start(entry, "start_failed").await,
        }
    }
    async fn issue_start(
        &self,
        controller: &super::controller::Controller,
        default: &YoloMode,
        entry: &QueuedStartRecord,
        spec: &StartSpec,
        request: &str,
        maximum: ApprovalLevel,
    ) -> Result<crate::storage::ServerCommand> {
        let images = self
            .storage
            .queued_images(entry.session_id, &spec.images)
            .await?;
        controller.set_mode(entry.session_id, spec.mode).await?;
        match self.storage.current_goal(entry.session_id).await? {
            None if spec.goal => {
                controller
                    .control_goal(entry.session_id, GoalControl::Set(spec.text.clone()))
                    .await?;
            }
            Some(goal) if spec.goal && goal.objective == spec.text => {
                if goal.state == crate::goal::GoalState::Paused {
                    controller
                        .control_goal(entry.session_id, GoalControl::Resume)
                        .await?;
                } else {
                    ensure!(
                        goal.state == crate::goal::GoalState::Active,
                        "Queued goal changed"
                    );
                }
            }
            Some(_) => anyhow::bail!("Queued goal changed"),
            None => {}
        }
        ensure!(
            self.queue_actor_valid(entry).await?,
            "Queued authorization changed"
        );
        let ceiling = self.storage.approval_level().await?.unwrap_or_default();
        controller
            .refresh_autonomy(default.level(), ceiling)
            .await?;
        ensure!(
            controller
                .autonomy_level()
                .await
                .is_some_and(|level| level <= maximum),
            "Queued approval level changed"
        );
        ensure!(
            !self.closed.load(Ordering::Acquire),
            "Server is shutting down"
        );
        let intent = if spec.goal {
            MessageIntent::QueuedGoal(&spec.text)
        } else {
            MessageIntent::Prompt
        };
        controller
            .admit_message(entry.session_id, request, spec.prompt(), intent, images)
            .await
    }
}

async fn supervise(
    pool: Weak<AgentPool>,
    default: YoloMode,
    wake: Arc<Notify>,
    stop: CancellationToken,
) {
    loop {
        let retry = {
            let Some(pool) = pool.upgrade() else {
                break;
            };
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                lock = pool.commands.lock() => {
                    let _lock = lock;
                    match pool.pump_start(&default).await {
                        Ok(retry) => retry,
                        Err(error) => { tracing::warn!(%error, "start queue waiting after storage failure"); true },
                    }
                }
            }
        };
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = wake.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(1)), if retry => {},
        }
    }
}

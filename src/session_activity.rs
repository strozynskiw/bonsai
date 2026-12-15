//! Session active-time ownership shared by interactive and headless runs.

use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{Result, bail};
use tokio::sync::Mutex;

use crate::storage::{SessionId, Storage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionActivity {
    pub(crate) active: bool,
    pub(crate) active_run_ms: u64,
}

#[derive(Debug, Default)]
struct ActivityState {
    owner: Option<SessionId>,
    next_claim: u64,
    main_runs: BTreeSet<u64>,
}

/// A foreground claim belongs to exactly one gate generation and session.
#[derive(Debug)]
pub(crate) struct ActivityClaim {
    id: u64,
    session_id: SessionId,
}

/// The claim and durable clock reading returned together at admission.
#[derive(Debug)]
pub(crate) struct MainActivity {
    pub(crate) claim: ActivityClaim,
    pub(crate) activity: SessionActivity,
}

/// Serializes one session's union-of-agent activity segment.
///
/// A segment is opened by the first main-agent run and remains open until both
/// that run and every registered subagent have finished. The owner is retained
/// through detached tails so a session rotation cannot attribute their time to
/// a replacement row.
#[derive(Debug, Clone)]
pub(crate) struct SessionActivityGate {
    storage: Storage,
    state: Arc<Mutex<ActivityState>>,
}

impl SessionActivityGate {
    pub(crate) fn new(storage: Storage) -> Self {
        Self {
            storage,
            state: Arc::new(Mutex::new(ActivityState::default())),
        }
    }

    /// Claim main-agent activity with an identity that can be released idempotently.
    pub(crate) async fn begin_main(&self, session_id: SessionId) -> Result<MainActivity> {
        let mut state = self.state.lock().await;
        let id = state
            .next_claim
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("session activity claim sequence exhausted"))?;
        let active_run_ms = match state.owner {
            Some(owner) if owner != session_id => {
                bail!("session activity is still owned by {owner}")
            }
            Some(owner) => self.storage.session_active_run_ms_now(owner).await?,
            None => {
                // No live claim/tail owns this segment. Reconcile here, under
                // the admission gate, so a replacement foreground run cannot
                // mark another live run's interval evidence as abandoned.
                if let Err(error) = self
                    .storage
                    .reconcile_open_task_run_timings(session_id)
                    .await
                {
                    tracing::warn!(%session_id, error = %format!("{error:#}"), "failed to reconcile abandoned task timing");
                }
                let elapsed = self.storage.begin_session_run(session_id).await?;
                state.owner = Some(session_id);
                elapsed
            }
        };
        state.next_claim = id;
        state.main_runs.insert(id);
        Ok(MainActivity {
            claim: ActivityClaim { id, session_id },
            activity: SessionActivity {
                active: true,
                active_run_ms,
            },
        })
    }

    /// Release only this claim. Retrying after a cancelled/failed write must not
    /// release a newer foreground run, including a newer run of the same session.
    pub(crate) async fn finish_main(
        &self,
        claim: &ActivityClaim,
        subagents_running: bool,
    ) -> Result<SessionActivity> {
        let mut state = self.state.lock().await;
        if state.owner != Some(claim.session_id) {
            return Ok(SessionActivity {
                active: false,
                active_run_ms: 0,
            });
        }
        state.main_runs.remove(&claim.id);
        self.reconcile_locked(&mut state, subagents_running).await
    }

    /// Reconcile authoritative subagent liveness after any runtime event.
    pub(crate) async fn reconcile(&self, subagents_running: bool) -> Result<SessionActivity> {
        let mut state = self.state.lock().await;
        self.reconcile_locked(&mut state, subagents_running).await
    }

    /// Whether an active interval still owns a session row.
    pub(crate) async fn is_active(&self) -> bool {
        self.state.lock().await.owner.is_some()
    }

    async fn reconcile_locked(
        &self,
        state: &mut ActivityState,
        subagents_running: bool,
    ) -> Result<SessionActivity> {
        let Some(owner) = state.owner else {
            return Ok(SessionActivity {
                active: false,
                active_run_ms: 0,
            });
        };
        if !state.main_runs.is_empty() || subagents_running {
            return Ok(SessionActivity {
                active: true,
                active_run_ms: self.storage.session_active_run_ms_now(owner).await?,
            });
        }

        let active_run_ms = self.storage.finish_session_run(owner).await?;
        state.owner = None;
        Ok(SessionActivity {
            active: false,
            active_run_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn detached_tail_keeps_one_persisted_union_segment_open() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let session_id = fixture.start_session().await;
        let gate = SessionActivityGate::new(fixture.storage.clone());

        let started = gate.begin_main(session_id).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let tail = gate.finish_main(&started.claim, true).await.unwrap();
        assert!(tail.active);
        assert!(tail.active_run_ms > started.activity.active_run_ms);

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let running = gate.reconcile(true).await.unwrap();
        assert!(running.active);
        assert!(running.active_run_ms > tail.active_run_ms);

        let finished = gate.reconcile(false).await.unwrap();
        assert!(!finished.active);
        assert_eq!(
            fixture
                .storage
                .session_active_run_ms_now(session_id)
                .await
                .unwrap(),
            finished.active_run_ms
        );
        assert_eq!(
            gate.reconcile(false).await.unwrap().active_run_ms,
            0,
            "closing an already idle gate is idempotent"
        );
    }
    #[tokio::test]
    async fn repeated_release_cannot_decrement_a_newer_claim_of_the_same_session() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let id = fixture.start_session().await;
        let gate = SessionActivityGate::new(fixture.storage.clone());
        let first = gate.begin_main(id).await.unwrap();
        gate.finish_main(&first.claim, true).await.unwrap();
        let next = gate.begin_main(id).await.unwrap();
        assert!(gate.finish_main(&first.claim, false).await.unwrap().active);
        assert!(gate.is_active().await);
        assert!(!gate.finish_main(&next.claim, false).await.unwrap().active);
    }

    #[tokio::test]
    async fn a_stale_release_cannot_close_the_replacement_sessions_activity() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let first = fixture.start_session().await;
        let next = fixture.start_session().await;
        let gate = SessionActivityGate::new(fixture.storage.clone());
        let old = gate.begin_main(first).await.unwrap();
        gate.finish_main(&old.claim, false).await.unwrap();
        let new = gate.begin_main(next).await.unwrap();
        gate.finish_main(&old.claim, false).await.unwrap();
        assert!(gate.is_active().await);
        assert!(!gate.finish_main(&new.claim, false).await.unwrap().active);
    }
}

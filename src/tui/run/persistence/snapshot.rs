//! Cheap frame capture and off-frame writes through the common snapshot gate.
use super::*;
use crate::persistence::{SnapshotStamp, SnapshotTicket};

fn usage_snapshot_from_context_report(
    report: &crate::agent::ContextReport,
) -> Option<crate::persistence::UsageStateSnapshot> {
    let has_usage = report.session_prompt_tokens > 0
        || report.session_completion_tokens > 0
        || report.session_cost_micros.is_some()
        || !report.usage_turns.is_empty();
    if !has_usage {
        return None;
    }
    let usage = crate::agent::UsageTotals {
        prompt_tokens: report.session_prompt_tokens,
        completion_tokens: report.session_completion_tokens,
        cost_micros: report.session_cost_micros,
        no_cache_cost_micros: report.session_no_cache_cost_micros,
        input_cache: report.session_input_cache,
    };
    let turns = report.usage_turns.clone();
    Some(crate::persistence::UsageStateSnapshot { usage, turns })
}

/// A session boundary must flush dirty surface and agent state together. Use a
/// required ticket so a previously queued periodic flush cannot write cleared
/// context over the outgoing session.
pub(in crate::tui::run) async fn persist_before_session_rotation(
    storage: &Storage,
    session_id: SessionId,
    app: &mut AppState,
    agent: &mut Agent,
    signatures: &mut PersistedSnapshotSignatures,
) -> Result<Option<crate::episode::Episode>> {
    persist_required_snapshot(storage, session_id, app, agent, signatures)
        .await
        .map(crate::persistence::AgentStateSnapshot::into_rotation_boundary)
}

// Resuming another session also needs a durable flush, but it does not
// permanently end the outgoing conversation's active episode.
pub(in crate::tui::run) async fn persist_required_snapshot(
    storage: &Storage,
    session_id: SessionId,
    app: &mut AppState,
    agent: &mut Agent,
    signatures: &mut PersistedSnapshotSignatures,
) -> Result<crate::persistence::AgentStateSnapshot> {
    let ticket = SnapshotTicket::new(storage, session_id);
    let outgoing = crate::persistence::AgentStateSnapshot::capture(agent);
    let transcript = app
        .transcript
        .iter()
        .map(crate::protocol::TranscriptItem::from)
        .collect::<Vec<_>>();
    let receipts = app.pending_peer_delivery_receipts();
    let snapshot = crate::persistence::SessionSnapshotData {
        transcript: &transcript,
        plan: &app.plan,
        todos: &app.todo,
        agent: Some(&outgoing),
        fallback_usage: None,
        ui_peer_delivery_receipts: &receipts,
        agent_peer_delivery_receipts: outgoing.peer_delivery_receipts(),
    };
    let written = ticket
        .lock_required()
        .await
        .persist(snapshot, *signatures)
        .await?;
    if written.changed {
        app.clear_peer_delivery_receipts(&receipts);
        agent.clear_peer_delivery_receipts(outgoing.peer_delivery_receipts());
    }
    *signatures = written.signatures;
    Ok(outgoing)
}

#[cfg(unix)]
pub(in crate::tui) async fn apply_session_rewind(
    storage: &Storage,
    session_id: SessionId,
    checkpoint: i64,
    root: &Path,
    transcript: &[crate::protocol::TranscriptItem],
    trust: crate::workspace_trust::WorkspaceTrust,
    mode: crate::recovery::rewind::RewindMode,
) -> anyhow::Result<crate::recovery::rewind::RewoundSession> {
    let ticket = SnapshotTicket::new(storage, session_id);
    let _guard = ticket.lock_required().await;
    crate::recovery::rewind::rewind_session(
        storage, session_id, checkpoint, root, transcript, trust, mode,
    )
    .await
}

/// The TUI-owned half of a session snapshot, captured on the input frame.
///
/// Deliberately cheap (#171): the transcript travels as a shared `Arc`, so this
/// is a refcount bump while the transcript is unchanged and never a deep item
/// clone. The agent half of the snapshot — message history, usage ledger, read
/// evidence, episode archives — is captured later, inside the spawned flush
/// task, because it is the bulk of the cost in a marathon session.
#[derive(Debug)]
struct CapturedSnapshot {
    transcript: Arc<Vec<TranscriptItem>>,
    plan: crate::plan::PlanDoc,
    todos: Vec<crate::todo::TodoItem>,
    /// Usage fallback, built on the input frame *only* while a run holds the
    /// agent lock: the live context report is then the only available source
    /// and the spawned task cannot read the locked agent.
    fallback_usage: Option<crate::persistence::UsageStateSnapshot>,
    ui_peer_delivery_receipts: Vec<crate::storage::PeerDeliveryReceipt>,
}

#[derive(Debug)]
pub(in crate::tui::run) struct PersistenceFlushResult {
    session_id: SessionId,
    stamp: SnapshotStamp,
    result: Option<Result<crate::persistence::SnapshotWriteOutcome>>,
    ui_peer_delivery_receipts: Vec<crate::storage::PeerDeliveryReceipt>,
    agent_peer_delivery_receipts: Vec<crate::storage::PeerDeliveryReceipt>,
    /// Completed off the input frame, reported separately so a regression is
    /// attributable: agent-state capture is the expensive clone that must never
    /// return to the frame, and `write` covers serialization plus SQLite.
    agent_capture: std::time::Duration,
    write: std::time::Duration,
}

/// Cheap input-frame fingerprints deciding whether a periodic flush has
/// anything new to persist (#171).
///
/// An unchanged interval then does O(1) work — no capture, no clone, no spawn,
/// no SQLite write. It is a conservative *filter* in front of the writer's own
/// signature check, never a substitute: everything it cannot see is covered
/// either by `agent_active` (a run holds the lock, so agent-owned state may be
/// moving) or by the bounded heartbeat. Worst-case staleness for agent-only
/// state that no transcript change mirrors is therefore
/// [`SNAPSHOT_GATE_HEARTBEAT_INTERVALS`] intervals (5 s) while the session is
/// idle, against one interval (500 ms) before this gate existed — mid-run state
/// still flushes every interval through `agent_active`, and a crash loses at
/// most the last bounded window.
#[derive(Debug, Clone, Copy)]
pub(in crate::tui::run) struct SnapshotFlushGate {
    session_id: SessionId,
    transcript_revision: u64,
    plan_revision: u64,
    todo_signature: u64,
    initialized: bool,
    skipped: u32,
}

/// Consecutive unchanged intervals tolerated before the gate forces a flush.
const SNAPSHOT_GATE_HEARTBEAT_INTERVALS: u32 = 10;

impl SnapshotFlushGate {
    pub(in crate::tui::run) fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            transcript_revision: 0,
            plan_revision: 0,
            todo_signature: 0,
            initialized: false,
            skipped: 0,
        }
    }

    /// Whether a periodic flush should run. `agent_active` is true whenever a
    /// run or command task holds or has just released the agent lock — the only
    /// window in which agent-owned snapshot state can change.
    ///
    /// Pending peer-delivery receipts are part of the fingerprint on purpose:
    /// the writer acknowledges them on persist, and the duplicate-delivery path
    /// inserts one *without* touching the transcript, so skipping here would
    /// defer that acknowledgement and could re-deliver a message.
    pub(in crate::tui::run) fn needs_flush(
        &mut self,
        session_id: SessionId,
        app: &AppState,
        agent_active: bool,
    ) -> bool {
        if session_id != self.session_id {
            self.reset(session_id);
        }
        let transcript_revision = app.transcript.revision();
        let plan_revision = app.plan.revision;
        let todo_signature = crate::persistence::todo_signature(&app.todo);
        let changed = !self.initialized
            || transcript_revision != self.transcript_revision
            || plan_revision != self.plan_revision
            || todo_signature != self.todo_signature
            || !app.queue.pending_peer_delivery_receipts.is_empty()
            || agent_active;
        if changed {
            self.record(transcript_revision, plan_revision, todo_signature);
            return true;
        }
        self.skipped = self.skipped.saturating_add(1);
        if self.skipped >= SNAPSHOT_GATE_HEARTBEAT_INTERVALS {
            self.record(transcript_revision, plan_revision, todo_signature);
            return true;
        }
        false
    }

    pub(in crate::tui::run) fn reset(&mut self, session_id: SessionId) {
        *self = Self::new(session_id);
    }

    fn record(&mut self, transcript_revision: u64, plan_revision: u64, todo_signature: u64) {
        self.initialized = true;
        self.skipped = 0;
        self.transcript_revision = transcript_revision;
        self.plan_revision = plan_revision;
        self.todo_signature = todo_signature;
    }
}

#[cfg(test)]
pub(in crate::tui::run) fn failed_persistence_flush_for_tests(
    storage: &Storage,
    session_id: SessionId,
    error: anyhow::Error,
) -> PersistenceFlushResult {
    let ticket = SnapshotTicket::new(storage, session_id);
    PersistenceFlushResult {
        session_id,
        stamp: ticket.stamp(),
        result: Some(Err(error)),
        ui_peer_delivery_receipts: Vec::new(),
        agent_peer_delivery_receipts: Vec::new(),
        agent_capture: std::time::Duration::ZERO,
        write: std::time::Duration::ZERO,
    }
}

fn capture_app_snapshot(app: &AppState, busy_session: Option<SessionId>) -> CapturedSnapshot {
    let fallback_usage = busy_session.and_then(|session_id| {
        app.latest_context_report
            .as_ref()
            .filter(|report| report.usage_session == Some(session_id))
            .and_then(usage_snapshot_from_context_report)
    });

    CapturedSnapshot {
        transcript: app.transcript.shared_items(),
        plan: app.plan.clone(),
        todos: app.todo.clone(),
        fallback_usage,
        ui_peer_delivery_receipts: app.pending_peer_delivery_receipts(),
    }
}

async fn persist_captured_snapshot(
    ticket: SnapshotTicket,
    capture: CapturedSnapshot,
    agent: Arc<Mutex<Agent>>,
    signatures: PersistedSnapshotSignatures,
) -> PersistenceFlushResult {
    let session_id = ticket.session_id();
    let stamp = ticket.stamp();
    // The agent half of the snapshot is captured HERE, on the flush task rather
    // than the input frame (#171): it clones the message history,
    // read evidence, and episode archives — the dominant capture cost.
    let capture_started = Instant::now();
    let agent_snapshot = agent
        .try_lock()
        .ok()
        .map(|agent| crate::persistence::AgentStateSnapshot::capture(&agent));
    let agent_capture = capture_started.elapsed();
    let agent_peer_delivery_receipts = agent_snapshot
        .as_ref()
        .map(|snapshot| snapshot.peer_delivery_receipts().to_vec())
        .unwrap_or_default();
    // A captured agent is authoritative; the frame-built fallback applies only
    // when the run still holds the lock (so this task could not read it).
    let fallback_usage = agent_snapshot
        .is_none()
        .then_some(capture.fallback_usage.as_ref())
        .flatten();

    let Some(writer) = ticket.lock_frame().await else {
        return PersistenceFlushResult {
            session_id,
            stamp,
            result: None,
            ui_peer_delivery_receipts: capture.ui_peer_delivery_receipts,
            agent_peer_delivery_receipts,
            agent_capture,
            write: std::time::Duration::ZERO,
        };
    };
    let transcript = capture
        .transcript
        .iter()
        .map(crate::protocol::TranscriptItem::from)
        .collect::<Vec<_>>();
    let data = crate::persistence::SessionSnapshotData {
        transcript: &transcript,
        plan: &capture.plan,
        todos: &capture.todos,
        agent: agent_snapshot.as_ref(),
        fallback_usage,
        ui_peer_delivery_receipts: &capture.ui_peer_delivery_receipts,
        agent_peer_delivery_receipts: &agent_peer_delivery_receipts,
    };
    let write_started = Instant::now();
    let result = writer.persist(data, signatures).await;
    PersistenceFlushResult {
        session_id,
        stamp,
        result: Some(result),
        ui_peer_delivery_receipts: capture.ui_peer_delivery_receipts,
        agent_peer_delivery_receipts,
        agent_capture,
        write: write_started.elapsed(),
    }
}

pub(in crate::tui::run) fn apply_persistence_flush_result(
    flush: PersistenceFlushResult,
    current_session_id: SessionId,
    app: &mut AppState,
    agent: &Arc<Mutex<Agent>>,
    signatures: &mut PersistedSnapshotSignatures,
) {
    if flush.session_id != current_session_id || !flush.stamp.is_current() {
        return;
    }
    // Separate off-frame timings (#171): a regression in agent-state capture is
    // distinguishable from one in serialization/SQLite.
    tracing::debug!(
        session_id = %flush.session_id,
        agent_capture_ms = u64::try_from(flush.agent_capture.as_millis()).unwrap_or(u64::MAX),
        write_ms = u64::try_from(flush.write.as_millis()).unwrap_or(u64::MAX),
        superseded = flush.result.is_none(),
        "periodic snapshot flush finished"
    );
    match flush.result {
        None => {}
        Some(Ok(outcome)) => {
            if outcome.changed {
                app.clear_peer_delivery_receipts(&flush.ui_peer_delivery_receipts);
                if !flush.agent_peer_delivery_receipts.is_empty()
                    && let Ok(mut agent) = agent.try_lock()
                {
                    agent.clear_peer_delivery_receipts(&flush.agent_peer_delivery_receipts);
                }
            }
            *signatures = outcome.signatures;
            if let Some(verification) = flush.stamp.terminal_verification() {
                signatures.verification = verification;
            }
        }
        Some(Err(err)) => {
            tracing::warn!(
                session_id = %flush.session_id,
                error = %err,
                "failed to persist session snapshot batch"
            );
            app.set_session_toast("Save failed. Run /doctor.");
        }
    }
}

pub(in crate::tui::run) fn spawn_changed_snapshot_flush(
    storage: &Storage,
    session_id: SessionId,
    app: &AppState,
    agent: &Arc<Mutex<Agent>>,
    signatures: PersistedSnapshotSignatures,
) -> tokio::task::JoinHandle<PersistenceFlushResult> {
    let ticket = SnapshotTicket::new(storage, session_id);
    // A run holds the agent lock for its whole duration, so a busy agent is
    // exactly when the input frame has to build the usage fallback itself.
    let agent_busy = agent.try_lock().is_err();
    let capture = capture_app_snapshot(app, agent_busy.then_some(session_id));
    let agent = agent.clone();
    // IMPORTANT UI RESPONSIVENESS INVARIANT: neither the SQLite snapshot write
    // nor the agent-state capture may run inside the input frame. Sessions 94+
    // showed >500 ms flushes, and a marathon capture measured p50 ~62 ms / p99
    // ~82 ms on the frame (session 119 scale, #171), long enough to starve
    // keyboard polling and make Ctrl+C appear broken.
    ticket.spawn(move |ticket| async move {
        persist_captured_snapshot(ticket, capture, agent, signatures).await
    })
}

pub(in crate::tui::run) async fn persist_changed_snapshots(
    storage: &Storage,
    session_id: SessionId,
    app: &mut AppState,
    agent: Arc<Mutex<Agent>>,
    signatures: &mut PersistedSnapshotSignatures,
) {
    let ticket = SnapshotTicket::new(storage, session_id);
    let agent_busy = agent.try_lock().is_err();
    let capture = capture_app_snapshot(app, agent_busy.then_some(session_id));
    let flush = persist_captured_snapshot(ticket, capture, agent.clone(), *signatures).await;
    apply_persistence_flush_result(flush, session_id, app, &agent, signatures);
}

pub(in crate::tui::run) fn transcript_signature(transcript: &[TranscriptItem]) -> u64 {
    crate::persistence::transcript_signature(
        &transcript
            .iter()
            .map(crate::protocol::TranscriptItem::from)
            .collect::<Vec<_>>(),
    )
}

pub(in crate::tui::run) fn plan_signature(plan: &crate::plan::PlanDoc) -> u64 {
    crate::persistence::plan_signature(plan)
}

pub(in crate::tui::run) fn todo_signature(todos: &[crate::todo::TodoItem]) -> u64 {
    crate::persistence::todo_signature(todos)
}

#[cfg(test)]
mod tests {
    use super::*;
    mod flush_ordering;

    /// Stub provider for the capture frame-budget measurement; never invoked.
    struct FrameStubProvider;

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for FrameStubProvider {
        async fn stream(
            &self,
            _messages: &[async_openai::types::chat::ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _cancellation_token: tokio_util::sync::CancellationToken,
            _sink: crate::output::SharedSink,
        ) -> crate::provider::ProviderResult<crate::provider::StreamedResponse> {
            Err(crate::provider::ProviderFailure::configuration(
                "capture frame-budget stub must not be invoked",
            ))
        }
    }

    fn usage_fixture(n: usize) -> (Agent, crate::tool::test_utils::TestFixture) {
        use crate::agent::{ContextRewriteKind, ExecutionLane, ExecutionLaneKind, UsageTurnStatus};
        let fixture = crate::tool::test_utils::TestFixture::new();
        let mut agent = Agent::new(
            Box::new(FrameStubProvider),
            Arc::new(crate::tool::ToolRegistry::new()),
            Arc::new(crate::tool::ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent.set_execution_lane(ExecutionLane::parent("42"));
        let mut rows: Vec<_> = (1..=n)
            .map(|seq| {
                crate::storage::test_utils::usage_turn(
                    seq,
                    UsageTurnStatus::Reported,
                    ContextRewriteKind::None,
                )
            })
            .collect();
        rows[0].provider_id = None;
        rows[0].model = None;
        rows[0].effective_reasoning = None;
        rows[0].no_cache_cost_micros = None;
        rows[1].lane_kind = ExecutionLaneKind::Subagent;
        rows[1].lane_id = "child".into();
        rows[1].provider_id = Some("codex".into());
        rows[1].provider_attempts[0].outcome = crate::agent::ProviderAttemptOutcome::Failed;
        agent.restore_usage_totals(
            n as u64 * 1000,
            n as u64 * 200,
            Some(123 * n as u64),
            None,
            None,
        );
        agent.restore_usage_turns(rows);
        (agent, fixture)
    }

    #[tokio::test]
    async fn mixed_usage_preserves_report_and_busy_snapshot() {
        let (agent, _fixture) = usage_fixture(4);
        let report = agent.context_report();
        let bytes = serde_json::to_vec(report.usage_turns.as_slice()).unwrap();
        assert_eq!(
            blake3::hash(&bytes).to_hex().as_str(),
            "7f6d6865b323d71129074e6593e0ed9c3253f6218b286e33fd2e42d6df208d39"
        );
        let snapshot = usage_snapshot_from_context_report(&report).unwrap();
        assert_eq!(snapshot.turns.as_slice(), agent.usage_turns());
        // No baseline on this legacy snapshot means zero savings.
        assert_eq!(snapshot.usage.no_cache_cost_micros, Some(492));
        assert_eq!(snapshot.usage.cost_micros, Some(492));
    }

    #[tokio::test]
    async fn busy_frames_pin_only_the_matching_usage_revision() {
        let (mut agent, _fixture) = usage_fixture(4);
        let mut app = crate::tui::test_utils::app();
        app.latest_context_report = Some(agent.context_report());
        let published = agent.context_report().usage_turns;
        for _ in 0..64 {
            let frame = capture_app_snapshot(&app, Some(SessionId::from_raw(42)));
            assert!(Arc::ptr_eq(
                &frame.fallback_usage.unwrap().turns,
                &published
            ));
        }
        assert!(
            capture_app_snapshot(&app, Some(SessionId::from_raw(43)))
                .fallback_usage
                .is_none()
        );
        let more = crate::storage::test_utils::usage_turn(
            5,
            crate::agent::UsageTurnStatus::Reported,
            crate::agent::ContextRewriteKind::None,
        );
        let mut rows = agent.usage_turns().to_vec();
        rows.push(more);
        agent.restore_usage_turns(rows);
        assert_eq!(agent.usage_turns().len(), 5);
        assert_eq!(published.len(), 4);
    }

    #[tokio::test]
    #[ignore = "local comparison of per-frame and context publication costs"]
    async fn measure_usage_capture_and_publication() {
        for n in [16, 256, 1024] {
            let (agent, _fixture) = usage_fixture(n);
            let mut app = crate::tui::test_utils::app();
            app.latest_context_report = Some(agent.context_report());
            let mut samples = (0..31)
                .map(|_| {
                    let t = Instant::now();
                    let report = std::hint::black_box(agent.context_report());
                    let publish = t.elapsed().as_nanos();
                    std::hint::black_box(&report);
                    let t = Instant::now();
                    let capture = std::hint::black_box(capture_app_snapshot(
                        &app,
                        Some(SessionId::from_raw(42)),
                    ));
                    let busy = t.elapsed().as_nanos();
                    let snapshot = capture.fallback_usage.unwrap();
                    let copied = snapshot
                        .turns
                        .iter()
                        .zip(agent.usage_turns())
                        .filter(|(a, b)| a.lane_id.as_ptr() != b.lane_id.as_ptr())
                        .count();
                    (publish, busy, copied)
                })
                .collect::<Vec<_>>();
            samples.sort_by_key(|s| s.0);
            let publish = samples[15].0;
            samples.sort_by_key(|s| s.1);
            let (_, busy, copied) = samples[15];
            eprintln!(
                "turns={n} publish_ns={publish} busy_ns={busy} allocated_lane_strings={copied}"
            );
        }
    }

    /// Explicit interactive frame budget for the periodic snapshot capture
    /// (#171). Capture runs on the input loop, so it must stay well inside a
    /// 60 Hz frame to keep keystrokes and Ctrl+C responsive.
    const CAPTURE_FRAME_BUDGET: std::time::Duration = std::time::Duration::from_millis(8);

    #[tokio::test]
    async fn marathon_session_capture_stays_within_the_interactive_frame_budget() {
        // Session 119 scale: 855 transcript blocks over ~1.8 MiB of execution
        // group body text, plus a large live context window on the agent.
        const BLOCKS: usize = 855;
        const BODY_BYTES: usize = 1_800_000;
        const CONTEXT_MESSAGES: usize = 220;

        let fixture = crate::tool::test_utils::TestFixture::new();
        let mut agent = Agent::new(
            Box::new(FrameStubProvider),
            Arc::new(crate::tool::ToolRegistry::new()),
            Arc::new(crate::tool::ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .unwrap();
        agent
            .restore_context_messages_with_ids(
                (0..CONTEXT_MESSAGES)
                    .map(|index| {
                        crate::provider::test_utils::user_message(&format!(
                            "message {index}: {}",
                            "context ".repeat(2_000)
                        ))
                    })
                    .collect(),
                (0..CONTEXT_MESSAGES)
                    .map(|index| format!("msg-{index}"))
                    .collect(),
            )
            .await
            .unwrap();

        let mut app = crate::tui::test_utils::app();
        let body = "x".repeat(BODY_BYTES / BLOCKS);
        for index in 0..BLOCKS {
            let mut activity = ToolActivity::new(
                format!("call-{index}"),
                "bash".to_string(),
                "{}".to_string(),
                Instant::now(),
            );
            activity.status = ToolStatus::Succeeded;
            activity.result = Some(body.clone());
            app.transcript.push(TranscriptItem::ToolActivity(activity));
        }

        // What the input frame does on every flush interval.
        let frame_capture = || {
            let started = Instant::now();
            let snapshot = capture_app_snapshot(&app, None);
            let elapsed = started.elapsed();
            std::hint::black_box(&snapshot);
            elapsed
        };
        // Warm the one-time shared-snapshot build before sampling.
        frame_capture();
        let mut samples = (0..40).map(|_| frame_capture()).collect::<Vec<_>>();
        samples.sort();
        let percentile = |p: usize| samples[(samples.len() - 1) * p / 100];
        let (p50, p95, p99) = (percentile(50), percentile(95), percentile(99));
        println!("frame capture p50={p50:?} p95={p95:?} p99={p99:?}");

        assert!(
            p95 <= CAPTURE_FRAME_BUDGET,
            "periodic snapshot capture must stay inside the interactive frame budget: \
             p50={p50:?} p95={p95:?} p99={p99:?} budget={CAPTURE_FRAME_BUDGET:?}"
        );

        // Repeated unchanged intervals do O(1) work and no deep transcript
        // clone: the same shared snapshot is handed over by refcount.
        let first = app.transcript.shared_items();
        let revision = app.transcript.revision();
        for _ in 0..100 {
            assert!(Arc::ptr_eq(&first, &app.transcript.shared_items()));
        }
        assert_eq!(app.transcript.revision(), revision);

        // A mutation invalidates it, so the writer can never persist stale items.
        app.transcript.push(TranscriptItem::UserMessage {
            text: "after capture".to_string(),
        });
        assert_ne!(app.transcript.revision(), revision);

        // A *changed* interval rebuilds the vector once. The bound is loose
        // (debug test build, and the rebuild only walks items this session
        // already owns) so it pins out a regression that reintroduces heavy
        // per-item work — payload copies or re-serialization — without flaking
        // on a loaded host.
        const REBUILD_BUDGET: std::time::Duration = std::time::Duration::from_millis(150);
        let rebuild_started = Instant::now();
        let rebuilt = app.transcript.shared_items();
        let rebuild = rebuild_started.elapsed();
        println!("changed-interval rebuild {rebuild:?}");
        assert!(!Arc::ptr_eq(&first, &rebuilt));
        assert!(
            Arc::ptr_eq(&rebuilt, &app.transcript.shared_items()),
            "the cache must be O(1) again on the interval after a change"
        );
        assert!(
            rebuild <= REBUILD_BUDGET,
            "a changed interval must stay bounded: {rebuild:?} > {REBUILD_BUDGET:?}"
        );

        // The expensive half — message history, usage ledger, read evidence,
        // episodes — is captured by the spawned task, never on this frame.
        // Measured only so a regression that pulls it back shows up.
        let agent = Arc::new(Mutex::new(agent));
        let started = Instant::now();
        let snapshot = agent
            .try_lock()
            .ok()
            .map(|agent| crate::persistence::AgentStateSnapshot::capture(&agent));
        let off_frame = started.elapsed();
        std::hint::black_box(&snapshot);
        println!("off-frame agent capture {off_frame:?}");
    }

    #[test]
    fn snapshot_flush_gate_skips_unchanged_intervals_and_wakes_on_a_change() {
        let session = SessionId::from_raw(1);
        let mut app = crate::tui::test_utils::app();
        let mut gate = SnapshotFlushGate::new(session);

        // The first interval always flushes, then unchanged intervals are
        // skipped — O(1), no capture and no spawn — until the bounded heartbeat.
        assert!(gate.needs_flush(session, &app, false));
        for _ in 0..SNAPSHOT_GATE_HEARTBEAT_INTERVALS - 1 {
            assert!(!gate.needs_flush(session, &app, false));
        }
        assert!(
            gate.needs_flush(session, &app, false),
            "the heartbeat must still flush agent-only changes the transcript never mirrored"
        );

        // An active run always flushes, so mid-run state reaches disk.
        assert!(gate.needs_flush(session, &app, true));
        assert!(gate.needs_flush(session, &app, true));

        // Any transcript mutation flushes on the next interval.
        app.transcript.push(TranscriptItem::UserMessage {
            text: "gate wake".to_string(),
        });
        assert!(gate.needs_flush(session, &app, false));
        assert!(!gate.needs_flush(session, &app, false));

        // A plan edit is a fingerprint change too.
        app.plan = crate::plan::PlanDoc {
            title: "gate plan".to_string(),
            revision: 7,
            ..crate::plan::PlanDoc::default()
        };
        assert!(gate.needs_flush(session, &app, false));

        // A pending peer-delivery receipt is not visible in the transcript, but
        // the writer acknowledges it on persist: the duplicate-delivery path
        // inserts one without touching the transcript, so the gate must never
        // skip past it — it keeps requesting a flush until the write acks it.
        app.queue.pending_peer_delivery_receipts.insert(
            77,
            crate::storage::PeerDeliveryReceipt::for_tests(
                77,
                crate::storage::PeerDeliveryConsumer::Ui,
                "lease-77",
            ),
        );
        assert!(gate.needs_flush(session, &app, false));
        assert!(
            gate.needs_flush(session, &app, false),
            "an unacknowledged delivery must not be skipped by the heartbeat"
        );
        app.queue.pending_peer_delivery_receipts.clear();
        assert!(!gate.needs_flush(session, &app, false));

        // A rotated session must not inherit the previous fingerprints.
        assert!(gate.needs_flush(SessionId::from_raw(2), &app, false));
    }
}

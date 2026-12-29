use super::*;
use crate::tui::event::CoreAction;

struct FlushFixture {
    project: crate::tool::test_utils::TestFixture,
    storage: Storage,
    recipient: SessionId,
    sender: SessionId,
    agent: Arc<Mutex<Agent>>,
}

impl FlushFixture {
    async fn new() -> Self {
        let project = crate::tool::test_utils::TestFixture::new();
        let storage = Storage::open_at(project.project_root.join("bonsai.db"))
            .await
            .unwrap();
        let recipient = storage
            .start_session(
                &project.project_root,
                "codex",
                "gpt-5.5",
                crate::provider::ReasoningSelection::default(),
            )
            .await
            .unwrap();
        let sender = storage
            .start_session(
                &project.project_root,
                "codex",
                "gpt-5.5",
                crate::provider::ReasoningSelection::default(),
            )
            .await
            .unwrap();
        let agent = Agent::new(
            Box::new(FrameStubProvider),
            Arc::new(crate::tool::ToolRegistry::new()),
            Arc::new(crate::tool::ToolRegistry::new()),
            project.read_tracker.clone(),
            String::new(),
            project.project_root.clone(),
        )
        .unwrap();
        Self {
            project,
            storage,
            recipient,
            sender,
            agent: Arc::new(Mutex::new(agent)),
        }
    }

    async fn delivery(&self, text: &str) -> crate::storage::LeasedPeerMessage {
        self.storage
            .send_peer_message(
                &self.project.project_root,
                self.sender,
                self.recipient,
                crate::storage::PeerMessageKind::Text,
                text,
                0,
            )
            .await
            .unwrap();
        let mut deliveries = self
            .storage
            .claim_ui_undelivered_messages(self.recipient)
            .await
            .unwrap();
        assert_eq!(deliveries.len(), 1);
        deliveries.pop().unwrap()
    }

    fn app_with_delivery(
        &self,
        delivery: &crate::storage::LeasedPeerMessage,
        prompt: &str,
    ) -> AppState {
        let mut app = crate::tui::test_utils::app();
        app.transcript.push(TranscriptItem::UserMessage {
            text: prompt.to_string(),
        });
        app.reduce(AppAction::Core(CoreAction::PeerMessage {
            source_message_id: Some(delivery.message.id),
            delivery_receipt: Some(delivery.receipt.clone()),
            session_id: self.sender.as_i64(),
            outgoing: false,
            text: delivery.message.body.clone(),
        }));
        app
    }
}

#[tokio::test]
async fn delayed_superseded_flush_waits_for_write_lock_then_skips_state_and_receipt_writes() {
    let fixture = FlushFixture::new().await;
    let older_delivery = fixture.delivery("old handoff").await;
    let old_app = fixture.app_with_delivery(&older_delivery, "old prompt");
    let ticket = SnapshotTicket::new(&fixture.storage, fixture.recipient);
    // Keep this future unpolled while the newer snapshot commits. The old app
    // and lease are captured, but its eventual write cannot race by scheduler luck.
    let mut older = Box::pin(persist_captured_snapshot(
        ticket,
        capture_app_snapshot(&old_app, None),
        fixture.agent.clone(),
        PersistedSnapshotSignatures::default(),
    ));

    let newer_delivery = fixture.delivery("new handoff").await;
    let mut app = fixture.app_with_delivery(&newer_delivery, "new prompt");
    let mut signatures = PersistedSnapshotSignatures::default();
    persist_changed_snapshots(
        &fixture.storage,
        fixture.recipient,
        &mut app,
        fixture.agent.clone(),
        &mut signatures,
    )
    .await;
    let current_signatures = signatures;

    let write_guard = crate::persistence::flush::write_lock_for_tests().await;
    // Even an already-superseded flush must acquire the write lock before the
    // per-session generation check. Checking generation first would return Ready.
    assert!(futures::poll!(&mut older).is_pending());
    drop(write_guard);
    let flush = older.await;
    assert!(
        flush.result.is_none(),
        "superseded work must skip the snapshot transaction"
    );
    assert_eq!(flush.write, Duration::ZERO);
    apply_persistence_flush_result(
        flush,
        fixture.recipient,
        &mut app,
        &fixture.agent,
        &mut signatures,
    );

    let stored = fixture
        .storage
        .load_session_snapshot(fixture.recipient)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(stored.transcript.as_slice(), [
        crate::protocol::TranscriptItem::UserMessage { text },
        crate::protocol::TranscriptItem::PeerMessage { source_message_id: Some(id), .. },
    ] if text == "new prompt" && *id == newer_delivery.message.id));
    assert_eq!(signatures, current_signatures);
    assert!(
        !fixture
            .storage
            .ui_peer_delivery_acknowledged(fixture.recipient, older_delivery.message.id)
            .await
            .unwrap(),
        "an omitted old handoff must remain unacknowledged"
    );
    assert!(
        fixture
            .storage
            .ui_peer_delivery_acknowledged(fixture.recipient, newer_delivery.message.id)
            .await
            .unwrap(),
        "the committed handoff must be acknowledged"
    );
}

#[tokio::test]
async fn late_successful_flush_callback_preserves_newer_signatures_and_pending_receipts() {
    let fixture = FlushFixture::new().await;
    let old_delivery = fixture.delivery("old handoff").await;
    let old_app = fixture.app_with_delivery(&old_delivery, "old prompt");
    // Let the old write succeed, but hold its completion until after a newer
    // synchronous flush has updated both durable state and the UI signatures.
    let old_flush = spawn_changed_snapshot_flush(
        &fixture.storage,
        fixture.recipient,
        &old_app,
        &fixture.agent,
        PersistedSnapshotSignatures::default(),
    )
    .await
    .unwrap();
    assert!(matches!(&old_flush.result, Some(Ok(outcome)) if outcome.changed));
    let new_delivery = fixture.delivery("new handoff").await;
    let mut app = fixture.app_with_delivery(&new_delivery, "new prompt");
    let mut signatures = PersistedSnapshotSignatures::default();
    persist_changed_snapshots(
        &fixture.storage,
        fixture.recipient,
        &mut app,
        fixture.agent.clone(),
        &mut signatures,
    )
    .await;
    let current_signatures = signatures;
    // A replayed receipt can arrive after the new commit. Only a current flush
    // may consume it; a stale successful callback cannot clear the current UI.
    app.queue
        .pending_peer_delivery_receipts
        .insert(old_delivery.message.id, old_delivery.receipt.clone());
    apply_persistence_flush_result(
        old_flush,
        fixture.recipient,
        &mut app,
        &fixture.agent,
        &mut signatures,
    );
    assert_eq!(signatures, current_signatures);
    assert_eq!(
        app.pending_peer_delivery_receipts(),
        vec![old_delivery.receipt]
    );
    let stored = fixture
        .storage
        .load_session_snapshot(fixture.recipient)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(stored.transcript.first(), Some(crate::protocol::TranscriptItem::UserMessage { text })
        if text == "new prompt")
    );
}

#[tokio::test]
async fn server_persistence_supersedes_a_delayed_tui_snapshot_and_its_receipt() {
    let fixture = FlushFixture::new().await;
    let old_delivery = fixture.delivery("old UI handoff").await;
    let old_app = fixture.app_with_delivery(&old_delivery, "old UI prompt");
    let ticket = SnapshotTicket::new(&fixture.storage, fixture.recipient);
    let older = persist_captured_snapshot(
        ticket,
        capture_app_snapshot(&old_app, None),
        fixture.agent.clone(),
        PersistedSnapshotSignatures::default(),
    );
    let transcript = vec![crate::protocol::TranscriptItem::UserMessage {
        text: "server snapshot".to_string(),
    }];
    let todos = Arc::new(Mutex::new(crate::todo::TodoStore::new()));
    let plan = Arc::new(Mutex::new(crate::plan::PlanDoc::default()));
    {
        let agent = fixture.agent.lock().await;
        crate::runtime::session::persist(
            &fixture.storage,
            fixture.recipient,
            &agent,
            &todos,
            &plan,
            &transcript,
        )
        .await
        .unwrap();
    }
    let old_flush = older.await;
    assert!(
        old_flush.result.is_none(),
        "server persistence must invalidate a queued TUI write"
    );
    let stored = fixture
        .storage
        .load_session_snapshot(fixture.recipient)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(stored.transcript.as_slice(), [crate::protocol::TranscriptItem::UserMessage { text }]
        if text == "server snapshot")
    );
    assert!(
        !fixture
            .storage
            .ui_peer_delivery_acknowledged(fixture.recipient, old_delivery.message.id)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn busy_flush_prefers_available_agent_and_never_erases_child_checkpoint() {
    let fixture = FlushFixture::new().await;
    let id = fixture.recipient;
    let mut app = crate::tui::test_utils::app();
    let (source, _project) = usage_fixture(4);
    let mut agent = fixture.agent.lock().await;
    agent.set_execution_lane(crate::agent::ExecutionLane::parent(id.as_i64().to_string()));
    agent.restore_usage_turns(source.usage_turns()[..1].to_vec());
    app.latest_context_report = Some(agent.context_report());
    let capture = capture_app_snapshot(&app, Some(id));
    assert_eq!(capture.fallback_usage.as_ref().unwrap().turns.len(), 1);
    agent.restore_usage_turns(source.usage_turns().to_vec());
    drop(agent);
    let flush = persist_captured_snapshot(
        SnapshotTicket::new(&fixture.storage, id),
        capture,
        fixture.agent.clone(),
        Default::default(),
    )
    .await;
    flush.result.unwrap().unwrap();
    // With the lock held, a second ticket can only see the pre-child report.
    let _busy = fixture.agent.lock().await;
    let flush = persist_captured_snapshot(
        SnapshotTicket::new(&fixture.storage, id),
        capture_app_snapshot(&app, Some(id)),
        fixture.agent.clone(),
        Default::default(),
    )
    .await;
    flush.result.unwrap().unwrap();
    let restored = fixture
        .storage
        .load_session_snapshot(id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.usage_turns, source.usage_turns());
}

#[tokio::test]
async fn terminal_checks_preserve_the_pending_transcript_and_peer_receipt() {
    use crate::storage::{TaskOutcome, TaskTerminalReason, TaskTerminalReasonCode};
    use crate::verification::{
        VerificationCheck, VerificationCheckStatus, VerificationKind, VerificationRunRecord,
        VerificationRunStatus,
    };

    let fixture = FlushFixture::new().await;
    let storage = &fixture.storage;
    let session = fixture.recipient;
    let task = storage
        .start_task_run(session, None, "Retry")
        .await
        .unwrap();
    let delivery = fixture.delivery("handoff").await;
    let mut app = fixture.app_with_delivery(&delivery, "pending prompt");
    let mut run = VerificationRunRecord::running(
        VerificationKind::Test,
        &[VerificationCheck {
            name: "test".into(),
            command: "sh check.sh".into(),
        }],
    );
    let now = run.started_at_ms;
    run.status = VerificationRunStatus::Passed;
    run.finished_at_ms = Some(now);
    run.checks[0].record_attempt("first", VerificationCheckStatus::Passed, Some(0), now);
    fixture
        .agent
        .lock()
        .await
        .restore_verification_runs(vec![run.clone()]);
    run.status = VerificationRunStatus::Failed;
    run.finished_at_ms = Some(now + 1);
    run.checks[0].record_attempt("retry", VerificationCheckStatus::Failed, Some(9), now + 1);
    let reason =
        TaskTerminalReason::new(TaskTerminalReasonCode::VerificationFailure, "Retry failed.");

    // Queue the task commit first. A frame arrives while the writer is busy,
    // with an old check but the only copy of the user's prompt and receipt.
    let lock = crate::persistence::flush::write_lock_for_tests().await;
    let mut finish = Box::pin(crate::persistence::flush::finish_task(
        storage,
        session,
        task.id,
        TaskOutcome::Failed,
        Some(&reason),
        std::slice::from_ref(&run),
    ));
    assert!(futures::poll!(&mut finish).is_pending());
    let mut frame = Box::pin(persist_captured_snapshot(
        SnapshotTicket::new(storage, session),
        capture_app_snapshot(&app, None),
        fixture.agent.clone(),
        PersistedSnapshotSignatures::default(),
    ));
    assert!(futures::poll!(&mut frame).is_pending());
    drop(lock);
    finish.await.unwrap();
    let flush = frame.await;
    let stored = storage
        .load_session_snapshot(session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.verification_runs, vec![run]);
    assert!(matches!(stored.transcript.first(),
        Some(crate::protocol::TranscriptItem::UserMessage { text }) if text == "pending prompt"));
    assert!(
        storage
            .ui_peer_delivery_acknowledged(session, delivery.message.id)
            .await
            .unwrap()
    );
    assert!(matches!(&flush.result, Some(Ok(outcome)) if outcome.changed));
    let mut signatures = PersistedSnapshotSignatures::default();
    apply_persistence_flush_result(flush, session, &mut app, &fixture.agent, &mut signatures);
    assert!(app.pending_peer_delivery_receipts().is_empty());
    let original = {
        let mut agent = fixture.agent.lock().await;
        let original = agent.verification_runs().to_vec();
        agent.restore_verification_runs(stored.verification_runs);
        let committed = crate::persistence::AgentStateSnapshot::capture(&agent);
        assert_eq!(
            signatures.verification,
            crate::persistence::agent_state_signatures(&committed).verification
        );
        // A later deliberate rewind to the original pass must still persist.
        agent.restore_verification_runs(original.clone());
        original
    };
    persist_changed_snapshots(
        storage,
        session,
        &mut app,
        fixture.agent.clone(),
        &mut signatures,
    )
    .await;
    assert_eq!(
        storage.load_verification_runs(session).await.unwrap(),
        original
    );
}

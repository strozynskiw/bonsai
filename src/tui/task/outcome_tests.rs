//! Observe SQLite immediately after task completion, before a periodic flush or quit.
use super::*;
use crate::persistence::SnapshotTicket;
use crate::storage::test_utils::TestStorage;
use crate::verification::{
    VerificationCheck, VerificationCheckStatus, VerificationKind, VerificationRunRecord,
    VerificationRunStatus,
};

fn runtime(storage: &Storage, session: SessionId) -> SessionRuntimeBudget {
    let subagents = Arc::new(SubagentRegistry::new());
    SessionRuntimeBudget {
        storage: storage.clone(),
        active_session_id: Arc::new(tokio::sync::Mutex::new(Some(session))),
        max_active_duration: None,
        timing_policy: crate::timing::TimingPolicy::ActiveCompute,
        activity: RunSession::new(storage.clone(), subagents.clone()),
        subagents,
    }
}

fn first_pass() -> VerificationRunRecord {
    let check = VerificationCheck {
        name: "Tests".into(),
        command: "sh check.sh".into(),
    };
    let mut run = VerificationRunRecord::running(VerificationKind::Test, &[check]);
    run.checks[0].record_attempt(
        "first",
        VerificationCheckStatus::Passed,
        Some(0),
        run.started_at_ms,
    );
    run.finished_at_ms = Some(run.started_at_ms);
    run.status = VerificationRunStatus::Passed;
    run
}

async fn finish(
    runtime: &SessionRuntimeBudget,
    task: TaskRunId,
    run: VerificationRunRecord,
    outcome: TaskOutcome,
) -> anyhow::Result<()> {
    let (context, _) = tests::completion_context();
    context
        .agent
        .lock()
        .await
        .restore_verification_runs(vec![run]);
    let reason = outcome.requires_reason().then(|| {
        TaskTerminalReason::new(
            TaskTerminalReasonCode::ExecutionFailure,
            "The retry failed.",
        )
    });
    finish_task_run(Some(runtime), Some(task), Some(&context), outcome, reason).await
}

#[tokio::test]
async fn terminal_task_and_latest_retry_survive_without_another_snapshot() {
    let fixture = TestStorage::new().await;
    let storage = &fixture.storage;
    let other = fixture.start_session().await;
    let unrelated = SnapshotTicket::new(storage, other);
    for (outcome, run_status, check_status, exit) in [
        (
            TaskOutcome::Failed,
            VerificationRunStatus::Failed,
            VerificationCheckStatus::Failed,
            9,
        ),
        (
            TaskOutcome::Succeeded,
            VerificationRunStatus::Passed,
            VerificationCheckStatus::Passed,
            0,
        ),
    ] {
        let session = fixture.start_session().await;
        let runtime = runtime(storage, session);
        let task = storage
            .start_task_run(session, None, "Retry")
            .await
            .unwrap();
        let mut run = first_pass();
        storage
            .replace_verification_runs_snapshot(session, std::slice::from_ref(&run))
            .await
            .unwrap();
        let stale = SnapshotTicket::new(storage, session);
        let now = run.started_at_ms + 1;
        run.checks[0].record_attempt("second", check_status, Some(exit), now);
        run.status = run_status;
        run.finished_at_ms = Some(now);
        finish(&runtime, task.id, run.clone(), outcome)
            .await
            .unwrap();
        assert_eq!(
            storage.task_run(task.id).await.unwrap().unwrap().outcome,
            Some(outcome)
        );
        assert_eq!(
            storage.load_verification_runs(session).await.unwrap(),
            vec![run]
        );
        assert!(stale.lock().await.is_none());
        assert!(unrelated.stamp().is_current());
    }
}

#[tokio::test]
async fn verification_write_failure_rolls_back_the_terminal_task() {
    let fixture = TestStorage::new().await;
    let storage = &fixture.storage;
    let session = fixture.start_session().await;
    let task = storage
        .start_task_run(session, None, "Retry")
        .await
        .unwrap();
    let pass = first_pass();
    storage
        .replace_verification_runs_snapshot(session, std::slice::from_ref(&pass))
        .await
        .unwrap();
    let mut tx = storage.begin_write().await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_retry BEFORE INSERT ON verification_checks \
        BEGIN SELECT RAISE(ABORT, 'check storage full'); END",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    // An identical history needs no rewrite. A new successful attempt has
    // the same run count and status but must be saved before completion.
    let runtime = runtime(storage, session);
    let (mut context, _) = tests::completion_context();
    {
        let mut agent = context.agent.lock().await;
        agent.restore_verification_runs(vec![pass.clone()]);
        // Restoring an issue starts its completion window after the prior checks.
        agent.restore_pending_issue(&Default::default());
        context.verification_start = agent.verification_runs().len();
    }
    finish_task_run(
        Some(&runtime),
        Some(task.id),
        Some(&context),
        TaskOutcome::Succeeded,
        None,
    )
    .await
    .unwrap();
    let task = storage
        .start_task_run(session, None, "Again")
        .await
        .unwrap();
    let mut retry = pass.clone();
    retry.checks[0].record_attempt(
        "again",
        VerificationCheckStatus::Passed,
        Some(0),
        pass.started_at_ms,
    );
    let queued = SnapshotTicket::new(storage, session);
    let result = finish(&runtime, task.id, retry, TaskOutcome::Succeeded).await;
    assert!(result.is_err());
    assert!(queued.stamp().is_current());
    assert_eq!(
        storage.active_task_run(session).await.unwrap().unwrap().id,
        task.id
    );
    assert_eq!(
        storage.load_verification_runs(session).await.unwrap(),
        vec![pass]
    );
}

#[tokio::test]
async fn late_completion_cannot_replace_the_next_tasks_evidence() {
    let fixture = TestStorage::new().await;
    let storage = &fixture.storage;
    let session = fixture.start_session().await;
    let old = storage.start_task_run(session, None, "Old").await.unwrap();
    let new = storage.start_task_run(session, None, "New").await.unwrap();
    let queued = SnapshotTicket::new(storage, session);
    finish(
        &runtime(storage, session),
        old.id,
        first_pass(),
        TaskOutcome::Succeeded,
    )
    .await
    .unwrap();
    assert!(queued.stamp().is_current());
    assert!(
        storage
            .load_verification_runs(session)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        storage.active_task_run(session).await.unwrap().unwrap().id,
        new.id
    );
}

#[tokio::test]
async fn switched_session_cannot_save_its_checks_to_another_task() {
    let fixture = TestStorage::new().await;
    let storage = &fixture.storage;
    let session = fixture.start_session().await;
    let other = fixture.start_session().await;
    let task = storage
        .start_task_run(session, None, "Original")
        .await
        .unwrap();
    assert!(
        finish(
            &runtime(storage, other),
            task.id,
            first_pass(),
            TaskOutcome::Succeeded
        )
        .await
        .is_err()
    );
    assert_eq!(
        storage.active_task_run(session).await.unwrap().unwrap().id,
        task.id
    );
    for id in [session, other] {
        assert!(storage.load_verification_runs(id).await.unwrap().is_empty());
    }
}

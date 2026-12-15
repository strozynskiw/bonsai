use super::*;
use crate::storage::test_utils::TestStorage;

#[tokio::test]
async fn next_dispatch_restores_the_persisted_compute_allowance() {
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let session = RunSession::new(fixture.storage.clone(), Arc::new(SubagentRegistry::new()));
    let task = fixture
        .storage
        .start_task_run(id, None, "first dispatch")
        .await
        .unwrap();
    let checkpoint = TimingCheckpoint {
        policy: TimingPolicy::ActiveCompute,
        wall_ms: 5_000,
        critical_path_ms: 5_000,
        active_compute_ms: 3_200,
        waiting_ms: 1_800,
        categories: Vec::new(),
        open_interval_count: 0,
    };
    session.checkpoint(task.id, &checkpoint).await;
    session
        .settle(
            task.id,
            TaskConclusion {
                outcome: TaskOutcome::Succeeded,
                reason: None,
            },
        )
        .await
        .unwrap();
    let mut lease = session
        .begin(RunRequest {
            session_id: id,
            limits: RunLimits::new(None, None),
            cancellation: RunCancellation::split(),
            keep_alive: None,
        })
        .await
        .unwrap();
    assert_eq!(lease.start().active_compute_ms, 3_200);
    assert_eq!(
        fixture
            .storage
            .task_run_timing(task.id)
            .await
            .unwrap()
            .unwrap()
            .active_compute_ms,
        3_200
    );
    lease.finish_main().await.unwrap();
}

#[tokio::test]
async fn detached_activity_keeps_its_session_owner_until_reconciled() {
    let fixture = TestStorage::new().await;
    let first = fixture.start_session().await;
    let second = fixture.start_session().await;
    let children = Arc::new(SubagentRegistry::new());
    let session = RunSession::new(fixture.storage.clone(), children.clone());
    let request = |session_id| RunRequest {
        session_id,
        limits: RunLimits::new(None, None),
        cancellation: RunCancellation::split(),
        keep_alive: None,
    };
    let mut first_lease = session.begin(request(first)).await.unwrap();
    let child = children.register("explore", "research", true);
    assert!(first_lease.finish_main().await.unwrap().active);
    assert!(session.begin(request(second)).await.is_err());
    children.finish(&child, crate::subagent::SubagentStatus::Succeeded, None);
    session.reconcile().await.unwrap();
    let mut second_lease = session.begin(request(second)).await.unwrap();
    second_lease.finish_main().await.unwrap();
    assert!(!session.is_active().await);
}

#[tokio::test(start_paused = true)]
async fn deadline_cancels_the_foreground_and_its_detached_children() {
    let cancellation = RunCancellation::split();
    let foreground = cancellation.foreground_token();
    let child = cancellation.detached_subagents_token();
    let deadline = RunLimits::new(Some(Duration::from_secs(2)), None)
        .select(0)
        .arm(cancellation);
    foreground.cancelled().await;
    assert!(child.is_cancelled());
    assert!(deadline.expired());
}

#[tokio::test(start_paused = true)]
async fn dropping_a_deadline_prevents_cancellation_after_the_run_has_finished() {
    let cancellation = RunCancellation::split();
    let foreground = cancellation.foreground_token();
    let child = cancellation.detached_subagents_token();
    let deadline = RunLimits::new(Some(Duration::from_secs(2)), None)
        .select(0)
        .arm(cancellation);
    tokio::task::yield_now().await;
    drop(deadline);
    tokio::time::advance(Duration::from_secs(3)).await;
    assert!(!foreground.is_cancelled());
    assert!(!child.is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn exhausted_preflight_does_not_cancel_unrelated_detached_work() {
    let cancellation = RunCancellation::split();
    let child = cancellation.detached_subagents_token();
    let timeout = RunLimits::new(None, Some(Duration::from_secs(1)))
        .with_policy(TimingPolicy::WallClock)
        .select(2_000);
    assert!(timeout.preflight().is_some());
    let deadline = timeout.arm(cancellation);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(!child.is_cancelled());
    assert!(!deadline.expired());
}

#[test]
fn unlimited_run_overrides_preserve_cumulative_session_limits() {
    let mut budget = RunBudget {
        max_turns: Some(5),
        max_run_seconds: Some(10),
        max_session_turns: Some(20),
        max_session_active_seconds: Some(60),
        max_session_cost_micros: Some(1_000),
        ..RunBudget::default()
    };
    BudgetOverrides {
        turns: LimitOverride::Unlimited,
        run_seconds: LimitOverride::Unlimited,
        ..BudgetOverrides::default()
    }
    .apply(&mut budget);
    assert_eq!((budget.max_turns, budget.max_run_seconds), (None, None));
    assert_eq!(
        (
            budget.max_session_turns,
            budget.max_session_active_seconds,
            budget.max_session_cost_micros
        ),
        (Some(20), Some(60), Some(1_000))
    );
}

async fn wait_for_idle(session: &RunSession) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while session.is_active().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unfinished_lease_cancels_both_lanes_and_releases_its_claim() {
    let fixture = TestStorage::new().await;
    let first = fixture.start_session().await;
    let next = fixture.start_session().await;
    let session = RunSession::new(fixture.storage.clone(), Arc::new(SubagentRegistry::new()));
    let cancellation = RunCancellation::split();
    let child = cancellation.detached_subagents_token();
    let lease = session
        .begin(RunRequest {
            session_id: first,
            limits: RunLimits::new(None, None),
            cancellation: cancellation.clone(),
            keep_alive: None,
        })
        .await
        .unwrap();
    drop(lease);
    assert!(cancellation.foreground_token().is_cancelled());
    assert!(child.is_cancelled());
    wait_for_idle(&session).await;
    let mut next = session
        .begin(RunRequest {
            session_id: next,
            limits: RunLimits::new(None, None),
            cancellation: RunCancellation::split(),
            keep_alive: None,
        })
        .await
        .unwrap();
    next.finish_main().await.unwrap();
}

#[tokio::test]
async fn panic_unwinding_releases_the_foreground_activity_lease() {
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let session = RunSession::new(fixture.storage.clone(), Arc::new(SubagentRegistry::new()));
    let owner = session.clone();
    let failed = tokio::spawn(async move {
        let _lease = owner
            .begin(RunRequest {
                session_id: id,
                limits: RunLimits::new(None, None),
                cancellation: RunCancellation::split(),
                keep_alive: None,
            })
            .await
            .unwrap();
        panic!("run failed after admission");
    });
    assert!(failed.await.unwrap_err().is_panic());
    wait_for_idle(&session).await;
}

#[tokio::test]
async fn cancelling_admission_cleans_up_after_the_in_flight_activation_finishes() {
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let session = RunSession::new(fixture.storage.clone(), Arc::new(SubagentRegistry::new()));
    let write = fixture.storage.begin_write().await.unwrap();
    let cancellation = RunCancellation::split();
    let mut activation = Box::pin(session.begin(RunRequest {
        session_id: id,
        limits: RunLimits::new(None, None),
        cancellation: cancellation.clone(),
        keep_alive: None,
    }));
    assert!(futures::poll!(activation.as_mut()).is_pending());
    drop(activation);
    drop(write);
    tokio::time::timeout(
        Duration::from_secs(30),
        cancellation.foreground_token().cancelled(),
    )
    .await
    .unwrap();
    wait_for_idle(&session).await;
}

#[tokio::test]
async fn normally_finished_lease_keeps_detached_children_alive() {
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let children = Arc::new(SubagentRegistry::new());
    let session = RunSession::new(fixture.storage.clone(), children.clone());
    let cancellation = RunCancellation::split();
    let child_token = cancellation.detached_subagents_token();
    let mut lease = session
        .begin(RunRequest {
            session_id: id,
            limits: RunLimits::new(None, None),
            cancellation,
            keep_alive: None,
        })
        .await
        .unwrap();
    let child = children.register("explore", "finish research", true);
    lease.finish_main().await.unwrap();
    drop(lease);
    assert!(!child_token.is_cancelled());
    assert!(session.is_active().await);
    children.finish(&child, crate::subagent::SubagentStatus::Succeeded, None);
    session.reconcile().await.unwrap();
    assert!(!session.is_active().await);
}

#[tokio::test]
async fn replacement_foreground_does_not_recover_a_live_runs_interval_markers() {
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let session = RunSession::new(fixture.storage.clone(), Arc::new(SubagentRegistry::new()));
    let request = || RunRequest {
        session_id: id,
        limits: RunLimits::new(None, None),
        cancellation: RunCancellation::split(),
        keep_alive: None,
    };
    let mut first = session.begin(request()).await.unwrap();
    let task = fixture
        .storage
        .start_task_run(id, None, "still running")
        .await
        .unwrap();
    session
        .checkpoint(
            task.id,
            &TimingCheckpoint {
                policy: TimingPolicy::ActiveCompute,
                wall_ms: 1,
                critical_path_ms: 1,
                active_compute_ms: 1,
                waiting_ms: 0,
                open_interval_count: 1,
                categories: vec![crate::timing::CategoryTimingDelta {
                    category: crate::timing::TimingCategory::ToolActive,
                    lane: crate::timing::TimingLane::Parent,
                    summed_ms: 1,
                    interval_count: 1,
                    open_count: 1,
                    latest_owner: None,
                    latest_reason: None,
                }],
            },
        )
        .await;
    let mut next = session.begin(request()).await.unwrap();
    let timing = fixture
        .storage
        .task_run_timing(task.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(timing.recovered_interval_count, 0);
    assert_eq!(timing.categories[0].open_count, 1);
    first.finish_main().await.unwrap();
    next.finish_main().await.unwrap();
}

#[tokio::test]
async fn admission_owner_outlives_abandoned_run_until_cleanup_and_children_settle() {
    #[derive(Debug)]
    struct Owner(Arc<AtomicBool>);
    impl Drop for Owner {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let children = Arc::new(SubagentRegistry::new());
    let session = RunSession::new(fixture.storage.clone(), children.clone());
    let released = Arc::new(AtomicBool::new(false));
    let owner = Arc::new(Owner(released.clone()));
    let lease = session
        .begin(RunRequest {
            session_id: id,
            limits: RunLimits::new(None, None),
            cancellation: RunCancellation::split(),
            keep_alive: Some(RunKeepAlive::new(owner.clone())),
        })
        .await
        .unwrap();
    let child = children.register("explore", "settle before release", true);
    drop(owner);
    drop(lease);
    assert!(!released.load(Ordering::Acquire));
    children.finish(&child, crate::subagent::SubagentStatus::Succeeded, None);
    session.wait_for_cleanup().await;
    assert!(released.load(Ordering::Acquire));
    assert!(!session.is_active().await);
}

#[tokio::test]
async fn cancelled_settlement_waiter_cannot_publish_terminal_state_before_its_timing() {
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let session = RunSession::new(fixture.storage.clone(), Arc::new(SubagentRegistry::new()));
    let task = fixture
        .storage
        .start_task_run(id, None, "settle with timing")
        .await
        .unwrap();
    let mut setup = fixture.storage.begin_write().await.unwrap();
    sqlx::query(
        "CREATE TRIGGER require_task_checkpoint BEFORE UPDATE OF outcome ON task_runs \
         WHEN NEW.outcome IS NOT NULL AND COALESCE(NEW.active_compute_ms, 0) <> 70 \
         BEGIN SELECT RAISE(ABORT, 'task terminalized before timing'); END",
    )
    .execute(&mut *setup)
    .await
    .unwrap();
    setup.commit().await.unwrap();
    assert!(
        fixture
            .storage
            .finish_task_run(task.id, TaskOutcome::Succeeded, None)
            .await
            .is_err(),
        "the fixture must reject a task outcome written ahead of its timing"
    );
    let write = fixture.storage.begin_write().await.unwrap();
    let mut settlement = Box::pin(session.complete(
        task.id,
        Some(TimingCheckpoint {
            policy: TimingPolicy::ActiveCompute,
            wall_ms: 100,
            critical_path_ms: 90,
            active_compute_ms: 70,
            waiting_ms: 20,
            categories: Vec::new(),
            open_interval_count: 0,
        }),
        TaskConclusion {
            outcome: TaskOutcome::Succeeded,
            reason: None,
        },
    ));
    assert!(futures::poll!(settlement.as_mut()).is_pending());
    drop(settlement);
    assert!(
        fixture
            .storage
            .task_run(task.id)
            .await
            .unwrap()
            .unwrap()
            .outcome
            .is_none()
    );
    drop(write);
    tokio::time::timeout(Duration::from_secs(30), session.wait_for_cleanup())
        .await
        .unwrap();
    assert_eq!(
        fixture
            .storage
            .task_run(task.id)
            .await
            .unwrap()
            .unwrap()
            .outcome,
        Some(TaskOutcome::Succeeded)
    );
    assert_eq!(
        fixture
            .storage
            .task_run_timing(task.id)
            .await
            .unwrap()
            .unwrap()
            .active_compute_ms,
        70
    );
}

#[tokio::test]
async fn detached_wall_limit_cancels_children_and_closes_the_union() {
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let mut tx = fixture.storage.begin_write().await.unwrap();
    sqlx::query("UPDATE sessions SET active_run_ms = 5000 WHERE id = ?")
        .bind(id.as_i64())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let children = Arc::new(SubagentRegistry::new());
    let session = RunSession::new(fixture.storage.clone(), children.clone());
    let limits =
        RunLimits::new(None, Some(Duration::from_secs(1))).with_policy(TimingPolicy::WallClock);
    let mut lease = session
        .begin(RunRequest {
            session_id: id,
            limits,
            cancellation: RunCancellation::split(),
            keep_alive: None,
        })
        .await
        .unwrap();
    let child = children.register("explore", "outstanding tail", true);
    let clock = lease.finish_main().await.unwrap();
    let tail = session
        .settle_detached(clock.active_run_ms, limits, Duration::from_secs(1), || {
            children.finish(&child, crate::subagent::SubagentStatus::Cancelled, None);
        })
        .await
        .unwrap();
    assert!(matches!(
        tail.exhaustion,
        Some(RunBudgetExhaustion::SessionTime {
            clock: crate::run_budget::SessionTimeClock::WallClock,
            ..
        })
    ));
    assert!(tail.active_run_ms >= 5000);
    assert!(!session.is_active().await);
    assert!(!children.has_running());
}

#[tokio::test]
async fn detached_wait_does_not_charge_compute_allowance_from_wall_time() {
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let children = Arc::new(SubagentRegistry::new());
    let session = RunSession::new(fixture.storage.clone(), children.clone());
    let limits =
        RunLimits::new(None, Some(Duration::from_secs(1))).with_policy(TimingPolicy::ActiveCompute);
    let mut lease = session
        .begin(RunRequest {
            session_id: id,
            limits,
            cancellation: RunCancellation::split(),
            keep_alive: None,
        })
        .await
        .unwrap();
    let child = children.register("explore", "finish naturally", true);
    lease.finish_main().await.unwrap();
    let mut waiter =
        Box::pin(
            session.settle_detached(5000, limits, Duration::from_secs(1), || {
                panic!("a wall reading must not consume the compute allowance");
            }),
        );
    assert!(futures::poll!(waiter.as_mut()).is_pending());
    children.finish(&child, crate::subagent::SubagentStatus::Succeeded, None);
    let tail = waiter.await.unwrap();
    assert!(tail.exhaustion.is_none());
    assert!(!session.is_active().await);
}

#[tokio::test]
async fn detached_wait_never_waits_for_a_foreground_record() {
    let fixture = TestStorage::new().await;
    let id = fixture.start_session().await;
    let children = Arc::new(SubagentRegistry::new());
    let session = RunSession::new(fixture.storage.clone(), children.clone());
    let limits = RunLimits::new(None, None);
    let mut lease = session
        .begin(RunRequest {
            session_id: id,
            limits,
            cancellation: RunCancellation::split(),
            keep_alive: None,
        })
        .await
        .unwrap();
    let child = children.register("explore", "foreground record", false);
    let clock = lease.finish_main().await.unwrap();
    let tail = tokio::time::timeout(
        Duration::from_secs(1),
        session.settle_detached(clock.active_run_ms, limits, Duration::from_secs(1), || {
            panic!("foreground is not a detached tail")
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(tail.exhaustion.is_none());
    assert!(
        session.is_active().await,
        "the foreground record still owns the union"
    );
    children.finish(&child, crate::subagent::SubagentStatus::Succeeded, None);
    session.reconcile().await.unwrap();
}

//! Background commands, subagents and shutdown.

use super::*;

fn shell() -> String {
    crate::util::shell::user_shell()
}

fn background_task_snapshot(
    id: &str,
    status: BackgroundTaskStatus,
    tool_call_id: Option<&str>,
    tail: &str,
) -> BackgroundTaskSnapshot {
    BackgroundTaskSnapshot {
        id: id.to_string(),
        incarnation: "test-task".to_string(),
        command: "sleep 30".to_string(),
        cwd: std::path::PathBuf::from("/tmp/project"),
        status,
        started_at: std::time::SystemTime::now(),
        finished_at: status.is_finished().then(std::time::SystemTime::now),
        exit_code: None,
        timeout_secs: 30,
        timed_out: false,
        tail: tail.to_string(),
        tail_truncated: false,
        total_output_chars: tail.chars().count(),
        version: 1,
        tool_call_id: tool_call_id.map(str::to_string),
    }
}

#[tokio::test]
async fn exact_tasks_command_opens_modal_while_agent_is_running() {
    let registry = Arc::new(BackgroundTaskRegistry::new());
    let terminals = Arc::new(crate::terminal::TerminalRegistry::new());
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("/tasks".to_string());
    let handled = open_tasks_command_if_exact("/tasks", &mut app, &registry, &terminals).await;

    assert!(handled);
    assert!(app.input().is_empty());
    assert!(app.transcript.is_empty());
    assert!(matches!(
        app.modal,
        Some(ModalKind::Manager(
            crate::tui::event::ManagerModal::TaskList { .. }
        ))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn task_list_includes_interactive_terminals() {
    let registry = Arc::new(BackgroundTaskRegistry::new());
    let terminals = Arc::new(crate::terminal::TerminalRegistry::new());
    let terminal = terminals
        .start("/bin/sh", "sleep 30", std::path::Path::new("/"), 60, None)
        .await
        .expect("PTY fixture should start");
    let mut app = app();

    refresh_background_task_list(&mut app, &registry, &terminals).await;
    app.reduce(AppAction::Modal(ModalAction::OpenTaskList));

    assert!(matches!(
        app.modal,
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::TaskList { ref tasks, .. }))
            if tasks.iter().any(|task| task.id == terminal.id)
    ));
    let _ = terminals.stop(&terminal.id).await;
}

#[tokio::test]
async fn deleting_selected_running_task_stops_then_removes_it() {
    let registry = Arc::new(BackgroundTaskRegistry::new());
    let terminals = Arc::new(crate::terminal::TerminalRegistry::new());
    let (runtime_tx, mut runtime_rx) = mpsc::unbounded_channel();
    let temp_dir = tempfile::TempDir::new().unwrap();
    let task = registry
        .start(&shell(), "sleep 5", temp_dir.path(), 30)
        .await
        .unwrap();
    let mut app = app();
    refresh_background_task_list(&mut app, &registry, &terminals).await;
    app.reduce(AppAction::Modal(ModalAction::OpenTaskList));

    start_delete_selected_background_task(
        &mut app,
        registry.clone(),
        terminals.clone(),
        runtime_tx,
    );

    assert!(matches!(
        app.notices.task_list_status.as_deref(),
        Some(status) if status == format!("Stopping {}...", task.id)
    ));

    let event = tokio::time::timeout(Duration::from_secs(10), runtime_rx.recv())
        .await
        .expect("removal should finish")
        .expect("runtime event should be sent");
    assert!(matches!(
        &event,
        RuntimeEvent::Command(CommandEvent::BackgroundTaskRemovalFinished { task_id, error: None })
            if task_id == &task.id
    ));
    app.reduce(AppAction::Core(CoreAction::Runtime(event)));
    refresh_background_task_list(&mut app, &registry, &terminals).await;

    assert!(registry.list().await.is_empty());
    assert!(matches!(
        app.notices.task_list_status.as_deref(),
        Some(status) if status == format!("Removed {}.", task.id)
    ));
    assert!(matches!(
        app.modal,
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::TaskList { ref tasks, .. })) if tasks.is_empty()
    ));
}

#[test]
fn background_task_events_request_task_modal_refresh() {
    let mut app = app();

    let refresh = apply_background_task_event(
        &mut app,
        BackgroundTaskEvent::Removed {
            task_id: "bg-1".to_string(),
        },
    );

    assert_eq!(
        refresh,
        BackgroundTaskUiEffect {
            refresh_task_list: true,
            wake_candidate: false,
        }
    );
}

#[test]
fn background_task_finished_event_updates_attached_tool_and_refreshes_tasks() {
    let mut app = app();
    let now = Instant::now();
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolStarted {
        id: "call-1".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"sleep 1","run_in_background":true}"#.to_string(),
        started_at: now,
        started_at_ms: crate::util::time::now_ms(),
    })));

    let refresh = apply_background_task_event(
        &mut app,
        BackgroundTaskEvent::Finished {
            task_id: "bg-1".to_string(),
            tool_call_id: Some("call-1".to_string()),
            status: BackgroundTaskStatus::Succeeded,
            summary: "done".to_string(),
            success: true,
            version: 2,
            finished_at_ms: Some(1_700_000_000_000),
        },
    );

    assert_eq!(
        refresh,
        BackgroundTaskUiEffect {
            refresh_task_list: true,
            wake_candidate: true,
        }
    );
    assert!(matches!(
        app.tool_activity("call-1").map(|activity| activity.status),
        Some(crate::tui::app::ToolStatus::Succeeded)
    ));
}

#[test]
fn stopped_background_task_finish_does_not_request_wake() {
    let mut app = app();

    let effect = apply_background_task_event(
        &mut app,
        BackgroundTaskEvent::Finished {
            task_id: "bg-1".to_string(),
            tool_call_id: Some("call-1".to_string()),
            status: BackgroundTaskStatus::Stopped,
            summary: "stopped".to_string(),
            success: false,
            version: 2,
            finished_at_ms: None,
        },
    );

    assert_eq!(
        effect,
        BackgroundTaskUiEffect {
            refresh_task_list: true,
            wake_candidate: false,
        }
    );
}

#[test]
fn terminal_wait_and_finish_update_attached_bash_tool() {
    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolStarted {
        id: "call-pty".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"read answer","interactive":true}"#.to_string(),
        started_at: Instant::now(),
        started_at_ms: crate::util::time::now_ms(),
    })));

    let waiting = apply_terminal_event(
        &mut app,
        TerminalEvent::WaitingForInput {
            terminal_id: "pty-1".to_string(),
            tool_call_id: Some("call-pty".to_string()),
            summary: "waiting for input".to_string(),
            version: 2,
        },
    );
    assert!(waiting.wake_candidate);
    let activity = app
        .tool_activity("call-pty")
        .expect("tool should remain visible");
    assert_eq!(activity.status, ToolStatus::Running);
    assert_eq!(activity.result.as_deref(), Some("waiting for input"));

    let finished = apply_terminal_event(
        &mut app,
        TerminalEvent::Finished {
            terminal_id: "pty-1".to_string(),
            tool_call_id: Some("call-pty".to_string()),
            status: TerminalStatus::Succeeded,
            summary: "terminal complete".to_string(),
            success: true,
            version: 2,
            finished_at_ms: Some(1_700_000_000_000),
        },
    );
    assert!(finished.wake_candidate);
    let activity = app
        .tool_activity("call-pty")
        .expect("tool should remain visible");
    assert_eq!(activity.status, ToolStatus::Succeeded);
    assert_eq!(activity.result.as_deref(), Some("terminal complete"));
}

#[test]
fn resume_marks_process_local_interactive_terminal_as_lost() {
    let now = Instant::now();
    let mut items = vec![TranscriptItem::ToolActivity(ToolActivity {
        id: "call-pty".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"repl","interactive":true}"#.to_string(),
        delegated_model: None,
        tool_result: None,
        status: ToolStatus::Running,
        result: Some("Started interactive terminal pty-1".to_string()),
        diff: None,
        started_at: now,
        finished_at: None,
        timing: Default::default(),
    })];

    let lost = normalize_lost_interactive_terminals(&mut items);

    let TranscriptItem::ToolActivity(activity) = &items[0] else {
        panic!("expected tool activity");
    };
    assert_eq!(activity.status, ToolStatus::Failed);
    assert_eq!(lost, vec!["pty-1"]);
    assert!(activity.finished_at.is_some());
    assert!(
        activity
            .result
            .as_deref()
            .is_some_and(|result| result.contains("process-local"))
    );
}

#[test]
fn shutdown_background_task_snapshot_finishes_attached_tool_before_persistence() {
    let mut app = app();
    let started_at = Instant::now();
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolStarted {
        id: "call-1".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"sleep 30","run_in_background":true}"#.to_string(),
        started_at,
        started_at_ms: crate::util::time::now_ms(),
    })));
    app.reduce(AppAction::Core(CoreAction::Runtime(RuntimeEvent::Run(
        RunEvent::Finished(Ok(crate::tui::event::AgentRunOutcome::Completed)),
    ))));
    assert!(matches!(
        app.tool_activity("call-1").map(|activity| activity.status),
        Some(ToolStatus::Running)
    ));
    let group_id = app.stream.active_execution_group_id;
    app.task_state = TaskState::Exiting;

    let effect = apply_background_task_snapshot(
        &mut app,
        &background_task_snapshot(
            "bg-1",
            BackgroundTaskStatus::Stopped,
            Some("call-1"),
            "partial output",
        ),
    );

    assert_eq!(
        effect,
        BackgroundTaskUiEffect {
            refresh_task_list: true,
            wake_candidate: false,
        }
    );
    let activity = app.tool_activity("call-1").expect("tool remains visible");
    assert_eq!(activity.status, ToolStatus::Interrupted);
    let result = activity.result.as_deref().unwrap_or_default();
    assert!(result.contains("stopped"), "result: {result}");
    assert!(result.contains("partial output"), "result: {result}");
    assert!(app.activity.active_tools.is_empty());
    assert!(app.stream.active_execution_group_id.is_none());
    let group = app
        .execution_group(group_id.expect("background group stays active until shutdown cleanup"))
        .expect("group remains in transcript");
    assert!(group.finished_at.is_some());
}

#[test]
fn snapshot_completions_carry_their_actual_finish_clock() {
    let mut app = app();
    let now = Instant::now();
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolStarted {
        id: "call-bg".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"sleep 30","run_in_background":true}"#.to_string(),
        started_at: now,
        started_at_ms: crate::util::time::now_ms(),
    })));
    app.task_state = TaskState::Exiting;

    // The task finished while the UI was busy: the persisted completion time
    // must come from the snapshot's clock, not this frame's receipt time (#166).
    let finished_at = std::time::SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000);
    let mut task = background_task_snapshot(
        "bg-1",
        BackgroundTaskStatus::Succeeded,
        Some("call-bg"),
        "done",
    );
    task.finished_at = Some(finished_at);
    let _ = apply_background_task_snapshot(&mut app, &task);
    assert_eq!(
        app.tool_activity("call-bg")
            .expect("activity")
            .timing
            .finished_at_ms,
        Some(1_700_000_000_000)
    );

    // Same contract for an interactive terminal's completion.
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolStarted {
        id: "call-pty".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"repl","interactive":true}"#.to_string(),
        started_at: now,
        started_at_ms: crate::util::time::now_ms(),
    })));
    let terminal = TerminalSnapshot {
        id: "pty-1".to_string(),
        incarnation: "inc".to_string(),
        command: "repl".to_string(),
        cwd: std::path::PathBuf::from("/tmp/project"),
        status: TerminalStatus::Succeeded,
        started_at: std::time::SystemTime::UNIX_EPOCH,
        finished_at: Some(finished_at),
        exit_code: Some(0),
        timeout_secs: 5,
        tail: "bye".to_string(),
        tail_truncated: false,
        total_output_chars: 3,
        version: 2,
        confined: false,
        tool_call_id: Some("call-pty".to_string()),
        rows: 24,
        cols: 80,
        prompt_state: crate::terminal::TerminalPromptState::Unknown,
        screen: String::new(),
    };
    let _ = apply_terminal_snapshot(&mut app, &terminal);
    assert_eq!(
        app.tool_activity("call-pty")
            .expect("terminal activity")
            .timing
            .finished_at_ms,
        Some(1_700_000_000_000)
    );
}

#[test]
fn completed_detached_subagent_finishes_attached_agent_tool() {
    let mut app = app();
    let started_at = Instant::now();
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolStarted {
        id: "call-1".to_string(),
        name: "agent".to_string(),
        arguments: r#"{"agent":"explore","prompt":"Review area","run_in_background":true}"#
            .to_string(),
        started_at,
        started_at_ms: crate::util::time::now_ms(),
    })));
    assert!(matches!(
        app.tool_activity("call-1").map(|activity| activity.status),
        Some(ToolStatus::Running)
    ));

    let subagents = crate::subagent::SubagentRegistry::new();
    let subtask_id = subagents.register("explore", "Review area", true);
    subagents
        .attach_tool_call(&subtask_id, "call-1")
        .expect("subagent should exist");
    subagents.finish(
        &subtask_id,
        crate::subagent::SubagentStatus::Succeeded,
        Some("all clear".to_string()),
    );
    let expected_finished_at_ms = subagents
        .snapshot(&subtask_id)
        .and_then(|snapshot| snapshot.finished_at)
        .and_then(crate::util::time::system_time_to_ms)
        .expect("finished subagent has a wall-clock endpoint");

    assert!(apply_completed_subagent_tool_calls(&mut app, &subagents));
    let activity = app.tool_activity("call-1").expect("tool remains visible");
    assert_eq!(activity.status, ToolStatus::Succeeded);
    assert_eq!(
        activity.timing.finished_at_ms,
        Some(expected_finished_at_ms)
    );
    assert!(
        activity
            .result
            .as_deref()
            .is_some_and(|result| result.contains("all clear")),
        "result: {:?}",
        activity.result
    );
    assert!(app.activity.active_tools.is_empty());
    assert!(!apply_completed_subagent_tool_calls(&mut app, &subagents));
}

#[test]
fn completed_subagent_reconciles_after_late_tool_started_event() {
    let mut app = app();
    let subagents = crate::subagent::SubagentRegistry::new();
    let subtask_id = subagents.register("explore", "Review area", true);
    subagents
        .attach_tool_call(&subtask_id, "call-1")
        .expect("subagent should exist");
    subagents.finish(
        &subtask_id,
        crate::subagent::SubagentStatus::Succeeded,
        Some("all clear".to_string()),
    );

    assert!(!apply_completed_subagent_tool_calls(&mut app, &subagents));
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolStarted {
        id: "call-1".to_string(),
        name: "agent".to_string(),
        arguments: r#"{"agent":"explore","prompt":"Review area","run_in_background":true}"#
            .to_string(),
        started_at: Instant::now(),
        started_at_ms: crate::util::time::now_ms(),
    })));

    assert!(apply_completed_subagent_tool_calls(&mut app, &subagents));
    assert_eq!(
        app.tool_activity("call-1").map(|activity| activity.status),
        Some(ToolStatus::Succeeded)
    );
    assert!(app.activity.active_tools.is_empty());
}

#[tokio::test]
async fn background_wake_starts_agent_with_completed_task_output() {
    let registry = Arc::new(BackgroundTaskRegistry::new());
    let temp_dir = tempfile::TempDir::new().unwrap();
    let task = registry
        .start(&shell(), "printf wake-output", temp_dir.path(), 5)
        .await
        .unwrap();
    registry.attach_tool_call(&task.id, "call-1").await.unwrap();
    registry
        .wait_for_task(&task.id, Duration::from_secs(2))
        .await
        .unwrap();
    assert!(registry.agent_wake_ready().await);

    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, requests) = CapturingProvider::new();
    let agent = test_agent(Box::new(provider));
    agent.lock().await.set_background_tasks(registry.clone());
    let mut app = app();
    let mut pending = Some(Instant::now() - Duration::from_millis(1));
    let subagents = Arc::new(crate::subagent::SubagentRegistry::new());
    let terminals = Arc::new(crate::terminal::TerminalRegistry::new());

    let peer_bus = Arc::new(crate::peer::PeerBus::new(
        crate::storage::Storage::open_at(temp_dir.path().join("t.db"))
            .await
            .unwrap(),
        Arc::new(tokio::sync::Mutex::new(None)),
        temp_dir.path().to_path_buf(),
    ));
    maybe_start_background_wake(
        &mut pending,
        &mut app,
        &mut tasks,
        WakeHandles {
            agent,
            sink: Arc::new(NullSink),
            background_tasks: &registry,
            terminals: &terminals,
            subagents: &subagents,
            peer_bus: &peer_bus,
        },
    )
    .await;

    assert!(pending.is_none());
    assert_eq!(app.task_state, TaskState::Running);
    assert!(tasks.is_busy());

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("background wake run should finish");

    let requests = requests.lock().await;
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("wake-output")),
        "request messages: {:?}",
        requests[0]
    );
    assert!(!registry.agent_wake_ready().await);
}

#[tokio::test]
async fn background_wake_recovers_missed_events_and_survives_policy_deferral() {
    for detached_review in [false, true] {
        let registry = Arc::new(BackgroundTaskRegistry::new());
        let subagents = Arc::new(crate::subagent::SubagentRegistry::new());
        let terminals = Arc::new(crate::terminal::TerminalRegistry::new());
        let temp_dir = tempfile::TempDir::new().unwrap();
        if detached_review {
            let id = subagents.register("review", "Review changes", true);
            subagents.attach_tool_call(&id, "call-review").unwrap();
            subagents.finish(
                &id,
                crate::subagent::SubagentStatus::Succeeded,
                Some("review-completion".to_string()),
            );
        } else {
            let task = registry
                .start(&shell(), "printf task-completion", temp_dir.path(), 5)
                .await
                .unwrap();
            registry
                .attach_tool_call(&task.id, "call-task")
                .await
                .unwrap();
            registry
                .wait_for_task(&task.id, Duration::from_secs(2))
                .await
                .unwrap();
        }
        let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(runtime_tx);
        let (provider, requests) = CapturingProvider::new();
        let agent = test_agent(Box::new(provider));
        agent.lock().await.set_background_tasks(registry.clone());
        let mut app = app();
        let peer_bus = Arc::new(crate::peer::PeerBus::new(
            crate::storage::Storage::open_at(temp_dir.path().join("t.db"))
                .await
                .unwrap(),
            Arc::new(tokio::sync::Mutex::new(None)),
            temp_dir.path().to_path_buf(),
        ));
        // No event receiver existed when the work finished.
        let mut pending = None;
        assert!(
            !maybe_start_background_wake(
                &mut pending,
                &mut app,
                &mut tasks,
                WakeHandles {
                    agent: agent.clone(),
                    sink: Arc::new(NullSink),
                    background_tasks: &registry,
                    terminals: &terminals,
                    subagents: &subagents,
                    peer_bus: &peer_bus,
                },
            )
            .await
        );
        assert!(
            pending.is_some(),
            "registry must recover the lost completion"
        );
        pending = Some(Instant::now() - Duration::from_millis(1));
        agent.lock().await.goal.request_start();
        assert!(
            !maybe_start_background_wake(
                &mut pending,
                &mut app,
                &mut tasks,
                WakeHandles {
                    agent: agent.clone(),
                    sink: Arc::new(NullSink),
                    background_tasks: &registry,
                    terminals: &terminals,
                    subagents: &subagents,
                    peer_bus: &peer_bus,
                },
            )
            .await
        );
        assert!(
            pending.is_some(),
            "policy deferral must not discard the wake"
        );
        assert!(!tasks.is_busy());
        agent.lock().await.goal.cancel_start();
        assert!(
            maybe_start_background_wake(
                &mut pending,
                &mut app,
                &mut tasks,
                WakeHandles {
                    agent: agent.clone(),
                    sink: Arc::new(NullSink),
                    background_tasks: &registry,
                    terminals: &terminals,
                    subagents: &subagents,
                    peer_bus: &peer_bus,
                },
            )
            .await
        );
        assert!(pending.is_none());
        tokio::time::timeout(Duration::from_secs(2), async {
            while tasks.poll_finished().await.is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(requests.lock().await.len(), 1);
    }
}

#[tokio::test]
async fn background_wake_resumes_under_the_active_persona_mode() {
    // A wake must not flip the session's persona: with the plan view active, a
    // hardcoded Coding resume turned the read-only planner into a mutating
    // coding agent, which then implemented the freshly drafted plan without
    // `/start` — bypassing phased todo seeding and canvas progress.
    let registry = Arc::new(BackgroundTaskRegistry::new());
    let temp_dir = tempfile::TempDir::new().unwrap();
    let task = registry
        .start(&shell(), "printf wake-output", temp_dir.path(), 5)
        .await
        .unwrap();
    registry.attach_tool_call(&task.id, "call-1").await.unwrap();
    registry
        .wait_for_task(&task.id, Duration::from_secs(2))
        .await
        .unwrap();

    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, _requests) = CapturingProvider::new();
    let agent = test_agent(Box::new(provider));
    agent.lock().await.set_background_tasks(registry.clone());
    let mut app = app();
    app.persona.active_persona = crate::agent::ActivePersona::Builtin(AgentMode::Planning);
    let mut pending = Some(Instant::now() - Duration::from_millis(1));
    let subagents = Arc::new(crate::subagent::SubagentRegistry::new());
    let terminals = Arc::new(crate::terminal::TerminalRegistry::new());
    let peer_bus = Arc::new(crate::peer::PeerBus::new(
        crate::storage::Storage::open_at(temp_dir.path().join("t.db"))
            .await
            .unwrap(),
        Arc::new(tokio::sync::Mutex::new(None)),
        temp_dir.path().to_path_buf(),
    ));
    maybe_start_background_wake(
        &mut pending,
        &mut app,
        &mut tasks,
        WakeHandles {
            agent: agent.clone(),
            sink: Arc::new(NullSink),
            background_tasks: &registry,
            terminals: &terminals,
            subagents: &subagents,
            peer_bus: &peer_bus,
        },
    )
    .await;
    assert!(tasks.is_busy());

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("background wake run should finish");

    // `set_mode` returns None when the mode already matches: the resume must
    // have run under Planning, not silently switched the agent to Coding.
    assert!(
        agent.lock().await.set_mode(AgentMode::Planning).is_none(),
        "wake resume must preserve the active planning persona"
    );
}

/// Thread-local tracing capture so shutdown tests can assert on what the drain
/// actually logs. `set_default` (not `init`) keeps it thread-scoped, which is
/// what the test harness needs — tests in this binary run on separate threads.
#[derive(Clone, Default)]
struct CapturedLogs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn text(&self) -> String {
        let bytes = self.0.lock().expect("captured log buffer lock").clone();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("captured log buffer lock")
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn capture_logs_at_debug() -> (CapturedLogs, tracing::subscriber::DefaultGuard) {
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::DEBUG)
        .without_time()
        .with_target(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (logs, guard)
}

#[tokio::test]
async fn shutdown_drain_treats_aborted_spawns_as_expected_cancellation() {
    let mut spawns = tokio::task::JoinSet::new();
    for _ in 0..4 {
        spawns.spawn(std::future::pending::<()>());
    }
    // Let every spawn reach its first await point so the abort below lands on
    // *running* tasks, which is the shape a real shutdown drains.
    tokio::task::yield_now().await;
    spawns.abort_all();

    let (logs, _guard) = capture_logs_at_debug();
    drain_background_spawns(&mut spawns).await;

    let captured = logs.text();
    assert!(
        captured.contains("cancelled during shutdown"),
        "expected debug-level cancellation traces, captured:\n{captured}"
    );
    assert!(
        !captured.contains("ERROR"),
        "normal shutdown must not report cancellations at error level:\n{captured}"
    );
    assert!(
        !captured.contains("panicked"),
        "cancelled tasks are not panics:\n{captured}"
    );
}

#[tokio::test]
async fn shutdown_drain_reports_a_panicking_spawn_at_error_level() {
    let mut spawns = tokio::task::JoinSet::new();
    // Not aborted: a real panic must still be attributable after the change to
    // silence expected cancellation.
    spawns.spawn(async {
        panic!("spawn drain test panic");
    });

    let (logs, _guard) = capture_logs_at_debug();
    drain_background_spawns(&mut spawns).await;

    let captured = logs.text();
    assert!(
        captured.contains("ERROR") && captured.contains("failed during shutdown"),
        "a panicking spawn must be surfaced at error level:\n{captured}"
    );
}

#[tokio::test(start_paused = true)]
async fn shutdown_drain_stays_bounded_when_a_spawn_ignores_cancellation() {
    let mut spawns = tokio::task::JoinSet::new();
    // An abort can cancel a queued blocking job. Wait for its body to start
    // so this test always exercises the deadline, never the cancellation log.
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    spawns.spawn_blocking(move || {
        started_tx.send(()).expect("signal blocking task start");
        let _ = release_rx.recv();
    });
    started_rx.await.expect("blocking task started");
    spawns.abort_all();

    {
        let mut drain = std::pin::pin!(drain_background_spawns(&mut spawns));
        assert!(futures::poll!(&mut drain).is_pending());
        // A running blocking task prevents auto-advance. Register a second
        // timer beyond the two-second deadline and wait for timer delivery
        // after advancing, rather than assuming a fixed number of yields.
        tokio::join!(
            biased;
            tokio::time::sleep(Duration::from_millis(2500)),
            tokio::time::advance(Duration::from_secs(3)),
        );
        assert!(
            futures::poll!(&mut drain).is_ready(),
            "the drain must stop at its deadline while the blocking task is parked"
        );
    }

    assert_eq!(
        spawns.len(),
        1,
        "the running task must still be outstanding"
    );
    drop(release_tx);
    spawns
        .join_next()
        .await
        .expect("blocking task present")
        .expect("blocking task finished normally");
}

#[test]
fn background_output_is_sanitized_before_transcript_capture() {
    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::ToolStarted {
        id: "attached".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"echo output","run_in_background":true}"#.to_string(),
        started_at: Instant::now(),
        started_at_ms: crate::util::time::now_ms(),
    })));
    let token = format!("ghp_{}", "a".repeat(40));
    let raw = format!("{}\x1b[31m{}", &token[..12], &token[12..]);
    for tail in [&raw[..8], raw.as_str()] {
        apply_background_task_event(
            &mut app,
            BackgroundTaskEvent::Output {
                task_id: "bg-redact".to_string(),
                tool_call_id: Some("orphan".to_string()),
                tail: tail.to_string(),
                version: 1,
            },
        );
    }
    apply_background_task_event(
        &mut app,
        BackgroundTaskEvent::Finished {
            task_id: "bg-redact".to_string(),
            tool_call_id: Some("orphan".to_string()),
            status: BackgroundTaskStatus::Succeeded,
            summary: raw.clone(),
            success: true,
            version: 2,
            finished_at_ms: None,
        },
    );
    apply_background_task_snapshot(
        &mut app,
        &background_task_snapshot(
            "bg-redact",
            BackgroundTaskStatus::Stopped,
            Some("attached"),
            &raw,
        ),
    );
    let activity = app.tool_activity("attached").expect("attached tool");
    assert!(
        activity
            .result
            .as_deref()
            .expect("result")
            .contains("[REDACTED:GitHub token]")
    );
    let captured = format!("{:?}", app.transcript.shared_items());
    assert!(!captured.contains(&token));
    assert!(!captured.contains(&token[12..]));
    assert!(captured.contains("[REDACTED:GitHub token]"));
}

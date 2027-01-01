//! Messages and commands that wait for a run.

use super::*;

#[tokio::test]
async fn running_enter_queues_normal_text_for_the_next_step() {
    let (mut tasks, _runtime_rx) = running_tasks().await;
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("follow up".to_string());
    assert!(enqueue_running_follow_up(
        &mut app,
        &tasks,
        FollowUpDelivery::Queue,
        &crate::provider::ProviderRegistry::default_registry(),
        None,
    ));

    assert_eq!(app.input(), "");
    assert_eq!(app.composer.text, "");
    assert!(matches!(
        app.queue.queued_inputs.as_slice(),
        [QueuedInput {
            id: 1,
            text,
            mode: AgentMode::Coding,
            delivery: FollowUpDelivery::Queue,
            ..
        }] if text == "follow up"
    ));
    assert!(matches!(
        app.transcript.last(),
        Some(TranscriptItem::QueuedUserMessage { text, .. }) if text == "follow up"
    ));
    tasks.abort();
}

#[tokio::test]
async fn a_message_nothing_can_take_says_it_waits_for_the_next_turn() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.task_state = TaskState::Shell;
    app.composer.set_text("after the command".to_string());
    assert!(enqueue_running_follow_up(
        &mut app,
        &tasks,
        FollowUpDelivery::Queue,
        &crate::provider::ProviderRegistry::default_registry(),
        None,
    ));
    assert_eq!(
        app.queue.queued_inputs[0].delivery,
        FollowUpDelivery::NextTurn
    );
    assert!(matches!(
        app.transcript.last(),
        Some(TranscriptItem::QueuedUserMessage {
            delivery: FollowUpDelivery::NextTurn,
            ..
        })
    ));
}

#[tokio::test]
async fn normal_follow_up_reaches_the_active_run() {
    struct BoundaryProvider {
        capture: CapturingProvider,
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl crate::provider::test_utils::ScriptedProvider for BoundaryProvider {
        async fn stream(
            &self,
            messages: &[ChatCompletionRequestMessage],
            tools: &[ChatCompletionTool],
            cancellation: tokio_util::sync::CancellationToken,
            sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            let response = self
                .capture
                .chat_stream(messages, tools, cancellation.clone(), sink)
                .await?;
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                self.started.notify_one();
                self.release.notified().await;
            }
            assert!(!cancellation.is_cancelled());
            Ok(response)
        }
    }
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (capture, requests) = CapturingProvider::new();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let agent = test_agent(Box::new(BoundaryProvider {
        capture,
        started: started.clone(),
        release: release.clone(),
        calls: AtomicUsize::new(0),
    }));
    tasks
        .start_agent_run(
            agent,
            crate::agent::UserInput::from_text("Explain the code"),
            Arc::new(NullSink),
            crate::agent::ActivePersona::Builtin(AgentMode::Coding),
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("Also explain the API".into());
    assert!(enqueue_running_follow_up(
        &mut app,
        &tasks,
        FollowUpDelivery::Queue,
        &crate::provider::ProviderRegistry::default_registry(),
        None
    ));
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        while tasks.poll_finished().await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let requests = requests.lock().await;
    assert!(requests.len() >= 2);
    assert!(
        requests[1]
            .iter()
            .any(|text| text == "Also explain the API")
    );
}

#[tokio::test]
async fn goal_follow_up_reaches_the_same_run_without_interrupting_or_replacing_objective() {
    struct BoundaryProvider {
        capture: CapturingProvider,
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl crate::provider::test_utils::ScriptedProvider for BoundaryProvider {
        async fn stream(
            &self,
            messages: &[ChatCompletionRequestMessage],
            tools: &[ChatCompletionTool],
            cancellation: tokio_util::sync::CancellationToken,
            sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            let response = self
                .capture
                .chat_stream(messages, tools, cancellation.clone(), sink)
                .await?;
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                self.started.notify_one();
                self.release.notified().await;
            }
            assert!(
                !cancellation.is_cancelled(),
                "conversation must preserve the run"
            );
            if call == 1 {
                Ok(StreamedResponse {
                    tool_calls: vec![crate::provider::ToolCall {
                        id: "goal-complete".into(),
                        name: "goal_complete".into(),
                        arguments:
                            r#"{"evidence":"The explanation and follow-up were addressed."}"#.into(),
                    }],
                    ..StreamedResponse::default()
                })
            } else {
                Ok(response)
            }
        }
    }
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, requests) = CapturingProvider::new();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let agent = test_agent(Box::new(BoundaryProvider {
        capture: provider,
        started: started.clone(),
        release: release.clone(),
        calls: AtomicUsize::new(0),
    }));
    let goal = agent.lock().await.goal.clone();
    let objective = goal
        .set("Explain the implementation with code evidence")
        .await
        .unwrap();
    tasks
        .start_agent_run(
            agent.clone(),
            crate::agent::UserInput::from_text(&objective.objective),
            Arc::new(NullSink),
            crate::agent::ActivePersona::Builtin(AgentMode::Coding),
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("Also explain the API".into());
    assert!(enqueue_running_follow_up(
        &mut app,
        &tasks,
        FollowUpDelivery::Queue,
        &crate::provider::ProviderRegistry::default_registry(),
        None,
    ));
    assert_eq!(app.task_state, TaskState::Running);
    assert_eq!(goal.snapshot().await.unwrap().id, objective.id);
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        while tasks.poll_finished().await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let requests = requests.lock().await;
    assert!(requests[0].iter().any(|text| text == &objective.objective));
    assert_eq!(requests.len(), 3);
    assert!(
        !requests[0]
            .iter()
            .any(|text| text == "Also explain the API")
    );
    assert!(
        requests[1]
            .iter()
            .any(|text| text == "Also explain the API")
    );
    assert!(
        requests[1]
            .iter()
            .any(|text| text.contains(&objective.objective))
    );
    assert_eq!(goal.snapshot().await.unwrap().id, objective.id);
}

#[tokio::test]
async fn running_follow_up_does_not_accept_slash_commands() {
    let (mut tasks, _runtime_rx) = running_tasks().await;
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("/clear".to_string());
    assert!(!enqueue_running_follow_up(
        &mut app,
        &tasks,
        FollowUpDelivery::Steer,
        &crate::provider::ProviderRegistry::default_registry(),
        None,
    ));

    assert_eq!(app.input(), "/clear");
    assert_eq!(app.composer.text, "/clear");
    assert!(app.queue.queued_inputs.is_empty());
    assert!(matches!(
        app.transcript.last(),
        Some(TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Error,
            ..
        })
    ));
    tasks.abort();
}

#[tokio::test]
async fn cancel_queued_action_removes_message_from_active_task_queue() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, requests) = CapturingProvider::new();
    let agent = test_agent(Box::new(provider));
    let agent_guard = agent.lock().await;
    tasks
        .start_agent_run(
            agent.clone(),
            crate::agent::UserInput::from_text("initial"),
            Arc::new(NullSink),
            crate::agent::ActivePersona::Builtin(AgentMode::Coding),
        )
        .expect("agent run should start");

    let mut app = app();
    app.task_state = TaskState::Running;
    for (id, text) in [(1, "remove me"), (2, "keep me")] {
        tasks
            .queue_agent_message(QueuedUserMessage {
                id,
                display_text: text.to_string(),
                transcript_text: text.to_string(),
                input: crate::agent::UserInput::from_text(text),
            })
            .expect("queued message should send to active task");
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id,
                text: text.to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));
    }

    apply_action_with_task_side_effects(
        AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::CancelQueuedInput { id: 1 },
        )),
        &mut app,
        &tasks,
    );
    drop(agent_guard);

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("agent run should finish");

    let requests = requests.lock().await;
    assert_eq!(
        requests.as_slice(),
        &[vec!["initial".to_string(), "keep me".to_string()]]
    );
    assert!(matches!(
        app.queue.queued_inputs.as_slice(),
        [QueuedInput { id: 2, text, .. }] if text == "keep me"
    ));
}

#[tokio::test]
async fn withdraw_queued_action_cancels_and_restores_most_recent_message() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, requests) = CapturingProvider::new();
    let agent = test_agent(Box::new(provider));
    let agent_guard = agent.lock().await;
    tasks
        .start_agent_run(
            agent.clone(),
            crate::agent::UserInput::from_text("initial"),
            Arc::new(NullSink),
            crate::agent::ActivePersona::Builtin(AgentMode::Coding),
        )
        .expect("agent run should start");

    let mut app = app();
    app.task_state = TaskState::Running;
    for (id, text) in [(1, "tell me more"), (2, "keep me")] {
        tasks
            .queue_agent_message(QueuedUserMessage {
                id,
                display_text: text.to_string(),
                transcript_text: text.to_string(),
                input: crate::agent::UserInput::from_text(text),
            })
            .expect("queued message should send to active task");
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id,
                text: text.to_string(),
                content: crate::tui::app::ComposerContent {
                    text: text.to_string(),
                    chips: Vec::new(),
                },
                mode: AgentMode::Coding,
            },
        )));
    }

    apply_action_with_task_side_effects(
        AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::WithdrawQueuedInput,
        )),
        &mut app,
        &tasks,
    );
    drop(agent_guard);

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("agent run should finish");

    let requests = requests.lock().await;
    assert_eq!(
        requests.as_slice(),
        &[vec!["initial".to_string(), "tell me more".to_string()]]
    );
    assert_eq!(app.input(), "keep me");
    assert_eq!(app.composer.text, "keep me");
    assert!(matches!(
        app.queue.queued_inputs.as_slice(),
        [QueuedInput { id: 1, text, .. }] if text == "tell me more"
    ));
}

#[tokio::test]
async fn pending_queued_input_dispatches_when_idle() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueNextInput {
            id: 3,
            text: "run me next".to_string(),
            content: crate::tui::app::ComposerContent::default(),
            mode: AgentMode::Planning,
        },
    )));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));
    let mut repo_map = empty_repo_map_injector();

    start_pending_queued_run_if_idle(
        &mut app,
        &mut tasks,
        test_agent(Box::new(CompleteProvider)),
        Arc::new(NullSink),
        &mut repo_map,
        &ProviderRegistry::default_registry(),
        &test_model_catalog(),
    )
    .await;

    assert!(app.queue.queued_inputs.is_empty());
    assert_eq!(app.task_state, TaskState::Running);
    assert!(tasks.is_busy());
    assert!(matches!(
        app.transcript.as_slice(),
        [TranscriptItem::UserMessage { text }] if text == "run me next"
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("queued fallback run should finish");
}

/// Regression: the primary queued message opens the run via `begin_run`, so it
/// must be excluded from the pre-seeded queue channel — leaving it in delivered
/// it twice (duplicate transcript row + duplicate model input).
#[tokio::test]
async fn pending_queued_run_does_not_resend_primary_message() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    for (id, text) in [(1, "primary"), (2, "follow-up")] {
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::QueueNextInput {
                id,
                text: text.to_string(),
                content: crate::tui::app::ComposerContent {
                    text: text.to_string(),
                    chips: Vec::new(),
                },
                mode: AgentMode::Coding,
            },
        )));
    }
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));
    let mut repo_map = empty_repo_map_injector();
    let (provider, requests) = CapturingProvider::new();

    start_pending_queued_run_if_idle(
        &mut app,
        &mut tasks,
        test_agent(Box::new(provider)),
        Arc::new(NullSink),
        &mut repo_map,
        &ProviderRegistry::default_registry(),
        &test_model_catalog(),
    )
    .await;

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("queued run should finish");

    let requests = requests.lock().await;
    for user_messages in requests.iter() {
        assert_eq!(
            user_messages
                .iter()
                .filter(|text| text.as_str() == "primary")
                .count(),
            1,
            "primary queued message must reach the model exactly once, got {user_messages:?}"
        );
    }
}

#[tokio::test]
async fn pending_steer_dispatches_all_queued_messages_in_one_run() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueNextInput {
            id: 1,
            text: "later work".to_string(),
            content: crate::tui::app::ComposerContent {
                text: "later work".to_string(),
                chips: Vec::new(),
            },
            mode: AgentMode::Coding,
        },
    )));
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::SteerInput {
            id: 2,
            text: "urgent correction".to_string(),
            content: crate::tui::app::ComposerContent {
                text: "urgent correction".to_string(),
                chips: Vec::new(),
            },
            mode: AgentMode::Coding,
        },
    )));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));
    let mut repo_map = empty_repo_map_injector();
    let (provider, requests) = CapturingProvider::new();

    assert!(
        start_pending_queued_run_if_idle(
            &mut app,
            &mut tasks,
            test_agent(Box::new(provider)),
            Arc::new(NullSink),
            &mut repo_map,
            &ProviderRegistry::default_registry(),
            &test_model_catalog(),
        )
        .await
    );

    // A steer takes the whole queue into the chat: the older Enter-queued
    // message is dispatched immediately (its transcript row converts), and the
    // steer itself is pre-seeded into the same run instead of staying pending
    // for a later one.
    assert!(
        !app.queue
            .queued_inputs
            .iter()
            .any(|queued| queued.text == "later work")
    );
    assert!(matches!(
        app.transcript.as_slice(),
        [
            TranscriptItem::UserMessage { text: first },
            TranscriptItem::QueuedUserMessage { text: second, .. }
        ] if first == "later work" && second == "urgent correction"
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("steer run should finish");
    assert_eq!(
        requests.lock().await.as_slice(),
        &[vec![
            "later work".to_string(),
            "urgent correction".to_string()
        ]]
    );
}

#[tokio::test]
async fn pending_queued_image_is_rechecked_before_idle_run() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut composer = crate::tui::app::Composer::default();
    composer.insert_image_chip(crate::tui::image_paste::EncodedImage {
        base64: "aW1hZ2U=".to_string(),
        byte_len: 5,
        width: 1,
        height: 1,
    });
    let content = composer.content();
    let display_text = content.submission().display_text;
    let mut app = app();
    app.provider = "nonvision".to_string();
    app.model = "text-only".to_string();
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::SteerInput {
            id: 9,
            text: display_text,
            content,
            mode: AgentMode::Coding,
        },
    )));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));
    let mut repo_map = empty_repo_map_injector();
    let registry = ProviderRegistry::default_registry();
    let model_catalog = test_model_catalog();

    start_pending_queued_run_if_idle(
        &mut app,
        &mut tasks,
        test_agent(Box::new(CompleteProvider)),
        Arc::new(NullSink),
        &mut repo_map,
        &registry,
        &model_catalog,
    )
    .await;

    assert!(app.queue.queued_inputs.is_empty());
    assert_eq!(app.task_state, TaskState::Idle);
    assert!(!tasks.is_busy());
    assert!(matches!(
        app.transcript.as_slice(),
        [TranscriptItem::CommandOutput { kind: CommandOutputKind::Error, text }]
            if text == "This model can't see images — pending image message not sent."
    ));
}

#[tokio::test]
async fn deferred_model_command_applies_after_idle_drain() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let mut session_store = SessionStore::load_with_storage(&storage).await.unwrap();
    session_store.ensure_provider("codex");
    session_store.session_mut("codex").api_key = "codex-token".to_string();
    let session_store = Arc::new(Mutex::new(session_store));
    let (runtime_tx, mut runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let registry = Arc::new(ProviderRegistry::default_registry());
    let model_catalog = test_model_catalog();
    let mut app = app();
    app.model = "before-run".to_string();
    app.task_state = TaskState::Running;
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueDeferredCommand {
            input: "/model codex:openai/gpt-5.5".to_string(),
            label: "/model codex:openai/gpt-5.5".to_string(),
        },
    )));

    assert_eq!(app.model, "before-run");
    assert_eq!(app.queue.deferred_commands.len(), 1);

    app.task_state = TaskState::Idle;
    let started = start_next_deferred_command_if_idle(
        &mut app,
        &mut tasks,
        test_agent(Box::new(CompleteProvider)),
        session_store,
        temp_dir.path(),
        DeferredCommandDeps {
            registry,
            model_catalog,
            storage: Some(&storage),
        },
    )
    .await;

    assert!(started);
    assert!(app.queue.deferred_commands.is_empty());
    assert_eq!(app.task_state, TaskState::Command);
    assert_eq!(app.model, "before-run");

    let event = tokio::time::timeout(Duration::from_secs(1), runtime_rx.recv())
        .await
        .expect("deferred command should send a runtime event")
        .expect("runtime event should be present");
    app.reduce(AppAction::Core(CoreAction::Runtime(event)));

    assert_eq!(app.task_state, TaskState::Idle);
    assert_eq!(app.provider, "codex");
    assert_eq!(app.model, "openai/gpt-5.5");
    drain_tasks(&mut tasks).await;
}

#[tokio::test]
async fn deferred_model_selection_preserves_reasoning_after_idle_drain() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let mut session_store = SessionStore::load_with_storage(&storage).await.unwrap();
    session_store.ensure_provider("codex");
    session_store.session_mut("codex").api_key = "codex-token".to_string();
    let session_store = Arc::new(Mutex::new(session_store));
    let (runtime_tx, mut runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let registry = Arc::new(ProviderRegistry::default_registry());
    let model_catalog = test_model_catalog();
    let mut app = app();
    app.reasoning = ReasoningSelection::default();
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueDeferredModelSelection {
            input: "/model codex:gpt-5.5".to_string(),
            label: "/model codex:gpt-5.5".to_string(),
            selection: ModelSelection {
                provider_id: "codex".to_string(),
                connection_id: "codex".to_string(),
                model_id: Some("openai/gpt-5.5".to_string()),
                model: "gpt-5.5".to_string(),
                selection_input: Some("codex:gpt-5.5".to_string()),
                reasoning: ReasoningSelection::High,
                size: Default::default(),
            },
        },
    )));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));

    let started = start_next_deferred_command_if_idle(
        &mut app,
        &mut tasks,
        test_agent(Box::new(CompleteProvider)),
        session_store,
        temp_dir.path(),
        DeferredCommandDeps {
            registry,
            model_catalog,
            storage: Some(&storage),
        },
    )
    .await;

    assert!(started);
    assert!(app.queue.deferred_commands.is_empty());
    assert_eq!(app.task_state, TaskState::Command);
    assert!(!tasks.is_busy());

    let event = tokio::time::timeout(Duration::from_secs(1), runtime_rx.recv())
        .await
        .expect("deferred model selection should send a runtime event")
        .expect("runtime event should be present");
    app.reduce(AppAction::Core(CoreAction::Runtime(event)));

    assert_eq!(app.task_state, TaskState::Idle);
    assert_eq!(app.provider, "codex");
    assert_eq!(app.model, "openai/gpt-5.5");
    assert_eq!(app.reasoning, ReasoningSelection::High);
}

#[tokio::test]
async fn deferred_command_drains_before_queued_user_message() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueDeferredCommand {
            input: "/model codex:openai/gpt-5.5".to_string(),
            label: "/model codex:openai/gpt-5.5".to_string(),
        },
    )));
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::SteerInput {
            id: 7,
            text: "queued user prompt".to_string(),
            content: crate::tui::app::ComposerContent::default(),
            mode: AgentMode::Coding,
        },
    )));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));

    let started = start_next_deferred_command_if_idle(
        &mut app,
        &mut tasks,
        test_agent(Box::new(CompleteProvider)),
        Arc::new(Mutex::new(authorized_codex_store())),
        temp_dir.path(),
        DeferredCommandDeps {
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            storage: None,
        },
    )
    .await;

    assert!(started);
    assert_eq!(app.task_state, TaskState::Command);
    assert!(tasks.is_busy());
    assert!(matches!(
        app.queue.queued_inputs.as_slice(),
        [QueuedInput { id: 7, text, .. }] if text == "queued user prompt"
    ));
    drain_tasks(&mut tasks).await;
}

#[tokio::test]
async fn deferred_command_drains_before_phase_auto_advance() {
    use crate::tui::app::{PhaseAdvance, PlanExecution};

    let temp_dir = tempfile::TempDir::new().unwrap();
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.plan = two_phase_plan();
    app.plan_run.plan_execution = Some(PlanExecution { phase_index: 0 });
    app.plan_run.phase_advance = Some(PhaseAdvance::Continue);
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueDeferredCommand {
            input: "/model codex:openai/gpt-5.5".to_string(),
            label: "/model codex:openai/gpt-5.5".to_string(),
        },
    )));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));

    let started = start_next_deferred_command_if_idle(
        &mut app,
        &mut tasks,
        test_agent(Box::new(CompleteProvider)),
        Arc::new(Mutex::new(authorized_codex_store())),
        temp_dir.path(),
        DeferredCommandDeps {
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            storage: None,
        },
    )
    .await;

    assert!(started);
    assert_eq!(app.task_state, TaskState::Command);
    assert_eq!(app.plan_run.phase_advance, Some(PhaseAdvance::Continue));
    assert_eq!(
        app.plan_run.plan_execution,
        Some(PlanExecution { phase_index: 0 })
    );
    drain_tasks(&mut tasks).await;
}

//! Ctrl+C, Escape and steering a run.

use super::*;

#[test]
fn interrupted_session_notice_is_short() {
    let one = format_interrupted_sessions(&[session_summary(54)]);

    // Single line: this renders in a composer meta row / header pill, so a
    // newline would split the banner.
    assert_eq!(
        one,
        "Interrupted session found. Use /resume to bring it back."
    );
    assert!(!one.contains('\n'));
    assert!(!one.contains("minimax-coding-plan"));
    assert!(!one.contains("/forget"));

    let many = format_interrupted_sessions(&[session_summary(54), session_summary(55)]);
    assert_eq!(
        many,
        "Interrupted sessions found. Use /resume to bring back the latest one."
    );
    assert!(!many.contains('\n'));
}

#[test]
fn ctrl_c_idle_first_press_arms_and_second_press_exits() {
    let now = Instant::now();
    assert_eq!(
        next_ctrl_c_action(TaskState::Idle, false, None, now),
        CtrlCAction::ArmExit
    );
    let prompt = CtrlCExitPrompt {
        kind: CtrlCExitPromptKind::Exit,
        expires_at: now + CTRL_C_EXIT_WINDOW,
    };

    assert_eq!(
        next_ctrl_c_action(
            TaskState::Idle,
            false,
            Some(prompt),
            now + Duration::from_secs(1)
        ),
        CtrlCAction::ConfirmExit
    );
}

#[test]
fn termination_signal_marks_the_session_interrupted_and_resumable() {
    let mut app = app();
    app.session.status = crate::storage::SessionStatus::Active;
    app.session.terminal_reason =
        Some(crate::run_budget::RunBudgetExhaustion::MaxTurns { limit: 10 });

    prepare_termination_shutdown(&mut app);

    assert_eq!(
        app.session.status,
        crate::storage::SessionStatus::Interrupted
    );
    assert_eq!(app.session.terminal_reason, None);
    assert_eq!(app.task_state, TaskState::Exiting);
}

#[test]
fn ctrl_c_timeout_clears_armed_prompt() {
    let now = Instant::now();
    let mut app = app();
    let mut prompt = Some(CtrlCExitPrompt {
        kind: CtrlCExitPromptKind::Exit,
        expires_at: now,
    });
    app.reduce(AppAction::Core(CoreAction::SetShutdownNotice(Some(
        CtrlCExitPromptKind::Exit.notice().to_string(),
    ))));

    clear_stale_ctrl_c_prompt(&mut app, &mut prompt, now + Duration::from_millis(1));

    assert!(prompt.is_none());
    assert!(app.notices.shutdown.is_none());
    assert_eq!(
        next_ctrl_c_action(TaskState::Idle, false, prompt, now + Duration::from_secs(1)),
        CtrlCAction::ArmExit
    );
}

#[test]
fn ctrl_c_stopping_work_requires_a_separate_exit_confirmation() {
    let now = Instant::now();
    assert_eq!(
        next_ctrl_c_action(TaskState::Running, false, None, now),
        CtrlCAction::CancelRun
    );
    let mut app = app();
    let mut prompt = None;
    set_ctrl_c_prompt(&mut app, &mut prompt, CtrlCExitPromptKind::Cancelling, now);

    let second = now + Duration::from_secs(2);
    for (state, detached) in [
        (TaskState::Cancelling, false),
        (TaskState::Cancelling, true),
        (TaskState::Shell, false),
        (TaskState::Idle, true),
        (TaskState::Idle, false),
    ] {
        assert_eq!(
            next_ctrl_c_action(state, detached, prompt, second),
            CtrlCAction::ArmExit,
            "{state:?} with detached={detached}"
        );
    }
    assert_eq!(app.notices.shutdown.as_deref(), Some("Cancelling..."));

    // Even a hung cancellation can be exited, with a fresh window from the second press.
    set_ctrl_c_prompt(&mut app, &mut prompt, CtrlCExitPromptKind::Exit, second);
    let third = second + Duration::from_secs(2);
    for state in [TaskState::Idle, TaskState::Cancelling, TaskState::Shell] {
        assert_eq!(
            next_ctrl_c_action(state, false, prompt, third),
            CtrlCAction::ConfirmExit
        );
    }
}

#[test]
fn ctrl_c_stopped_work_clears_cancelling_but_keeps_an_explicit_exit_prompt() {
    let now = Instant::now();
    let mut app = app();
    let mut prompt = None;
    for state in [TaskState::Cancelling, TaskState::Shell] {
        app.task_state = state;
        set_ctrl_c_prompt(&mut app, &mut prompt, CtrlCExitPromptKind::Cancelling, now);
        clear_stale_ctrl_c_prompt(&mut app, &mut prompt, now);
        assert!(prompt.is_some());
        app.task_state = TaskState::Idle;
        clear_stale_ctrl_c_prompt(&mut app, &mut prompt, now);
        assert!(app.notices.shutdown.is_none());
        assert!(prompt.is_none());
        assert_eq!(
            next_ctrl_c_action(app.task_state, false, prompt, now),
            CtrlCAction::ArmExit
        );
    }

    set_ctrl_c_prompt(&mut app, &mut prompt, CtrlCExitPromptKind::Exit, now);
    clear_stale_ctrl_c_prompt(&mut app, &mut prompt, now);
    assert_eq!(
        app.notices.shutdown.as_deref(),
        Some("Ctrl+C again to exit")
    );
}

#[tokio::test]
async fn ctrl_c_pending_children_keep_exit_responsive_with_busy_parent() {
    let (sender, _rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(sender);
    let mut app = app();
    app.task_state = TaskState::Cancelling;
    let subagents = crate::subagent::SubagentRegistry::new();
    subagents.register("explore", "inspect", true);
    let mut prompt = None;
    let agent = test_agent(Box::new(CompleteProvider));
    let runner = agent.lock().await.subagent_runner_handle();
    let _busy_parent = agent.lock().await;
    for exit in [false, false, true] {
        assert_eq!(
            handle_ctrl_c(
                &mut app,
                &mut tasks,
                &mut prompt,
                &subagents,
                runner.as_ref()
            ),
            exit
        );
    }
    assert_eq!(app.task_state, TaskState::Exiting);
}

#[test]
fn ctrl_c_aborting_a_command_does_not_arm_exit() {
    let mut app = app();
    app.task_state = TaskState::Command;
    let (sender, _receiver) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(sender);
    let mut prompt = None;
    let subagents = crate::subagent::SubagentRegistry::new();
    assert!(!handle_ctrl_c(
        &mut app,
        &mut tasks,
        &mut prompt,
        &subagents,
        None
    ));
    assert_eq!(app.task_state, TaskState::Idle);
    assert!(app.notices.shutdown.is_none());
    assert!(prompt.is_none());
    assert!(!handle_ctrl_c(
        &mut app,
        &mut tasks,
        &mut prompt,
        &subagents,
        None
    ));
    assert_eq!(
        app.notices.shutdown.as_deref(),
        Some("Ctrl+C again to exit")
    );
    assert!(handle_ctrl_c(
        &mut app,
        &mut tasks,
        &mut prompt,
        &subagents,
        None
    ));
    assert_eq!(app.task_state, TaskState::Exiting);
}

#[test]
fn ctrl_c_command_aborts() {
    let now = Instant::now();
    assert_eq!(
        next_ctrl_c_action(TaskState::Command, false, None, now),
        CtrlCAction::CancelCommand
    );
}

#[test]
fn ctrl_c_stops_a_shell_command() {
    let now = Instant::now();
    assert_eq!(
        next_ctrl_c_action(TaskState::Shell, false, None, now),
        CtrlCAction::CancelShell
    );
}

#[test]
fn ctrl_c_cancelling_arms_exit() {
    let now = Instant::now();
    assert_eq!(
        next_ctrl_c_action(TaskState::Cancelling, false, None, now),
        CtrlCAction::ArmExit
    );
}

#[test]
fn ctrl_c_cancelling_after_escape_stops_remaining_subagents() {
    let now = Instant::now();
    assert_eq!(
        next_ctrl_c_action(TaskState::Cancelling, true, None, now),
        CtrlCAction::CancelPending
    );
}

#[test]
fn esc_hints_expire_on_timeout_or_stop_and_never_arm_exit() {
    let now = Instant::now();
    let mut app = app();
    let mut prompt = None;
    for (state, at) in [
        (TaskState::Running, now + CTRL_C_EXIT_WINDOW),
        (TaskState::Idle, now),
    ] {
        app.task_state = TaskState::Running;
        set_ctrl_c_prompt(&mut app, &mut prompt, CtrlCExitPromptKind::StopHint, now);
        assert!(!clear_stale_ctrl_c_prompt(&mut app, &mut prompt, now));
        assert_eq!(
            app.notices.shutdown.as_deref(),
            Some("Press Ctrl+C to stop the run.")
        );
        assert_eq!(
            next_ctrl_c_action(app.task_state, false, prompt, now),
            CtrlCAction::CancelRun
        );
        app.task_state = state;
        assert!(clear_stale_ctrl_c_prompt(&mut app, &mut prompt, at));
        assert!(app.notices.shutdown.is_none());
        assert!(prompt.is_none());
    }
}

#[test]
fn ctrl_c_idle_with_running_subagents_cancels_them() {
    let now = Instant::now();
    assert_eq!(
        next_ctrl_c_action(TaskState::Idle, true, None, now),
        CtrlCAction::CancelPending
    );
}

#[test]
fn command_cancellation_filters_only_the_stale_command_event() {
    let mut app = app();
    let stale_generation = app.command_generation();
    app.invalidate_pending_commands();
    let (runtime_tx, mut runtime_rx) = mpsc::unbounded_channel();
    runtime_tx
        .send(RuntimeEvent::Command(CommandEvent::Finished(Box::new(
            CommandOutcomeEvent::Applied {
                generation: Some(stale_generation),
                clear_transcript: false,
                messages: Vec::new(),
                provider: None,
                context_report: None,
                quit: true,
                open_modal: None,
            },
        ))))
        .expect("send should succeed");
    runtime_tx
        .send(RuntimeEvent::Peer(PeerEvent::InboxChanged(2)))
        .expect("send should succeed");
    runtime_tx
        .send(RuntimeEvent::Command(
            CommandEvent::BackgroundTaskRemovalFinished {
                task_id: "bg-1".to_string(),
                error: None,
            },
        ))
        .expect("send should succeed");

    let retained = std::iter::from_fn(|| runtime_rx.try_recv().ok())
        .filter(|event| !runtime_event_is_stale_command(&app, event))
        .collect::<Vec<_>>();

    assert_eq!(retained.len(), 2);
    assert!(matches!(
        retained[0],
        RuntimeEvent::Peer(PeerEvent::InboxChanged(2))
    ));
    assert!(matches!(
        retained[1],
        RuntimeEvent::Command(CommandEvent::BackgroundTaskRemovalFinished { .. })
    ));
}

#[test]
fn normal_key_clears_ctrl_c_prompt() {
    let now = Instant::now();
    let mut app = app();
    let mut prompt = None;
    set_ctrl_c_prompt(&mut app, &mut prompt, CtrlCExitPromptKind::Exit, now);

    assert!(clears_ctrl_c_prompt(&KeyIntent::Insert('x')));
    clear_ctrl_c_prompt(&mut app, &mut prompt);

    assert!(prompt.is_none());
    assert!(app.notices.shutdown.is_none());
    assert!(!clears_ctrl_c_prompt(&KeyIntent::CancelOrQuit));
}

#[tokio::test]
async fn running_escape_interrupts_for_queued_message_without_sending_draft() {
    let (mut tasks, mut runtime_rx) = running_tasks().await;
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("do this now".to_string());
    assert!(enqueue_running_follow_up(
        &mut app,
        &tasks,
        FollowUpDelivery::Queue,
        &crate::provider::ProviderRegistry::default_registry(),
        None,
    ));
    app.composer.set_text("unsent draft".to_string());

    assert!(steer_active_run(&mut app, &tasks));

    assert_eq!(app.task_state, TaskState::Cancelling);
    assert_eq!(app.input(), "unsent draft");
    assert!(matches!(
        app.queue.queued_inputs.as_slice(),
        [QueuedInput {
            text,
            delivery: FollowUpDelivery::Steer,
            ..
        }] if text == "do this now"
    ));
    assert!(matches!(
        app.transcript.last(),
        Some(TranscriptItem::QueuedUserMessage {
            text,
            delivery: FollowUpDelivery::Steer,
            ..
        }) if text == "do this now"
    ));
    let finished = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Some(RuntimeEvent::Run(RunEvent::Finished(result))) = runtime_rx.recv().await {
                break result;
            }
        }
    })
    .await
    .expect("Esc should promptly stop the foreground run")
    .expect("foreground interruption should be a normal run outcome");
    assert!(matches!(
        finished,
        crate::tui::event::AgentRunOutcome::Interrupted
    ));
    assert!(tasks.poll_finished().await.is_some());
}

#[tokio::test]
async fn running_escape_without_queued_message_keeps_foreground_active() {
    let (mut tasks, _runtime_rx) = running_tasks().await;
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("unsent draft".to_string());

    assert!(!steer_active_run(&mut app, &tasks));

    assert_eq!(app.task_state, TaskState::Running);
    assert_eq!(app.input(), "unsent draft");
    assert!(app.queue.queued_inputs.is_empty());
    assert!(tasks.is_busy());
    tasks.abort();
}

#[tokio::test]
async fn ctrl_c_pending_steer_cannot_restart_across_the_old_completion() {
    for after_completion in [false, true] {
        for detached in [true, false] {
            let (mut tasks, mut runtime_rx) = running_tasks().await;
            let mut app = app();
            app.task_state = TaskState::Running;
            let registry = ProviderRegistry::default_registry();
            for text in ["first", "correction"] {
                app.composer.set_text(text.into());
                assert!(enqueue_running_follow_up(
                    &mut app,
                    &tasks,
                    FollowUpDelivery::Queue,
                    &registry,
                    None,
                ));
            }
            app.composer.set_text("private draft".into());
            assert!(steer_active_run(&mut app, &tasks));
            let subagents = crate::subagent::SubagentRegistry::new();
            if detached {
                subagents.register("explore", "inspect", true);
            }
            let agent = test_agent(Box::new(CompleteProvider));
            let mut prompt = None;
            // Stop on either side of the old run's Finished event, before idle dispatch.
            if !after_completion {
                assert!(!handle_ctrl_c(
                    &mut app,
                    &mut tasks,
                    &mut prompt,
                    &subagents,
                    None
                ));
            }
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let event = runtime_rx.recv().await.expect("old foreground run");
                    if matches!(event, RuntimeEvent::Run(RunEvent::Finished(_))) {
                        app.reduce(AppAction::Core(CoreAction::Runtime(event)));
                        break;
                    }
                }
                while !reap_finished_task(&mut app, &mut tasks).await {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("foreground interruption should complete");
            assert_eq!(app.task_state, TaskState::Idle);
            if after_completion {
                assert!(!handle_ctrl_c(
                    &mut app,
                    &mut tasks,
                    &mut prompt,
                    &subagents,
                    None
                ));
            }

            assert!(app.first_queued_input().is_none());
            assert_eq!(app.input(), "private draft");
            assert!(
                !start_pending_queued_run_if_idle(
                    &mut app,
                    &mut tasks,
                    agent,
                    Arc::new(NullSink),
                    &mut empty_repo_map_injector(),
                    &registry,
                    &test_model_catalog(),
                )
                .await
            );
            assert_eq!(
                next_ctrl_c_action(TaskState::Idle, false, prompt, Instant::now()),
                CtrlCAction::ArmExit
            );
            app.composer.clear_content();
            app.reduce(AppAction::Input(InputAction::RestoreUnsent));
            assert_eq!(app.input(), "correction");
        }
    }
}

#[test]
fn ctrl_c_pending_steer_preserves_work_added_after_escape() {
    let (sender, _rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(sender);
    let mut app = app();
    let (keys, problems) = crate::tui::keymap::bindings::KeyBindings::from_config(
        &"restore_message = 'f11'".parse().unwrap(),
    );
    assert!(problems.is_empty());
    app.resources.keys = keys;
    let registry = ProviderRegistry::default_registry();
    let subagents = crate::subagent::SubagentRegistry::new();
    subagents.register("explore", "inspect", true);
    for text in ["correction", "later"] {
        app.composer.set_text(text.into());
        assert!(enqueue_running_follow_up(
            &mut app,
            &tasks,
            FollowUpDelivery::Queue,
            &registry,
            None,
        ));
        if text == "correction" {
            app.task_state = TaskState::Running;
            assert!(steer_active_run(&mut app, &tasks));
        }
    }
    app.task_state = TaskState::Idle;
    let mut prompt = None;
    assert!(!handle_ctrl_c(
        &mut app,
        &mut tasks,
        &mut prompt,
        &subagents,
        None
    ));
    assert!(matches!(
        app.queue.queued_inputs.as_slice(),
        [QueuedInput { text, .. }] if text == "later"
    ));
    let hint = &app.notices.session_toast.as_ref().unwrap().text;
    assert!(hint.contains("F11") && !hint.contains("F3"), "{hint}");
}

#[tokio::test]
async fn escape_steer_reduces_old_completion_before_starting_replacement() {
    let (mut tasks, mut runtime_rx) = running_tasks().await;
    let mut app = app();
    app.task_state = TaskState::Running;
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueNextInput {
            id: 1,
            text: "do this now".to_string(),
            content: crate::tui::app::ComposerContent {
                text: "do this now".to_string(),
                chips: Vec::new(),
            },
            mode: AgentMode::Coding,
        },
    )));

    assert!(steer_active_run(&mut app, &tasks));
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if reap_finished_task(&mut app, &mut tasks).await {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("interrupted run should be reaped");

    assert!(!tasks.is_busy());
    assert!(matches!(
        app.queue.queued_inputs.as_slice(),
        [QueuedInput {
            delivery: FollowUpDelivery::Steer,
            ..
        }]
    ));

    let old_result = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Some(RuntimeEvent::Run(RunEvent::Finished(result))) = runtime_rx.recv().await {
                break result;
            }
        }
    })
    .await
    .expect("old completion event should be queued");
    app.reduce(AppAction::Core(CoreAction::Runtime(RuntimeEvent::Run(
        RunEvent::Finished(old_result),
    ))));

    let mut repo_map = empty_repo_map_injector();
    assert!(
        start_pending_queued_run_if_idle(
            &mut app,
            &mut tasks,
            test_agent(Box::new(BlockingProvider)),
            Arc::new(NullSink),
            &mut repo_map,
            &ProviderRegistry::default_registry(),
            &test_model_catalog(),
        )
        .await
    );

    assert_eq!(app.task_state, TaskState::Running);
    assert!(tasks.is_busy());
    assert_ne!(
        crate::tui::view::status_dot_spans(&app)[0].content.as_ref(),
        "●",
        "the replacement run must keep the active spinner"
    );
    tasks.abort();
}

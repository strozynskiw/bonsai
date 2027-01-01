//! Clearing a chat and saving its state.

use super::*;

#[tokio::test]
async fn clear_rotation_persists_hard_boundary_and_isolates_episode_ledger() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let old_session_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let agent = test_agent(Box::new(CompleteProvider));
    let episode_store = crate::episode::SharedEpisodeStore::default();
    let identities = crate::provider::ToolCallIdentityStore::default();
    let mut calls = [crate::provider::ToolCall {
        id: "old-wire-id".into(),
        name: "read".into(),
        arguments: "{}".into(),
    }];
    identities.assign_calls("old-provider", &mut calls);
    let old_identities = identities.snapshot();
    let mut old_native_replay = crate::agent::NativeReplaySnapshot::default();
    let compaction_event = crate::agent::CompactionEvent {
        seq: 1,
        occurred_at_ms: 1_700_000_000_050,
        before_tokens: 90_000,
        after_tokens: 50_000,
        messages_omitted: 12,
        prefix_hash_before: Some("before-prefix".to_string()),
        prefix_hash_after: Some("after-prefix".to_string()),
        ..crate::agent::CompactionEvent::default()
    };
    {
        let mut agent = agent.lock().await;
        agent.set_episode_store(episode_store);
        agent
            .run(
                "old session task",
                tokio_util::sync::CancellationToken::new(),
                Arc::new(NullSink),
            )
            .await
            .unwrap();
        agent.restore_verification_runs(vec![sample_verification_run(
            1_700_000_000_000,
            "cargo test --locked",
        )]);
        agent.restore_self_review_runs(vec![sample_self_review_run(1_700_000_000_100, 4)]);
        agent.restore_compaction_events(vec![compaction_event.clone()]);
        agent.restore_tool_call_identities(&old_identities);
        let context = agent.context_message_snapshot();
        let (id, _) = context
            .ids
            .iter()
            .zip(&context.messages)
            .find(|(_, message)| {
                matches!(
                    message,
                    async_openai::types::chat::ChatCompletionRequestMessage::Assistant(_)
                )
            })
            .unwrap();
        let response_id = crate::provider::ResponseId::new();
        old_native_replay
            .records
            .push(crate::provider::NativeReplayRecord {
                response_id: response_id.clone(),
                provider_scope: "native-scope".into(),
                payload: crate::provider::NativeReplayPayload::OpenAiChat(
                    crate::provider::ChatNativeReplay {
                        reasoning_content: Some("rotation trace".into()),
                        ..Default::default()
                    },
                ),
            });
        old_native_replay
            .live_bindings
            .insert(id.clone(), response_id);
        agent.restore_native_replay(&old_native_replay).unwrap();
    }
    let mut command = CommandOutcomeEvent::Applied {
        generation: None,
        clear_transcript: true,
        messages: Vec::new(),
        provider: None,
        context_report: None,
        quit: false,
        open_modal: None,
    };
    let active_session_id = Arc::new(Mutex::new(Some(old_session_id)));
    let plan_store = Arc::new(Mutex::new(crate::plan::PlanDoc::default()));
    let mut app = app();
    let mut current_session_id = old_session_id;
    let mut signatures = PersistedSnapshotSignatures::default();
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let tasks = TaskController::new(sender);

    rotate_persisted_session_on_clear(
        &mut command,
        &tasks,
        SessionRotationDeps {
            storage: &storage,
            active_session_id: &active_session_id,
            project_root: temp_dir.path(),
            plan_store: &plan_store,
            agent: &agent,
        },
        &mut app,
        &mut current_session_id,
        &mut signatures,
    )
    .await;

    assert_ne!(current_session_id, old_session_id);
    let outgoing = storage.load_episodes(old_session_id).await.unwrap();
    assert_eq!(outgoing.len(), 1);
    assert_eq!(
        outgoing[0].close_reason(),
        Some(crate::episode::EpisodeCloseReason::HardBoundary)
    );
    assert_eq!(outgoing[0].status(), crate::episode::EpisodeStatus::Closed);
    let outgoing_snapshot = storage
        .load_session_snapshot(old_session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        outgoing[0].end_stable_id(),
        outgoing_snapshot
            .context_message_ids
            .last()
            .map(String::as_str)
    );
    assert_eq!(outgoing_snapshot.verification_runs.len(), 1);
    assert_eq!(outgoing_snapshot.self_review_runs.len(), 1);
    assert_eq!(outgoing_snapshot.compaction_events, [compaction_event]);
    assert_eq!(outgoing_snapshot.tool_call_identities, old_identities);
    assert_eq!(outgoing_snapshot.native_replay, old_native_replay);
    assert_eq!(
        agent.lock().await.native_replay_snapshot(),
        crate::agent::NativeReplaySnapshot::default()
    );
    assert!(agent.lock().await.tool_call_identity_snapshot().is_empty());
    let resumed_agent = test_agent(Box::new(CompleteProvider));
    {
        let mut resumed = resumed_agent.lock().await;
        crate::persistence::restore_agent_state(&mut resumed, &outgoing_snapshot).await;
        assert_eq!(resumed.tool_call_identity_snapshot(), old_identities);
        assert_eq!(resumed.native_replay_snapshot(), old_native_replay);
        assert_eq!(
            resumed.compaction_events(),
            outgoing_snapshot.compaction_events
        );
        assert_eq!(
            resumed.context_report().compaction_events,
            outgoing_snapshot.compaction_events
        );
    }
    assert!(
        agent
            .lock()
            .await
            .episodes_snapshot()
            .expect("episodes remain wired")
            .is_empty(),
        "new persisted session must not inherit the outgoing archive"
    );
    assert!(
        storage
            .load_episodes(current_session_id)
            .await
            .unwrap()
            .is_empty()
    );
    persist_changed_snapshots(
        &storage,
        current_session_id,
        &mut app,
        agent.clone(),
        &mut signatures,
    )
    .await;
    persist_changed_snapshots(
        &storage,
        current_session_id,
        &mut app,
        agent.clone(),
        &mut signatures,
    )
    .await;
    let rotated = storage
        .load_session_snapshot(current_session_id)
        .await
        .unwrap()
        .unwrap();
    assert!(rotated.verification_runs.is_empty());
    assert!(rotated.self_review_runs.is_empty());
    assert!(rotated.compaction_events.is_empty());
}

#[tokio::test]
async fn failed_session_save_keeps_database_details_out_of_the_persisted_error() {
    let dir = tempfile::TempDir::new().unwrap();
    let (storage, session) = storage_with_active_session(dir.path()).await;
    let mut tx = storage.begin_write().await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_next BEFORE INSERT ON sessions
        BEGIN SELECT RAISE(ABORT, 'private rotation marker'); END",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut app = app();
    let mut active = session;
    let mut signatures = PersistedSnapshotSignatures::default();
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let tasks = TaskController::new(sender);
    let agent = test_agent(Box::new(CompleteProvider));
    let mut command = CommandOutcomeEvent::Applied {
        generation: None,
        clear_transcript: true,
        messages: Vec::new(),
        provider: None,
        context_report: None,
        quit: false,
        open_modal: None,
    };
    rotate_persisted_session_on_clear(
        &mut command,
        &tasks,
        SessionRotationDeps {
            storage: &storage,
            active_session_id: &Arc::new(Mutex::new(Some(session))),
            project_root: dir.path(),
            plan_store: &Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            agent: &agent,
        },
        &mut app,
        &mut active,
        &mut signatures,
    )
    .await;
    assert_eq!(active, session);
    persist_changed_snapshots(&storage, session, &mut app, agent, &mut signatures).await;
    let saved = storage
        .load_session_snapshot(session)
        .await
        .unwrap()
        .unwrap();
    let Some(crate::protocol::TranscriptItem::Error { error }) = saved.transcript.last() else {
        panic!("expected a saved session error");
    };
    assert!(!error.detail.contains("private rotation marker"));
    assert!(!error.detail.contains("error returned from database"));
    assert!(error.detail.contains("disk") && error.detail.contains("/doctor"));
}

#[tokio::test]
async fn rejected_clear_preserves_live_and_resumable_state_after_command_reduction() {
    // A real command first runs the shared handler, then the frame handles the
    // rotation, then the reducer applies the command. Test all three steps.
    for (input, trigger) in [
        (
            "/clear",
            "CREATE TRIGGER reject_clear BEFORE INSERT ON sessions
             BEGIN SELECT RAISE(ABORT, 'private clear marker'); END",
        ),
        (
            "/new",
            "CREATE TRIGGER reject_clear BEFORE INSERT ON transcript_blocks
             BEGIN SELECT RAISE(ABORT, 'private clear marker'); END",
        ),
        (
            "/clear",
            "CREATE TRIGGER reject_clear BEFORE UPDATE OF peer_execution_root ON sessions
             BEGIN SELECT RAISE(ABORT, 'private clear marker'); END",
        ),
        (
            "/new",
            "CREATE TRIGGER reject_clear BEFORE UPDATE OF status ON episodes
             WHEN OLD.status = 'active' AND NEW.status = 'closed'
             BEGIN SELECT RAISE(ABORT, 'private clear marker'); END",
        ),
    ] {
        let dir = tempfile::TempDir::new().unwrap();
        let (storage, session) = storage_with_active_session(dir.path()).await;
        let (sender, mut events) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender.clone());
        let deps = runtime_action_deps(
            &storage,
            dir.path(),
            session,
            Arc::new(Mutex::new(authorized_codex_store())),
            sender.clone(),
        );
        let mut app = app();
        app.transcript.push(TranscriptItem::UserMessage {
            text: "keep me".into(),
        });
        let plan = section_only_plan("Keep this plan");
        *deps.plan_store.lock().await = plan.clone();
        app.plan = plan.clone();
        let context = {
            let mut agent = deps.agent.lock().await;
            agent.set_episode_store(crate::episode::SharedEpisodeStore::default());
            agent
                .run(
                    "keep me",
                    tokio_util::sync::CancellationToken::new(),
                    Arc::new(NullSink),
                )
                .await
                .unwrap();
            agent.restore_verification_runs(vec![sample_verification_run(
                1_700_000_000_000,
                "cargo test",
            )]);
            agent.context_message_snapshot()
        };
        let mut active = session;
        let mut signatures = zero_signatures();
        persist_changed_snapshots(
            &storage,
            session,
            &mut app,
            deps.agent.clone(),
            &mut signatures,
        )
        .await;
        app.transcript.push(TranscriptItem::UserMessage {
            text: "last dirty edit".into(),
        });
        let mut tx = storage.begin_write().await.unwrap();
        sqlx::query(trigger).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();

        app.reduce(AppAction::Core(CoreAction::SetTaskState(
            TaskState::Command,
        )));
        tasks
            .start_command(
                input.into(),
                app.command_generation(),
                CommandTaskDeps {
                    agent: deps.agent.clone(),
                    session_store: deps.session_store.clone(),
                    project_root: dir.path().to_path_buf(),
                    registry: deps.registry.clone(),
                    model_catalog: deps.model_catalog.clone(),
                    storage: Some(storage.clone()),
                    credential_persistence: app.credential_persistence,
                    active_mode: Some(AgentMode::Coding),
                },
            )
            .unwrap();
        let RuntimeEvent::Command(CommandEvent::Finished(outcome)) = events.recv().await.unwrap()
        else {
            panic!("expected a completed command");
        };
        let event = if input == "/new" {
            CommandEvent::CatalogReloaded {
                model_catalog: deps.model_catalog.clone(),
                registry: deps.registry.clone(),
                outcome,
            }
        } else {
            CommandEvent::Finished(outcome)
        };
        sender.send(RuntimeEvent::Command(event)).unwrap();
        let peer_bus = Arc::new(crate::peer::PeerBus::new(
            storage.clone(),
            deps.active_session_id.clone(),
            dir.path().to_path_buf(),
        ));
        let (_ui, mut ui_receiver) = mpsc::unbounded_channel();
        assert!(
            drain_runtime_events_for_frame(
                &mut events,
                &mut app,
                &tasks,
                RuntimeDrainState {
                    ui_receiver: &mut ui_receiver,
                    deferred_ui_event: &mut None,
                    current_session_id: &mut active,
                    persisted_signatures: &mut signatures,
                    model_catalog: &mut deps.model_catalog.clone(),
                    registry: &mut deps.registry.clone(),
                    last_model_cache_signature: &mut None,
                    pending_peer_wake: &mut None,
                    pending_peer_wait_recheck: &mut None,
                    repo_map: &mut empty_repo_map_injector(),
                    background_spawns: &mut tokio::task::JoinSet::new(),
                },
                RuntimeEventDrainDeps {
                    storage: &storage,
                    agent: &deps.agent,
                    active_session_id: &deps.active_session_id,
                    project_root: dir.path(),
                    plan_store: &deps.plan_store,
                    session_store: &deps.session_store,
                    background_tasks: &deps.background_tasks,
                    terminals: &deps.terminals,
                    peer_bus: &peer_bus,
                    memory: &None,
                },
            )
            .await
        );
        assert_eq!(app.task_state, TaskState::Idle);
        assert_eq!(active, session);
        assert_eq!(*deps.active_session_id.lock().await, Some(session));
        assert_eq!(app.plan, plan);
        assert_eq!(*deps.plan_store.lock().await, plan);
        assert_eq!(
            deps.agent.lock().await.context_message_snapshot().messages,
            context.messages
        );

        // A crash before the next flush must restore the same active span,
        // even when the replacement failed after the boundary was written.
        let episodes = storage.load_episodes(session).await.unwrap();
        assert_eq!(episodes.len(), 1);
        assert_eq!(episodes[0].status(), crate::episode::EpisodeStatus::Active);
        assert_eq!(episodes[0].close_reason(), None);
        assert_eq!(episodes[0].end_stable_id(), None);

        // A later periodic or shutdown flush must not overwrite the old session
        // with empty engine context or the success message from the rejected command.
        let mut tx = storage.begin_write().await.unwrap();
        sqlx::query("DROP TRIGGER reject_clear")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        persist_changed_snapshots(
            &storage,
            session,
            &mut app,
            deps.agent.clone(),
            &mut signatures,
        )
        .await;
        let saved = storage
            .load_session_snapshot(session)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.summary.status, SessionStatus::Active);
        assert_eq!(saved.verification_runs.len(), 1);
        assert_eq!(
            saved.episodes[0].status(),
            crate::episode::EpisodeStatus::Active
        );
        assert_eq!(saved.plan.title, plan.title);
        assert!(matches!(saved.transcript.as_slice(), [
            crate::protocol::TranscriptItem::UserMessage { text: first },
            crate::protocol::TranscriptItem::UserMessage { text: last },
            crate::protocol::TranscriptItem::Error { error },
        ] if first=="keep me" && last=="last dirty edit" && error.detail.contains("/doctor") && !error.detail.contains("private clear marker")));
        let resumed = test_agent(Box::new(CompleteProvider));
        let mut resumed = resumed.lock().await;
        crate::persistence::restore_agent_state(&mut resumed, &saved).await;
        assert_eq!(
            resumed.context_message_snapshot().messages,
            context.messages
        );
    }
}

#[tokio::test]
async fn rotation_rolls_back_replacement_task_and_claims_when_termination_fails() {
    use crate::storage::{TaskOutcome, TaskTerminalReasonCode};

    // Reject only after both creation and task supersession happened. The
    // session trigger also rejects a compensating attempt to close a stray
    // identity. The claim trigger fails even later, after termination itself.
    for trigger in [
        "CREATE TRIGGER reject_switch BEFORE UPDATE OF status ON sessions
         WHEN NEW.status='completed' AND EXISTS (SELECT 1 FROM sessions WHERE kind='lifecycle_only')
            AND EXISTS (SELECT 1 FROM task_runs WHERE outcome='superseded')
         BEGIN SELECT RAISE(ABORT, 'switch fixture'); END",
        "CREATE TRIGGER reject_switch BEFORE UPDATE OF released_at_ms ON peer_claims
         WHEN EXISTS (SELECT 1 FROM sessions WHERE kind='lifecycle_only')
            AND EXISTS (SELECT 1 FROM task_runs WHERE outcome='superseded')
         BEGIN SELECT RAISE(ABORT, 'switch fixture'); END",
        "CREATE TRIGGER reject_switch BEFORE UPDATE OF last_heartbeat_ms ON sessions
         WHEN NEW.kind='lifecycle_only'
         BEGIN SELECT RAISE(ABORT, 'switch fixture'); END",
        "CREATE TRIGGER reject_switch BEFORE UPDATE OF session_id ON recovery_points
         BEGIN SELECT RAISE(ABORT, 'switch fixture'); END",
    ] {
        let dir = tempfile::TempDir::new().unwrap();
        let (storage, session) = storage_with_active_session(dir.path()).await;
        let prior = storage.start_task_run(session, None, "done").await.unwrap();
        let prior = storage
            .finish_task_run(prior.id, TaskOutcome::Succeeded, None)
            .await
            .unwrap();
        let running = storage
            .start_task_run(session, None, "keep running")
            .await
            .unwrap();
        storage.begin_session_run(session).await.unwrap();
        storage
            .record_session_heartbeat(session, true)
            .await
            .unwrap();
        storage
            .add_peer_claim(dir.path(), session, "src/lib.rs")
            .await
            .unwrap();
        let execution_root = dir.path().join("worktree");
        std::fs::create_dir(&execution_root).unwrap();
        let root = crate::storage::canonical_project_path(&execution_root);
        let mut tx = storage.begin_write().await.unwrap();
        sqlx::query(
            "INSERT INTO recovery_points
             (id, session_id, project_path, repository_path, worktree_path,
              baseline_ref, source_index_tree, state, created_at_ms, updated_at_ms)
             VALUES ('swap', ?, 'project', 'repo', ?, 'base', 'tree', 'active', 1, 1)",
        )
        .bind(session.as_i64())
        .bind(&root)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(trigger).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        let mut app = app();
        app.session.status = SessionStatus::Active;
        app.workspace.project_root = execution_root;

        let error = rotate_persisted_session(&storage, session, dir.path(), &app, None, None)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("switch fixture"));
        let mut tx = storage.begin_write().await.unwrap();
        let ids = sqlx::query_scalar::<_, i64>("SELECT id FROM sessions")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert_eq!(
            ids,
            [session.as_i64()],
            "a rejected switch cannot leave a replacement identity"
        );
        let active = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM sessions WHERE status='active' AND busy=1
             AND active_run_started_at_ms IS NOT NULL AND ended_at_ms IS NULL",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(
            active, 1,
            "failed rotation must not close the active time segment"
        );
        let owner = sqlx::query_scalar::<_, i64>(
            "SELECT session_id FROM recovery_points WHERE id = 'swap'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(owner, session.as_i64());
        sqlx::query("DROP TRIGGER reject_switch")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            storage.active_task_run(session).await.unwrap(),
            Some(running.clone())
        );
        assert_eq!(
            storage.peer_claims_for_session(session).await.unwrap(),
            ["src/lib.rs"]
        );

        // Only a new explicit request after the fault is removed may switch.
        let (next, cache_key) =
            rotate_persisted_session(&storage, session, dir.path(), &app, None, None)
                .await
                .unwrap();
        assert_ne!(next, session);
        assert_eq!(
            storage.conversation_cache_key(next).await.unwrap(),
            cache_key
        );
        let mut tx = storage.begin_write().await.unwrap();
        let ready = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM sessions s JOIN recovery_points r ON r.session_id = s.id
             WHERE s.id = ? AND s.peer_execution_root = ? AND s.last_heartbeat_ms IS NOT NULL
               AND s.busy = 0 AND r.id = 'swap'",
        )
        .bind(next.as_i64())
        .bind(&root)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(ready, 1, "the replacement must be ready at commit");
        tx.commit().await.unwrap();
        assert_eq!(
            storage.session_summary(next).await.unwrap().unwrap().status,
            SessionStatus::Active
        );
        assert_eq!(
            storage
                .session_summary(session)
                .await
                .unwrap()
                .unwrap()
                .status,
            SessionStatus::Completed
        );
        let superseded = storage.task_run(running.id).await.unwrap().unwrap();
        assert_eq!(superseded.outcome, Some(TaskOutcome::Superseded));
        assert_eq!(
            superseded.terminal_reason.unwrap().code,
            TaskTerminalReasonCode::GoalSuperseded
        );
        assert_eq!(storage.task_run(prior.id).await.unwrap(), Some(prior));
        assert!(
            storage
                .peer_claims_for_session(session)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn clear_rotation_flushes_dirty_edit_made_since_the_last_periodic_flush() {
    // N2 regression: a dirty transcript edit made after the last periodic
    // flush (signatures still default, so nothing has hit storage yet) must
    // not be stranded when `/clear` rotates to a new session before the next
    // 500ms `PERSISTENCE_FLUSH_INTERVAL` tick fires.
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, old_session_id) = storage_with_active_session(temp_dir.path()).await;
    let agent = test_agent(Box::new(CompleteProvider));
    let mut command = CommandOutcomeEvent::Applied {
        generation: None,
        clear_transcript: true,
        messages: Vec::new(),
        provider: None,
        context_report: None,
        quit: false,
        open_modal: None,
    };
    let active_session_id = Arc::new(Mutex::new(Some(old_session_id)));
    let plan_store = Arc::new(Mutex::new(crate::plan::PlanDoc::default()));
    let mut app = app();
    app.transcript.push(TranscriptItem::UserMessage {
        text: "unflushed edit before switch".to_string(),
    });
    let mut current_session_id = old_session_id;
    let mut signatures = PersistedSnapshotSignatures::default();
    let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let tasks = TaskController::new(sender);

    rotate_persisted_session_on_clear(
        &mut command,
        &tasks,
        SessionRotationDeps {
            storage: &storage,
            active_session_id: &active_session_id,
            project_root: temp_dir.path(),
            plan_store: &plan_store,
            agent: &agent,
        },
        &mut app,
        &mut current_session_id,
        &mut signatures,
    )
    .await;

    assert_ne!(current_session_id, old_session_id);
    let outgoing = storage
        .load_session_snapshot(old_session_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            outgoing.transcript.as_slice(),
            [crate::protocol::TranscriptItem::UserMessage { text }] if text == "unflushed edit before switch"
        ),
        "dirty transcript edit must be flushed to the outgoing session before rotation, \
         got {:?}",
        outgoing.transcript
    );
}

#[tokio::test]
async fn periodic_snapshot_flush_runs_in_background_and_applies_signatures() {
    let project = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(project.path()).await;
    let mut app = app();
    app.transcript.push(TranscriptItem::UserMessage {
        text: "background persistence".to_string(),
    });
    let agent = test_agent(Box::new(CompleteProvider));
    let mut signatures = PersistedSnapshotSignatures::default();

    let handle = spawn_changed_snapshot_flush(&storage, session_id, &app, &agent, signatures);
    let flush = handle.await.unwrap();
    apply_persistence_flush_result(flush, session_id, &mut app, &agent, &mut signatures);

    let snapshot = storage
        .load_session_snapshot(session_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        snapshot.transcript.as_slice(),
        [crate::protocol::TranscriptItem::UserMessage { text }] if text == "background persistence"
    ));
    assert_ne!(signatures.transcript, 0);
}

#[tokio::test]
async fn failed_snapshot_flush_surfaces_actionable_recovery_guidance() {
    let project = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(project.path()).await;
    let mut app = app();
    let agent = test_agent(Box::new(CompleteProvider));
    let mut signatures = PersistedSnapshotSignatures::default();
    let flush = failed_persistence_flush_for_tests(
        &storage,
        session_id,
        anyhow::anyhow!("database or disk is full"),
    );

    apply_persistence_flush_result(flush, session_id, &mut app, &agent, &mut signatures);

    assert_eq!(
        app.notices
            .session_toast
            .as_ref()
            .map(|toast| toast.text.as_str()),
        Some("Save failed. Run /doctor.")
    );
    assert_eq!(signatures, PersistedSnapshotSignatures::default());
}

#[tokio::test]
async fn superseded_background_flush_cannot_overwrite_newer_snapshot() {
    let project = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(project.path()).await;
    let mut app = app();
    app.transcript.push(TranscriptItem::UserMessage {
        text: "older snapshot".to_string(),
    });
    let agent = test_agent(Box::new(CompleteProvider));
    let mut signatures = PersistedSnapshotSignatures::default();
    let older = spawn_changed_snapshot_flush(&storage, session_id, &app, &agent, signatures);

    app.transcript.push(TranscriptItem::UserMessage {
        text: "newer snapshot".to_string(),
    });
    persist_changed_snapshots(
        &storage,
        session_id,
        &mut app,
        agent.clone(),
        &mut signatures,
    )
    .await;
    let current_signature = signatures.transcript;

    let older = older.await.unwrap();
    apply_persistence_flush_result(older, session_id, &mut app, &agent, &mut signatures);

    let snapshot = storage
        .load_session_snapshot(session_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        snapshot.transcript.as_slice(),
        [
            crate::protocol::TranscriptItem::UserMessage { text: older },
            crate::protocol::TranscriptItem::UserMessage { text: newer },
        ] if older == "older snapshot" && newer == "newer snapshot"
    ));
    assert_eq!(
        signatures.transcript, current_signature,
        "IMPORTANT snapshot invariant: a superseded task must not roll signatures back"
    );
}

#[tokio::test]
async fn export_session_command_flushes_and_matches_the_cli_render() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let current_session_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let mut current_session_id_mut = current_session_id;
    let mut signatures = PersistedSnapshotSignatures::default();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id_mut,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.transcript.push(TranscriptItem::UserMessage {
        text: "deploy with AKIAIOSFODNN7EXAMPLE".to_string(),
    });
    app.transcript.push(TranscriptItem::AssistantMessage {
        text: "Deployed.".to_string(),
    });

    let command = persistence_command("/export session exports/run.md").unwrap();
    assert_eq!(command, PersistenceCommand::ExportSession("exports/run.md"));
    assert_eq!(
        persistence_command("/export sessions.md"),
        Some(PersistenceCommand::ExportPlan("sessions.md"))
    );
    apply_persistence_command(
        command,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(SessionStore::default())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_session_id))),
        },
        &mut state,
    )
    .await
    .unwrap();

    let written = std::fs::read_to_string(temp_dir.path().join("exports/run.md")).unwrap();
    // The un-flushed turn reached storage before the export read it.
    assert!(written.contains("deploy with [REDACTED:AWS access key]"));
    assert!(written.contains("Deployed."));
    let cli = crate::session_export::export_session(
        &storage,
        current_session_id,
        crate::session_export::ExportOptions::local(
            crate::session_export::ExportFormat::Markdown,
            crate::session_export::ReasoningInclusion::Omit,
        ),
    )
    .await
    .unwrap();
    assert_eq!(written, cli);
}

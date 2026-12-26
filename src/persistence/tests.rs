use super::*;
use crate::agent::{ContextMessageSnapshot, UsageTotals};
use crate::protocol::{ToolActivity, TranscriptItem};
use crate::todo::TodoItem;
use std::collections::HashMap;

#[test]
fn task_graph_metadata_changes_the_snapshot_signature() {
    let plan: crate::plan::PlanDoc = serde_json::from_value(serde_json::json!({"phases":[
        {"name":"Wire", "tasks":[{"id":"wire","text":"Build parser"}]},
        {"name":"Tests", "tasks":[{"id":"test","text":"Test parser","depends_on":["wire"]}]}
    ]}))
    .unwrap();
    let before = plan_signature(&plan);
    let mut changed = plan.clone();
    changed.phases[0].tasks[0]
        .files
        .push("src/parser.rs".into());
    assert_ne!(before, plan_signature(&changed));
    let mut changed = plan.clone();
    changed.phases[0].tasks[0].status = crate::plan::PlanTaskStatus::InProgress;
    assert_ne!(before, plan_signature(&changed));
    let mut changed = plan.clone();
    changed.phases[1].tasks[0].depends_on.clear();
    assert_ne!(before, plan_signature(&changed));
    assert_eq!(before, plan_signature(&plan));
}

fn agent_snapshot() -> AgentStateSnapshot {
    AgentStateSnapshot {
        context: ContextMessageSnapshot {
            messages: Vec::new(),
            ids: Vec::new(),
        },
        tool_call_identities: Vec::new(),
        native_replay: Default::default(),
        read_evidence: Vec::new(),
        read_folders: Vec::new(),
        inspection_events: Vec::new(),
        usage: UsageTotals::default(),
        controls: HashMap::new(),
        sources: HashMap::new(),
        source_stable_ids: HashMap::new(),
        compaction_events: Vec::new(),
        usage_turns: Default::default(),
        verification_runs: Vec::new(),
        self_review_runs: Vec::new(),
        episodes: Some(Vec::new()),
        peer_delivery_receipts: Vec::new(),
    }
}

#[tokio::test]
async fn opened_and_closed_folders_are_saved_with_the_session() {
    let fixture = crate::storage::test_utils::TestStorage::new().await;
    let session_id = fixture.start_session().await;
    let plan = crate::plan::PlanDoc::default();
    let mut agent = agent_snapshot();
    let mut saved = SessionSnapshotSignatures::default();
    for folders in [vec!["/srv/my shop".into(), "/srv/api".into()], Vec::new()] {
        agent.read_folders = folders;
        saved = SessionSnapshotWriter::new(&fixture.storage, session_id)
            .persist(
                SessionSnapshotData {
                    transcript: &[],
                    plan: &plan,
                    todos: &[],
                    agent: Some(&agent),
                    fallback_usage: None,
                    ui_peer_delivery_receipts: &[],
                    agent_peer_delivery_receipts: &[],
                },
                saved,
            )
            .await
            .unwrap()
            .signatures;
        let loaded = fixture
            .storage
            .load_session_snapshot(session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.read_folders, agent.read_folders);
    }
}

#[tokio::test]
async fn every_snapshot_group_failure_rolls_back_the_whole_batch() {
    let fixture = crate::storage::test_utils::TestStorage::new().await;
    let session_id = fixture.start_session().await;
    let transcript = vec![TranscriptItem::UserMessage {
        text: "atomic transcript".to_string(),
    }];
    let plan = crate::plan::PlanDoc {
        title: "atomic plan".to_string(),
        ..crate::plan::PlanDoc::default()
    };
    let todos = vec![TodoItem {
        content: "atomic todo".to_string(),
        status: crate::todo::TodoStatus::Pending,
    }];
    let mut agent = agent_snapshot();
    let identities = crate::provider::ToolCallIdentityStore::default();
    let mut calls = [crate::provider::ToolCall {
        id: "wire-id".to_string(),
        name: "read".to_string(),
        arguments: "{}".to_string(),
    }];
    identities.assign_calls("provider-scope", &mut calls);
    agent.tool_call_identities = identities.snapshot();
    let response_id = crate::provider::ResponseId::new();
    agent.context.messages = vec![crate::provider::test_utils::assistant_message(
        "same answer",
    )];
    agent.context.ids = vec!["live-response".into()];
    agent.native_replay = crate::agent::NativeReplaySnapshot {
        records: vec![crate::provider::NativeReplayRecord {
            response_id: response_id.clone(),
            provider_scope: "native-scope".into(),
            payload: crate::provider::NativeReplayPayload::OpenAiChat(
                crate::provider::ChatNativeReplay {
                    reasoning_content: Some("private native trace".into()),
                    ..Default::default()
                },
            ),
        }],
        live_bindings: std::collections::BTreeMap::from([("live-response".into(), response_id)]),
        ..Default::default()
    };
    let writer = SessionSnapshotWriter::new(&fixture.storage, session_id);

    for failed_group in [
        SnapshotGroup::Transcript,
        SnapshotGroup::Plan,
        SnapshotGroup::Todos,
        SnapshotGroup::Context,
        SnapshotGroup::ContextControls,
        SnapshotGroup::Usage,
        SnapshotGroup::Verification,
        SnapshotGroup::SelfReview,
        SnapshotGroup::Episodes,
        SnapshotGroup::ReadFolders,
    ] {
        let snapshot = SessionSnapshotData {
            transcript: &transcript,
            plan: &plan,
            todos: &todos,
            agent: Some(&agent),
            fallback_usage: None,
            ui_peer_delivery_receipts: &[],
            agent_peer_delivery_receipts: &[],
        };
        let mut reached = false;
        let error = writer
            .persist_with_checkpoint(snapshot, SessionSnapshotSignatures::default(), |group| {
                if group == failed_group {
                    reached = true;
                    anyhow::bail!("injected failure after {group:?}");
                }
                Ok(())
            })
            .await
            .unwrap_err();

        assert!(reached, "checkpoint {failed_group:?} was not reached");
        assert!(error.to_string().contains("injected failure"));
        let stored = fixture
            .storage
            .load_session_snapshot(session_id)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.transcript.is_empty(), "failed at {failed_group:?}");
        assert!(stored.plan.is_empty(), "failed at {failed_group:?}");
        assert!(stored.todos.is_empty(), "failed at {failed_group:?}");
        assert!(
            stored.tool_call_identities.is_empty(),
            "failed at {failed_group:?}"
        );
        assert_eq!(
            stored.native_replay,
            crate::agent::NativeReplaySnapshot::default(),
            "native replay must roll back at {failed_group:?}"
        );
        assert!(
            stored.context_messages.is_empty(),
            "context must roll back at {failed_group:?}"
        );
    }

    let snapshot = SessionSnapshotData {
        transcript: &transcript,
        plan: &plan,
        todos: &todos,
        agent: Some(&agent),
        fallback_usage: None,
        ui_peer_delivery_receipts: &[],
        agent_peer_delivery_receipts: &[],
    };
    let outcome = writer
        .persist(snapshot, SessionSnapshotSignatures::default())
        .await
        .unwrap();
    assert!(outcome.changed);
    let stored = fixture
        .storage
        .load_session_snapshot(session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.transcript.len(), 1);
    assert!(matches!(
        &stored.transcript[0],
        TranscriptItem::UserMessage { text } if text == "atomic transcript"
    ));
    assert_eq!(stored.plan.title, "atomic plan");
    assert_eq!(stored.todos, todos);
    assert_eq!(stored.tool_call_identities, agent.tool_call_identities);
    assert_eq!(stored.native_replay, agent.native_replay);
    assert_eq!(stored.context_messages, agent.context.messages);
}

#[tokio::test]
async fn only_durable_transcript_rows_are_persisted() {
    let fixture = crate::storage::test_utils::TestStorage::new().await;
    let session_id = fixture.start_session().await;
    let transcript = vec![TranscriptItem::CommandOutput {
        kind: crate::protocol::CommandOutputKind::Status,
        text: "Durable action required.".to_string(),
    }];
    let plan = crate::plan::PlanDoc::default();
    let todos = Vec::new();
    let writer = SessionSnapshotWriter::new(&fixture.storage, session_id);

    let outcome = writer
        .persist(
            SessionSnapshotData {
                transcript: &transcript,
                plan: &plan,
                todos: &todos,
                agent: None,
                fallback_usage: None,
                ui_peer_delivery_receipts: &[],
                agent_peer_delivery_receipts: &[],
            },
            SessionSnapshotSignatures::default(),
        )
        .await
        .unwrap();

    assert!(outcome.changed);
    let stored = fixture
        .storage
        .load_session_snapshot(session_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        stored.transcript.as_slice(),
        [TranscriptItem::CommandOutput {
            kind: crate::protocol::CommandOutputKind::Status,
            text,
        }] if text == "Durable action required."
    ));
}

#[test]
fn timing_only_tool_change_updates_transcript_signature() {
    let mut activity =
        ToolActivity::new("call-1".to_string(), "read".to_string(), "{}".to_string());
    activity.timing.started_at_ms = None;
    let before = vec![TranscriptItem::ToolActivity(activity.clone())];
    activity.timing.started_at_ms = Some(1_700_000_000_000);
    activity.timing.finished_at_ms = Some(1_700_000_000_025);
    activity.timing.legacy_duration_ms = Some(25);
    let after = vec![TranscriptItem::ToolActivity(activity)];

    assert_ne!(transcript_signature(&before), transcript_signature(&after));
}

#[tokio::test]
async fn checkpoint_order_is_stable_and_unchanged_snapshots_skip_writes() {
    let fixture = crate::storage::test_utils::TestStorage::new().await;
    let session_id = fixture.start_session().await;
    let transcript = vec![TranscriptItem::UserMessage {
        text: "checkpoint order".into(),
    }];
    let plan = crate::plan::PlanDoc::default();
    let agent = agent_snapshot();
    let data = || SessionSnapshotData {
        transcript: &transcript,
        plan: &plan,
        todos: &[],
        agent: Some(&agent),
        fallback_usage: None,
        ui_peer_delivery_receipts: &[],
        agent_peer_delivery_receipts: &[],
    };
    let writer = SessionSnapshotWriter::new(&fixture.storage, session_id);
    let mut groups = Vec::new();
    let outcome = writer
        .persist_with_checkpoint(data(), Default::default(), |group| {
            groups.push(group);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        groups,
        vec![
            SnapshotGroup::Transcript,
            SnapshotGroup::Plan,
            SnapshotGroup::Todos,
            SnapshotGroup::Context,
            SnapshotGroup::ContextControls,
            SnapshotGroup::Usage,
            SnapshotGroup::Verification,
            SnapshotGroup::SelfReview,
            SnapshotGroup::Episodes,
            SnapshotGroup::ReadFolders,
        ]
    );
    let unchanged = writer
        .persist_with_checkpoint(data(), outcome.signatures, |_| {
            anyhow::bail!("unchanged snapshot reached a write checkpoint")
        })
        .await
        .unwrap();
    assert!(!unchanged.changed);
    assert_eq!(unchanged.signatures, outcome.signatures);
}

#[tokio::test]
async fn receipt_only_flush_acknowledges_delivery_without_replacing_transcript_rows() {
    let fixture = crate::storage::test_utils::TestStorage::new().await;
    let recipient = fixture.start_session().await;
    let sender = fixture.start_session().await;
    fixture
        .storage
        .send_peer_message(
            fixture.project_path(),
            sender,
            recipient,
            crate::storage::PeerMessageKind::Text,
            "handoff",
            0,
        )
        .await
        .unwrap();
    let delivery = fixture
        .storage
        .claim_ui_undelivered_messages(recipient)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let transcript = vec![
        TranscriptItem::UserMessage {
            text: "receipt-only".into(),
        },
        TranscriptItem::PeerMessage {
            source_message_id: Some(delivery.message.id),
            session_id: sender.as_i64(),
            outgoing: false,
            text: "handoff".into(),
        },
    ];
    let plan = crate::plan::PlanDoc::default();
    let writer = SessionSnapshotWriter::new(&fixture.storage, recipient);
    let baseline = writer
        .persist(
            SessionSnapshotData {
                transcript: &transcript,
                plan: &plan,
                todos: &[],
                agent: None,
                fallback_usage: None,
                ui_peer_delivery_receipts: &[],
                agent_peer_delivery_receipts: &[],
            },
            Default::default(),
        )
        .await
        .unwrap();
    fixture.storage.with_session_snapshot_tx("guard receipt-only transcript", async |tx, _| {
        sqlx::query("CREATE TRIGGER forbid_receipt_rewrite BEFORE DELETE ON transcript_blocks BEGIN SELECT RAISE(FAIL, 'receipt-only transcript rewrite'); END")
            .execute(&mut **tx).await?;
        Ok(())
    }).await.unwrap();
    let mut groups = Vec::new();
    let outcome = writer
        .persist_with_checkpoint(
            SessionSnapshotData {
                transcript: &transcript,
                plan: &plan,
                todos: &[],
                agent: None,
                fallback_usage: None,
                ui_peer_delivery_receipts: &[delivery.receipt],
                agent_peer_delivery_receipts: &[],
            },
            baseline.signatures,
            |group| {
                groups.push(group);
                Ok(())
            },
        )
        .await
        .unwrap();
    assert!(outcome.changed);
    assert_eq!(outcome.signatures, baseline.signatures);
    assert_eq!(groups, vec![SnapshotGroup::Transcript]);
    assert!(
        fixture
            .storage
            .ui_peer_delivery_acknowledged(recipient, delivery.message.id)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn disabled_episode_snapshot_preserves_rows_and_previous_signature() {
    let fixture = crate::storage::test_utils::TestStorage::new().await;
    let session_id = fixture.start_session().await;
    let transcript = vec![TranscriptItem::UserMessage {
        text: "before".into(),
    }];
    let plan = crate::plan::PlanDoc::default();
    let mut agent = agent_snapshot();
    agent.context.messages = vec![crate::provider::test_utils::user_message("episode")];
    agent.context.ids = vec!["msg-1".into()];
    let mut ledger = crate::episode::EpisodeLedger::default();
    ledger.open_episode("msg-1".into(), "Retained episode".into(), "goal".into(), 1);
    agent.episodes = Some(ledger.episodes().to_vec());
    let writer = SessionSnapshotWriter::new(&fixture.storage, session_id);
    let baseline = writer
        .persist(
            SessionSnapshotData {
                transcript: &transcript,
                plan: &plan,
                todos: &[],
                agent: Some(&agent),
                fallback_usage: None,
                ui_peer_delivery_receipts: &[],
                agent_peer_delivery_receipts: &[],
            },
            Default::default(),
        )
        .await
        .unwrap();
    fixture.storage.with_session_snapshot_tx("guard disabled episode writes", async |tx, _| {
        sqlx::query("CREATE TRIGGER forbid_disabled_episode_delete BEFORE DELETE ON episodes BEGIN SELECT RAISE(FAIL, 'disabled episode delete'); END")
            .execute(&mut **tx).await?;
        Ok(())
    }).await.unwrap();
    agent.episodes = None;
    let transcript = vec![TranscriptItem::UserMessage {
        text: "after".into(),
    }];
    let mut groups = Vec::new();
    let outcome = writer
        .persist_with_checkpoint(
            SessionSnapshotData {
                transcript: &transcript,
                plan: &plan,
                todos: &[],
                agent: Some(&agent),
                fallback_usage: None,
                ui_peer_delivery_receipts: &[],
                agent_peer_delivery_receipts: &[],
            },
            baseline.signatures,
            |group| {
                groups.push(group);
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.signatures.episodes, baseline.signatures.episodes);
    assert!(!groups.contains(&SnapshotGroup::Episodes));
    let stored = fixture
        .storage
        .load_session_snapshot(session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.episodes.len(), 1);
    assert_eq!(stored.episodes[0].title(), "Retained episode");
}

#[tokio::test]
async fn fallback_usage_updates_the_ledger_without_replacing_agent_context() {
    let fixture = crate::storage::test_utils::TestStorage::new().await;
    let session_id = fixture.start_session().await;
    let transcript = vec![TranscriptItem::UserMessage {
        text: "busy turn".into(),
    }];
    let plan = crate::plan::PlanDoc::default();
    let mut agent = agent_snapshot();
    agent.context.messages = vec![crate::provider::test_utils::user_message(
        "retained context",
    )];
    agent.context.ids = vec!["ctx-1".into()];
    let writer = SessionSnapshotWriter::new(&fixture.storage, session_id);
    let baseline = writer
        .persist(
            SessionSnapshotData {
                transcript: &transcript,
                plan: &plan,
                todos: &[],
                agent: Some(&agent),
                fallback_usage: None,
                ui_peer_delivery_receipts: &[],
                agent_peer_delivery_receipts: &[],
            },
            Default::default(),
        )
        .await
        .unwrap();
    let usage = UsageStateSnapshot {
        usage: UsageTotals {
            prompt_tokens: 17,
            completion_tokens: 5,
            ..Default::default()
        },
        turns: Default::default(),
    };
    let mut groups = Vec::new();
    let outcome = writer
        .persist_with_checkpoint(
            SessionSnapshotData {
                transcript: &transcript,
                plan: &plan,
                todos: &[],
                agent: None,
                fallback_usage: Some(&usage),
                ui_peer_delivery_receipts: &[],
                agent_peer_delivery_receipts: &[],
            },
            baseline.signatures,
            |group| {
                groups.push(group);
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(groups, vec![SnapshotGroup::Usage]);
    assert_eq!(outcome.signatures.context, baseline.signatures.context);
    assert_eq!(outcome.signatures.episodes, baseline.signatures.episodes);
    let stored = fixture
        .storage
        .load_session_snapshot(session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.context_messages, agent.context.messages);
    assert_eq!(stored.summary.prompt_token_count, 17);
    assert_eq!(stored.summary.completion_token_count, 5);
}

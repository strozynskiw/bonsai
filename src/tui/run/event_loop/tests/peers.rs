//! Messages between chats.

use super::*;

#[tokio::test]
async fn ui_peer_delivery_persists_transcript_and_ack_in_one_boundary() {
    let project = tempfile::TempDir::new().unwrap();
    let (storage, recipient) = storage_with_active_session(project.path()).await;
    let sender = storage
        .start_session(
            project.path(),
            "codex",
            "gpt-5.5",
            ReasoningSelection::default(),
        )
        .await
        .unwrap();
    storage
        .send_peer_message(
            project.path(),
            sender,
            recipient,
            crate::storage::PeerMessageKind::Text,
            "durable UI handoff",
            0,
        )
        .await
        .unwrap();
    let mut deliveries = storage
        .claim_ui_undelivered_messages(recipient)
        .await
        .unwrap();
    let delivery = deliveries.pop().unwrap();
    let message_id = delivery.message.id;

    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::PeerMessage {
        source_message_id: Some(message_id),
        delivery_receipt: Some(delivery.receipt),
        session_id: sender.as_i64(),
        outgoing: false,
        text: delivery.message.body,
    }));
    let agent = test_agent(Box::new(CompleteProvider));
    let mut signatures = PersistedSnapshotSignatures::default();
    persist_changed_snapshots(&storage, recipient, &mut app, agent, &mut signatures).await;

    let snapshot = storage
        .load_session_snapshot(recipient)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        snapshot.transcript.as_slice(),
        [crate::protocol::TranscriptItem::PeerMessage {
            source_message_id: Some(id),
            text,
            ..
        }] if *id == message_id && text == "durable UI handoff"
    ));
    assert!(
        storage
            .claim_ui_undelivered_messages(recipient)
            .await
            .unwrap()
            .is_empty(),
        "the transcript commit must acknowledge the matching UI lease"
    );

    // A replayed runtime event with the same durable id cannot duplicate the
    // transcript entry even if it arrives before receipt cleanup.
    app.reduce(AppAction::Core(CoreAction::PeerMessage {
        source_message_id: Some(message_id),
        delivery_receipt: None,
        session_id: sender.as_i64(),
        outgoing: false,
        text: "durable UI handoff".to_string(),
    }));
    assert_eq!(app.transcript.len(), 1);
}

// Peer wake gate: a solicited wake (done notice for a park this session
// entered itself) resumes in-flight work, so it bypasses the autonomy gate,
// the hop cap, and the budget; unsolicited wakes keep every brake.
#[test]
fn peer_wake_gate_solicited_bypasses_policy_brakes() {
    use crate::tool::ApprovalLevel;

    // Unsolicited: gated on autonomy and hop.
    assert!(peer_wake_gate_allows(false, ApprovalLevel::Balanced, 0));
    assert!(!peer_wake_gate_allows(
        false,
        ApprovalLevel::Conservative,
        0
    ));
    assert!(!peer_wake_gate_allows(
        false,
        ApprovalLevel::Balanced,
        crate::peer::MAX_PEER_HOPS
    ));

    // Solicited: resumes regardless of autonomy or hop depth.
    assert!(peer_wake_gate_allows(true, ApprovalLevel::Conservative, 0));
    assert!(peer_wake_gate_allows(
        true,
        ApprovalLevel::Conservative,
        crate::peer::MAX_PEER_HOPS
    ));
}

#[test]
fn peer_wake_authority_is_message_bound_and_keeps_the_maximum_hop() {
    use crate::agent::PeerWait;
    use crate::storage::{PeerMessage, PeerMessageKind, SessionId};

    let peer = SessionId::from_raw(45);
    let recipient = SessionId::from_raw(7);
    let message = |id, kind, hop_count, wake_subscription_id| PeerMessage {
        id,
        from_session_id: peer,
        to_session_id: recipient,
        kind,
        body: "peer update".to_string(),
        hop_count,
        created_at_ms: 0,
        wake_subscription_id,
    };
    let wait = Some(PeerWait {
        session_id: peer,
        subscription_id: 99,
    });

    let exact_done = message(1, PeerMessageKind::DoneNotice, 1, Some(99));
    assert_eq!(peer_wake_authority(&[exact_done], wait), Some((1, true)));

    // Once that exact done notice is absent from the current durable inbox, a
    // later ordinary message cannot inherit its solicited bypass.
    let ordinary = message(2, PeerMessageKind::Text, 0, None);
    assert_eq!(
        peer_wake_authority(std::slice::from_ref(&ordinary), wait),
        Some((0, false))
    );

    let wrong_done = message(3, PeerMessageKind::DoneNotice, 0, Some(100));
    // A stale completion is informational only; it cannot be downgraded into
    // an unsolicited automatic wake.
    assert_eq!(peer_wake_authority(&[wrong_done], wait), None);

    // Merging a lower-hop message never lowers an earlier pending cap.
    let capped = message(4, PeerMessageKind::Text, crate::peer::MAX_PEER_HOPS, None);
    assert_eq!(
        peer_wake_authority(&[capped, ordinary], None),
        Some((crate::peer::MAX_PEER_HOPS, false))
    );
}

#[test]
fn peer_wait_recheck_tracks_only_the_current_parked_subscription() {
    use crate::agent::{PeerWait, WaitReason};
    use crate::storage::SessionId;
    use crate::tui::event::AgentRunOutcome;

    let first = PeerWait {
        session_id: SessionId::from_raw(45),
        subscription_id: 99,
    };
    let second = PeerWait {
        session_id: SessionId::from_raw(46),
        subscription_id: 100,
    };
    let now = Instant::now();
    let mut pending = None;

    update_peer_wait_recheck(
        &mut pending,
        &RuntimeEvent::Run(RunEvent::Finished(Ok(AgentRunOutcome::Waiting(
            WaitReason::Peer(first),
        )))),
        now,
    );
    let scheduled = pending.expect("peer park schedules a recheck");
    assert_eq!(scheduled.wait, first);
    assert_eq!(scheduled.deadline, now + PEER_WAIT_RECHECK_DELAY);

    update_peer_wait_recheck(
        &mut pending,
        &RuntimeEvent::Run(RunEvent::Finished(Ok(AgentRunOutcome::Waiting(
            WaitReason::Peer(second),
        )))),
        now,
    );
    assert_eq!(
        pending.map(|recheck| recheck.wait),
        Some(second),
        "a later park must replace the old subscription identity"
    );

    update_peer_wait_recheck(&mut pending, &RuntimeEvent::Run(RunEvent::Started), now);
    assert!(
        pending.is_none(),
        "starting another run abandons the parked wait timer"
    );
}

// Stranded-waiter sweep: a missing target expires immediately; an idle target
// expires only on the second consecutive idle observation; a working target
// resets its counter; resolved waits drop stale counters.
#[test]
fn wake_sweep_expires_missing_immediately_and_idle_on_second_tick() {
    use crate::storage::SessionId;
    use std::collections::HashMap;

    let dead = SessionId::from_raw(1);
    let idle = SessionId::from_raw(2);
    let busy = SessionId::from_raw(3);
    let waiting_on = vec![dead, idle, busy];
    let mut live_working = HashMap::new();
    live_working.insert(idle, false);
    live_working.insert(busy, true);
    let mut idle_ticks = HashMap::new();

    // Tick 1: only the dead target expires; the idle one starts counting.
    let expired = expired_wake_targets(&waiting_on, &live_working, &mut idle_ticks);
    assert_eq!(expired, vec![dead]);
    assert_eq!(idle_ticks.get(&idle), Some(&1));

    // Tick 2: still idle → expires; the working target never counted.
    let waiting_on = vec![idle, busy];
    let expired = expired_wake_targets(&waiting_on, &live_working, &mut idle_ticks);
    assert_eq!(expired, vec![idle]);
    assert!(!idle_ticks.contains_key(&idle));
    assert!(!idle_ticks.contains_key(&busy));

    // A target that resumes working between ticks resets its counter.
    let waiting_on = vec![busy];
    let mut flapping = HashMap::new();
    flapping.insert(busy, false);
    let expired = expired_wake_targets(&waiting_on, &flapping, &mut idle_ticks);
    assert!(expired.is_empty());
    assert_eq!(idle_ticks.get(&busy), Some(&1));
    flapping.insert(busy, true);
    let expired = expired_wake_targets(&waiting_on, &flapping, &mut idle_ticks);
    assert!(expired.is_empty());
    assert!(
        !idle_ticks.contains_key(&busy),
        "a working observation must reset the idle counter"
    );

    // A wait that resolved on its own drops its stale counter.
    idle_ticks.insert(idle, 1);
    let expired = expired_wake_targets(&[], &flapping, &mut idle_ticks);
    assert!(expired.is_empty());
    assert!(idle_ticks.is_empty());
}

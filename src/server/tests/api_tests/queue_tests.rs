use super::*;

async fn create(h: &HttpFixture, request: &str) -> SessionId {
    let response: Value = h
        .post("/sessions", json!({"request_id":request,"autonomy":"ask"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    SessionId::from_raw(response["session_id"].as_i64().unwrap())
}
async fn enqueue(h: &HttpFixture, id: SessionId, request: &str) -> Value {
    h.post(
        &format!("/sessions/{id}/queue"),
        json!({"request_id":request,"text":format!("Work on {id}"),
        "mode":"planning","isolation":"checkout","goal":true,"max_autonomy":"ask"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap()
}
async fn wait_state(
    h: &HttpFixture,
    id: SessionId,
    state: &str,
) -> crate::storage::QueuedStartRecord {
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            if let Some(entry) = h
                .api
                .0
                .storage
                .queued_start(&h.api.0.root, id)
                .await
                .unwrap()
                && entry.state == state
            {
                return entry;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
async fn busy(h: &HttpFixture) {
    h.resume().await;
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":"occupy","text":"Hold the slot"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    h.f.wait_calls(1).await;
}

#[tokio::test]
async fn durable_queue_starts_without_client_and_preserves_complete_intent() {
    let h = HttpFixture::with_config(Config {
        agents: 1,
        ..Default::default()
    })
    .await;
    busy(&h).await;
    let id = create(&h, "new-waiting").await;
    let entry = enqueue(&h, id, "wait").await;
    assert_eq!(
        enqueue(&h, id, "wait").await,
        entry,
        "retry is the same admission"
    );
    for action in ["resume", "messages", "mode", "autonomy", "goal"] {
        let response = h
            .post(
                &format!("/sessions/{id}/{action}"),
                json!({"request_id":"overtake"}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT, "{action}");
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            "start_queued"
        );
    }
    let narrow = h.token(&["read"], vec![id.as_i64()], 3600).await;
    let list: Value = h
        .client
        .get(format!("{}/sessions", h.url))
        .bearer_auth(narrow)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["queue"].as_array().unwrap().len(), 1);
    assert_eq!(list["queue"][0], entry);
    assert!(!list.to_string().contains("token_digest"));
    let hidden = h.token(&["read"], vec![h.f.id.as_i64()], 3600).await;
    let list: Value = h
        .client
        .get(format!("{}/sessions", h.url))
        .bearer_auth(hidden)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["queue"], json!([]));
    // Drop the HTTP listener: no page, SSE reader or poller can start this job.
    h.server.abort();
    h.api
        .0
        .pool
        .get(h.f.id)
        .unwrap()
        .interrupt(h.f.id)
        .await
        .unwrap();
    let started = wait_state(&h, id, "started").await;
    h.f.wait_calls(2).await;
    assert!(started.run_id.is_some());
    let controller = h.api.0.pool.get(id).unwrap();
    let (snapshot, _) = controller.subscribe().await.unwrap();
    assert_eq!(
        snapshot.control.mode,
        crate::server::controller::SessionMode::Planning
    );
    assert_eq!(snapshot.goal.unwrap().objective, format!("Work on {id}"));
    let user_messages = snapshot
        .transcript
        .iter()
        .filter_map(|item| match item {
            crate::protocol::TranscriptItem::UserMessage { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(user_messages, [format!("/goal Work on {id}")]);
    assert!(
        h.f.mock
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .contains("Start working on the current goal.")
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn durable_queue_cancellation_is_bound_to_the_displayed_entry() {
    let h = HttpFixture::with_config(Config {
        agents: 1,
        ..Default::default()
    })
    .await;
    busy(&h).await;
    let id = create(&h, "new-cancel").await;
    let entry = enqueue(&h, id, "cancel-old").await;
    let cancel = |request: &str, queue: &Value| {
        h.client
            .delete(format!("{}/sessions/{id}/queue", h.url))
            .bearer_auth(&h.token)
            .json(&json!({"request_id":request,"queue_id":queue["queue_id"]}))
    };
    cancel("remove", &entry)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let replacement = enqueue(&h, id, "replacement").await;
    assert_ne!(replacement["queue_id"], entry["queue_id"]);
    // A replay of the acknowledged removal never cancels a replacement.
    cancel("remove", &entry)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        wait_state(&h, id, "queued").await.id,
        replacement["queue_id"].as_str().unwrap()
    );
    assert_eq!(
        cancel("late", &entry).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    cancel("remove-new", &replacement)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    h.api
        .0
        .pool
        .get(h.f.id)
        .unwrap()
        .interrupt(h.f.id)
        .await
        .unwrap();
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn durable_queue_holds_changed_authority_and_requires_explicit_release() {
    let h = HttpFixture::with_config(Config {
        agents: 1,
        ..Default::default()
    })
    .await;
    busy(&h).await;
    let first = create(&h, "first").await;
    let second = create(&h, "second").await;
    let entry = enqueue(&h, first, "held-policy").await;
    enqueue(&h, second, "behind-held").await;
    h.api
        .0
        .storage
        .set_session_approval_level(first, crate::tool::ApprovalLevel::Balanced)
        .await
        .unwrap();
    h.api.0.pool.queue.wake.notify_one();
    assert_eq!(
        wait_state(&h, first, "held").await.reason.as_deref(),
        Some("autonomy_changed")
    );
    h.api
        .0
        .pool
        .get(h.f.id)
        .unwrap()
        .interrupt(h.f.id)
        .await
        .unwrap();
    assert_eq!(wait_state(&h, second, "queued").await.state, "queued");
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    let stale = h
        .post(
            &format!("/sessions/{first}/queue/release"),
            json!({"request_id":"stale-confirm","queue_id":entry["queue_id"],"max_autonomy":"ask"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale.json::<Value>().await.unwrap()["error"]["code"],
        "autonomy_changed"
    );
    h.post(
        &format!("/sessions/{first}/queue/release"),
        json!({"request_id":"confirm","queue_id":entry["queue_id"],"max_autonomy":"balanced"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_state(&h, first, "started").await;
    h.f.wait_calls(2).await;
    assert_eq!(
        h.api.0.pool.get(first).unwrap().autonomy_level().await,
        Some(crate::tool::ApprovalLevel::Balanced)
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn durable_queue_rechecks_revoked_tokens_and_recovers_without_replay() {
    let h = HttpFixture::with_config(Config {
        agents: 1,
        ..Default::default()
    })
    .await;
    busy(&h).await;
    let id = create(&h, "revoke-first").await;
    let entry = enqueue(&h, id, "revoke-wait").await;
    let actor = h
        .api
        .0
        .storage
        .api_token(&auth::digest(&h.token))
        .await
        .unwrap()
        .unwrap();
    h.api
        .0
        .storage
        .api_revoke(&h.api.0.root, &actor.id)
        .await
        .unwrap();
    h.api.0.pool.queue.wake.notify_one();
    assert_eq!(
        wait_state(&h, id, "held").await.reason.as_deref(),
        Some("authorization_changed")
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
    let pool = Arc::new(
        AgentPool::new(
            h.f.db.project_path(),
            h.api.0.storage.clone(),
            h.f.factory.clone(),
            1,
        )
        .unwrap(),
    );
    pool.start_queue(h.f.factory.runtime.autonomy.clone())
        .await
        .unwrap();
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    // Explicit recovery can acknowledge a command already admitted before a crash.
    h.api
        .0
        .storage
        .admit_server_command(
            id,
            &format!("queue:{}", entry["queue_id"].as_str().unwrap()),
            "Start working on the current goal.",
            "previous-run",
        )
        .await
        .unwrap();
    let record = wait_state(&h, id, "held").await;
    h.api
        .0
        .storage
        .release_queued_start(&record.id, &record.payload_json, &auth::digest(&h.token))
        .await
        .unwrap();
    pool.queue.wake.notify_one();
    let recovered = wait_state(&h, id, "started").await;
    assert_eq!(recovered.run_id.as_deref(), Some("previous-run"));
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn durable_queue_restart_holds_unstarted_intent() {
    let h = HttpFixture::with_config(Config {
        agents: 1,
        ..Default::default()
    })
    .await;
    busy(&h).await;
    let id = create(&h, "restart").await;
    enqueue(&h, id, "restart-wait").await;
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
    let pool = Arc::new(
        AgentPool::new(
            h.f.db.project_path(),
            h.api.0.storage.clone(),
            h.f.factory.clone(),
            1,
        )
        .unwrap(),
    );
    pool.start_queue(h.f.factory.runtime.autonomy.clone())
        .await
        .unwrap();
    let held = wait_state(&h, id, "held").await;
    assert_eq!(held.reason.as_deref(), Some("server_restarted"));
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

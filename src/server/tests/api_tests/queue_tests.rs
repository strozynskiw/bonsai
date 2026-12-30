use super::*;

#[test]
fn new_chat_start_spec_preserves_legacy_receipt_identity() {
    use crate::server::queue::StartSpec;

    let old = concat!(
        r#"{"text":"Inspect the project","goal":false,"mode":"coding","isolation":"auto","max_autonomy":"ask","#,
        r#""selection":{"provider_id":"openai-compatible","model":"mock-model","reasoning":"default"}}"#,
    );
    let legacy: StartSpec = serde_json::from_str(old).unwrap();
    assert_eq!(serde_json::to_string(&legacy).unwrap(), old);

    let mut uploaded: Value = serde_json::from_str(old).unwrap();
    uploaded["images"] = json!([{
        "id":"test-queued-reference", "name":"fixture.png", "mime_type":"image/png",
        "byte_len":8, "width":1, "height":1
    }]);
    let with_attachment: StartSpec = serde_json::from_value(uploaded.clone()).unwrap();
    assert_eq!(serde_json::to_value(with_attachment).unwrap(), uploaded);
}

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

async fn answer(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let response = request.send().await.unwrap();
    (response.status(), response.json().await.unwrap())
}

#[tokio::test]
async fn new_chat_queue_rejects_text_only_images_without_admission() {
    let h = HttpFixture::new().await;
    let (_, created) = answer(h.post(
        "/sessions",
        json!({
            "request_id":"new-text-only", "provider_id":h.f.selection.provider_id,
            "model":"other-model", "autonomy":"ask"
        }),
    ))
    .await;
    let id = SessionId::from_raw(created["session_id"].as_i64().unwrap());
    let (status, error) = answer(h.post(
        &format!("/sessions/{id}/queue"),
        json!({
            "request_id":"text-picture", "text":"Describe", "images":[image_tests::image()],
            "max_autonomy":"ask"
        }),
    ))
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"]["code"], "image_model_unsupported");
    assert!(
        h.api
            .0
            .storage
            .queued_start(&h.api.0.root, id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);
    assert!(h.api.0.pool.loaded_ids().is_empty());
}

#[tokio::test]
async fn new_chat_queue_rejects_selection_changed_before_image_admission() {
    use crate::server::http::QueueAdmissionGate;
    use axum::body::{Body, to_bytes};
    use base64::Engine as _;
    use tokio::sync::Barrier;
    use tower::ServiceExt as _;

    let h = HttpFixture::new().await;
    let id = create(&h, "queue-selection-race").await;
    let storage = &h.api.0.storage;
    let initial = storage.session_summary(id).await.unwrap().unwrap();
    assert!(crate::model_resolution::model_supports_vision(
        &h.api.0.registry,
        Some(&h.api.0.catalog),
        &initial.provider_id,
        &initial.model,
    ));
    let upload = image_tests::image();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(upload["data_base64"].as_str().unwrap())
        .unwrap();
    let image_id = blake3::hash(&bytes).to_hex().to_string();
    let request_id = "queue-image-while-model-changes";
    let payload = json!({
        "request_id": request_id, "text": "Describe this", "images": [upload],
        "max_autonomy": "ask"
    });
    let gate = Arc::new(QueueAdmissionGate(Barrier::new(2)));
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/api/experimental/v0/sessions/{id}/queue"))
        .header("host", &h.api.0.host)
        .header("authorization", format!("Bearer {}", h.token))
        .header("content-type", "application/json")
        .extension(Arc::clone(&gate))
        .body(Body::from(payload.to_string()))
        .unwrap();
    let switch = async {
        gate.0.wait().await;
        let response = h
            .post(
                &format!("/sessions/{id}/model"),
                json!({
                    "request_id": "switch-before-queue-admission",
                    "provider_id": h.f.selection.provider_id,
                    "model": "other-model"
                }),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        gate.0.wait().await;
    };
    let (response, ()) = tokio::time::timeout(STATE_WAIT, async {
        tokio::join!(h.api.router().oneshot(request), switch)
    })
    .await
    .expect("model switch should finish before queue admission takes the mutation lock");
    let response = response.unwrap();
    let status = response.status();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 16_384).await.unwrap()).unwrap();
    let held_reason = if status == StatusCode::ACCEPTED {
        wait_state(&h, id, "held").await.reason
    } else {
        None
    };
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "{result}; held reason: {held_reason:?}"
    );
    assert_eq!(result["error"]["code"], "session_changed");

    assert_eq!(
        storage.session_summary(id).await.unwrap().unwrap().model,
        "other-model"
    );
    assert!(
        storage
            .queued_start(&h.api.0.root, id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        storage
            .session_image(id, &image_id, crate::storage::ImageVariant::Original)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        storage
            .api_mutation(
                &h.api.0.root,
                "queue_start",
                id.as_i64(),
                request_id,
                "no-receipt-for-a-refused-request",
            )
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn new_chat_queued_goal_passes_images_to_the_first_turn() {
    let h = HttpFixture::new().await;
    let id = create(&h, "goal-picture").await;
    let (status, _) = answer(h.post(
        &format!("/sessions/{id}/queue"),
        json!({
            "request_id":"goal-picture", "text":"Review the screenshot", "goal":true,
            "images":[image_tests::image()], "max_autonomy":"ask"
        }),
    ))
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    wait_state(&h, id, "started").await;
    h.f.wait_calls(1).await;
    let request = h.f.mock.requests.lock().unwrap().last().unwrap().clone();
    assert!(request.contains("data:image/png;base64,"));
    assert!(request.contains("Start working on the current goal."));
    let snapshot = h.ctl().subscribe().await.unwrap().0;
    assert_eq!(snapshot.goal.unwrap().objective, "Review the screenshot");
    assert!(snapshot.transcript.iter().any(|item| matches!(
        item, crate::protocol::TranscriptItem::UserImageMessage {text, ..}
            if text == "/goal Review the screenshot"
    )));
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn new_chat_cancel_drops_only_the_unstarted_images() {
    let h = HttpFixture::with_config(Config {
        agents: 1,
        ..Default::default()
    })
    .await;
    busy(&h).await;
    let id = create(&h, "cancel-picture").await;
    let path = format!("/sessions/{id}/queue");
    let (status, receipt) = answer(h.post(&path, json!({"request_id":"picture","text":"Describe","images":[image_tests::image()],"max_autonomy":"ask"}))).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let entry = wait_state(&h, id, "queued").await;
    let spec: Value = serde_json::from_str(&entry.payload_json).unwrap();
    let image_id = spec["images"][0]["id"].as_str().unwrap();
    let storage = &h.api.0.storage;
    let get = || storage.session_image(id, image_id, crate::storage::ImageVariant::Original);
    assert!(get().await.unwrap().is_some());
    let token = h.token(&["control"], vec![id.as_i64()], 3600).await;
    h.client
        .delete(format!("{}{path}", h.url))
        .bearer_auth(token)
        .json(&json!({"request_id":"cancel","queue_id":receipt["queue_id"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(get().await.unwrap().is_none());
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    h.f.mock.release.notify_one();
}

#[tokio::test]
async fn new_chat_queue_preserves_images_and_deduplicates_an_uncertain_start() {
    let h = HttpFixture::new().await;
    h.f.mock.immediate.store(true, Ordering::SeqCst);
    let id = create(&h, "new-picture").await;
    let path = format!("/sessions/{id}/queue");
    let upload = image_tests::image();
    let request = json!({"request_id":"picture","text":"","max_autonomy":"ask","images":[upload]});
    let mut invalid = request.clone();
    invalid["images"][0]["data_base64"] = "broken".into();
    let (status, error) = answer(h.post(&path, invalid)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "invalid_images");
    let (status, receipt) = answer(h.post(&path, request.clone())).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{receipt}");
    let entry = wait_state(&h, id, "started").await;
    h.f.wait_calls(1).await;
    assert!(!entry.payload_json.contains("data_base64"));
    assert!(!receipt.to_string().contains("data_base64"));
    assert!(
        h.f.mock
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.contains("data:image/png;base64,"))
    );
    let (_, duplicate) = answer(h.post(&path, request.clone())).await;
    assert_eq!(duplicate, receipt);
    let mut changed = request;
    changed["images"][0]["name"] = "other.png".into();
    let (status, _) = answer(h.post(&path, changed)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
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

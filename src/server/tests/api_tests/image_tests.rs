use super::*;
use base64::Engine as _;

pub(super) fn image() -> Value {
    let bytes = crate::image_input::png_bytes(32, 16, &[130; 32 * 16 * 4]).unwrap();
    json!({"name":"screen <script>.png","mime_type":"image/png",
        "data_base64":base64::engine::general_purpose::STANDARD.encode(bytes)})
}

async fn wait_image_idle(h: &HttpFixture) {
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            let control = h.ctl().snapshot().await.unwrap().0;
            assert_ne!(
                control.state, "failed",
                "image run failed: {:?}",
                control.failure
            );
            if control.state == "idle" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn fallback_title_names_a_captionless_first_answer() {
    let h = HttpFixture::new().await;
    h.f.mock.immediate.store(true, Ordering::SeqCst);
    h.resume().await;
    let path = format!("/sessions/{}/messages", h.f.id);
    h.post(
        &path,
        json!({"request_id":"captionless-first","text":"","images":[image()]}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_image_idle(&h).await;
    let title =
        h.f.db
            .storage
            .session_summary(h.f.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(title.summary, "Image message");
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn image_turn_checkpoints_keep_the_prior_context_and_attachment_prefix() {
    let h = HttpFixture::new().await;
    h.f.mock.immediate.store(true, Ordering::SeqCst);
    h.resume().await;
    let path = format!("/sessions/{}/messages", h.f.id);
    h.post(
        &path,
        json!({"request_id":"before-checkpoint-image","text":"Previous image context"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_image_idle(&h).await;
    let prefix = h.ctl().snapshot().await.unwrap().1.transcript().len();
    let image_body = json!({"request_id":"checkpoint-image","text":"","images":[image()]});
    h.post(&path, image_body.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    wait_image_idle(&h).await;
    let entries = h.f.db.storage.list_turn_checkpoints(h.f.id).await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0].1, "Image message",
        "image-only turns need a visible checkpoint label"
    );
    let checkpoint =
        h.f.db
            .storage
            .load_turn_checkpoints_from(h.f.id, entries[0].0)
            .await
            .unwrap()
            .remove(0);
    assert_eq!(checkpoint.transcript_position, prefix);
    assert!(
        matches!(&h.ctl().snapshot().await.unwrap().1.transcript()[prefix], crate::protocol::TranscriptItem::UserImageMessage { text, .. } if text.is_empty())
    );
    let before_image = serde_json::to_string(&checkpoint.conversation.messages).unwrap();
    assert!(before_image.contains("Previous image context"));
    assert!(!before_image.contains("data:image/png;base64,"));
    h.post(
        &path,
        json!({"request_id":"after-checkpoint-image","text":"After image context"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_image_idle(&h).await;
    h.post(&path, image_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let entries = h.f.db.storage.list_turn_checkpoints(h.f.id).await.unwrap();
    assert_eq!(
        entries.len(),
        3,
        "replaying an old image receipt cannot add a checkpoint"
    );
    let checkpoint =
        h.f.db
            .storage
            .load_turn_checkpoints_from(h.f.id, entries[0].0)
            .await
            .unwrap()
            .remove(0);
    assert!(
        serde_json::to_string(&checkpoint.conversation.messages)
            .unwrap()
            .contains("data:image/png;base64,"),
        "forking after an image must retain the model-visible attachment prefix"
    );
    assert!(checkpoint.workspace_journal.is_some());
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn image_message_reaches_provider_and_survives_reload_without_snapshot_bytes() {
    let h = HttpFixture::new().await;
    h.f.mock.immediate.store(true, Ordering::SeqCst);
    h.resume().await;
    let path = format!("/sessions/{}/messages", h.f.id);
    let mut upload = image();
    // A valid image body larger than the normal 1 MiB API ceiling must pass
    // only this route. Keep the original encoded bytes for the download check.
    let mut padded = base64::engine::general_purpose::STANDARD
        .decode(upload["data_base64"].as_str().unwrap())
        .unwrap();
    padded.resize(crate::server::http::BODY_LIMIT + 1, 0);
    upload["data_base64"] = base64::engine::general_purpose::STANDARD
        .encode(padded)
        .into();
    let body = json!({"request_id":"image-turn","text":"","images":[upload]});
    let accepted: Value = h
        .post(&path, body.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    wait_image_idle(&h).await;
    let requests = h.f.mock.requests.lock().unwrap().clone();
    assert!(
        requests
            .iter()
            .any(|request| request.contains("data:image/png;base64,"))
    );
    let saved: Value = h
        .get(&format!("/sessions/{}", h.f.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["supports_images"], true);
    let entry = saved["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["type"] == "user_image_message")
        .unwrap();
    let reference = &entry["data"]["images"][0];
    assert_eq!(reference["name"], upload["name"]);
    assert_eq!(reference["width"], 32);
    assert!(
        !saved
            .to_string()
            .contains(upload["data_base64"].as_str().unwrap())
    );
    let image_id = reference["id"].as_str().unwrap();
    let image_path = format!("/sessions/{}/images/{image_id}", h.f.id);
    let thumbnail = h.get(&image_path).send().await.unwrap();
    assert_eq!(thumbnail.headers()["content-type"], "image/png");
    assert_eq!(thumbnail.headers()["cache-control"], "no-store");
    assert_eq!(thumbnail.headers()["x-content-type-options"], "nosniff");
    let decoded = image::load_from_memory(&thumbnail.bytes().await.unwrap()).unwrap();
    assert!(decoded.width() <= 240 && decoded.height() <= 240);
    let original = h
        .get(&format!("{image_path}?original=true"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(
        original.as_ref(),
        base64::engine::general_purpose::STANDARD
            .decode(upload["data_base64"].as_str().unwrap())
            .unwrap()
    );
    let duplicate: Value = h
        .post(&path, body.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(duplicate["run_id"], accepted["run_id"]);
    let mut renamed = body.clone();
    renamed["images"][0]["name"] = "different.png".into();
    assert_eq!(
        h.post(&path, renamed).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.post(&path, json!({"request_id":"image-turn","text":""}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let markdown = h
        .get(&format!("/sessions/{}/export?format=markdown", h.f.id))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(markdown.contains("screen <script>.png"));
    assert!(!markdown.contains("data:image"));
    h.api.0.pool.release_idle(h.f.id).await.unwrap();
    h.post(
        &format!("/sessions/{}/resume", h.f.id),
        json!({"request_id":"image-resume"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    h.post(
        &path,
        json!({"request_id":"after-image","text":"Remember the image"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_image_idle(&h).await;
    assert!(
        h.f.mock
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .contains("data:image/png;base64,")
    );
    let row =
        h.f.db
            .storage
            .load_session_snapshot(h.f.id)
            .await
            .unwrap()
            .unwrap();
    assert!(row.transcript.iter().any(|item| matches!(item, crate::protocol::TranscriptItem::UserImageMessage { images, .. } if images[0].name == "screen <script>.png")));
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn image_validation_and_nonvision_models_refuse_input_before_admission() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let path = format!("/sessions/{}/messages", h.f.id);
    let invalid = json!({"request_id":"invalid-image","text":"Inspect","images":[{"name":"bad.png","mime_type":"image/png","data_base64":"AAAA"}]});
    let response: Value = h
        .post(&path, invalid)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["error"]["code"], "invalid_images");
    let switched: Value = h.post(&format!("/sessions/{}/model", h.f.id), json!({"request_id":"no-vision","provider_id":h.f.selection.provider_id,"model":"other-model"})).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(switched["supports_images"], false);
    let snapshot: Value = h
        .get(&format!("/sessions/{}", h.f.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["supports_images"], false);
    let response = h
        .post(
            &path,
            json!({"request_id":"unsupported-image","text":"Inspect","images":[image()]}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let refused: Value = response.json().await.unwrap();
    assert_eq!(refused["error"]["code"], "image_model_unsupported");
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);
    for request in ["invalid-image", "unsupported-image"] {
        assert!(
            h.f.db
                .storage
                .server_command(h.f.id, request, "Inspect")
                .await
                .unwrap()
                .is_none()
        );
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(image()["data_base64"].as_str().unwrap())
        .unwrap();
    let id = blake3::hash(&bytes).to_hex().to_string();
    assert!(
        h.f.db
            .storage
            .session_image(h.f.id, &id, crate::storage::ImageVariant::Original)
            .await
            .unwrap()
            .is_none()
    );
    let large_text = "x".repeat(crate::server::http::BODY_LIMIT + 1);
    assert_eq!(
        h.post(&path, json!({"request_id":"too-long","text":large_text}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn image_reads_require_read_scope_and_the_owning_session() {
    let h = HttpFixture::new().await;
    h.f.mock.immediate.store(true, Ordering::SeqCst);
    h.resume().await;
    let upload = image();
    let image_id = blake3::hash(
        &base64::engine::general_purpose::STANDARD
            .decode(upload["data_base64"].as_str().unwrap())
            .unwrap(),
    )
    .to_hex()
    .to_string();
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":"image-scope","text":"Inspect","images":[upload]}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_image_idle(&h).await;
    let path = format!("/sessions/{}/images/{image_id}", h.f.id);
    assert_eq!(
        h.client
            .get(format!("{}{path}", h.url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let control = h.token(&["control"], vec![], 3600).await;
    assert_eq!(
        h.client
            .get(format!("{}{path}", h.url))
            .bearer_auth(control)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let other = h.f.db.start_session().await;
    assert_eq!(
        h.get(&format!("/sessions/{other}/images/{image_id}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let scoped = h.token(&["read"], vec![other.as_i64()], 3600).await;
    assert_eq!(
        h.client
            .get(format!("{}{path}", h.url))
            .bearer_auth(scoped)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn queued_image_followup_is_delivered_once_into_the_same_goal_run() {
    let h = HttpFixture::new().await;
    h.resume().await;
    h.post(
        &format!("/sessions/{}/goal", h.f.id),
        json!({"request_id":"image-goal","action":"set","objective":"Explain the images"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let path = format!("/sessions/{}/messages", h.f.id);
    let first: Value = h
        .post(
            &path,
            json!({"request_id":"start-image-goal","text":"Explain"}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    h.f.wait_calls(1).await;
    let body = json!({"request_id":"image-followup","text":"Look here","images":[image()]});
    let second: Value = h
        .post(&path, body.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["run_id"], first["run_id"]);
    let queued: Value = h
        .get(&format!("/sessions/{}", h.f.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        queued["transcript"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["type"] == "followup_message"
                && entry["data"]["state"] == "queued"
                && entry["data"]["images"].as_array().unwrap().len() == 1)
    );
    h.post(&path, body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    h.f.mock.release.notify_one();
    h.f.wait_calls(2).await;
    let requests = h.f.mock.requests.lock().unwrap().clone();
    assert_eq!(requests[1].matches("data:image/png;base64,").count(), 1);
    h.f.mock.release.notify_one();
    wait_image_idle(&h).await;
    let saved =
        h.f.db
            .storage
            .load_session_snapshot(h.f.id)
            .await
            .unwrap()
            .unwrap();
    let followups = saved
        .transcript
        .iter()
        .filter_map(|entry| match entry {
            crate::protocol::TranscriptItem::FollowUpMessage(message) => Some(message),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(followups.len(), 1);
    assert_eq!(
        followups[0].state,
        crate::protocol::FollowUpState::Delivered
    );
    assert_eq!(followups[0].images.len(), 1);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

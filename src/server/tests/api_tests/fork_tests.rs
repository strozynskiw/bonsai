use super::*;

pub(super) async fn fork_fixture(home: &std::path::Path) -> HttpFixture {
    let db = crate::storage::test_utils::TestStorage {
        temp_dir: tempfile::TempDir::new().unwrap(),
        storage: crate::storage::Storage::open_at(home.join("bonsai.db"))
            .await
            .unwrap(),
    };
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(db.project_path())
            .status()
            .unwrap()
            .success()
    );
    let f = Fixture::with_storage(db, Default::default()).await;
    f.factory
        .runtime
        .trust
        .set_state(crate::workspace_trust::WorkspaceTrust::Trusted)
        .await
        .unwrap();
    let models = vec![crate::server::models::ModelGroup {
        provider_id: f.selection.provider_id.clone(),
        label: "Test".into(),
        models: vec![f.selection.model.clone()],
        reasoning: f.selection.reasoning,
    }];
    let h = HttpFixture::with_fixture(f, Config::default(), models).await;
    h.f.mock.immediate.store(true, Ordering::SeqCst);
    h.resume().await;
    h
}

async fn turn(h: &HttpFixture, text: &str, images: Value) -> Value {
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":text,"text":text,"images":images}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_http_idle(h).await;
    let list = rewind_tests::settled_listing(h).await;
    json!({"request_id":"fork-1","revision":list["revision"],"checkpoint_id":list["checkpoints"][0]["id"]})
}

#[tokio::test]
async fn fork_preserves_only_the_prefix_and_resumes_in_a_separate_worktree() {
    let home = tempfile::TempDir::new().unwrap();
    let h = fork_fixture(home.path()).await;
    let parent = h.f.id;
    let db = &h.f.db.storage;
    let path = format!("/sessions/{parent}/fork");
    let before_image = turn(&h, "prefix", json!([image_tests::image()])).await;
    let input = turn(&h, "excluded", json!([])).await;
    let parent_snapshot = db.load_session_snapshot(parent).await.unwrap().unwrap();
    let checkpoint = db
        .load_turn_checkpoints_from(parent, input["checkpoint_id"].as_i64().unwrap())
        .await
        .unwrap()
        .remove(0);
    let root = h.f.db.project_path();
    std::fs::write(root.join("dirty.txt"), "uncommitted").unwrap();
    let create = |body| h.post(&path, body).send();
    let result: Value = create(input.clone())
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["state"], "forked");
    assert_eq!(result["parent_id"], parent.as_i64());
    assert_eq!(result["prompt"], "excluded");
    let child = SessionId::from_raw(result["session_id"].as_i64().unwrap());
    assert_ne!(child, parent);
    let list: Value = h
        .get("/sessions")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let row = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == child.as_i64())
        .unwrap();
    assert_eq!(row["forked_from"], parent.as_i64());
    assert_eq!(row["autonomy"], "ask");
    assert_eq!(row["loaded"], false);
    assert_eq!(row["worktree"]["state"], "ready");
    let forked =
        h.f.db
            .storage
            .session_summary(child)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        forked.status,
        crate::storage::SessionStatus::Completed,
        "nothing was interrupted in a new fork"
    );
    assert_eq!(
        db.conversation_cache_key(child).await.unwrap(),
        db.conversation_cache_key(parent).await.unwrap()
    );
    let saved = db.load_session_snapshot(child).await.unwrap().unwrap();
    assert_eq!(saved.context_message_ids, checkpoint.conversation.ids);
    assert_eq!(
        serde_json::to_value(saved.context_messages).unwrap(),
        serde_json::to_value(checkpoint.conversation.messages).unwrap()
    );
    assert_eq!(saved.transcript.len(), checkpoint.transcript_position);
    assert!(saved.read_evidence.is_empty());
    assert!(saved.usage_turns.is_empty());
    let image = saved
        .transcript
        .iter()
        .find_map(|row| match row {
            crate::protocol::TranscriptItem::UserImageMessage { images, .. } => Some(&images[0].id),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        h.get(&format!("/sessions/{child}/images/{image}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let mut earlier = before_image;
    earlier["revision"] = input["revision"].clone();
    assert_eq!(
        create(earlier.clone()).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    earlier["request_id"] = json!("fork-2");
    let empty: Value = create(earlier)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(empty["prompt"].is_null(), "its image would be missing");
    assert_eq!(
        h.get(&format!("/sessions/{}/images/{image}", empty["session_id"]))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(h.f.mock.requests.lock().unwrap().len(), 2);
    h.api.0.pool.release_idle(parent).await.unwrap();
    let again: Value = create(input)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result, again);
    h.post(
        &format!("/sessions/{child}/resume"),
        json!({"request_id":"child-load"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let tree = h.api.0.pool.worktree(child).unwrap();
    assert_ne!(tree, root);
    assert_eq!(
        std::fs::read_to_string(tree.join("dirty.txt")).unwrap(),
        "uncommitted"
    );
    std::fs::write(tree.join("dirty.txt"), "child edit").unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("dirty.txt")).unwrap(),
        "uncommitted"
    );
    h.post(
        &format!("/sessions/{child}/messages"),
        json!({"request_id":"branch","text":"alternative"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_http_idle(&h).await;
    let prompt = h.f.mock.requests.lock().unwrap().last().unwrap().clone();
    assert!(
        prompt.contains("prefix")
            && prompt.contains("alternative")
            && prompt.contains("data:image/png;base64,")
    );
    assert!(!prompt.contains("excluded"));
    assert_eq!(
        db.fork_prompt(child).await.unwrap(),
        None,
        "the fork went its own way"
    );
    let after = db.load_session_snapshot(parent).await.unwrap().unwrap();
    assert_eq!(
        after.context_message_ids,
        parent_snapshot.context_message_ids
    );
    assert_eq!(after.transcript.len(), parent_snapshot.transcript.len());
    assert_eq!(db.list_turn_checkpoints(parent).await.unwrap().len(), 2);
    h.api.0.pool.release_idle(child).await.unwrap();
    std::fs::rename(&tree, tree.with_file_name("relocated")).unwrap();
    assert!(
        h.api.0.pool.resume(child, &h.f.selection).await.is_err(),
        "a missing fork must never fall back to the checkout"
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn fork_refuses_foreign_grants_stale_revisions_and_revoked_trust() {
    let home = tempfile::TempDir::new().unwrap();
    let h = fork_fixture(home.path()).await;
    let path = format!("/sessions/{}/fork", h.f.id);
    let old = turn(&h, "earlier", json!([])).await;
    let mut input = turn(&h, "later", json!([])).await;
    let scoped = h
        .token(&["control", "read"], vec![h.f.id.as_i64()], 3600)
        .await;
    assert_eq!(
        h.client
            .post(format!("{}{path}", h.url))
            .bearer_auth(scoped)
            .json(&input)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let stale = h.post(&path, old).send().await.unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert!(stale.text().await.unwrap().contains("checkpoint_changed"));
    h.f.factory
        .runtime
        .trust
        .set_state(crate::workspace_trust::WorkspaceTrust::Restricted)
        .await
        .unwrap();
    input["request_id"] = json!("revoked");
    assert_eq!(
        h.post(&path, input).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert!(
        h.f.db
            .storage
            .list_recovery_points(10)
            .await
            .unwrap()
            .is_empty()
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

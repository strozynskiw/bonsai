use super::*;

async fn listing(h: &HttpFixture) -> Value {
    h.get(&format!("/sessions/{}/checkpoints", h.f.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn ready(h: &HttpFixture) -> Value {
    h.f.mock.immediate.store(true, Ordering::SeqCst);
    h.resume().await;
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":"before-rewind","text":"Explain the checkpoint target"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_http_idle(h).await;
    settled_listing(h).await
}

pub(super) async fn settled_listing(h: &HttpFixture) -> Value {
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            let list = listing(h).await;
            if list["ready"] == true {
                return list;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

fn request(list: &Value, id: &str, mode: &str) -> Value {
    json!({"request_id":id,"checkpoint_id":list["checkpoints"][0]["id"],"revision":list["revision"],"mode":mode})
}

async fn file_journal(h: &HttpFixture, checkpoint: i64) {
    use crate::recovery::rewind::{PendingMutation, RewindJournal};
    let root = h.f.db.project_path().canonicalize().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success()
    );
    h.f.factory
        .runtime
        .trust
        .set_state(crate::workspace_trust::WorkspaceTrust::Trusted)
        .await
        .unwrap();
    let journal = RewindJournal::default();
    journal
        .scope(async {
            let write = PendingMutation::prepare(
                &root,
                Some(std::path::Path::new("agent.txt")),
                Some(None),
            )
            .unwrap();
            std::fs::write(root.join("agent.txt"), b"agent change\n").unwrap();
            write.committed(Some(b"agent change\n"));
        })
        .await;
    h.f.db
        .storage
        .finish_turn_checkpoint(checkpoint, &journal.snapshot().unwrap())
        .await
        .unwrap();
    std::fs::write(root.join("unrelated.txt"), b"later user edit\n").unwrap();
}

#[tokio::test]
async fn rewind_api_restores_all_modes_and_invalidates_old_event_replay() {
    use futures::StreamExt;
    for mode in ["code", "conversation", "both"] {
        let h = HttpFixture::new().await;
        let list = ready(&h).await;
        assert!(h.ctl().snapshot().await.unwrap().0.last_finished.is_some());
        let checkpoint = list["checkpoints"][0]["id"].as_i64().unwrap();
        file_journal(&h, checkpoint).await;
        let before: Value = h
            .get(&format!("/sessions/{}", h.f.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let old_cursor = format!("{}:{}", h.api.0.epoch, list["revision"].as_str().unwrap());
        let path = format!("/sessions/{}/rewind", h.f.id);
        let body = request(&list, "restore-one", mode);
        let response = h.post(&path, body.clone()).send().await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{mode}: {}",
            response.text().await.unwrap_or_default()
        );
        let answer: Value = response.json().await.unwrap();
        let prompt = list["checkpoints"][0]["prompt"].clone();
        assert_eq!(
            answer["prompt"],
            if mode == "code" { Value::Null } else { prompt }
        );
        assert!(h.ctl().snapshot().await.unwrap().0.last_finished.is_none());
        let restored: Value = h
            .get(&format!("/sessions/{}", h.f.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        for spent in ["prompt_tokens", "completion_tokens", "cost_micros"] {
            assert_eq!(
                restored["usage"][spent], before["usage"][spent],
                "rewind is not a usage refund: {spent}"
            );
        }
        // The context is measured again: it is what the next message sends.
        assert_eq!(
            restored["usage"]["context_limit"],
            before["usage"]["context_limit"]
        );
        assert!(restored["usage"]["context_tokens"].as_u64().unwrap() > 0);
        assert_eq!(
            std::fs::read(h.f.db.project_path().join("unrelated.txt")).unwrap(),
            b"later user edit\n"
        );
        assert_eq!(
            h.f.db.project_path().join("agent.txt").exists(),
            mode == "conversation"
        );
        let has_user = restored["transcript"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["type"] == "user_message");
        assert_eq!(has_user, mode == "code");
        let replay = h
            .get(&format!("/sessions/{}/events", h.f.id))
            .header("Last-Event-ID", &old_cursor)
            .send()
            .await
            .unwrap();
        let chunk = tokio::time::timeout(STATE_WAIT, replay.bytes_stream().next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&chunk).contains("event: reset"),
            "an old cursor must resnapshot after rewind"
        );
        assert_eq!(
            h.post(&path, body.clone()).send().await.unwrap().status(),
            StatusCode::OK,
            "a duplicate cannot execute the restore again"
        );
        let mut conflict = body.clone();
        conflict["mode"] = json!(if mode == "code" { "both" } else { "code" });
        assert_eq!(
            h.post(&path, conflict).send().await.unwrap().status(),
            StatusCode::CONFLICT
        );
        let read_only = h.token(&["read"], vec![h.f.id.as_i64()], 3600).await;
        assert_eq!(
            h.client
                .post(format!("{}{path}", h.url))
                .bearer_auth(read_only)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        h.api.0.pool.release_idle(h.f.id).await.unwrap();
        let saved: Value = h
            .get(&format!("/sessions/{}", h.f.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["transcript"], restored["transcript"]);
        assert_eq!(
            h.post(&path, body).send().await.unwrap().status(),
            StatusCode::OK,
            "the receipt remains valid after unloading"
        );
        h.post(
            &format!("/sessions/{}/resume", h.f.id),
            json!({"request_id":"resume-after-rewind"}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
        let stale_after_resume: Value = h
            .post(&path, request(&list, "old-runtime-selection", mode))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stale_after_resume["error"]["code"], "checkpoint_changed");
        h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
    }
}

#[tokio::test]
async fn rewind_api_refuses_busy_stale_and_foreign_selections() {
    let h = HttpFixture::new().await;
    let list = ready(&h).await;
    let path = format!("/sessions/{}/rewind", h.f.id);
    h.f.mock.immediate.store(false, Ordering::SeqCst);
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":"later-turn","text":"Wait for cancellation"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    h.f.wait_calls(2).await;
    let busy = tokio::time::timeout(STATE_WAIT, listing(&h)).await.unwrap();
    assert_eq!(busy["ready"], false);
    assert_eq!(busy["reason"], "session_busy");
    let refused: Value = h
        .post(&path, request(&list, "busy-restore", "conversation"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(refused["error"]["code"], "session_busy");
    h.ctl().interrupt(h.f.id).await.unwrap();
    wait_http_idle(&h).await;
    let stale: Value = h
        .post(&path, request(&list, "stale-restore", "conversation"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stale["error"]["code"], "checkpoint_changed");
    let fresh = settled_listing(&h).await;
    let mut missing = request(&fresh, "foreign-restore", "conversation");
    let other = h.f.db.start_session().await;
    let foreign =
        h.f.db
            .storage
            .begin_turn_checkpoint(
                other,
                h.f.db.project_path(),
                0,
                "Foreign session prompt",
                &crate::agent::ContextMessageSnapshot {
                    messages: Vec::new(),
                    ids: Vec::new(),
                },
                None,
            )
            .await
            .unwrap();
    missing["checkpoint_id"] = json!(foreign);
    let missing: Value = h
        .post(&path, missing)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(missing["error"]["code"], "checkpoint_not_found");
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn checkpoint_listing_is_scoped_metadata_and_does_not_load_an_agent() {
    let h = HttpFixture::new().await;
    let list = ready(&h).await;
    assert_eq!(list["ready"], true);
    let encoded = list.to_string();
    assert!(!encoded.contains(h.f.db.project_path().to_string_lossy().as_ref()));
    for checkpoint in list["checkpoints"].as_array().unwrap() {
        for field in ["workspace", "conversation", "workspace_journal"] {
            assert!(checkpoint.get(field).is_none());
        }
    }
    assert!(!encoded.contains("agent change"));
    h.api.0.pool.release_idle(h.f.id).await.unwrap();
    h.f.db.storage.with_session_snapshot_tx("opaque checkpoint payload", async |tx, _| {
        sqlx::query("UPDATE turn_checkpoints SET conversation = X'00', workspace_journal = X'00' WHERE session_id = ?")
            .bind(h.f.id.as_i64()).execute(&mut **tx).await?;
        anyhow::Ok(())
    }).await.unwrap();
    let builds = h.f.factory.builds.load(Ordering::SeqCst);
    let unloaded = listing(&h).await;
    assert_eq!(unloaded["revision"], Value::Null);
    assert_eq!(unloaded["reason"], "resume_required");
    assert_eq!(unloaded["checkpoints"].as_array().unwrap().len(), 1);
    assert_eq!(h.f.factory.builds.load(Ordering::SeqCst), builds);
    let other = h.f.db.start_session().await;
    let denied = h.token(&["read"], vec![other.as_i64()], 3600).await;
    assert_eq!(
        h.client
            .get(format!("{}/sessions/{}/checkpoints", h.url, h.f.id))
            .bearer_auth(denied)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn rewind_rechecks_saved_trust_before_restoring_code() {
    let h = HttpFixture::new().await;
    let list = ready(&h).await;
    file_journal(&h, list["checkpoints"][0]["id"].as_i64().unwrap()).await;
    let project =
        h.f.db
            .storage
            .ensure_project(h.f.db.project_path())
            .await
            .unwrap();
    let independent_gate =
        crate::workspace_trust::WorkspaceTrustGate::load(h.f.db.storage.clone(), project)
            .await
            .unwrap();
    independent_gate
        .set_state(crate::workspace_trust::WorkspaceTrust::Restricted)
        .await
        .unwrap();
    assert_eq!(
        h.f.factory.runtime.trust.state(),
        crate::workspace_trust::WorkspaceTrust::Trusted,
        "the separate operator update leaves the original runtime cache unchanged"
    );
    let path = format!("/sessions/{}/rewind", h.f.id);
    let refused: Value = h
        .post(&path, request(&list, "revoked-trust", "both"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(refused["error"]["code"], "workspace_untrusted");
    let fresh = listing(&h).await;
    h.post(&path, request(&fresh, "keep-working-files", "conversation"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(h.f.db.project_path().join("agent.txt").exists());
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn rewind_conflict_preserves_both_files_and_session_and_can_use_a_new_selection() {
    let h = HttpFixture::new().await;
    let list = ready(&h).await;
    file_journal(&h, list["checkpoints"][0]["id"].as_i64().unwrap()).await;
    let file = h.f.db.project_path().join("agent.txt");
    std::fs::write(&file, b"overlapping user edit\n").unwrap();
    let path = format!("/sessions/{}/rewind", h.f.id);
    let conflict: Value = h
        .post(&path, request(&list, "overlap", "both"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conflict["error"]["code"], "rewind_conflict");
    assert_eq!(std::fs::read(&file).unwrap(), b"overlapping user edit\n");
    assert_eq!(
        listing(&h).await["ready"],
        true,
        "an expected overlap must not poison the runtime"
    );
    let fresh = listing(&h).await;
    h.post(
        &path,
        request(&fresh, "conversation-instead", "conversation"),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"overlapping user edit\n");
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn rewind_commit_failure_blocks_further_execution_after_code_was_restored() {
    let h = HttpFixture::new().await;
    let list = ready(&h).await;
    file_journal(&h, list["checkpoints"][0]["id"].as_i64().unwrap()).await;
    h.f.db.storage.with_session_snapshot_tx("inject rewind failure", async |tx, _| {
        sqlx::query("CREATE TRIGGER reject_rewind BEFORE DELETE ON transcript_blocks BEGIN SELECT RAISE(FAIL, 'intentional rewind save failure'); END")
            .execute(&mut **tx).await?;
        anyhow::Ok(())
    }).await.unwrap();
    let failed: Value = h
        .post(
            &format!("/sessions/{}/rewind", h.f.id),
            request(&list, "failed-commit", "both"),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(failed["error"]["code"], "recovery_required");
    assert!(!h.f.db.project_path().join("agent.txt").exists());
    assert_eq!(listing(&h).await["reason"], "recovery_required");
    assert!(
        h.api.0.pool.release_idle(h.f.id).await.is_err(),
        "automatic unloading must not discard the recovery block"
    );
    let calls = h.f.mock.calls.load(Ordering::SeqCst);
    let response = h
        .post(
            &format!("/sessions/{}/messages", h.f.id),
            json!({"request_id":"after-failed-rewind","text":"Must not execute"}),
        )
        .send()
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), calls);
    h.f.db
        .storage
        .with_session_snapshot_tx("remove rewind failure", async |tx, _| {
            sqlx::query("DROP TRIGGER reject_rewind")
                .execute(&mut **tx)
                .await?;
            anyhow::Ok(())
        })
        .await
        .unwrap();
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

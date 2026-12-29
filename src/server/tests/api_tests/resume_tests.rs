use super::*;

/// The exact message the browser sends for a stopped run.
fn resume_message() -> String {
    include_str!("../../ui/assets/chat.js")
        .lines()
        .find_map(|line| line.strip_prefix("export const RETRY_MESSAGE = '"))
        .and_then(|line| line.strip_suffix("';"))
        .unwrap()
        .replace("failed run", "interrupted run")
}

/// Status and guard gaps of the latest completion report.
async fn latest_completion(h: &HttpFixture) -> (Value, Value) {
    let session: Value = h
        .get(&format!("/sessions/{}/export?format=json", h.f.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let report = session["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|item| item["type"] == "completion_report")
        .unwrap()["data"]
        .clone();
    (
        report["status"].clone(),
        report["completion_guard"]["attempts"][0]["gaps"].clone(),
    )
}

#[tokio::test]
async fn resumed_run_is_held_to_the_request_it_continues() {
    for restarted in [false, true] {
        for (request, status) in [
            ("Explain the feature", "completed"),
            ("Fix the feature", "failed"),
        ] {
            let h = HttpFixture::new().await;
            h.resume().await;
            let run = h.ctl().message(h.f.id, "first", request).await.unwrap();
            h.f.wait_calls(1).await;
            h.post(
                &format!("/sessions/{}/interrupt", h.f.id),
                json!({"request_id":"stop","run_id":run.run_id}),
            )
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
            wait_http_idle(&h).await;
            assert_eq!(latest_completion(&h).await.0, "interrupted");
            let after = if restarted {
                h.api.0.pool.release_idle(h.f.id).await.unwrap();
                h.post(
                    &format!("/sessions/{}/resume", h.f.id),
                    json!({"request_id":"reload"}),
                )
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
                Value::Null
            } else {
                json!(run.run_id)
            };

            h.f.mock.immediate.store(true, Ordering::SeqCst);
            let resumed = h
                .post(
                    &format!("/sessions/{}/messages", h.f.id),
                    json!({"request_id":"resume","text":resume_message(),"retry":{"after_run_id":after}}),
                )
                .send()
                .await
                .unwrap();
            let accepted = resumed.status();
            let body = resumed.text().await.unwrap();
            assert_eq!(
                accepted,
                StatusCode::ACCEPTED,
                "restarted: {restarted}: {body}"
            );
            wait_http_idle(&h).await;

            let (actual, gaps) = latest_completion(&h).await;
            assert_eq!(actual, status, "{request}, restarted: {restarted}: {gaps}");
            h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
        }
    }
}

const UNSAVED_REASON: &str = "Could not save the task result.";

async fn page(h: &HttpFixture, suffix: &str) -> Value {
    h.get(&format!("/sessions/{}{suffix}", h.f.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn listed_session(h: &HttpFixture) -> Value {
    let list: Value = h
        .get("/sessions")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let row = &list["sessions"][0];
    assert_eq!(row["id"], h.f.id.as_i64());
    row.clone()
}

#[tokio::test]
async fn unsaved_result_notice_is_view_only_on_restore_and_after_a_later_run() {
    use crate::protocol::TranscriptItem;
    use crate::storage::{TaskOutcome, TaskTerminalReason, TaskTerminalReasonCode};

    let h = HttpFixture::new().await;
    let storage = &h.f.db.storage;
    let id = h.f.id;
    let previous = [
        TranscriptItem::UserMessage {
            text: "Earlier question".into(),
        },
        TranscriptItem::AssistantMessage {
            text: "Earlier answer".into(),
        },
    ];
    storage
        .replace_transcript_snapshot(id, &previous)
        .await
        .unwrap();
    let task = storage
        .start_task_run(id, None, "private-unsaved-prompt")
        .await
        .unwrap();
    let reason = TaskTerminalReason::new(TaskTerminalReasonCode::ExecutionFailure, UNSAVED_REASON);
    storage
        .finish_task_run(task.id, TaskOutcome::Failed, Some(&reason))
        .await
        .unwrap();
    let original = serde_json::to_value(&previous).unwrap();
    let mut notice = Value::Null;
    for state in ["unloaded", "idle"] {
        if state == "idle" {
            h.resume().await;
        }
        let view = page(&h, "").await;
        assert_eq!(view["state"], state);
        assert!(view["failure"].is_null());
        assert_eq!(view["total"], 3);
        assert_eq!(view["unsaved_result"], true);
        assert_eq!(view["transcript"].as_array().unwrap().len(), 3);
        assert_eq!(view["transcript"][0], original[0]);
        assert_eq!(view["transcript"][1], original[1]);
        let last = &view["transcript"][2];
        assert_eq!(last["type"], "command_output");
        assert_eq!(last["data"]["kind"], "status");
        assert!(
            last["data"]["text"]
                .as_str()
                .unwrap()
                .contains("failed before")
        );
        assert!(!view.to_string().contains("private-unsaved-prompt"));
        let listed = listed_session(&h).await;
        assert_eq!(listed["unsaved_result"], true);
        assert!(!listed.to_string().contains("private-unsaved-prompt"));
        assert!(!view.to_string().contains(UNSAVED_REASON));
        if state == "unloaded" {
            notice = last.clone();
        } else {
            assert_eq!(last, &notice);
        }
        let tail = page(&h, "?tail=true&limit=1").await;
        assert_eq!(tail["offset"], 2);
        assert_eq!(tail["total"], 3);
        assert_eq!(tail["unsaved_result"], true);
        assert_eq!(tail["transcript"], json!([notice]));
        let first = page(&h, "?offset=0&limit=2").await;
        assert_eq!(first["total"], 3);
        assert_ne!(first["unsaved_result"], true);
        assert_eq!(first["transcript"], original);
        let beyond = page(&h, "?offset=3&limit=1").await;
        assert_eq!(beyond["transcript"], json!([]));
        assert_eq!(
            page(&h, "/export?format=json").await["transcript"],
            original
        );
    }
    let (stream, _, _) = h.ctl().subscribe_stream().await.unwrap();
    let stream = crate::server::contract::snapshot(&stream, 0, 100);
    assert_eq!(stream["transcript"], page(&h, "").await["transcript"]);
    assert_eq!(stream["unsaved_result"], true);
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);

    h.f.mock.immediate.store(true, Ordering::SeqCst);
    let response = h
        .post(
            &format!("/sessions/{id}/messages"),
            json!({
                "request_id":"next", "text":"Explain the project"
            }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    wait_http_idle(&h).await;
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    let text = notice["data"]["text"].as_str().unwrap();
    let requests = h.f.mock.requests.lock().unwrap().join("");
    assert!(!requests.contains(text));
    assert!(!requests.contains("private-unsaved-prompt"));
    assert!(!page(&h, "").await.to_string().contains(text));
    h.api.0.pool.release_idle(id).await.unwrap();
    let saved = storage.load_session_snapshot(id).await.unwrap().unwrap();
    assert_eq!(
        saved.summary.latest_task.unwrap().outcome,
        Some(TaskOutcome::Succeeded)
    );
    assert!(
        !serde_json::to_string(&saved.transcript)
            .unwrap()
            .contains(text)
    );
    let after = page(&h, "").await;
    assert_eq!(listed_session(&h).await["unsaved_result"], false);
    assert_eq!(after["state"], "unloaded");
    assert_ne!(after["unsaved_result"], true);
    assert!(!after.to_string().contains(text));
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn unsaved_result_notice_ignores_other_outcomes_and_private_errors() {
    use crate::storage::{TaskOutcome, TaskTerminalReason, TaskTerminalReasonCode};
    let h = HttpFixture::new().await;
    let storage = &h.f.db.storage;
    let id = h.f.id;
    for (outcome, code, detail) in [
        (
            TaskOutcome::Failed,
            TaskTerminalReasonCode::ExecutionFailure,
            UNSAVED_REASON,
        ),
        (
            TaskOutcome::Failed,
            TaskTerminalReasonCode::ExecutionFailure,
            "private-unrelated-failure",
        ),
        (
            TaskOutcome::Failed,
            TaskTerminalReasonCode::ProviderFailure,
            UNSAVED_REASON,
        ),
        (
            TaskOutcome::Cancelled,
            TaskTerminalReasonCode::UserCancelled,
            UNSAVED_REASON,
        ),
        (
            TaskOutcome::Superseded,
            TaskTerminalReasonCode::GoalSuperseded,
            UNSAVED_REASON,
        ),
        (
            TaskOutcome::Succeeded,
            TaskTerminalReasonCode::ExecutionFailure,
            "",
        ),
    ] {
        let task = storage
            .start_task_run(id, None, "Private task")
            .await
            .unwrap();
        // An active attempt supersedes the older warning immediately.
        assert_eq!(page(&h, "").await["total"], 0);
        assert_eq!(listed_session(&h).await["unsaved_result"], false);
        let reason = outcome
            .requires_reason()
            .then(|| TaskTerminalReason::new(code, detail));
        storage
            .finish_task_run(task.id, outcome, reason.as_ref())
            .await
            .unwrap();
        let view = page(&h, "").await;
        let count = usize::from(
            outcome == TaskOutcome::Failed
                && code == TaskTerminalReasonCode::ExecutionFailure
                && detail == UNSAVED_REASON,
        );
        assert_eq!(view["total"], count);
        assert!(!view.to_string().contains("private-unrelated-failure"));
        let listed = listed_session(&h).await;
        assert_eq!(listed["unsaved_result"], count == 1);
        assert!(!listed.to_string().contains("private-unrelated-failure"));
        assert!(!listed.to_string().contains(UNSAVED_REASON));
    }
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn unsaved_result_notice_blocks_recovery_of_an_older_interrupted_turn() {
    use crate::storage::{TaskOutcome, TaskTerminalReason, TaskTerminalReasonCode};

    let h = HttpFixture::new().await;
    let id = h.f.id;
    h.resume().await;
    let run = h
        .ctl()
        .message(id, "first", "Explain the feature")
        .await
        .unwrap();
    h.f.wait_calls(1).await;
    h.post(
        &format!("/sessions/{id}/interrupt"),
        json!({"request_id":"stop","run_id":run.run_id}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_http_idle(&h).await;
    assert_eq!(latest_completion(&h).await.0, "interrupted");
    h.api.0.pool.release_idle(id).await.unwrap();

    let storage = &h.f.db.storage;
    let task = storage
        .start_task_run(id, None, "Later task")
        .await
        .unwrap();
    let reason = TaskTerminalReason::new(TaskTerminalReasonCode::ExecutionFailure, UNSAVED_REASON);
    storage
        .finish_task_run(task.id, TaskOutcome::Failed, Some(&reason))
        .await
        .unwrap();
    h.post(
        &format!("/sessions/{id}/resume"),
        json!({"request_id":"reload"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let listed = listed_session(&h).await;
    assert_eq!(listed["unsaved_result"], true);
    assert_eq!(listed["completion_status"], "interrupted");
    let response = h
        .post(
            &format!("/sessions/{id}/messages"),
            json!({"request_id":"stale","text":resume_message(),"retry":{"after_run_id":null}}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

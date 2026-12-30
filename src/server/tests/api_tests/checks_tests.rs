//! Running the project's checks over HTTP: trust, refusals and one safe retry.
use super::*;
use crate::workspace_trust::WorkspaceTrust;

async fn answer(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let response = request.send().await.unwrap();
    (response.status(), response.json().await.unwrap())
}

fn configure(h: &HttpFixture, verification: &str) {
    let folder = h.f.db.project_path().join(".bonsai");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("config.toml"),
        format!("[verification]\n{verification}\n"),
    )
    .unwrap();
}

async fn trusted() -> HttpFixture {
    let h = HttpFixture::new().await;
    h.f.factory
        .runtime
        .trust
        .set_state(WorkspaceTrust::Trusted)
        .await
        .unwrap();
    h
}

#[tokio::test]
async fn checks_need_trust_and_a_command() {
    let h = HttpFixture::new().await;
    let path = format!("/sessions/{}/checks", h.f.id);
    let (status, body) = answer(h.post(&path, json!({"request_id":"checks"}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "workspace_untrusted");
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();

    let h = trusted().await;
    h.resume().await;
    let path = format!("/sessions/{}/checks", h.f.id);
    let (status, body) = answer(h.post(&path, json!({"request_id":"checks"}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "checks_unavailable");
    let (status, _) = answer(h.post(&path, json!({"request_id":"lint","kind":"lint"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn checks_run_once_without_the_model_and_report_the_failure() {
    let h = trusted().await;
    configure(&h, "test = [\"true\", \"false\"]");
    h.f.factory
        .runtime
        .autonomy
        .set_level(crate::tool::ApprovalLevel::Yolo);
    h.resume().await;
    let path = format!("/sessions/{}/checks", h.f.id);

    // Only a build was asked for, and there is none.
    let (_, body) = answer(h.post(&path, json!({"request_id":"build","kind":"build"}))).await;
    assert_eq!(body["error"]["code"], "checks_unavailable");

    let (status, receipt) = answer(h.post(&path, json!({"request_id":"checks"}))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{receipt}");
    wait_http_idle(&h).await;
    let (_, replay) = answer(h.post(&path, json!({"request_id":"checks"}))).await;
    assert_eq!(replay["run_id"], receipt["run_id"]);
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0, "no model call");

    let (_, snapshot) = answer(h.get(&format!("/sessions/{}", h.f.id))).await;
    let items = snapshot["transcript"].as_array().unwrap();
    let of = |kind: &str| {
        items
            .iter()
            .filter(|item| item["type"] == kind)
            .collect::<Vec<_>>()
    };
    // A check request is an action. Show it once and leave the actual
    // commands in the verification report, without Markdown in the bubble.
    assert_eq!(of("user_message").len(), 1);
    assert_eq!(of("user_message")[0]["data"]["text"], "Run the tests");
    let reports = of("completion_report");
    assert_eq!(reports.len(), 1);
    let report = &reports[0]["data"];
    assert_eq!(report["status"], "failed", "{report}");
    assert_eq!(report["verification"]["status"], "failed", "{report}");
    assert_eq!(report["verification"]["checks"][0]["command"], "true");
    assert_eq!(report["verification"]["checks"][1]["command"], "false");
    assert_eq!(report["verification"]["checks"][0]["status"], "passed");
    assert_eq!(report["verification"]["checks"][1]["status"], "failed");
    assert!(of("error").is_empty(), "the run itself did not fail");
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn checks_wait_for_an_idle_coding_agent() {
    let h = trusted().await;
    configure(&h, "test = [\"true\"]");
    h.resume().await;
    let path = format!("/sessions/{}/checks", h.f.id);
    h.ctl()
        .message(h.f.id, "work", "Wait for the provider")
        .await
        .unwrap();
    h.f.wait_calls(1).await;
    let (status, body) = answer(h.post(&path, json!({"request_id":"busy"}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "session_busy");
    h.ctl().interrupt_run(h.f.id, None).await.unwrap();
    wait_http_idle(&h).await;

    h.post(
        &format!("/sessions/{}/mode", h.f.id),
        json!({"request_id":"plan","mode":"planning"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let (_, body) = answer(h.post(&path, json!({"request_id":"plan-checks"}))).await;
    assert_eq!(body["error"]["code"], "checks_need_coding_agent");
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn checks_build_action_keeps_the_command_out_of_the_chat_label() {
    let h = trusted().await;
    configure(&h, "build = [\"true\"]");
    h.f.factory
        .runtime
        .autonomy
        .set_level(crate::tool::ApprovalLevel::Yolo);
    h.resume().await;
    let path = format!("/sessions/{}/checks", h.f.id);
    let (status, _) = answer(h.post(&path, json!({"request_id":"build"}))).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    wait_http_idle(&h).await;
    let (_, snapshot) = answer(h.get(&format!("/sessions/{}", h.f.id))).await;
    let messages: Vec<_> = snapshot["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "user_message")
        .map(|item| &item["data"]["text"])
        .collect();
    assert_eq!(messages, ["Run the build"]);
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

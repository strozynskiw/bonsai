use super::*;
use crate::server::{
    artifacts::Artifacts,
    auth,
    config::Config,
    http::{Api, ApiState},
    pool::AgentPool,
};
use reqwest::StatusCode;
use serde_json::{Value, json};

struct HttpFixture {
    f: Fixture,
    api: Api,
    server: tokio::task::JoinHandle<()>,
    url: String,
    token: String,
    client: reqwest::Client,
}

#[tokio::test]
async fn goal_mutations_are_scoped_idempotent_and_do_not_start_work() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let path = format!("/sessions/{}/goal", h.f.id);
    let input = json!({"request_id":"goal-set", "action":"set", "objective":"Deliver the feature"});
    let read_only = h.token(&["read"], vec![h.f.id.as_i64()], 3600).await;
    assert_eq!(
        h.client
            .post(format!("{}{path}", h.url))
            .bearer_auth(read_only)
            .json(&input)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.post(&path, input.clone()).send().await.unwrap().status(),
        StatusCode::OK
    );
    let first: Value = h.get(&path).send().await.unwrap().json().await.unwrap();
    assert_eq!(
        h.post(
            &path,
            json!({"request_id":"fake-complete", "action":"complete"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        h.post(
            &path,
            json!({"request_id":"fake-usage", "action":"pause", "cost_micros":0})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );
    let unchanged: Value = h.get(&path).send().await.unwrap().json().await.unwrap();
    assert_eq!(unchanged["goal"], first["goal"]);
    assert_eq!(
        h.post(&path, input).send().await.unwrap().status(),
        StatusCode::OK
    );
    let repeated: Value = h.get(&path).send().await.unwrap().json().await.unwrap();
    assert_eq!(first["goal"]["id"], repeated["goal"]["id"]);
    assert_eq!(
        h.post(
            &path,
            json!({"request_id":"goal-set", "action":"set", "objective":"Different"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.post(&path, json!({"request_id":"pause", "action":"pause"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.get(&path)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["goal"]["state"],
        "paused"
    );
    assert_eq!(
        h.post(
            &path,
            json!({"request_id":"resume-goal", "action":"resume"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.get(&path)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["goal"]["state"],
        "active"
    );
    assert_eq!(
        h.post(&path, json!({"request_id":"clear", "action":"clear"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(
        h.get(&path)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["goal"]
            .is_null()
    );
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn pausing_a_goal_over_http_cancels_the_active_run() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let goal_path = format!("/sessions/{}/goal", h.f.id);
    assert_eq!(
        h.post(
            &goal_path,
            json!({"request_id":"set-live", "action":"set", "objective":"Explain the feature"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.post(
            &format!("/sessions/{}/messages", h.f.id),
            json!({"request_id":"run-live", "text":"Explain it"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::ACCEPTED
    );
    h.f.wait_calls(1).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let live: Value = h
        .get(&goal_path)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(live["elapsed_ms"].as_u64().unwrap() >= 40);
    assert_eq!(
        h.post(
            &goal_path,
            json!({"request_id":"pause-live", "action":"pause"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            let snapshot = h.ctl().snapshot().await.unwrap().0;
            if snapshot.state == "idle" {
                break;
            }
            assert_ne!(snapshot.state, "failed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let goal: Value = h
        .get(&goal_path)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(goal["goal"]["state"], "paused");
    let paused_ms = goal["elapsed_ms"].as_u64().unwrap();
    assert!(paused_ms >= 40);
    tokio::time::sleep(Duration::from_millis(80)).await;
    let still_paused: Value = h
        .get(&goal_path)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(still_paused["elapsed_ms"].as_u64().unwrap(), paused_ms);
    assert_eq!(
        h.post(
            &goal_path,
            json!({"request_id":"resume-live", "action":"resume"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.post(
            &format!("/sessions/{}/messages", h.f.id),
            json!({"request_id":"run-again", "text":"Continue"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::ACCEPTED
    );
    h.f.wait_calls(2).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let resumed: Value = h
        .get(&goal_path)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(resumed["elapsed_ms"].as_u64().unwrap() > paused_ms + 40);
    let snapshot: Value = h
        .get(&format!("/sessions/{}", h.f.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(snapshot["goal_elapsed_ms"].as_u64().unwrap() >= paused_ms);
    assert_eq!(
        h.post(
            &goal_path,
            json!({"request_id":"pause-again", "action":"pause"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            let snapshot = h.ctl().snapshot().await.unwrap().0;
            if snapshot.state == "idle" {
                break;
            }
            assert_ne!(snapshot.state, "failed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 2);
    let final_goal: Value = h
        .get(&goal_path)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let final_ms = final_goal["elapsed_ms"].as_u64().unwrap();
    h.api.0.pool.release_idle(h.f.id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let unloaded: Value = h
        .get(&goal_path)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unloaded["elapsed_ms"].as_u64().unwrap(), final_ms);
    assert_eq!(
        h.post(
            &format!("/sessions/{}/resume", h.f.id),
            json!({"request_id":"restore-timer"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    let restored: Value = h
        .get(&goal_path)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored["elapsed_ms"].as_u64().unwrap(), final_ms);
    assert_eq!(restored["goal"]["state"], "paused");
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn goal_read_is_scoped_and_survives_session_resume() {
    let h = HttpFixture::new().await;
    let path = format!("/sessions/{}/goal", h.f.id);
    let empty: Value = h.get(&path).send().await.unwrap().json().await.unwrap();
    assert!(empty["goal"].is_null());
    let service = crate::goal::GoalService::default();
    service.bind(h.f.db.storage.clone(), h.f.id).await.unwrap();
    let goal = service.set("Deliver the feature").await.unwrap();
    let before: Value = h.get(&path).send().await.unwrap().json().await.unwrap();
    assert_eq!(before["goal"]["id"], goal.id);
    assert_eq!(before["goal"]["state"], "active");
    let unloaded: Value = h
        .get(&format!("/sessions/{}", h.f.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unloaded["goal"]["id"], goal.id);
    let denied = h.token(&["control"], vec![h.f.id.as_i64()], 3600).await;
    assert_eq!(
        h.client
            .get(format!("{}{path}", h.url))
            .bearer_auth(denied)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let other =
        h.f.db
            .start_session_with("opencode", &h.f.selection.model)
            .await;
    let wrong_session = h.token(&["read"], vec![other.as_i64()], 3600).await;
    assert_eq!(
        h.client
            .get(format!("{}{path}", h.url))
            .bearer_auth(wrong_session)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    h.resume().await;
    let after: Value = h.get(&path).send().await.unwrap().json().await.unwrap();
    assert_eq!(after["goal"]["id"], goal.id);
    assert_eq!(after["goal"]["state"], "paused");
    let loaded: Value = h
        .get(&format!("/sessions/{}", h.f.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(loaded["goal"]["state"], "paused");
    let mut events = h
        .get(&format!("/sessions/{}/events", h.f.id))
        .send()
        .await
        .unwrap();
    let initial = String::from_utf8(events.chunk().await.unwrap().unwrap().to_vec()).unwrap();
    assert!(
        initial.contains("event: snapshot")
            && initial.contains("Deliver the feature")
            && initial.contains("paused"),
        "{initial}"
    );
    let live_goal = h.f.factory.handles.lock().await.goal.clone().unwrap();
    live_goal.clear().await.unwrap();
    let change = tokio::time::timeout(STATE_WAIT, async {
        loop {
            let chunk = String::from_utf8(events.chunk().await.unwrap().unwrap().to_vec()).unwrap();
            if chunk.contains("\"kind\":\"goal\"") {
                break chunk;
            }
        }
    })
    .await
    .unwrap();
    assert!(change.contains("\"goal\":null"), "{change}");
    drop(events);
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}
#[tokio::test]
async fn model_switch_offers_only_authorized_models_and_reloads_the_session() {
    let h = HttpFixture::new().await;
    let models: Value = h.get("/models").send().await.unwrap().json().await.unwrap();
    assert_eq!(models["default"]["model"], json!(h.f.selection.model));
    assert_eq!(
        models["groups"][0]["models"],
        json!([h.f.selection.model, "other-model"])
    );
    h.resume().await;
    let path = format!("/sessions/{}/model", h.f.id);
    let provider = h.f.selection.provider_id.clone();

    // Only offered models; nothing else reaches the selection.
    let unknown = h
        .post(
            &path,
            json!({"request_id":"m-1","provider_id":provider,"model":"nope"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);

    // A session-scoped reader cannot switch.
    let reader = h.token(&["read"], vec![h.f.id.as_i64()], 3600).await;
    let denied = h
        .client
        .post(format!("{}{path}", h.url))
        .bearer_auth(reader)
        .json(&json!({"request_id":"m-2","provider_id":provider,"model":"other-model"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let body = json!({"request_id":"m-3","provider_id":provider,"model":"other-model"});
    let switched = h.post(&path, body.clone()).send().await.unwrap();
    assert_eq!(switched.status(), StatusCode::OK);
    let saved =
        h.f.db
            .storage
            .load_runtime_session_snapshot(h.f.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(saved.summary.model, "other-model");
    // Still loaded, now on the new model; a retry is the same answer.
    let (control, _) = h.ctl().snapshot().await.unwrap();
    assert_eq!(control.session_id, h.f.id);
    let again: Value = h
        .post(&path, body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["model"], json!("other-model"));
    let listed: Value = h
        .get("/sessions")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let row = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == json!(h.f.id.as_i64()))
        .unwrap()
        .clone();
    assert_eq!(row["model"], json!("other-model"));
    assert_eq!(row["provider_id"], json!(provider));

    // A new session may start on an offered model, never a half-named one.
    let created: Value = h
        .post(
            "/sessions",
            json!({"request_id":"c-1","provider_id":provider,"model":"other-model"}),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_id = crate::storage::SessionId::from_raw(created["session_id"].as_i64().unwrap());
    let fresh =
        h.f.db
            .storage
            .load_runtime_session_snapshot(new_id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(fresh.summary.model, "other-model");
    let half = h
        .post(
            "/sessions",
            json!({"request_id":"c-2","model":"other-model"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(half.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn autonomy_is_capped_at_the_operator_level_and_needs_a_workspace_control_token() {
    use crate::tool::ApprovalLevel;
    let h = HttpFixture::new().await;
    h.f.db
        .storage
        .set_approval_level(ApprovalLevel::AutoAccept)
        .await
        .unwrap();
    let read: Value = h
        .get("/autonomy")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(read["level"], json!("ask"));
    assert_eq!(read["ceiling"], json!("auto-accept"));
    let offered: Vec<_> = read["levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(offered, ["ask", "conservative", "balanced", "auto-accept"]);

    // Above the operator's saved level: refused, level unchanged.
    let above = h
        .post("/autonomy", json!({"request_id":"a-1","level":"yolo"}))
        .send()
        .await
        .unwrap();
    assert_eq!(above.status(), StatusCode::FORBIDDEN);
    assert_eq!(h.api.0.autonomy.level(), ApprovalLevel::Ask);

    // A session-scoped token cannot change a server-wide setting.
    let narrow = h.token(&["read", "control"], vec![1], 3600).await;
    let scoped = h
        .client
        .post(format!("{}/autonomy", h.url))
        .bearer_auth(narrow)
        .json(&json!({"request_id":"a-2","level":"balanced"}))
        .send()
        .await
        .unwrap();
    assert_eq!(scoped.status(), StatusCode::FORBIDDEN);
    assert_eq!(h.api.0.autonomy.level(), ApprovalLevel::Ask);

    let unknown = h
        .post("/autonomy", json!({"request_id":"a-3","level":"auto"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);

    let set = h
        .post(
            "/autonomy",
            json!({"request_id":"a-4","level":"auto-accept"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(set.status(), StatusCode::OK);
    assert_eq!(h.api.0.autonomy.level(), ApprovalLevel::AutoAccept);

    // Once the operator lowers the saved level, nothing above it is offered.
    h.f.db
        .storage
        .set_approval_level(ApprovalLevel::Ask)
        .await
        .unwrap();
    let read: Value = h
        .get("/autonomy")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(read["levels"].as_array().unwrap().len(), 1);
    assert_eq!(read["level"], json!("ask"));
    assert_eq!(h.api.0.autonomy.level(), ApprovalLevel::Ask);
}

#[tokio::test]
async fn listing_reports_the_agent_limit_and_worktree_landing_is_checked() {
    let h = HttpFixture::with_config(Config {
        agents: 2,
        ..Config::default()
    })
    .await;
    h.resume().await;
    let listed: Value = h
        .get("/sessions")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["agents"], json!({"limit": 2, "loaded": 1}));
    let row = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == json!(h.f.id.as_i64()))
        .unwrap()
        .clone();
    assert_eq!(row["worktree"], Value::Null);
    let path = format!("/sessions/{}/worktree", h.f.id);
    let invalid = h
        .post(&path, json!({"request_id":"w-1","action":"push"}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    // A session-scoped reader cannot land anything.
    let reader = h.token(&["read"], vec![h.f.id.as_i64()], 3600).await;
    let denied = h
        .client
        .post(format!("{}{path}", h.url))
        .bearer_auth(reader)
        .json(&json!({"request_id":"w-2","action":"discard"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let none = h
        .post(&path, json!({"request_id":"w-3","action":"merge"}))
        .send()
        .await
        .unwrap();
    assert_eq!(none.status(), StatusCode::CONFLICT);
    let body: Value = none.json().await.unwrap();
    assert_eq!(body["error"]["code"], json!("no_worktree"));
    // Resume takes only the worktree isolation; interrupt takes none.
    let resume = format!("/sessions/{}/resume", h.f.id);
    let odd = h
        .post(&resume, json!({"request_id":"r-1","isolation":"container"}))
        .send()
        .await
        .unwrap();
    assert_eq!(odd.status(), StatusCode::BAD_REQUEST);
    let interrupt = format!("/sessions/{}/interrupt", h.f.id);
    let odd = h
        .post(
            &interrupt,
            json!({"request_id":"r-2","isolation":"worktree"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(odd.status(), StatusCode::BAD_REQUEST);
    // The preview is a read: a session reader may ask, and a session in the
    // checkout has nothing to preview.
    let preview = h
        .client
        .get(format!("{}{path}", h.url))
        .bearer_auth(h.token(&["read"], vec![h.f.id.as_i64()], 3600).await)
        .send()
        .await
        .unwrap();
    assert_eq!(preview.status(), StatusCode::NOT_FOUND);
    let body: Value = preview.json().await.unwrap();
    assert_eq!(body["error"]["code"], json!("no_worktree"));
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn export_downloads_the_transcript_for_a_reader() {
    let h = HttpFixture::new().await;
    let path = format!("/sessions/{}/export", h.f.id);
    let reader = h.token(&["read"], vec![h.f.id.as_i64()], 3600).await;
    let get = |query: &str| {
        h.client
            .get(format!("{}{path}{query}", h.url))
            .bearer_auth(&reader)
            .send()
    };
    // Unloaded: the stored transcript, as Markdown by default.
    let stored = get("").await.unwrap();
    assert_eq!(stored.status(), StatusCode::OK);
    assert_eq!(
        stored.headers()["content-type"],
        "text/markdown; charset=utf-8"
    );
    assert_eq!(
        stored.headers()["content-disposition"],
        format!("attachment; filename=\"bonsai-session-{}.md\"", h.f.id).as_str()
    );
    assert!(stored.text().await.unwrap().contains("- Session: "));
    let odd = get("?format=pdf").await.unwrap();
    assert_eq!(odd.status(), StatusCode::BAD_REQUEST);
    let body: Value = odd.json().await.unwrap();
    assert_eq!(body["error"]["code"], json!("invalid_format"));
    // Loaded and running: the live transcript.
    h.resume().await;
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":"run","text":"Export me"}),
    )
    .send()
    .await
    .unwrap();
    let markdown = get("?format=markdown").await.unwrap().text().await.unwrap();
    assert!(markdown.contains("\n## You\n\nExport me\n"), "{markdown}");
    let exported: Value = get("?format=json").await.unwrap().json().await.unwrap();
    assert_eq!(exported["session_id"], json!(h.f.id.as_i64()));
    assert_eq!(
        exported["transcript"][0],
        json!({"type":"user_message","data":{"text":"Export me"}})
    );
    // A token without the read scope gets nothing.
    let other = h.token(&["respond"], vec![h.f.id.as_i64()], 3600).await;
    let denied = h
        .client
        .get(format!("{}{path}", h.url))
        .bearer_auth(other)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    h.api.0.pool.shutdown(Duration::from_secs(5)).await.unwrap();
}

#[tokio::test]
async fn plan_mode_switches_and_start_hands_the_plan_to_the_coding_agent() {
    let h = HttpFixture::new().await;
    let mode = format!("/sessions/{}/mode", h.f.id);
    let start = format!("/sessions/{}/start", h.f.id);
    // Not loaded: nothing to switch.
    let unloaded = h
        .post(&mode, json!({"request_id":"m-0","mode":"planning"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unloaded.status(), StatusCode::CONFLICT);
    h.resume().await;
    let session = |h: &HttpFixture| h.get(&format!("/sessions/{}", h.f.id)).send();
    let snapshot: Value = session(&h).await.unwrap().json().await.unwrap();
    assert_eq!(snapshot["mode"], json!("coding"));
    let odd = h
        .post(&mode, json!({"request_id":"m-1","mode":"review"}))
        .send()
        .await
        .unwrap();
    assert_eq!(odd.status(), StatusCode::BAD_REQUEST);
    // A reader cannot switch.
    let reader = h.token(&["read"], vec![h.f.id.as_i64()], 3600).await;
    let denied = h
        .client
        .post(format!("{}{mode}", h.url))
        .bearer_auth(reader)
        .json(&json!({"request_id":"m-2","mode":"planning"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let planning: Value = h
        .post(&mode, json!({"request_id":"m-3","mode":"planning"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(planning["mode"], json!("planning"));
    let snapshot: Value = session(&h).await.unwrap().json().await.unwrap();
    assert_eq!(snapshot["mode"], json!("planning"));
    assert_eq!(
        h.ctl().agent_mode_for_test().await,
        Some(crate::agent::AgentMode::Planning)
    );
    // The mode is kept with the session: a reload brings the planner back.
    h.api.0.pool.release_idle(h.f.id).await.unwrap();
    let reload = |request: &'static str| {
        h.post(
            &format!("/sessions/{}/resume", h.f.id),
            json!({ "request_id": request }),
        )
        .send()
    };
    assert_eq!(reload("resume-2").await.unwrap().status(), StatusCode::OK);
    let snapshot: Value = session(&h).await.unwrap().json().await.unwrap();
    assert_eq!(snapshot["mode"], json!("planning"));
    assert_eq!(
        h.ctl().agent_mode_for_test().await,
        Some(crate::agent::AgentMode::Planning)
    );
    // Nothing to start yet.
    let empty = h
        .post(&start, json!({"request_id":"s-1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::CONFLICT);
    let body: Value = empty.json().await.unwrap();
    assert_eq!(body["error"]["code"], json!("no_plan"));
    h.ctl()
        .replace_plan_for_test(crate::plan::PlanDoc {
            title: "Parser fix".into(),
            tasks: vec![crate::plan::PlanTask {
                text: "Handle empty input".into(),
                done: false,
            }],
            revision: 1,
            ..Default::default()
        })
        .await;
    let phase = h
        .post(&start, json!({"request_id":"s-2","phase":3}))
        .send()
        .await
        .unwrap();
    assert_eq!(phase.status(), StatusCode::BAD_REQUEST);
    let started = h
        .post(&start, json!({"request_id":"s-3"}))
        .send()
        .await
        .unwrap();
    assert_eq!(started.status(), StatusCode::ACCEPTED);
    let started: Value = started.json().await.unwrap();
    assert_eq!(started["mode"], json!("coding"));
    let snapshot: Value = session(&h).await.unwrap().json().await.unwrap();
    assert_eq!(snapshot["mode"], json!("coding"));
    assert_eq!(snapshot["plan"]["title"], json!("Parser fix"));
    let users: Vec<_> = snapshot["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == json!("user_message"))
        .map(|e| e["data"]["text"].clone())
        .collect();
    assert_eq!(users, [json!("Implement plan: Parser fix")]);
    // A retry with the same request id is the same run.
    let again: Value = h
        .post(&start, json!({"request_id":"s-3"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["run_id"], started["run_id"]);
    assert_eq!(
        h.f.db
            .storage
            .session_agent_mode(h.f.id)
            .await
            .unwrap()
            .as_deref(),
        Some("coding")
    );
    h.api.0.pool.shutdown(Duration::from_secs(5)).await.unwrap();
}

#[tokio::test]
async fn plan_task_toggles_are_positional_revision_checked_and_saved() {
    let h = HttpFixture::new().await;
    let path = format!("/sessions/{}/plan/tasks", h.f.id);
    h.resume().await;
    let task = |text: &str| crate::plan::PlanTask {
        text: text.into(),
        done: false,
    };
    h.ctl()
        .replace_plan_for_test(crate::plan::PlanDoc {
            title: "Parser fix".into(),
            phases: vec![crate::plan::PlanPhase {
                name: "One".into(),
                tasks: vec![task("same"), task("same")],
            }],
            revision: 1,
            ..Default::default()
        })
        .await;
    let toggle = |request: &str, revision: u64, index: usize, done: bool| {
        h.post(
            &path,
            json!({"request_id":request,"revision":revision,"phase":0,"index":index,"done":done}),
        )
        .send()
    };
    // A reader cannot change the plan.
    let reader = h.token(&["read"], vec![h.f.id.as_i64()], 3600).await;
    let denied = h
        .client
        .post(format!("{}{path}", h.url))
        .bearer_auth(reader)
        .json(&json!({"request_id":"t-0","revision":1,"phase":0,"index":1,"done":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    // The second of two identical tasks: position, not text, names it.
    let done: Value = toggle("t-1", 1, 1, true)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(done["revision"], json!(2));
    let snapshot: Value = h
        .get(&format!("/sessions/{}", h.f.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tasks = &snapshot["plan"]["phases"][0]["tasks"];
    assert_eq!(
        (tasks[0]["done"].clone(), tasks[1]["done"].clone()),
        (json!(false), json!(true))
    );
    // Read against an older plan: refused.
    let stale = toggle("t-2", 1, 0, true).await.unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let body: Value = stale.json().await.unwrap();
    assert_eq!(body["error"]["code"], json!("plan_changed"));
    let missing = toggle("t-3", 2, 5, true).await.unwrap();
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
    // Already done: nothing changes, the revision stays.
    let same: Value = toggle("t-4", 2, 1, true)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(same["revision"], json!(2));
    // Saved at once on an idle session, not only when it unloads.
    let saved =
        h.f.db
            .storage
            .load_runtime_session_snapshot(h.f.id)
            .await
            .unwrap()
            .unwrap();
    assert!(saved.plan.phases[0].tasks[1].done);
    assert!(!saved.plan.phases[0].tasks[0].done);
    h.api.0.pool.shutdown(Duration::from_secs(5)).await.unwrap();
}

#[tokio::test]
async fn listing_reports_how_a_worktree_was_landed() {
    use crate::storage::{NewRecoveryPoint, RecoveryId, RecoveryState};
    let h = HttpFixture::new().await;
    let storage = &h.f.db.storage;
    let root = &h.f.db.project_path().canonicalize().unwrap();
    let point = |id: &str| RecoveryId::parse(id).unwrap();
    let row = || async {
        let listed: Value = h
            .get("/sessions")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        listed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == json!(h.f.id.as_i64()))
            .unwrap()
            .clone()
    };
    assert_eq!(row().await["landed"], Value::Null);
    let insert = |id: RecoveryId| async move {
        storage
            .insert_recovery_point(NewRecoveryPoint {
                id: &id,
                project_path: root,
                repository_path: root,
                worktree_path: &root.join("wt"),
                baseline_ref: "refs/bonsai/baseline",
                source_index_tree: "tree",
            })
            .await
            .unwrap();
        storage.attach_recovery_session(&id, h.f.id).await.unwrap();
        id
    };
    let kept = insert(point("landed-kept")).await;
    storage
        .mark_recovery_state(
            &kept,
            RecoveryState::Kept,
            Some("bonsai/kept-1"),
            None,
            true,
        )
        .await
        .unwrap();
    let listed = row().await;
    assert_eq!(listed["worktree"], Value::Null);
    assert_eq!(
        listed["landed"],
        json!({"outcome": "kept", "branch": "bonsai/kept-1"})
    );
    // A newer unlanded worktree takes over: the card shows it, not history.
    tokio::time::sleep(Duration::from_millis(5)).await;
    insert(point("landed-active")).await;
    let listed = row().await;
    assert_eq!(listed["worktree"]["state"], json!("active"));
    assert_eq!(listed["landed"], Value::Null);
}

#[tokio::test]
async fn scoped_listing_filters_before_pagination_and_idle_switch_is_safe() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let second = h.api.0.pool.create(&h.f.selection).await.unwrap();
    h.f.db
        .storage
        .set_session_summary(second, "fix auth")
        .await
        .unwrap();
    // A model without pricing: usage is stored with an unknown cost.
    h.f.db
        .storage
        .update_session_usage(second, 123, 45, None, None)
        .await
        .unwrap();
    let narrow = h.token(&["read"], vec![second.as_i64()], 3600).await;
    let response = h
        .client
        .get(format!("{}/sessions?limit=1", h.url))
        .bearer_auth(narrow)
        .send()
        .await
        .unwrap();
    let value: Value = response.json().await.unwrap();
    let sessions = value["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    let listed = &sessions[0];
    assert_eq!(listed["id"], json!(second.as_i64()));
    // Sidebar metadata rides along; a session nobody has resumed is not live.
    assert_eq!(listed["title"], json!("fix auth"));
    assert!(listed["updated_at_ms"].as_i64().unwrap() > 0);
    assert_eq!(listed["working"], json!(false));
    assert_eq!(listed["goal_state"], Value::Null);
    assert_eq!(listed["loaded"], json!(false));
    assert_eq!(listed["pending_interactions"], json!(0));
    // Unknown pricing is null, never the storage sentinel.
    assert_eq!(listed["cost_micros"], Value::Null);
    // The full list names the slot owner.
    let all: Value = h
        .get("/sessions")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let owner = all["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == json!(h.f.id.as_i64()))
        .unwrap();
    assert_eq!(owner["loaded"], json!(true));
    assert_eq!(owner["pending_interactions"], json!(0));
    let result = h
        .post(
            &format!("/sessions/{second}/resume"),
            json!({"request_id":"switch-idle"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(h.ctl().snapshot().await.unwrap().0.session_id, second);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn slow_sse_reader_releases_slot_and_requires_reconnect() {
    use tower::ServiceExt;
    let h = HttpFixture::new().await;
    h.resume().await;
    let request = axum::http::Request::builder()
        .uri(format!("/api/experimental/v0/sessions/{}/events", h.f.id))
        .header("host", &h.api.0.host)
        .header("authorization", format!("Bearer {}", h.token))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = h.api.router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // Keep body alive but never poll it: no consumer can block the producer.
    tokio::time::timeout(STATE_WAIT, async {
        while h.api.0.streams.available_permits() != 8 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    drop(response);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn allowed_browser_preflight_is_public_but_actual_resources_require_bearer() {
    let origin = "https://client.example";
    let h = HttpFixture::with_config(Config {
        origins: vec![origin.into()],
        ..Config::default()
    })
    .await;
    let preflight = || {
        h.client
            .request(reqwest::Method::OPTIONS, format!("{}/sessions", h.url))
            .header("origin", origin)
            .header("access-control-request-method", "POST")
            .header(
                "access-control-request-headers",
                "authorization, content-type",
            )
    };
    let response = preflight().send().await.unwrap();
    version(&response);
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(response.headers()["access-control-allow-origin"], origin);
    assert!(response.bytes().await.unwrap().is_empty());
    let response = h
        .client
        .get(format!("{}/sessions", h.url))
        .header("origin", origin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        h.get("/sessions")
            .header("origin", origin)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        preflight()
            .header("host", "rebind.example")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        preflight()
            .header("access-control-request-method", "DELETE")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        preflight()
            .header("access-control-request-headers", "x-unsafe")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn reconnect_after_same_process_session_reload_always_resets_cursor() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let path = format!("/sessions/{}/events", h.f.id);
    let mut first = h.get(&path).send().await.unwrap();
    let initial = String::from_utf8(first.chunk().await.unwrap().unwrap().to_vec()).unwrap();
    let cursor = initial
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .unwrap()
        .to_owned();
    drop(first);
    let old_sequence = cursor.rsplit_once(':').unwrap().1.parse::<u64>().unwrap();
    h.api.0.pool.release_idle(h.f.id).await.unwrap();
    let resumed = h
        .post(
            &format!("/sessions/{}/resume", h.f.id),
            json!({"request_id":"reload-generation"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resumed.status(), StatusCode::OK);
    let (_, sink) = h.ctl().snapshot().await.unwrap();
    // Make the old sequence valid numerically in the replacement sink. Only
    // its generation can distinguish this from a legitimate reconnect.
    while sink.subscribe().0 <= old_sequence {
        sink.publish(crate::server::sink::SessionEvent::Status(
            "new generation".into(),
        ));
    }
    let mut response = h
        .get(&path)
        .header("last-event-id", cursor)
        .send()
        .await
        .unwrap();
    let chunk = String::from_utf8(response.chunk().await.unwrap().unwrap().to_vec()).unwrap();
    assert!(chunk.contains("event: reset"), "{chunk}");
    let chunk = String::from_utf8(response.chunk().await.unwrap().unwrap().to_vec()).unwrap();
    assert!(chunk.contains("event: snapshot"), "{chunk}");
    drop(response);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

impl Drop for HttpFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl HttpFixture {
    /// The loaded session's controller; these tests load one at a time.
    fn ctl(&self) -> Arc<Controller> {
        let ids = self.api.0.pool.loaded_ids();
        assert_eq!(ids.len(), 1, "expected exactly one loaded session");
        self.api.0.pool.get(ids[0]).unwrap()
    }
    async fn new() -> Self {
        Self::with_config(Config::default()).await
    }
    async fn with_config(config: Config) -> Self {
        let f = Fixture::new().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let root =
            f.db.project_path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned();
        let api = Api::new(ApiState {
            pool: Arc::new(
                AgentPool::new(
                    f.db.project_path(),
                    f.db.storage.clone(),
                    f.factory.clone(),
                    config.agents,
                )
                .unwrap(),
            ),
            storage: f.db.storage.clone(),
            root,
            selection: f.selection.clone(),
            config,
            host: address.to_string(),
            epoch: "test-epoch".into(),
            mutations: Mutex::new(()),
            streams: Arc::new(tokio::sync::Semaphore::new(8)),
            requests: Arc::new(tokio::sync::Semaphore::new(32)),
            rate: std::sync::Mutex::new((std::time::Instant::now(), 0)),
            artifacts: Artifacts::new(f.db.storage.home_dir()).unwrap(),
            launch: Default::default(),
            autonomy: crate::yolo::YoloMode::new(),
            models: vec![crate::server::models::ModelGroup {
                provider_id: f.selection.provider_id.clone(),
                label: "Test".into(),
                models: vec![f.selection.model.clone(), "other-model".into()],
                reasoning: f.selection.reasoning,
            }],
        });
        let router = api.router();
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let mut this = Self {
            f,
            api,
            server,
            url: format!("http://{address}/api/experimental/v0"),
            token: String::new(),
            client: reqwest::Client::new(),
        };
        this.token = this
            .token(&["read", "control", "respond", "artifacts"], vec![], 3600)
            .await;
        this
    }
    async fn token(&self, scopes: &[&str], sessions: Vec<i64>, ttl: u64) -> String {
        let outside = tempfile::tempdir().unwrap();
        let path = outside.path().join("token");
        auth::mint(
            &self.f.db.storage,
            self.f.db.project_path(),
            &path,
            ttl,
            sessions,
            scopes.iter().map(|s| s.to_string()).collect(),
        )
        .await
        .unwrap();
        std::fs::read_to_string(path).unwrap()
    }
    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
    }
    fn post(&self, path: &str, body: Value) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .json(&body)
    }
    async fn resume(&self) {
        assert_eq!(
            self.post(
                &format!("/sessions/{}/resume", self.f.id),
                json!({"request_id":"resume"})
            )
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::OK
        );
    }
}
fn version(response: &reqwest::Response) {
    assert_eq!(response.headers()["bonsai-api-version"], "experimental-v0");
}

#[tokio::test]
async fn incomplete_post_never_holds_mutation_lock() {
    use tokio::io::AsyncWriteExt;
    let h = HttpFixture::new().await;
    h.resume().await;
    let mut socket = tokio::net::TcpStream::connect(&h.api.0.host).await.unwrap();
    socket.write_all(format!("POST /api/experimental/v0/sessions/{}/messages HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: 100\r\nContent-Type: application/json\r\n\r\n{{",h.f.id,h.api.0.host,h.token).as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    // Stay well under the server's 30 s request timeout: past it, a request
    // that wrongly held the mutation lock would have released it anyway.
    let response = tokio::time::timeout(
        Duration::from_secs(15),
        h.post("/sessions", json!({"request_id":"unblocked"}))
            .send(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    drop(socket);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn http_expiry_workspace_scopes_and_retry_revocation() {
    let h = HttpFixture::new().await;
    let secret = auth::random_id().unwrap();
    let token = crate::storage::server_api::ApiToken {
        id: auth::random_id().unwrap(),
        workspace: h.api.0.root.clone(),
        sessions: vec![],
        scopes: vec!["read".into()],
        expires_at_ms: 0,
    };
    h.f.db
        .storage
        .api_insert_token(&token, &auth::digest(&secret))
        .await
        .unwrap();
    assert_eq!(
        h.client
            .get(format!("{}/sessions", h.url))
            .bearer_auth(secret)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let secret = auth::random_id().unwrap();
    let token = crate::storage::server_api::ApiToken {
        id: auth::random_id().unwrap(),
        workspace: "/another-workspace".into(),
        expires_at_ms: i64::MAX,
        ..token
    };
    h.f.db
        .storage
        .api_insert_token(&token, &auth::digest(&secret))
        .await
        .unwrap();
    assert_eq!(
        h.client
            .get(format!("{}/sessions", h.url))
            .bearer_auth(secret)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let scoped = h.token(&["control"], vec![h.f.id.as_i64()], 3600).await;
    assert_eq!(
        h.client
            .post(format!("{}/sessions", h.url))
            .bearer_auth(scoped)
            .json(&json!({"request_id":"create"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let created = h
        .post("/sessions", json!({"request_id":"durable-create"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let token =
        h.f.db
            .storage
            .api_token(&auth::digest(&h.token))
            .await
            .unwrap()
            .unwrap();
    h.f.db
        .storage
        .api_revoke(&h.api.0.root, &token.id)
        .await
        .unwrap();
    assert_eq!(
        h.post("/sessions", json!({"request_id":"durable-create"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn http_stream_limits_expiry_and_replay_gap() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let path = format!("/sessions/{}/events", h.f.id);
    let mut streams = Vec::new();
    for _ in 0..8 {
        let response = h.get(&path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        streams.push(response);
    }
    assert_eq!(
        h.get(&path).send().await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    drop(streams);
    let (_, sink) = h.ctl().snapshot().await.unwrap();
    for _ in 0..1001 {
        sink.publish(crate::server::sink::SessionEvent::Status("event".into()));
    }
    let mut response = h
        .get(&path)
        .header("last-event-id", "test-epoch:0")
        .send()
        .await
        .unwrap();
    assert!(
        String::from_utf8(response.chunk().await.unwrap().unwrap().to_vec())
            .unwrap()
            .contains("reset")
    );
    drop(response);
    let short = h.token(&["read"], vec![h.f.id.as_i64()], 1).await;
    let mut response = h
        .client
        .get(format!("{}{path}", h.url))
        .bearer_auth(short)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let _ = response.chunk().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(
        tokio::time::timeout(STATE_WAIT, response.chunk())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn http_all_interaction_types_are_correlated_and_single_use() {
    use crate::interaction::InteractionRequest as R;
    let h = HttpFixture::new().await;
    h.resume().await;
    let response = h
        .post(
            &format!("/sessions/{}/messages", h.f.id),
            json!({"request_id":"run","text":"Hello"}),
        )
        .send()
        .await
        .unwrap();
    let run = response.json::<Value>().await.unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let interaction =
        h.f.factory
            .handles
            .lock()
            .await
            .interaction
            .clone()
            .unwrap();
    let templates = [
        R::Permission {
            request_id: 0,
            command: "test".into(),
            origin: None,
        },
        R::WebDomain {
            request_id: 0,
            url: "https://example.com".into(),
            host: "example.com".into(),
            redirected_from: None,
            origin: None,
        },
        R::ExtensionTool {
            request_id: 0,
            id: "test".into(),
            server: "test".into(),
            capabilities: vec![],
            args_preview: "{}".into(),
        },
        R::HookTrust {
            request_id: 0,
            name: "test".into(),
            event: "test".into(),
            action_kind: "shell".into(),
            action_preview: "test".into(),
        },
        R::SandboxEscalation {
            request_id: 0,
            command: "test".into(),
            origin: None,
            kind: crate::interaction::SandboxEscalationKind::SandboxOnly,
        },
        R::Question {
            request_id: 0,
            prompt: "Choose".into(),
            header: None,
            options: vec![crate::interaction::QuestionOption::new("one", "")],
            multiple: false,
            origin: None,
        },
    ];
    for (n, template) in templates.into_iter().enumerate() {
        let interaction = interaction.clone();
        let waiter = tokio::spawn(async move {
            interaction
                .request(|id| {
                    let mut request = template;
                    match &mut request {
                        R::Permission { request_id, .. }
                        | R::WebDomain { request_id, .. }
                        | R::ExtensionTool { request_id, .. }
                        | R::HookTrust { request_id, .. }
                        | R::SandboxEscalation { request_id, .. }
                        | R::Question { request_id, .. } => *request_id = id,
                    }
                    request
                })
                .await
        });
        let pending = tokio::time::timeout(STATE_WAIT, async {
            loop {
                let snapshot = h.ctl().subscribe().await.unwrap().0;
                if let Some(request) = snapshot.control.pending.first() {
                    break crate::server::contract::interaction(request);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let id = pending["request_id"].as_u64().unwrap();
        let path = format!("/sessions/{}/interactions/{id}/responses", h.f.id);
        let answer = match n {
            4 => json!({"kind":"sandbox","decision":"deny"}),
            5 => json!({"kind":"question","choices":[0]}),
            _ => json!({"kind":"permission","decision":"deny"}),
        };
        assert_eq!(
            h.post(
                &path,
                json!({"request_id":format!("stale-{n}"),"run_id":"old","answer":answer})
            )
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::CONFLICT
        );
        assert!(!waiter.is_finished());
        let body = json!({"request_id":format!("answer-{n}"),"run_id":run,"answer":answer});
        assert_eq!(
            h.post(&path, body.clone()).send().await.unwrap().status(),
            StatusCode::OK
        );
        assert!(waiter.await.unwrap().is_ok());
        assert_eq!(
            h.post(&path, body).send().await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            h.post(
                &path,
                json!({"request_id":format!("double-{n}"),"run_id":run,"answer":answer})
            )
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::CONFLICT
        );
    }
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn http_auth_matrix_host_origin_version_and_limits() {
    let h = HttpFixture::new().await;
    for token in [None, Some("invalid")] {
        let mut r = h.client.get(format!("{}/sessions", h.url));
        if let Some(token) = token {
            r = r.bearer_auth(token);
        }
        let r = r.send().await.unwrap();
        version(&r);
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let no_read = h.token(&["control"], vec![], 3600).await;
    assert_eq!(
        h.client
            .get(format!("{}/sessions", h.url))
            .bearer_auth(no_read)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    for (header, value) in [("host", "evil.test"), ("origin", "https://evil.test")] {
        let r = h
            .get("/sessions")
            .header(header, value)
            .send()
            .await
            .unwrap();
        version(&r);
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
    }
    for path in ["/unknown", "/sessions?limit=101", "/sessions?token=secret"] {
        let r = h.get(path).send().await.unwrap();
        version(&r);
        assert!(r.status().is_client_error());
    }
    let r = h
        .client
        .request(reqwest::Method::OPTIONS, format!("{}/sessions", h.url))
        .header("origin", "https://evil.test")
        .send()
        .await
        .unwrap();
    version(&r);
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = h
        .post(
            "/sessions",
            json!({"request_id":"create","system_prompt":"evil"}),
        )
        .send()
        .await
        .unwrap();
    version(&r);
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = h
        .post(
            "/sessions",
            json!({"request_id":"create","padding":"x".repeat(1024*1024)}),
        )
        .send()
        .await
        .unwrap();
    version(&r);
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let digest = auth::digest(&h.token);
    let record = h.f.db.storage.api_token(&digest).await.unwrap().unwrap();
    h.f.db
        .storage
        .api_revoke(&h.api.0.root, &record.id)
        .await
        .unwrap();
    assert_eq!(
        h.get("/sessions").send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}
#[tokio::test]
async fn http_goal_followup_reports_interruption_on_retry() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let goal_path = format!("/sessions/{}/goal", h.f.id);
    assert_eq!(
        h.post(
            &goal_path,
            json!({"request_id":"goal", "action":"set", "objective":"Explain the feature"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    let path = format!("/sessions/{}/messages", h.f.id);
    let first: Value = h
        .post(&path, json!({"request_id":"first", "text":"Start"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    h.f.wait_calls(1).await;
    let body = json!({"request_id":"followup", "text":"Include details"});
    let queued: Value = h
        .post(&path, body.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(queued["run_id"], first["run_id"]);
    assert_eq!(queued["state"], "accepted");
    assert_eq!(
        h.post(
            &format!("/sessions/{}/interrupt", h.f.id),
            json!({"request_id":"stop"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            let retry: Value = h
                .post(&path, body.clone())
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if retry["state"] == "interrupted" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn http_sessions_dedup_conflicts_and_sensitive_scope() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let path = format!("/sessions/{}/messages", h.f.id);
    let body = json!({"request_id":"one","text":"Hello"});
    let first = h.post(&path, body.clone()).send().await.unwrap();
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let first: Value = first.json().await.unwrap();
    let retry: Value = h
        .post(&path, body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first, retry);
    assert_eq!(
        h.post(&path, json!({"request_id":"one","text":"different"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.post(&path, json!({"request_id":"two","text":"busy"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let artifact_only = h.token(&["artifacts"], vec![h.f.id.as_i64()], 3600).await;
    assert_eq!(
        h.client
            .get(format!("{}/sessions/{}", h.url, h.f.id))
            .bearer_auth(artifact_only)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        h.post(
            &format!("/sessions/{}/interrupt", h.f.id),
            json!({"request_id":"stop"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}
#[tokio::test]
async fn http_sse_snapshot_replay_reset_and_disconnect_does_not_interrupt() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let path = format!("/sessions/{}/events", h.f.id);
    let mut response = h.get(&path).send().await.unwrap();
    version(&response);
    assert_eq!(response.status(), StatusCode::OK);
    let first = String::from_utf8(response.chunk().await.unwrap().unwrap().to_vec()).unwrap();
    assert!(first.contains("event: snapshot"), "{first}");
    let cursor = first
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .unwrap()
        .to_owned();
    drop(response);
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":"run","text":"Hello"}),
    )
    .send()
    .await
    .unwrap();
    let mut response = h
        .get(&path)
        .header("last-event-id", cursor)
        .send()
        .await
        .unwrap();
    let event = String::from_utf8(response.chunk().await.unwrap().unwrap().to_vec()).unwrap();
    assert!(event.contains("user_message"), "{event}");
    drop(response);
    assert_eq!(h.ctl().snapshot().await.unwrap().0.state, "running");
    let mut response = h
        .get(&path)
        .header("last-event-id", "old-epoch:1")
        .send()
        .await
        .unwrap();
    let event = String::from_utf8(response.chunk().await.unwrap().unwrap().to_vec()).unwrap();
    assert!(event.contains("reset"), "{event}");
    drop(response);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}
#[tokio::test]
async fn completion_artifact_scope_never_exposes_verification_or_review_secrets() {
    use crate::completion_report::{
        CompletionEvidenceSnapshot, CompletionReport, CompletionSessionEvidence, CompletionStatus,
    };
    let h = HttpFixture::new().await;
    let secret = "synthetic-artifact-secret-NEVER-PUBLISH";
    let mut verification = crate::verification::VerificationRunRecord::running(
        crate::verification::VerificationKind::Build,
        &[crate::verification::VerificationCheck {
            name: "test".into(),
            command: format!("SERVICE_PASSWORD={secret} pytest"),
        }],
    );
    verification.terminal_reason = Some(format!("SERVICE_PASSWORD={secret} pytest"));
    let review = crate::self_review::SelfReviewRunRecord {
        tool_call_id: None,
        started_at_ms: 1,
        mode: crate::self_review::SelfReviewMode::On,
        scope: crate::self_review::SelfReviewScope::Scoped,
        diff_line_count: 0,
        reviewer_duration_ms: 1,
        reviewer_prompt_tokens: 0,
        reviewer_completion_tokens: 0,
        reviewer_cost_micros: None,
        status: crate::self_review::SelfReviewRunStatus::TimedOut,
        result: Some(secret.into()),
        findings: Default::default(),
        disposition: None,
    };
    let report = CompletionReport::from_evidence(
        CompletionStatus::Completed,
        CompletionEvidenceSnapshot::default(),
        CompletionSessionEvidence {
            completion_guard: None,
            verification: Some(verification),
            review: Some(review),
            authorization_decisions: &[],
            usage: crate::agent::UsageTotals::default(),
            session_budget: Default::default(),
            budget_exhaustion: None,
        },
    );
    assert!(serde_json::to_string(&report).unwrap().contains(secret));
    let record = h
        .api
        .0
        .artifacts
        .publish_completion(&h.f.db.storage, h.f.id.as_i64(), "safe-run", &report)
        .await
        .unwrap();
    let token = h.token(&["artifacts"], vec![h.f.id.as_i64()], 3600).await;
    let response = h
        .client
        .get(format!(
            "{}/sessions/{}/artifacts/{}",
            h.url, h.f.id, record.id
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.text().await.unwrap();
    assert!(!bytes.contains(secret));
    assert!(!bytes.contains("SERVICE_PASSWORD"));
    let summary: Value = serde_json::from_str(&bytes).unwrap();
    assert_eq!(summary.as_object().unwrap().len(), 7);
    assert!(summary["verification_status"].is_string());
    assert_eq!(
        h.client
            .get(format!("{}/sessions/{}", h.url, h.f.id))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn http_artifact_is_private_copy_attachment_and_scope_bound() {
    let h = HttpFixture::new().await;
    let source = h.f.db.project_path().join("report.svg");
    std::fs::write(&source, "<svg><script>alert(1)</script></svg>").unwrap();
    let record = h
        .api
        .0
        .artifacts
        .register(
            &h.f.db.storage,
            h.f.db.project_path(),
            h.f.id.as_i64(),
            std::path::Path::new("report.svg"),
        )
        .await
        .unwrap();
    std::fs::write(&source, "changed workspace").unwrap();
    let response = h
        .get(&format!("/sessions/{}/artifacts/{}", h.f.id, record.id))
        .send()
        .await
        .unwrap();
    version(&response);
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        response.headers()["content-type"],
        "application/octet-stream"
    );
    assert!(
        response.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );
    assert!(response.text().await.unwrap().contains("<svg>"));
    let other = h.api.0.pool.create(&h.f.selection).await.unwrap();
    let wrong = h.token(&["artifacts"], vec![other.as_i64()], 3600).await;
    assert_eq!(
        h.client
            .get(format!(
                "{}/sessions/{}/artifacts/{}",
                h.url, h.f.id, record.id
            ))
            .bearer_auth(wrong)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    use std::os::unix::fs::symlink;
    symlink(&source, h.f.db.project_path().join("linked.svg")).unwrap();
    assert!(
        h.api
            .0
            .artifacts
            .register(
                &h.f.db.storage,
                h.f.db.project_path(),
                h.f.id.as_i64(),
                std::path::Path::new("linked.svg")
            )
            .await
            .is_err()
    );
    std::fs::hard_link(&source, h.f.db.project_path().join("hard.svg")).unwrap();
    assert!(
        h.api
            .0
            .artifacts
            .register(
                &h.f.db.storage,
                h.f.db.project_path(),
                h.f.id.as_i64(),
                std::path::Path::new("hard.svg")
            )
            .await
            .is_err()
    );
    assert!(
        h.api
            .0
            .artifacts
            .register(
                &h.f.db.storage,
                h.f.db.project_path(),
                h.f.id.as_i64(),
                std::path::Path::new("../report.svg")
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn built_in_ui_is_public_static_and_grants_no_api_access() {
    let h = HttpFixture::new().await;
    let base = h.url.trim_end_matches("/api/experimental/v0").to_owned();
    for path in ["/", "/ui/app.js", "/ui/style.css"] {
        let r = h.client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{path}");
        let csp = r.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("script-src 'self'") && !csp.contains("unsafe"));
        assert_eq!(r.headers()["x-frame-options"], "DENY");
        assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    }
    let index = h.client.get(format!("{base}/")).send().await.unwrap();
    assert!(index.text().await.unwrap().contains("/ui/app.js"));
    // Unknown UI paths and other methods expose nothing. A dot-segment path
    // normalizes out of the UI prefix and meets the authenticated API instead.
    let r = h
        .client
        .get(format!("{base}/ui/missing.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = h
        .client
        .get(format!("{base}/ui/%2e%2e/Cargo.toml"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = h.client.post(format!("{base}/")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
    // The UI keeps the API's DNS-rebinding defense.
    let r = h
        .client
        .get(format!("{base}/"))
        .header("host", "evil.test")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    // Serving the page grants no API access: the API still requires Bearer.
    let r = h
        .client
        .get(format!("{}/sessions", h.url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn own_origin_is_allowed_for_the_built_in_ui_and_others_stay_denied() {
    let h = HttpFixture::new().await;
    let own = h.url.trim_end_matches("/api/experimental/v0").to_owned();
    let r = h
        .get("/sessions")
        .header("origin", &own)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["access-control-allow-origin"], own.as_str());
    let r = h
        .post("/sessions", json!({"request_id":"ui-create"}))
        .header("origin", &own)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    for origin in ["https://evil.test", "http://localhost", "null"] {
        let r = h
            .get("/sessions")
            .header("origin", origin)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{origin}");
    }
    // Own origin never replaces the token.
    let r = h
        .client
        .get(format!("{}/sessions", h.url))
        .header("origin", &own)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn launch_code_trades_once_for_the_token_on_the_own_origin_only() {
    let h = HttpFixture::new().await;
    let own = h.url.trim_end_matches("/api/experimental/v0").to_owned();
    let launch = format!("{own}/ui/launch");
    let code = h.api.0.launch.issue(h.token.clone()).unwrap();
    let post = |origin: &str, code: &str| {
        h.client
            .post(&launch)
            .header("origin", origin)
            .json(&json!({ "code": code }))
            .send()
    };
    assert_eq!(
        h.client.get(&launch).send().await.unwrap().status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    // Wrong origins and wrong codes consume nothing.
    for origin in ["https://evil.test", "null", "http://localhost"] {
        let r = post(origin, &code).await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{origin}");
    }
    let r = h
        .client
        .post(&launch)
        .json(&json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN, "missing origin");
    assert_eq!(
        post(&own, "not-the-code").await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let r = post(&own, &code).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["cache-control"], "no-store");
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["token"], h.token.as_str());
    // Single use.
    assert_eq!(
        post(&own, &code).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

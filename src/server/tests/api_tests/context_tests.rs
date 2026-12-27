use super::*;

/// A session whose first message is large enough for a row of its own.
async fn with_large_message() -> HttpFixture {
    let h = HttpFixture::new().await;
    h.f.mock.immediate.store(true, Ordering::SeqCst);
    h.resume().await;
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":"large","text":format!("Read this log\n{}", "alpha beta gamma ".repeat(1500))}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    settled(&h).await;
    h
}

async fn settled(h: &HttpFixture) {
    tokio::time::timeout(STATE_WAIT, async {
        while h.ctl().is_busy().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    wait_http_idle_or_report(h).await;
}

async fn wait_http_idle_or_report(h: &HttpFixture) {
    let (control, _) = h.ctl().snapshot().await.unwrap();
    assert!(control.failure.is_none(), "{control:?}");
}

async fn context(h: &HttpFixture) -> Value {
    h.get(&format!("/sessions/{}/context", h.f.id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["context"]
        .clone()
}

/// The largest message of the conversation.
fn message(context: &Value) -> Value {
    context["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["id"] == "messages")
        .unwrap()["items"][0]
        .clone()
}

fn find(context: &Value, id: &Value) -> Value {
    context["categories"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|category| category["items"].as_array().unwrap())
        .find(|item| item["id"] == *id)
        .unwrap()
        .clone()
}

async fn edit(h: &HttpFixture, body: Value) -> (StatusCode, Value) {
    let answer = h
        .post(&format!("/sessions/{}/context", h.f.id), body)
        .send()
        .await
        .unwrap();
    (answer.status(), answer.json().await.unwrap())
}

#[tokio::test]
async fn context_rows_can_be_pinned_left_out_and_put_back() {
    let h = with_large_message().await;
    let before = context(&h).await;
    let row = message(&before);
    assert_eq!(row["kind"], "you");
    assert_eq!(row["label"], "Read this log");
    assert!(before["used"].as_u64().unwrap() > row["tokens"].as_u64().unwrap());
    assert!(before["compact_at"].as_u64().unwrap() < before["limit"].as_u64().unwrap());
    assert!(
        !before.to_string().contains("alpha beta"),
        "names, not content"
    );
    let snapshot: Value = h
        .get(&format!("/sessions/{}", h.f.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["usage"]["context_tokens"], before["used"]);
    assert_eq!(snapshot["usage"]["context_limit"], before["limit"]);

    let item = &row["id"];
    let (status, out) = edit(
        &h,
        json!({"request_id":"out","action":"leave_out","items":[item],"on":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(find(&out["context"], item)["left_out"], true);
    assert!(out["context"]["used"].as_u64() < before["used"].as_u64());
    assert_eq!(out["changed"], json!([item]));
    // Asking for the same state again never flips it back.
    let (_, again) = edit(
        &h,
        json!({"request_id":"out-2","action":"leave_out","items":[item],"on":true}),
    )
    .await;
    assert_eq!(find(&again["context"], item)["left_out"], true);
    assert_eq!(again["changed"], json!([]));
    let (_, back) = edit(
        &h,
        json!({"request_id":"back","action":"leave_out","items":[item],"on":false}),
    )
    .await;
    assert_eq!(back["context"], before, "undo leaves no trace");

    let (status, _) = edit(
        &h,
        json!({"request_id":"pin","action":"pin","items":[item],"on":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    h.api.0.pool.release_idle(h.f.id).await.unwrap();
    h.post(
        &format!("/sessions/{}/resume", h.f.id),
        json!({"request_id":"again"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    assert_eq!(message(&context(&h).await)["pinned"], true, "saved at once");
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn context_refuses_unknown_rows_bad_requests_and_running_sessions() {
    let h = with_large_message().await;
    let item = message(&context(&h).await)["id"].clone();
    for (body, status, code) in [
        (
            json!({"request_id":"a","action":"pin","items":["msg-999"],"on":true}),
            StatusCode::CONFLICT,
            "context_item_changed",
        ),
        (
            json!({"request_id":"b","action":"shorten","items":[item],"on":true}),
            StatusCode::CONFLICT,
            "context_item_changed",
        ),
        (
            json!({"request_id":"c","action":"pin","items":[item]}),
            StatusCode::BAD_REQUEST,
            "invalid_context_action",
        ),
        (
            json!({"request_id":"d","action":"compact","items":[item]}),
            StatusCode::BAD_REQUEST,
            "invalid_context_action",
        ),
        (
            json!({"request_id":"g","action":"pin","items":[],"on":true}),
            StatusCode::BAD_REQUEST,
            "invalid_context_action",
        ),
    ] {
        let (got, answer) = edit(&h, body.clone()).await;
        assert_eq!(got, status, "{body} {answer}");
        assert_eq!(answer["error"]["code"], code, "{body}");
    }
    h.f.mock.immediate.store(false, Ordering::SeqCst);
    let calls = h.f.mock.calls.load(Ordering::SeqCst);
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":"run","text":"Continue"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    h.f.wait_calls(calls + 1).await;
    for action in [
        json!({"request_id":"e","action":"pin","items":[item],"on":true}),
        json!({"request_id":"f","action":"compact"}),
    ] {
        let (status, answer) = edit(&h, action).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(answer["error"]["code"], "session_busy");
    }
    // Reading never waits for the run.
    assert_eq!(message(&context(&h).await)["pinned"], false);
    h.f.mock.release.notify_one();
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn compacting_answers_at_once_and_reports_in_the_conversation() {
    let h = with_large_message().await;
    let (_, sink) = h.ctl().snapshot().await.unwrap();
    let (status, answer) = edit(&h, json!({"request_id":"compact","action":"compact"})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["compacting"], true);
    settled(&h).await;
    wait_http_idle(&h).await;
    let transcript = serde_json::to_string(&sink.transcript()).unwrap();
    assert!(
        transcript.contains("Compacted the conversation")
            || transcript.contains("Nothing to compact yet"),
        "{transcript}"
    );
    // The session takes the next message as before.
    h.post(
        &format!("/sessions/{}/messages", h.f.id),
        json!({"request_id":"next","text":"Hello"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn a_model_can_be_held_to_a_smaller_context() {
    let h = with_large_message().await;
    let selection = h.f.selection.clone();
    let set = async |request: &str, size: Value| {
        let body = json!({"request_id":request,"provider_id":selection.provider_id,"model":selection.model,"context_size":size});
        let path = format!("/sessions/{}/model", h.f.id);
        h.post(&path, body).send().await.unwrap().status()
    };
    let automatic = context(&h).await["limit"].as_u64().unwrap();

    assert_eq!(set("small", json!(40_000)).await, StatusCode::OK);
    let held = context(&h).await;
    assert_eq!(held["limit"], 40_000);
    let chosen = held["sizes"]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|choice| choice["chosen"] == true)
        .unwrap();
    assert_eq!(chosen["label"], "40k");
    assert!(chosen["compact_at"].as_u64().unwrap() < 40_000);

    assert_eq!(set("tiny", json!(1_000)).await, StatusCode::BAD_REQUEST);
    assert_eq!(context(&h).await["limit"], 40_000);
    let models: Value = h.get("/models").send().await.unwrap().json().await.unwrap();
    let sizes = &models["groups"][0]["capabilities"][&selection.model]["sizes"];
    assert_eq!(sizes["window"], 40_000, "{models}");

    assert_eq!(set("auto", json!(0)).await, StatusCode::OK);
    assert_eq!(context(&h).await["limit"], automatic);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

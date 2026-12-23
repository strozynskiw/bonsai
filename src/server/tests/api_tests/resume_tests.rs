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

//! Messages that join an ordinary run at its next model call.
use super::*;

async fn accepted(h: &HttpFixture, body: Value) -> Value {
    h.post(&format!("/sessions/{}/messages", h.f.id), body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn refused(h: &HttpFixture, body: Value) {
    let response = h
        .post(&format!("/sessions/{}/messages", h.f.id), body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
}

async fn followups(h: &HttpFixture) -> Vec<(String, crate::protocol::FollowUpState)> {
    let saved = h.f.db.storage.load_session_snapshot(h.f.id).await;
    saved
        .unwrap()
        .unwrap()
        .transcript
        .into_iter()
        .filter_map(|entry| match entry {
            crate::protocol::TranscriptItem::FollowUpMessage(message) => {
                Some((message.text, message.state))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn messages_join_the_named_run_once_and_in_order() {
    use crate::protocol::FollowUpState::Delivered;
    let h = HttpFixture::new().await;
    h.resume().await;
    let first = accepted(&h, json!({"request_id":"first","text":"Start"})).await;
    let run = &first["run_id"];
    h.f.wait_calls(1).await;
    // Clients that name no run keep the answer they always had.
    refused(&h, json!({"request_id":"plain","text":"Busy?"})).await;
    let one = json!({"request_id":"one","text":"Use tabs","into_run":run});
    let two = json!({"request_id":"two","text":"Then add tests","into_run":run});
    for body in [&one, &two, &one] {
        let receipt = accepted(&h, body.clone()).await;
        assert_eq!(&receipt["run_id"], run);
        assert_eq!(receipt["state"], "accepted");
    }
    h.f.mock.release.notify_one();
    h.f.wait_calls(2).await;
    assert_eq!(h.f.mock.cancelled.load(Ordering::SeqCst), 0);
    let request = h.f.mock.requests.lock().unwrap()[1].clone();
    assert_eq!(request.matches("Use tabs").count(), 1);
    assert_eq!(request.matches("Then add tests").count(), 1);
    assert!(request.find("Use tabs") < request.find("Then add tests"));
    h.f.mock.release.notify_one();
    wait_http_idle(&h).await;
    assert_eq!(
        followups(&h).await,
        [
            ("Use tabs".to_string(), Delivered),
            ("Then add tests".to_string(), Delivered)
        ]
    );
    // A lost response is settled by its receipt, never by a second delivery.
    assert_eq!(accepted(&h, one).await["state"], "finished");
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 2);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn a_message_for_another_run_is_refused_and_starts_nothing() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let first = accepted(&h, json!({"request_id":"first","text":"Start"})).await;
    let run = &first["run_id"];
    h.f.wait_calls(1).await;
    refused(
        &h,
        json!({"request_id":"old","text":"Late","into_run":"other"}),
    )
    .await;
    refused(
        &h,
        json!({"request_id":"both","text":"Late","into_run":run,"queued_after":run}),
    )
    .await;
    h.f.mock.release.notify_one();
    wait_http_idle(&h).await;
    refused(
        &h,
        json!({"request_id":"late","text":"Late","into_run":run}),
    )
    .await;
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    assert!(followups(&h).await.is_empty());
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn a_message_the_run_never_took_reports_that() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let first = accepted(&h, json!({"request_id":"first","text":"Start"})).await;
    h.f.wait_calls(1).await;
    let body = json!({"request_id":"join","text":"Use tabs","into_run":first["run_id"]});
    accepted(&h, body.clone()).await;
    h.post(
        &format!("/sessions/{}/interrupt", h.f.id),
        json!({"request_id":"stop","run_id":first["run_id"]}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_http_idle(&h).await;
    assert_eq!(accepted(&h, body).await["state"], "interrupted");
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 1);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn a_joining_message_never_answers_an_approval() {
    use crate::interaction::InteractionRequest;
    let h = HttpFixture::new().await;
    h.resume().await;
    let first = accepted(&h, json!({"request_id":"first","text":"Start"})).await;
    let run = &first["run_id"];
    h.f.wait_calls(1).await;
    let interaction =
        h.f.factory
            .handles
            .lock()
            .await
            .interaction
            .clone()
            .unwrap();
    let waiter = tokio::spawn(async move {
        interaction
            .request(|request_id| InteractionRequest::Permission {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id,
                command: "test command".into(),
                origin: None,
            })
            .await
    });
    let request = tokio::time::timeout(STATE_WAIT, async {
        loop {
            let pending = h.ctl().snapshot().await.unwrap().0.pending;
            if let Some(InteractionRequest::Permission { request_id, .. }) = pending.first() {
                break *request_id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    accepted(&h, json!({"request_id":"join","text":"yes","into_run":run})).await;
    assert_eq!(h.ctl().snapshot().await.unwrap().0.pending.len(), 1);
    assert!(!waiter.is_finished());
    h.post(
        &format!("/sessions/{}/interactions/{request}/responses", h.f.id),
        json!({"request_id":"answer","run_id":run,"answer":{"kind":"permission","decision":"deny"}}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    assert!(waiter.await.unwrap().is_ok());
    h.f.mock.release.notify_one();
    h.f.wait_calls(2).await;
    h.f.mock.release.notify_one();
    wait_http_idle(&h).await;
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn review_questions_take_no_other_messages() {
    let h = HttpFixture::new().await;
    h.resume().await;
    let receipt: Value = h
        .post(
            &format!("/sessions/{}/review/questions", h.f.id),
            json!({"request_id":"ask","questions":[{"location":"a:1","code":"b","text":"Why?"}]}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    h.f.wait_calls(1).await;
    refused(
        &h,
        json!({"request_id":"join","text":"Also fix it","into_run":receipt["run_id"]}),
    )
    .await;
    h.f.mock.release.notify_one();
    wait_http_idle(&h).await;
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

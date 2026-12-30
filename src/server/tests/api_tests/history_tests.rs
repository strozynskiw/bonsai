use super::*;

#[tokio::test]
async fn delete_history_requires_exact_reviewed_ids_and_workspace_access() {
    let h = HttpFixture::new().await;
    let db = &h.f.db;
    let first = db.start_session().await.as_i64();
    let second = db.start_session().await.as_i64();
    let other = tempfile::tempdir().unwrap();
    let foreign = db
        .storage
        .start_session(other.path(), "mock", "model", Default::default())
        .await
        .unwrap()
        .as_i64();
    let delete = |token: &str, body: Value| {
        h.client
            .delete(format!("{}/sessions", h.url))
            .bearer_auth(token)
            .json(&body)
    };
    let request =
        json!({"request_id":"subset","sessions":[second,first],"project":false,"selected_count":2});
    let limited = h
        .token(&["read", "control"], vec![first, second], 3600)
        .await;
    assert_eq!(
        delete(&limited, request.clone())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    for body in [
        json!({"request_id":"empty","sessions":[],"project":true}),
        json!({"request_id":"none","sessions":[],"project":false,"selected_count":0}),
        json!({"request_id":"implicit","sessions":[first,second],"project":false}),
        json!({"request_id":"mismatch","sessions":[first,second],"project":false,"selected_count":1}),
        json!({"request_id":"mixed","sessions":[first,second],"project":true,"selected_count":2}),
    ] {
        assert_eq!(
            delete(&h.token, body).send().await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    for body in [
        json!({"request_id":"incomplete","sessions":[first,second],"project":true}),
        json!({"request_id":"stale","sessions":[first,i64::MAX],"project":false,"selected_count":2}),
        json!({"request_id":"foreign","sessions":[first,foreign],"project":false,"selected_count":2}),
        json!({"request_id":"duplicate","sessions":[first,first],"project":false,"selected_count":2}),
    ] {
        assert_eq!(
            delete(&h.token, body).send().await.unwrap().status(),
            StatusCode::CONFLICT
        );
    }
    for _ in 0..2 {
        let reply = delete(&h.token, request.clone())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(reply.json::<Value>().await.unwrap(), json!({"deleted":2}));
    }
    assert_eq!(
        db.storage
            .api_session_ids(&h.api.0.root, 0, -1, &[])
            .await
            .unwrap(),
        [h.f.id.as_i64()]
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

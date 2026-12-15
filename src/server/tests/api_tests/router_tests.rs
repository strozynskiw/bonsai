use super::*;

#[tokio::test]
async fn router_errors_keep_the_authenticated_json_envelope() {
    let h = HttpFixture::with_config(Config {
        origins: vec!["https://client.example".into()],
        ..Config::default()
    })
    .await;
    for (method, path, status, code) in [
        (
            reqwest::Method::GET,
            "/missing",
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (
            reqwest::Method::POST,
            "/missing",
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (
            reqwest::Method::DELETE,
            "/about",
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
        ),
        (
            reqwest::Method::PUT,
            "/sessions",
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
        ),
        (
            reqwest::Method::GET,
            "/sessions/0",
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (
            reqwest::Method::GET,
            "/sessions/not-a-number",
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (
            reqwest::Method::GET,
            "/plans/not-a-number",
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (
            reqwest::Method::GET,
            "/sessions?limit=0",
            StatusCode::BAD_REQUEST,
            "invalid_page",
        ),
    ] {
        let response = h
            .client
            .request(method.clone(), format!("{}{path}", h.url))
            .bearer_auth(&h.token)
            .header("origin", "https://client.example")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{method} {path}");
        version(&response);
        assert_eq!(
            response.headers()["access-control-allow-origin"],
            "https://client.example"
        );
        let request_id = response.headers()["x-request-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let value: Value = response.json().await.unwrap();
        assert_eq!(
            value,
            json!({"error":{"code":code,"message":code,"request_id":request_id}}),
            "{method} {path}"
        );
    }
    let response = h
        .client
        .head(format!("{}/about", h.url))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn router_normalizes_only_legacy_outer_slashes_and_preserves_queries() {
    let h = HttpFixture::new().await;
    for path in ["/about/", "//about///", "/sessions///?limit=1"] {
        let response = h.get(path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
    let response = h.get("/sessions///?limit=0").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = h
        .client
        .get(format!("{}-other/about", h.url))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn unknown_mutations_cannot_reach_resume_or_review_handlers() {
    let h = HttpFixture::new().await;
    for suffix in ["unknown", "review/unknown", "queue/unknown"] {
        let response = h
            .post(
                &format!("/sessions/{}/{suffix}", h.f.id),
                json!({"request_id":"unknown"}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{suffix}");
    }
    assert!(h.api.0.pool.loaded_ids().is_empty());
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

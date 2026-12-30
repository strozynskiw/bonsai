use super::*;

async fn fixture() -> HttpFixture {
    let f = Fixture::new().await;
    let canonical = crate::model_resolution::resolved_model_for_provider_model(
        Some(&f.factory.runtime.catalog),
        &f.selection.provider_id,
        &f.selection.model,
    )
    .unwrap()
    .model_id
    .to_string();
    let models = vec![crate::server::models::ModelGroup {
        provider_id: f.selection.provider_id.clone(),
        label: "Test".into(),
        models: vec![canonical],
        reasoning: f.selection.reasoning,
    }];
    HttpFixture::with_fixture(f, Config::default(), models).await
}

fn canonical_model(h: &HttpFixture) -> &str {
    &h.api.0.models[0].models[0]
}

fn raw_model(h: &HttpFixture) -> String {
    crate::model_resolution::resolved_model_for_provider_model(
        Some(&h.f.factory.runtime.catalog),
        &h.f.selection.provider_id,
        &h.f.selection.model,
    )
    .unwrap()
    .remote_model_id
    .into()
}

async fn listed(h: &HttpFixture, session: SessionId) -> Value {
    let response: Value = h
        .get("/sessions")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    response["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == session.as_i64())
        .unwrap()
        .clone()
}

#[tokio::test]
async fn saved_model_aliases_project_offered_choices_without_rewriting_history() {
    let h = fixture().await;
    let raw = raw_model(&h);
    assert_ne!(raw, canonical_model(&h));
    let alias =
        h.f.db
            .start_session_with(&h.f.selection.provider_id, &raw)
            .await;
    let unavailable =
        h.f.db
            .start_session_with(&h.f.selection.provider_id, "unlisted-legacy-model")
            .await;
    let other_connection = h.f.db.start_session_with("anthropic", &raw).await;
    let alias_row = listed(&h, alias).await;
    assert_eq!(alias_row["model"], raw);
    assert_eq!(alias_row["model_choice"], canonical_model(&h));
    assert_eq!(
        listed(&h, h.f.id).await["model_choice"],
        canonical_model(&h)
    );
    let models: Value = h.get("/models").send().await.unwrap().json().await.unwrap();
    assert_eq!(models["default"]["model"], canonical_model(&h));
    let absent = listed(&h, unavailable).await;
    assert_eq!(absent["model"], "unlisted-legacy-model");
    assert!(absent["model_choice"].is_null());
    assert!(listed(&h, other_connection).await["model_choice"].is_null());
    assert_eq!(
        h.f.db
            .storage
            .session_summary(alias)
            .await
            .unwrap()
            .unwrap()
            .model,
        raw
    );
    assert!(
        h.api.0.pool.loaded_ids().is_empty(),
        "read projections never load or switch a runtime"
    );
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);

    // Review/New agent may reuse this exact choice, while old unoffered ids
    // remain rejected by the mutation boundary.
    let created: Value = h.post("/sessions", json!({"request_id":"copy-alias","provider_id":alias_row["provider_id"],"model":alias_row["model_choice"]})).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let created_id = SessionId::from_raw(created["session_id"].as_i64().unwrap());
    assert_eq!(
        h.f.db
            .storage
            .session_summary(created_id)
            .await
            .unwrap()
            .unwrap()
            .model,
        canonical_model(&h)
    );
    assert_eq!(h.post("/sessions", json!({"request_id":"cannot-offer-old","provider_id":absent["provider_id"],"model":absent["model"]})).send().await.unwrap().status(), StatusCode::BAD_REQUEST);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn loaded_aliases_keep_the_canonical_models_image_capability() {
    let h = fixture().await;
    h.f.mock.immediate.store(true, Ordering::SeqCst);
    let created: Value = h.post("/sessions", json!({"request_id":"canonical-capability","provider_id":h.f.selection.provider_id,"model":canonical_model(&h)})).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let canonical = SessionId::from_raw(created["session_id"].as_i64().unwrap());
    h.post(
        &format!("/sessions/{canonical}/resume"),
        json!({"request_id":"resume-canonical"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let expected = h.ctl().snapshot().await.unwrap().0.supports_images;
    h.api.0.pool.release_idle(canonical).await.unwrap();
    let alias =
        h.f.db
            .start_session_with(&h.f.selection.provider_id, &raw_model(&h))
            .await;
    h.post(
        &format!("/sessions/{alias}/resume"),
        json!({"request_id":"resume-alias"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let snapshot: Value = h
        .get(&format!("/sessions/{alias}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["supports_images"], expected);
    assert_eq!(listed(&h, alias).await["model_choice"], canonical_model(&h));
    h.post(
        &format!("/sessions/{alias}/messages"),
        json!({"request_id":"use-alias","text":"Explain the current model"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_http_idle(&h).await;
    assert!(h.f.mock.calls.load(Ordering::SeqCst) > 0);
    assert_eq!(listed(&h, alias).await["model_choice"], canonical_model(&h));
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn new_chat_model_capabilities_share_the_runtime_image_decision() {
    let h = HttpFixture::new().await;
    let response: Value = h
        .get("/models")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    for group in &h.api.0.models {
        for model in &group.models {
            let expected = crate::model_resolution::model_supports_vision(
                &h.f.factory.runtime.registry,
                Some(&h.api.0.catalog),
                &group.provider_id,
                model,
            );
            let offered = response["groups"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["provider_id"] == group.provider_id)
                .unwrap();
            assert_eq!(
                offered["capabilities"][model]["supports_images"], expected,
                "{model}"
            );
        }
    }
    assert!(h.api.0.pool.loaded_ids().is_empty());
    assert_eq!(h.f.mock.calls.load(Ordering::SeqCst), 0);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

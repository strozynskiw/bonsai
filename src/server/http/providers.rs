//! Operator-only credential setup; ordinary workspace/session control is insufficient.
use super::extract::ApiRequest;
use super::*;

pub(super) async fn list(context: ApiRequest) -> Result<Response> {
    let api = &context.api;
    authorize(api, &context.id, "providers", None).await?;
    let connections = api.0.connections.as_ref().ok_or(Failure(
        StatusCode::NOT_IMPLEMENTED,
        "provider_setup_unavailable",
    ))?;
    let persistence = api
        .0
        .storage
        .credential_persistence()
        .await
        .map_err(|_| Failure::internal())?
        .unwrap_or_default();
    let session = connections.session.lock().await;
    Ok(response(json!({
        "providers": super::super::provider_setup::choices(&connections.registry, &session, &connections.catalog, persistence),
        "current": session.current_kind_id(),
        "persistence": persistence,
    })))
}

pub(super) async fn connect(context: ApiRequest, req: Request) -> Result<Response> {
    let api = &context.api;
    authorize(api, &context.id, "providers", None).await?;
    let connections = api.0.connections.as_ref().ok_or(Failure(
        StatusCode::NOT_IMPLEMENTED,
        "provider_setup_unavailable",
    ))?;
    // Never admit the secret body into the mutation/idempotency journal.
    let input: super::super::provider_setup::Reply = body(req).await?;
    let mut session = connections.session.lock().await;
    authorize(api, &context.id, "providers", None).await?;
    let persistence = api
        .0
        .storage
        .credential_persistence()
        .await
        .map_err(|_| Failure::internal())?
        .unwrap_or_default();
    // Other desktop windows may have saved connections since this snapshot.
    let mut next = crate::session::SessionStore::load_with_storage_and_catalog(
        &api.0.storage,
        Some(&connections.catalog),
    )
    .await
    .map_err(|_| Failure::internal())?;
    for (id, provider) in &session.providers {
        if matches!(
            provider.credential_source,
            crate::session::CredentialSource::Session
        ) {
            next.providers.insert(id.clone(), provider.clone());
        }
    }

    if let Err(message) = super::super::provider_setup::apply(
        &connections.registry,
        &connections.catalog,
        &mut next,
        persistence,
        input,
    )
    .await
    {
        return Ok(error_with(
            StatusCode::BAD_REQUEST,
            "provider_setup_failed",
            message,
            &context.id.request,
        ));
    }
    *session = next;
    Ok(response(json!({"connected": true})))
}

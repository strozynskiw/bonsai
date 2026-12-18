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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Probe {
    id: String,
}

/// Probe only an already configured connection, without holding the registry
/// lock during network I/O or returning upstream diagnostics to the renderer.
pub(super) async fn test_connection(context: ApiRequest, req: Request) -> Result<Response> {
    use crate::provider::ProviderFailure;
    let api = &context.api;
    authorize(api, &context.id, "providers", None).await?;
    let Probe { id } = body(req).await?;
    let connections = api.0.connections.as_ref().ok_or(Failure(
        StatusCode::NOT_IMPLEMENTED,
        "provider_setup_unavailable",
    ))?;
    let missing = || Failure(StatusCode::BAD_REQUEST, "provider_not_connected");
    let factory = connections.registry.get(&id).ok_or_else(missing)?;
    let session = connections
        .session
        .lock()
        .await
        .session_if_present(&id)
        .filter(|s| factory.is_authorized(s))
        .cloned()
        .ok_or_else(missing)?;
    authorize(api, &context.id, "providers", None).await?;
    let status = if matches!(
        factory.metadata().discovery,
        crate::model_catalog::DiscoveryKind::Static | crate::model_catalog::DiscoveryKind::Zai
    ) {
        "unsupported"
    } else {
        match tokio::time::timeout(
            Duration::from_secs(10),
            factory.probe_reachability(&session),
        )
        .await
        {
            Err(_) => "timeout",
            Ok(Ok(())) => "reachable",
            Ok(Err(err)) => match err.downcast_ref::<ProviderFailure>() {
                Some(ProviderFailure::Http { status: 401, .. }) => "unauthorized",
                Some(ProviderFailure::Http { status: 403, .. }) => "forbidden",
                Some(ProviderFailure::Http { status: 402, .. }) => "quota",
                Some(ProviderFailure::Http { status: 429, .. }) => "rate_limited",
                Some(ProviderFailure::Http { status: 404, .. }) => "unsupported",
                _ => "unavailable",
            },
        }
    };
    Ok(response(json!({"status":status})))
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

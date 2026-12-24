//! Operator ceilings and session approval policies.
use super::extract::{ApiRequest, SessionRequest};
use super::*;
use crate::storage::HistoryCleanup;

pub(super) async fn get(context: ApiRequest) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    authorize(api, id, "read", None).await?;
    let _lock = api.0.mutations.lock().await;
    let ceiling = refresh_policy(api).await?;
    authorize(api, id, "read", None).await?;
    Ok(response(describe_autonomy(api.0.autonomy.level(), ceiling)))
}
pub(super) async fn set(context: ApiRequest, req: Request) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    authorize(api, id, "control", None).await?;
    let _lock = api.0.mutations.lock().await;
    let ceiling = refresh_policy(api).await?;
    use crate::tool::ApprovalLevel;
    let input: AutonomyMutation = body(req).await?;
    request_id(&input.request_id)?;
    authorize(api, id, "control", None).await?;
    let level = ApprovalLevel::parse(&input.level)
        .filter(|level| level.label() == input.level)
        .ok_or(Failure(StatusCode::BAD_REQUEST, "unknown_level"))?;
    if level > ceiling {
        return Err(Failure(StatusCode::FORBIDDEN, "above_operator_level"));
    }
    api.0.autonomy.set_level(level);
    api.0
        .pool
        .refresh_autonomy(level, ceiling)
        .await
        .map_err(|_| Failure::internal())?;
    api.0
        .storage
        .api_audit(
            Some(&id.token.id),
            None,
            None,
            &id.request,
            &format!("autonomy:{}", level.label()),
            "allow",
        )
        .await
        .map_err(|_| Failure::internal())?;
    Ok(response(describe_autonomy(level, ceiling)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CleanupMutation {
    request_id: String,
    delete_after: String,
}

fn describe_cleanup(choice: HistoryCleanup) -> Value {
    json!({"delete_after": choice.label(), "choices": HistoryCleanup::LABELS})
}

pub(super) async fn get_cleanup(context: ApiRequest) -> Result<Response> {
    let api = &context.api;
    authorize(api, &context.id, "read", None).await?;
    let choice = api.0.storage.history_cleanup().await;
    Ok(response(describe_cleanup(
        choice.map_err(|_| Failure::internal())?,
    )))
}

/// Saves the choice only. Sessions go at the next start or daily pass, so a
/// misplaced click can still be taken back.
pub(super) async fn set_cleanup(context: ApiRequest, req: Request) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    authorize(api, id, "control", None).await?;
    let input: CleanupMutation = body(req).await?;
    request_id(&input.request_id)?;
    let choice = HistoryCleanup::parse(&input.delete_after)
        .ok_or(Failure(StatusCode::BAD_REQUEST, "unknown_cleanup"))?;
    let _lock = api.0.mutations.lock().await;
    authorize(api, id, "control", None).await?;
    let audit = format!("history_cleanup:{}", choice.label());
    api.0
        .storage
        .api_audit(Some(&id.token.id), None, None, &id.request, &audit, "allow")
        .await
        .map_err(|_| Failure::internal())?;
    api.0
        .storage
        .set_history_cleanup(choice)
        .await
        .map_err(|_| Failure::internal())?;
    Ok(response(describe_cleanup(choice)))
}
pub(super) async fn get_session(context: SessionRequest) -> Result<Response> {
    let api = &context.request.api;
    let id = &context.request.id;
    let session = context.sid;
    authorize(api, id, "read", Some(session.as_i64())).await?;
    let _lock = api.0.mutations.lock().await;
    let ceiling = refresh_policy(api).await?;
    let saved = api
        .0
        .storage
        .session_approval_level(session)
        .await
        .map_err(|_| Failure::internal())?;
    let level = match api.0.pool.get(session) {
        Some(controller) => controller.autonomy_level().await.unwrap_or_default(),
        None => saved.unwrap_or(api.0.autonomy.level()).min(ceiling),
    };
    let mut info = describe_autonomy(level, ceiling);
    info["session_id"] = json!(session.as_i64());
    info["inherited"] = json!(saved.is_none());
    Ok(response(info))
}
pub(super) async fn set_session(context: SessionRequest, req: Request) -> Result<Response> {
    let api = &context.request.api;
    let id = &context.request.id;
    let session = context.sid;
    authorize(api, id, "control", Some(session.as_i64())).await?;
    let _lock = api.0.mutations.lock().await;
    let ceiling = refresh_policy(api).await?;
    reject_queued(api, session).await?;
    let input: AutonomyMutation = body(req).await?;
    request_id(&input.request_id)?;
    let level = crate::tool::ApprovalLevel::parse(&input.level)
        .filter(|level| level.label() == input.level)
        .ok_or(Failure(StatusCode::BAD_REQUEST, "unknown_level"))?;
    if level > ceiling {
        return Err(Failure(StatusCode::FORBIDDEN, "above_operator_level"));
    }
    if let Some(result) = prior(
        api,
        "session_autonomy",
        session.as_i64(),
        &input.request_id,
        &input.level,
    )
    .await?
    {
        return Ok(response(result));
    }
    let controller = loaded(api, session)?;
    admit(
        api,
        id,
        "session_autonomy",
        session.as_i64(),
        &input.request_id,
        &input.level,
    )
    .await?;
    controller
        .set_autonomy(session, level)
        .await
        .map_err(|_| Failure::internal())?;
    api.0
        .storage
        .api_audit(
            Some(&id.token.id),
            Some(session.as_i64()),
            None,
            &id.request,
            &format!("session_autonomy:{}", level.label()),
            "allow",
        )
        .await
        .map_err(|_| Failure::internal())?;
    let mut result = describe_autonomy(level, ceiling);
    result["session_id"] = json!(session.as_i64());
    result["inherited"] = json!(false);
    finish(
        api,
        "session_autonomy",
        session.as_i64(),
        &input.request_id,
        &result,
    )
    .await?;
    Ok(response(result))
}

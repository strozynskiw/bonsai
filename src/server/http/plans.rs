//! Workspace-wide saved plan library.
use super::extract::{ApiRequest, PlanRequest};
use super::*;

pub(super) async fn list(context: ApiRequest, req: Request) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    authorize(api, id, "read", None).await?;
    let root = std::path::Path::new(&api.0.root);
    let query = req.uri().query();
    let page = page(query)?;
    if page.after.is_some() || page.tail {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_page"));
    }
    let offset = page.offset.unwrap_or(0);
    let limit = page.limit.unwrap_or(50);
    let mut plans = api
        .0
        .storage
        .saved_plan_page(
            root,
            (limit + 1) as i64,
            i64::try_from(offset).unwrap_or(i64::MAX),
        )
        .await
        .map_err(|_| Failure::internal())?;
    let next_offset = (plans.len() > limit).then_some(offset.saturating_add(limit));
    plans.truncate(limit);
    Ok(response(
        json!({"plans": plans.iter().map(saved_plan_summary).collect::<Vec<_>>(), "next_offset": next_offset}),
    ))
}
pub(super) async fn get(context: PlanRequest) -> Result<Response> {
    let api = &context.request.api;
    let root = std::path::Path::new(&api.0.root);
    let saved = api
        .0
        .storage
        .saved_plan_for_project(root, context.plan)
        .await
        .map_err(|_| Failure::internal())?
        .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
    Ok(response(
        json!({"summary": saved_plan_summary(&saved.summary), "plan": saved.plan}),
    ))
}
pub(super) async fn open(context: PlanRequest, req: Request) -> Result<Response> {
    let api = &context.request.api;
    let id = &context.request.id;
    let plan_id = context.plan.as_i64();
    let root = std::path::Path::new(&api.0.root);
    let input: Mutation = body(req).await?;
    request_id(&input.request_id)?;
    let _lock = api.0.mutations.lock().await;
    authorize(api, id, "control", None).await?;
    let content = plan_id.to_string();
    if let Some(result) = prior(api, "plan_open", 0, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    let saved = api
        .0
        .storage
        .saved_plan_for_project(root, context.plan)
        .await
        .map_err(|_| Failure::internal())?
        .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
    admit(api, id, "plan_open", 0, &input.request_id, &content).await?;
    authorize(api, id, "control", None).await?;
    let session = api
        .0
        .pool
        .create(&api.0.selection)
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "create_failed"))?;
    api.0
        .storage
        .initialize_saved_plan_session(session, &saved)
        .await
        .map_err(|_| Failure::internal())?;
    let result =
        json!({"session_id": session.as_i64(), "saved_plan_id": plan_id, "mode": "planning"});
    finish(api, "plan_open", 0, &input.request_id, &result).await?;
    Ok((StatusCode::CREATED, axum::Json(result)).into_response())
}

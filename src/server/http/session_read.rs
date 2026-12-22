//! HTTP endpoint handlers.
use super::extract::SessionRequest;
use super::*;

pub(super) async fn inspection(context: SessionRequest) -> Result<Response> {
    let api = &context.request.api;
    let sid = context.sid;
    let inspection_id = crate::protocol::inspection::InspectionId::parse(
        context.path.inspection.as_deref().unwrap_or_default(),
    )
    .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
    if let Some(controller) = api.0.pool.get(sid)
        && let Some((inspection, live)) = controller.inspection(sid, &inspection_id).await
    {
        return Ok(response(json!({"inspection":inspection,"live":live})));
    }
    let (_, transcript) = api
        .0
        .storage
        .load_session_export(sid)
        .await
        .map_err(|_| Failure::internal())?
        .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
    let inspection = crate::protocol::inspection::find(&transcript, &inspection_id)
        .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
    Ok(response(json!({"inspection":inspection,"live":false})))
}

pub(super) async fn snapshot(context: SessionRequest, req: Request) -> Result<Response> {
    let api = &context.request.api;
    let sid = context.sid;
    let session = sid.as_i64();
    let query = req.uri().query().map(str::to_owned);
    let page = page(query.as_deref())?;
    let limit = page.limit.unwrap_or(100);
    if let Some(controller) = api.0.pool.get(sid)
        && let Ok(snapshot) = controller
            .page(|total| {
                let start = page.start(total, limit);
                start..start.saturating_add(limit)
            })
            .await
        && snapshot.control.session_id == sid
    {
        return Ok(response(contract::snapshot(
            &snapshot,
            snapshot.transcript_offset,
            limit,
        )));
    }
    let saved = api
        .0
        .storage
        .load_session_page(sid)
        .await
        .map_err(|_| Failure::internal())?
        .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
    let start = page.start(saved.transcript.len(), limit);
    let goal = api
        .0
        .storage
        .current_goal(sid)
        .await
        .map_err(|_| Failure::internal())?;
    let goal_elapsed_ms = match &goal {
        Some(goal) => Some(
            api.0
                .pool
                .goal_elapsed_ms(sid, &goal.id)
                .await
                .map_err(|_| Failure::internal())?,
        ),
        None => None,
    };
    let mode = api
        .0
        .storage
        .session_agent_mode(sid)
        .await
        .map_err(|_| Failure::internal())?
        .unwrap_or_else(|| "coding".into());
    Ok(response(
        json!({"session_id":session,"state":"unloaded","mode":mode,"pending":[],"transcript":saved.transcript.iter().skip(start).take(limit).map(contract::transcript_item).collect::<Vec<_>>(),"total":saved.transcript.len(),"offset":start,"plan":saved.plan,"todos":saved.todos,"goal":goal,"goal_elapsed_ms":goal_elapsed_ms,"usage":{"prompt_tokens":saved.summary.prompt_token_count,"completion_tokens":saved.summary.completion_token_count,"cost_micros":crate::storage::decode_cost_micros(saved.summary.cost_micros)}}),
    ))
}

pub(super) async fn mentions(context: SessionRequest, req: Request) -> Result<Response> {
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    // File names extend beyond the session transcript.
    authorize(api, id, "read", None).await?;
    authorize(api, id, "control", None).await?;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Search {
        q: String,
    }
    let axum::extract::Query(Search { q }) = axum::extract::Query::try_from_uri(req.uri())
        .map_err(|_| Failure(StatusCode::BAD_REQUEST, "invalid_search"))?;
    if q.len() > 256 || q.contains(char::is_control) {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_search"));
    }
    let project = api
        .0
        .storage
        .api_workspace_summary(&api.0.root)
        .await
        .map_err(|_| Failure::internal())?
        .ok_or_else(Failure::internal)?;
    let trust =
        crate::workspace_trust::WorkspaceTrustGate::load(api.0.storage.clone(), project.project_id)
            .await
            .map_err(|_| Failure::internal())?;
    if trust.state() != crate::workspace_trust::WorkspaceTrust::Trusted {
        return Err(Failure(StatusCode::FORBIDDEN, "workspace_untrusted"));
    }
    let root = crate::recovery::RecoveryWorkspace::session_execution_root(
        &api.0.storage,
        &api.0.pool.root,
        sid,
    )
    .await
    .map_err(|_| Failure(StatusCode::CONFLICT, "checkout_unavailable"))?;
    let result = api
        .0
        .mentions
        .search(root, q)
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "checkout_unavailable"))?;
    Ok(response(json!(result)))
}

#[cfg(unix)]
pub(super) async fn checkpoints(context: SessionRequest) -> Result<Response> {
    let api = &context.request.api;
    let sid = context.sid;
    let listing = if let Some(controller) = api.0.pool.get(sid) {
        controller.checkpoints(sid).await
    } else {
        crate::server::controller::CheckpointList::read(&api.0.storage, sid, None).await
    }
    .map_err(|_| Failure::internal())?;
    Ok(response(
        serde_json::to_value(listing).map_err(|_| Failure::internal())?,
    ))
}

pub(super) async fn goal(context: SessionRequest) -> Result<Response> {
    let api = &context.request.api;
    let sid = context.sid;
    let session = sid.as_i64();
    let goal = api
        .0
        .storage
        .current_goal(sid)
        .await
        .map_err(|_| Failure::internal())?;
    let elapsed_ms = match &goal {
        Some(goal) => Some(
            api.0
                .pool
                .goal_elapsed_ms(sid, &goal.id)
                .await
                .map_err(|_| Failure::internal())?,
        ),
        None => None,
    };
    Ok(response(
        json!({"session_id": session, "goal": goal, "elapsed_ms": elapsed_ms}),
    ))
}

pub(super) async fn image(context: SessionRequest, req: Request) -> Result<Response> {
    let api = &context.request.api;
    let sid = context.sid;
    let query = req.uri().query().map(str::to_owned);
    let variant = match query.as_deref() {
        None | Some("") => crate::storage::ImageVariant::Thumbnail,
        Some("original=true") => crate::storage::ImageVariant::Original,
        _ => return Err(Failure(StatusCode::BAD_REQUEST, "invalid_image_variant")),
    };
    let content = api
        .0
        .storage
        .session_image(
            sid,
            context.path.image.as_deref().unwrap_or_default(),
            variant,
        )
        .await
        .map_err(|_| Failure::internal())?
        .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
    if !matches!(
        content.mime_type.as_str(),
        "image/png" | "image/jpeg" | "image/webp"
    ) {
        return Err(Failure(StatusCode::NOT_FOUND, "not_found"));
    }
    let mut output = content.bytes.into_response();
    output.headers_mut().insert(
        "content-type",
        HeaderValue::from_str(&content.mime_type).map_err(|_| Failure::internal())?,
    );
    output.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("private, no-store"),
    );
    output.headers_mut().insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    Ok(output)
}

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

/// All the output of a command whose result in this chat was shortened.
pub(super) async fn saved_output(context: SessionRequest) -> Result<Response> {
    use crate::protocol::ToolResultContent;
    use crate::tool::saved_output;

    const MISSING: Failure = Failure(StatusCode::NOT_FOUND, "not_found");
    let api = &context.request.api;
    let sid = context.sid;
    let name = context.path.output.unwrap_or_default();
    if !saved_output::is_file_name(&name) {
        return Err(MISSING);
    }
    // Other chats save to the same folder.
    let path = format!("{}/{name}", saved_output::FOLDER);
    let owns = |transcript: &[crate::protocol::TranscriptItem]| {
        transcript
            .iter()
            .flat_map(crate::protocol::inspection::activities)
            .filter_map(|activity| activity.tool_result.as_ref())
            .any(|result| {
                matches!(&result.content, ToolResultContent::Command { truncation: Some(saved), .. }
                    if saved.path == path)
            })
    };
    // A running turn is ahead of what is stored.
    let live = match api.0.pool.get(sid) {
        Some(controller) => controller.snapshot().await.ok(),
        None => None,
    };
    if !live.is_some_and(|(_, sink)| owns(&sink.transcript())) {
        let (_, stored) = api
            .0
            .storage
            .load_session_export(sid)
            .await
            .map_err(|_| Failure::internal())?
            .ok_or(MISSING)?;
        if !owns(&stored) {
            return Err(MISSING);
        }
    }
    // The command ran in the worktree while the session had one, and in the
    // project's own checkout otherwise.
    let project = std::path::PathBuf::from(&api.0.root);
    let current =
        crate::recovery::RecoveryWorkspace::session_execution_root(&api.0.storage, &project, sid)
            .await
            .ok();
    let output = tokio::task::spawn_blocking(move || {
        current
            .iter()
            .chain([&project])
            .find_map(|folder| saved_output::read(folder, &name))
    })
    .await
    .map_err(|_| Failure::internal())?
    .ok_or(Failure(StatusCode::NOT_FOUND, "output_gone"))?;
    Ok(response(
        json!({"path":path,"text":output.text,"truncated":output.truncated}),
    ))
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
    let mut saved = api
        .0
        .storage
        .load_session_page(sid)
        .await
        .map_err(|_| Failure::internal())?
        .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
    let unsaved = saved.summary.has_unsaved_result();
    let total = saved.transcript.len();
    if unsaved {
        saved.transcript.push(contract::unsaved_result_notice());
    }
    let start = page.start(saved.transcript.len(), limit);
    let end = start.saturating_add(limit).min(total);
    crate::server::sink::RecordedChanges::restore(&mut saved.transcript[..end]);
    let includes_notice = unsaved && (start..start.saturating_add(limit)).contains(&total);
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
        json!({"session_id":session,"unsaved_result":includes_notice,"state":"unloaded","mode":mode,"pending":[],"transcript":saved.transcript.iter().skip(start).take(limit).map(contract::transcript_item).collect::<Vec<_>>(),"total":saved.transcript.len(),"offset":start,"plan":saved.plan,"todos":saved.todos,"goal":goal,"goal_elapsed_ms":goal_elapsed_ms,"usage":{"prompt_tokens":saved.summary.prompt_token_count,"completion_tokens":saved.summary.completion_token_count,"cost_micros":crate::storage::decode_cost_micros(saved.summary.cost_micros)}}),
    ))
}

pub(super) async fn workspace_mentions(
    context: extract::ApiRequest,
    req: Request,
) -> Result<Response> {
    search_mentions(&context, None, req).await
}

pub(super) async fn mentions(context: SessionRequest, req: Request) -> Result<Response> {
    search_mentions(&context.request, Some(context.sid), req).await
}

async fn search_mentions(
    context: &extract::ApiRequest,
    session: Option<SessionId>,
    req: Request,
) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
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
    require_trust(api).await?;
    let root = match session {
        Some(sid) => crate::recovery::RecoveryWorkspace::session_execution_root(
            &api.0.storage,
            &api.0.pool.root,
            sid,
        )
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "checkout_unavailable"))?,
        None => api.0.pool.root.clone(),
    };
    let result = api
        .0
        .mentions
        .search(root, q)
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "checkout_unavailable"))?;
    Ok(response(json!(result)))
}

/// Recheck recorded inputs, never the commands. Only the trusted workspace
/// preview may do this. An older chat report describes its own delivery.
async fn finish_check_summary(
    api: &Api,
    sid: SessionId,
    source: crate::finish::FinishSource,
) -> anyhow::Result<Option<String>> {
    let storage = &api.0.storage;
    let runs = storage.load_verification_runs(sid).await?;
    if runs.iter().all(|run| run.checks.is_empty()) {
        return Ok(None);
    }
    let project = &api.0.pool.root;
    let root =
        crate::recovery::RecoveryWorkspace::session_execution_root(storage, project, sid).await?;
    // A combined worktree has separate evidence. Never apply the parent
    // checkout's checks to it, or compare across a change of destination.
    if (source == crate::finish::FinishSource::Checkout) != (root == *project) {
        return Ok(None);
    }
    let home = storage.home_dir().to_owned();
    let (root, config) = tokio::task::spawn_blocking(move || {
        let config = crate::config::load(&root, &home);
        (root, config.verification)
    })
    .await?;
    Ok(Some(
        crate::finish::checks_label(&root, &config, &runs).await,
    ))
}

/// `GET /sessions/{id}/finish`: the uncommitted files, a drafted message and
/// where a commit would go. Names and line counts only, never content.
pub(super) async fn finish_preview(context: SessionRequest) -> Result<Response> {
    let api = &context.request.api;
    // The list names other uncommitted work too, so one session's grant is
    // not enough.
    authorize(api, &context.request.id, "read", None).await?;
    require_trust(api).await?;
    let preview = match api.0.pool.finish_preview(context.sid).await {
        Ok(preview) => preview,
        Err(PoolError::Failed(error)) => {
            let detail = format!("{error:#}");
            return Ok(error_with(
                StatusCode::CONFLICT,
                "finish_unavailable",
                &crate::redact::redact(&detail),
                &context.request.id.request,
            ));
        }
        Err(error) => return Err(pool_failure(error)),
    };
    let checks = finish_check_summary(api, context.sid, preview.source).await;
    let mut value = serde_json::to_value(&preview).map_err(|_| Failure::internal())?;
    value["session_id"] = json!(context.sid.as_i64());
    match checks {
        Ok(Some(label)) => value["check_summary"] = json!(preview.check_summary(None, &label)),
        Ok(None) => {}
        Err(_) => value["check_summary"] = json!("checks unverified"),
    }
    match api.0.pool.last_commit(context.sid).await {
        Ok(Some(saved)) => value["last_commit"] = json!(saved),
        Ok(None) => {}
        Err(error) => {
            return session_mutations::finish_refusal(
                error,
                "finish_unavailable",
                &context.request.id.request,
            );
        }
    }
    Ok(response(value))
}

/// `GET /sessions/{id}/publish`: where the session's branch would be pushed.
/// Asks GitHub, and sends and changes nothing.
pub(super) async fn publish_preview(context: SessionRequest) -> Result<Response> {
    let api = &context.request.api;
    let id = &context.request.id;
    authorize(api, id, "read", None).await?;
    require_trust(api).await?;
    let preview = match api.0.pool.publish_preview(context.sid).await {
        Ok(preview) => preview,
        Err(error) => {
            return session_mutations::finish_refusal(error, "publish_unavailable", &id.request);
        }
    };
    let mut value = serde_json::to_value(preview).map_err(|_| Failure::internal())?;
    value["session_id"] = json!(context.sid.as_i64());
    Ok(response(value))
}

/// `GET /sessions/{id}/pull-request`: its state and checks, or null.
pub(super) async fn pull_request(context: SessionRequest) -> Result<Response> {
    let api = &context.request.api;
    let id = &context.request.id;
    authorize(api, id, "read", None).await?;
    require_trust(api).await?;
    match api.0.pool.pull_request(context.sid).await {
        Ok(pull_request) => Ok(response(
            json!({"session_id": context.sid.as_i64(), "pull_request": pull_request}),
        )),
        Err(error) => {
            session_mutations::finish_refusal(error, "pull_request_unavailable", &id.request)
        }
    }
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

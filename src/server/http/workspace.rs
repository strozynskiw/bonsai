//! HTTP endpoint handlers.
use super::extract::{ApiRequest, JsonBody};
use super::*;

pub(super) async fn about(context: ApiRequest) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    authorize(api, id, "read", None).await?;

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
    let trust = match trust.state() {
        crate::workspace_trust::WorkspaceTrust::Trusted => "trusted",
        crate::workspace_trust::WorkspaceTrust::Restricted => "restricted",
    };
    Ok(response(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": "experimental-v0",
        "protocol": {"schemas": contract::SCHEMAS, "capabilities": contract::CAPABILITIES},
        "workspace": {"name": project.name, "path": api.0.root, "trust": trust,
            "session_count": project.session_count, "last_activity_ms": project.last_activity_ms},
        "limits": {"agents": api.0.pool.limit(), "loaded": api.0.pool.loaded_ids().len(),
            "daily_cost_micros": null, "idle_policy": "on_demand"},
    })))
}

/// `GET /sessions/search?q=`: chats whose messages hold the text, newest first,
/// with the line it is on.
pub(super) async fn search_sessions(context: ApiRequest, req: Request) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    if !id.token.scopes.iter().any(|s| s == "read") {
        return Err(Failure(StatusCode::FORBIDDEN, "scope_denied"));
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Search {
        q: String,
    }
    let axum::extract::Query(Search { q }) = axum::extract::Query::try_from_uri(req.uri())
        .map_err(|_| Failure(StatusCode::BAD_REQUEST, "invalid_search"))?;
    if q.trim().is_empty() || q.len() > 256 || q.contains(char::is_control) {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_search"));
    }
    // A delegated token searches only the sessions it may read.
    if id.token.sessions.is_empty() {
        authorize(api, id, "read", None).await?;
    }
    for &session in &id.token.sessions {
        authorize(api, id, "read", Some(session)).await?;
    }
    let matches = api
        .0
        .storage
        .search_project_sessions(&api.0.root, &q, SEARCH_RESULTS, &id.token.sessions)
        .await
        .map_err(|_| Failure::internal())?;
    Ok(response(json!({"matches": matches})))
}

/// Enough to recognize a chat; a longer word narrows the list.
const SEARCH_RESULTS: i64 = 50;

/// The newest notes in this build, for reopening them.
pub(super) async fn whats_new(context: ApiRequest) -> Result<Response> {
    authorize(&context.api, &context.id, "read", None).await?;
    Ok(response(json!({"releases": crate::whats_new::latest()})))
}

/// Hand the notes of an update to the first window that asks, once per user.
pub(super) async fn take_whats_new(
    context: ApiRequest,
    JsonBody(input): JsonBody<Mutation>,
) -> Result<Response> {
    let api = &context.api;
    authorize(api, &context.id, "control", None).await?;
    request_id(&input.request_id)?;
    let releases = crate::whats_new::take_unseen(&api.0.storage).await;
    Ok(response(json!({"releases": releases})))
}

pub(super) async fn list_sessions(context: ApiRequest, req: Request) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    let query = req.uri().query().map(str::to_owned);
    // Session-scoped readers may list only their explicitly delegated sessions.
    if !id.token.scopes.iter().any(|s| s == "read") {
        return Err(Failure(StatusCode::FORBIDDEN, "scope_denied"));
    }
    let _policy_lock = api.0.mutations.lock().await;
    let ceiling = refresh_policy(api).await?;
    let page = page(query.as_deref())?;
    let limit = page.limit.unwrap_or(50);
    let ids = api
        .0
        .storage
        .api_session_ids(
            &api.0.root,
            page.after.unwrap_or(0),
            limit as i64,
            &id.token.sessions,
        )
        .await
        .map_err(|_| Failure::internal())?;
    // Revalidate the workspace grant once per page. Delegated tokens still
    // require a session-specific check for each row selected by the SQL filter.
    if id.token.sessions.is_empty() {
        authorize(api, id, "read", None).await?;
    } else {
        for &session in &ids {
            authorize(api, id, "read", Some(session)).await?;
        }
    }
    let listed = ids;
    let summaries = api
        .0
        .storage
        .api_session_summaries(&listed)
        .await
        .map_err(|_| Failure::internal())?;
    // Loaded sessions and their waiting prompts: the only pending
    // interactions this server knows.
    let loaded: std::collections::HashMap<i64, _> = api
        .0
        .pool
        .loaded()
        .await
        .into_iter()
        .map(|agent| (agent.id.as_i64(), agent))
        .collect();
    let (worktrees, landed) = worktrees(api, &listed).await?;
    let models = api.models().await;
    let work_mode = api.0.storage.starting_work_mode().await;
    let work_mode = work_mode.map_err(|_| Failure::internal())?;
    let items: Vec<_> = listed
        .iter()
        .map(|session| {
            let Some(s) = summaries.get(session) else {
                return json!({"id": session});
            };
            let pending = loaded.get(session)
                .map(|agent| agent.pending.as_slice())
                .unwrap_or_default();
            json!({
                "id": session,
                "title": s.title,
                "forked_from": s.forked_from.filter(|parent| id.token.sessions.is_empty() || id.token.sessions.contains(parent)),
                "updated_at_ms": s.updated_at_ms,
                // Unknown pricing is stored as a negative sentinel; the API says null.
                "cost_micros": loaded.get(session).map(|agent| agent.cost_micros)
                    .unwrap_or_else(|| crate::storage::decode_cost_micros(s.cost_micros)),
                "live": s.live || loaded.contains_key(session),
                "working": loaded.get(session).map_or(s.working, |agent| agent.working),
                "run_started_at_ms": s.run_started_at_ms,
                "task_started_at_ms": s.task_started_at_ms,
                "task_ended_at_ms": s.task_ended_at_ms,
                "goal_state": s.goal_state,
                "goal_objective": s.goal_objective,
                "todos": loaded.get(session).and_then(|agent| agent.todos).unwrap_or(s.todos),
                "activity": loaded.get(session).filter(|agent| agent.working).and_then(|agent| agent.activity.as_deref()),
                "quiet_ms": loaded.get(session).filter(|agent| agent.working).and_then(|agent| agent.quiet_ms),
                "changed_files": s.changed_files,
                "caveats": s.caveats,
                "completion_verification": s.completion_verification,
                "provider_id": s.provider_id,
                "model": s.model,
                "reasoning": s.reasoning.as_str(),
                "model_choice": crate::server::models::selection_model(&models, &api.0.catalog, &s.provider_id, &s.model),
                "loaded": loaded.contains_key(session),
                "pending_interactions": pending.len(),
                "pending_questions": pending.iter().filter(|request| request.is_question()).count(),
                "pending_requests": pending,
                "completion_status": s.completion_status,
                "unsaved_result": s.unsaved_result,
                "last_finished": loaded.get(session).and_then(|agent| agent.last_finished.as_ref()),
                "autonomy": loaded.get(session).map(|agent| agent.autonomy)
                    .or(s.approval_level).unwrap_or(api.0.autonomy.level()).min(ceiling).label(),
                "work_mode": s.work_mode.unwrap_or(work_mode).as_str(),
                "worktree": worktrees.get(session),
                // Its latest landed worktree, while none is unlanded.
                "landed": if worktrees.contains_key(session) { None } else { landed.get(session) },
            })
        })
        .collect();
    let queue: Vec<_> = api
        .0
        .storage
        .pending_starts(&api.0.root)
        .await
        .map_err(|_| Failure::internal())?
        .iter()
        .filter(|entry| listed.contains(&entry.session_id.as_i64()))
        .map(crate::server::queue::project)
        .collect::<anyhow::Result<_>>()
        .map_err(|_| Failure::internal())?;
    Ok(response(json!({
        "queue": queue,
        "sessions": items,
        "next_after": items.last().and_then(|v| v.get("id")),
        "agents": {"limit": api.0.pool.limit(), "loaded": loaded.len()},
    })))
}

pub(super) async fn create_session(
    context: ApiRequest,
    JsonBody(input): JsonBody<CreateSession>,
) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    request_id(&input.request_id)?;
    let selection = match (&input.provider_id, &input.model) {
        (None, None) => {
            let selection = api.selection().await;
            if api.0.connections.is_some() {
                let models = api.models().await;
                let model = crate::server::models::selection_model(
                    &models,
                    &api.0.catalog,
                    &selection.provider_id,
                    &selection.model,
                )
                .ok_or(Failure(StatusCode::BAD_REQUEST, "unknown_model"))?;
                offered(api, &selection.provider_id, model).await?
            } else {
                selection
            }
        }
        (Some(provider_id), Some(model)) => offered(api, provider_id, model).await?,
        _ => return Err(Failure(StatusCode::BAD_REQUEST, "unknown_model")),
    };
    let selection = with_effort(api, selection, input.reasoning.as_deref())?;
    let size = wanted_size(api, &selection, input.context_size)?;
    // An explicit pick is part of the request; the default keeps the old digest.
    let mut content = match (&input.provider_id, &input.model) {
        (Some(provider_id), Some(model)) => format!("{provider_id}\n{model}"),
        _ => String::new(),
    };
    if let Some(effort) = input.reasoning.as_deref() {
        content.push_str(&format!("\nreasoning:{effort}"));
    }
    if let Some(size) = input.context_size {
        content.push_str(&format!("\nsize:{size}"));
    }
    let mode = input.work_mode.as_deref().map(work_mode).transpose()?;
    if let Some(mode) = mode {
        content.push_str(&format!("\nwork_mode:{}", mode.as_str()));
    }
    let _lock = api.0.mutations.lock().await;
    authorize(api, id, "control", None).await?;
    let level = match input.autonomy.as_deref() {
        Some(value) => {
            let level = crate::tool::ApprovalLevel::parse(value)
                .filter(|level| level.label() == value)
                .ok_or(Failure(StatusCode::BAD_REQUEST, "unknown_level"))?;
            let ceiling = api
                .0
                .storage
                .approval_level()
                .await
                .map_err(|_| Failure::internal())?
                .unwrap_or_default();
            if level > ceiling {
                return Err(Failure(StatusCode::FORBIDDEN, "above_operator_level"));
            }
            content.push_str(&format!("\nautonomy:{}", level.label()));
            Some(level)
        }
        None => None,
    };
    if let Some(r) = prior(api, "create", 0, &input.request_id, &content).await? {
        return Ok(response(r));
    }
    admit(api, id, "create", 0, &input.request_id, &content).await?;
    authorize(api, id, "control", None).await?;
    if let Some((key, size)) = size {
        let saved = api.0.storage.set_context_size(&key, size).await;
        saved.map_err(|_| Failure(StatusCode::CONFLICT, "context_not_saved"))?;
    }
    let session = match level {
        Some(level) => api.0.pool.create_with_autonomy(&selection, level).await,
        None => api.0.pool.create(&selection).await,
    }
    .map_err(|_| Failure(StatusCode::CONFLICT, "create_failed"))?;
    if let Some(mode) = mode {
        let saved = api.0.storage.set_session_work_mode(session, mode).await;
        saved.map_err(|_| Failure(StatusCode::CONFLICT, "create_failed"))?;
    }
    let result = json!({"session_id":session.as_i64()});
    finish(api, "create", 0, &input.request_id, &result).await?;
    Ok((StatusCode::CREATED, axum::Json(result)).into_response())
}

pub(super) async fn models(context: ApiRequest) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    authorize(api, id, "read", None).await?;
    let models = api.models().await;
    let selection = api.selection().await;
    let chosen = api.0.storage.context_sizes().await;
    let chosen = chosen.map_err(|_| Failure::internal())?;
    let groups: Vec<_> = models
        .iter()
        .map(|g| {
            let capabilities: std::collections::BTreeMap<_, _> = g.models.iter().map(|id| {
                let model = crate::model_resolution::resolved_model_for_provider_model(
                    Some(&api.0.catalog), &g.provider_id, id,
                );
                let (_, sizes) = crate::model_resolution::context_sizes_for_provider_model(
                    Some(&api.0.catalog), &chosen, &g.provider_id, id, None,
                );
                let mut capability = model.map(|model| json!({"context": model.context_window, "output": model.output_limit,
                    "sizes": crate::server::context::Sizes::new(sizes),
                    "features": model.features, "unverified": model.unverified,
                    "efforts": crate::server::models::efforts(&api.0.catalog, &g.provider_id, id)
                        .iter().map(|level| level.as_str()).collect::<Vec<_>>()})).unwrap_or_else(|| json!({}));
                capability["supports_images"] = crate::model_resolution::model_supports_vision(
                    &api.0.registry, Some(&api.0.catalog), &g.provider_id, id,
                ).into();
                (id, capability)
            }).collect();
            json!({"provider_id": g.provider_id, "label": g.label, "models": g.models, "capabilities": capabilities})
        })
        .collect();
    Ok(response(json!({
        "default": {"provider_id": selection.provider_id,
            "model": crate::server::models::selection_model(&models, &api.0.catalog, &selection.provider_id, &selection.model).unwrap_or(&selection.model)},
        "groups": groups,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeleteHistory {
    request_id: String,
    sessions: Vec<i64>,
    project: bool,
    selected_count: Option<usize>,
}

/// Only an unrestricted workspace operator can remove history. The caller
/// supplies the exact set shown in the confirmation, never a project path.
pub(super) async fn delete_history(
    context: ApiRequest,
    JsonBody(input): JsonBody<DeleteHistory>,
) -> Result<Response> {
    let api = &context.api;
    let id = &context.id;
    request_id(&input.request_id)?;
    let _lock = api.0.mutations.lock().await;
    authorize(api, id, "control", None).await?;
    authorize(api, id, "read", None).await?;
    let ids = &input.sessions;
    // A legacy single-chat request must not silently become a bulk deletion.
    let valid_scope = match input.selected_count {
        Some(n) => !input.project && n > 1 && n == ids.len(),
        None => input.project || ids.len() == 1,
    };
    if !valid_scope || ids.is_empty() || ids.iter().any(|i| *i <= 0) {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_history"));
    }
    let content = serde_json::to_string(&(input.project, ids)).map_err(|_| Failure::internal())?;
    let op = "delete_history";
    if let Some(result) = prior(api, op, 0, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    let changed = || Failure(StatusCode::CONFLICT, "history_changed");
    let mut selected = ids.clone();
    selected.sort_unstable();
    let listed = api
        .0
        .storage
        .api_session_ids(&api.0.root, 0, -1, if input.project { &[] } else { ids })
        .await
        .map_err(|_| Failure::internal())?;
    if selected != listed {
        return Err(changed());
    }
    if !worktrees(api, ids).await?.0.is_empty() {
        return Err(Failure(StatusCode::CONFLICT, "unfinished_worktree"));
    }
    let pool = &api.0.pool;
    let loaded = pool
        .loaded_ids()
        .into_iter()
        .filter(|s| selected.binary_search(&s.as_i64()).is_ok())
        .collect::<Vec<_>>();
    for sid in &loaded {
        if let Some(controller) = pool.get(*sid)
            && controller.is_busy().await
        {
            return Err(Failure(StatusCode::CONFLICT, "session_busy"));
        }
    }
    if api
        .0
        .storage
        .pending_starts(&api.0.root)
        .await
        .map_err(|_| Failure::internal())?
        .iter()
        .any(|q| selected.binary_search(&q.session_id.as_i64()).is_ok())
    {
        return Err(Failure(StatusCode::CONFLICT, "start_queued"));
    }
    admit(api, id, op, 0, &input.request_id, &content).await?;
    for sid in loaded {
        pool.release_idle(sid).await.map_err(pool_failure)?;
    }
    authorize(api, id, "control", None).await?;
    let storage = &api.0.storage;
    let deleted = if input.project {
        storage
            .forget_history(
                &api.0.root,
                ids,
                Some(crate::storage::SessionListScope::All),
            )
            .await
    } else {
        storage.forget_selected_history(&api.0.root, ids).await
    };
    if !deleted.map_err(|_| Failure::internal())? {
        return Err(changed());
    }
    let result = json!({"deleted": ids.len()});
    finish(api, op, 0, &input.request_id, &result).await?;
    Ok(response(result))
}

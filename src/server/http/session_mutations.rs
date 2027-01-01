//! HTTP endpoint handlers.
use super::extract::{MutationKind, SessionRequest};
use super::*;

pub(super) async fn fork(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Checkpoint).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    // A session-only grant must never mint a second session.
    authorize(api, id, "control", None).await?;
    let input: crate::server::controller::ForkRequest = body(req).await?;
    request_id(&input.request_id)?;
    if input.checkpoint_id <= 0 || input.revision.is_empty() || input.revision.len() > 128 {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_checkpoint"));
    }
    let content = serde_json::to_string(&(input.checkpoint_id, &input.revision))
        .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(api, "fork", session, &input.request_id, &content).await? {
        return Ok(response(with_fork_prompt(api, result).await));
    }
    reject_queued(api, sid).await?;
    admit(api, id, "fork", session, &input.request_id, &content).await?;
    authorize(api, id, "control", None).await?;
    let result = loaded(api, sid)?
        .fork(sid, &input, &api.0.root)
        .await
        .map_err(checkpoint_failure)?;
    Ok(response(with_fork_prompt(api, result).await))
}

/// Add the message the fork was made before, which receipts do not store.
async fn with_fork_prompt(api: &Api, mut receipt: Value) -> Value {
    if let Some(fork) = receipt["session_id"].as_i64() {
        match api.0.storage.fork_prompt(SessionId::from_raw(fork)).await {
            Ok(prompt) => receipt["prompt"] = json!(prompt),
            Err(error) => tracing::warn!(%error, "failed to read the forked message"),
        }
    }
    receipt
}

pub(super) async fn rewind(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Checkpoint).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: crate::server::controller::RewindRequest = body(req).await?;
    request_id(&input.request_id)?;
    if input.checkpoint_id <= 0 || input.revision.is_empty() || input.revision.len() > 128 {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_checkpoint"));
    }
    let content = serde_json::to_string(&(input.checkpoint_id, &input.revision, input.mode))
        .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(api, "rewind", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    reject_queued(api, sid).await?;
    admit(api, id, "rewind", session, &input.request_id, &content).await?;
    authorize(api, id, "control", Some(session)).await?;
    let prompt = loaded(api, sid)?
        .rewind(sid, &input)
        .await
        .map_err(checkpoint_failure)?;
    let mut result = json!({"session_id": session, "checkpoint_id": input.checkpoint_id, "mode": input.mode, "state":"rewound"});
    finish(api, "rewind", session, &input.request_id, &result).await?;
    // Removed text belongs in this answer only, not in the saved receipt.
    result["prompt"] = json!(prompt);
    Ok(response(result))
}

async fn save_size(api: &Api, key: &str, size: Option<u32>) -> Result<()> {
    api.0
        .storage
        .set_context_size(key, size)
        .await
        .map(|_| ())
        .map_err(|_| Failure(StatusCode::CONFLICT, "context_not_saved"))
}

pub(super) async fn set_model(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let summary = context.summary;
    let input: ModelMutation = body(req).await?;
    request_id(&input.request_id)?;
    let next = offered(api, &input.provider_id, &input.model).await?;
    let next = with_effort(api, next, input.reasoning.as_deref())?;
    let size = wanted_size(api, &next, input.context_size)?;
    let mut content = format!("{}\n{}", input.provider_id, input.model);
    if input.reload {
        content.push_str("\nreload");
    }
    if let Some(effort) = &input.reasoning {
        content.push_str("\neffort:");
        content.push_str(effort);
    }
    if let Some(size) = input.context_size {
        content.push_str(&format!("\nsize:{size}"));
    }
    if let Some(result) = prior(api, "model", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    admit(api, id, "model", session, &input.request_id, &content).await?;
    authorize(api, id, "control", Some(session)).await?;
    let current = SessionRunSelection {
        provider_id: summary.provider_id,
        model: summary.model,
        reasoning: summary.reasoning,
    };
    let previous = match &size {
        Some((key, size)) => {
            let saved = api.0.storage.context_sizes().await;
            let previous = saved.map_err(|_| Failure::internal())?.get(key).copied();
            save_size(api, key, *size).await?;
            Some((key, previous))
        }
        None => None,
    };
    let switched = if input.reload {
        reload_on_model(api, sid, &current, &next).await
    } else if size.is_some()
        || current.provider_id != next.provider_id
        || current.model != next.model
        || (input.reasoning.is_some() && current.reasoning != next.reasoning)
    {
        switch_model(api, sid, &current, &next).await
    } else {
        Ok(())
    };
    if let Err(failure) = switched {
        // A size that could not be applied is not remembered either.
        if let Some((key, previous)) = previous {
            save_size(api, key, previous).await?;
        }
        return Err(failure);
    }
    // Clients keep their stream across the change, so say what it carries.
    let supports_images = match api.0.pool.get(sid) {
        Some(controller) => controller
            .snapshot()
            .await
            .ok()
            .map(|(control, _)| control.supports_images),
        None => None,
    };
    let result = json!({"session_id": session, "provider_id": next.provider_id, "model": next.model, "reasoning": next.reasoning.as_str(), "supports_images": supports_images});
    finish(api, "model", session, &input.request_id, &result).await?;
    Ok(response(result))
}

pub(super) async fn set_goal(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: GoalMutation = body(req).await?;
    request_id(&input.request_id)?;
    let action = match (input.action.as_str(), input.objective.as_deref()) {
        ("set", Some(objective))
            if !objective.trim().is_empty() && objective.trim().chars().count() <= 16_384 =>
        {
            crate::server::controller::GoalControl::Set(objective.to_owned())
        }
        ("pause", None) => crate::server::controller::GoalControl::Pause,
        ("resume", None) => crate::server::controller::GoalControl::Resume,
        ("clear", None) => crate::server::controller::GoalControl::Clear,
        _ => return Err(Failure(StatusCode::BAD_REQUEST, "invalid_goal_action")),
    };
    let content = serde_json::to_string(&(&input.action, &input.objective))
        .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(api, "goal", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    admit(api, id, "goal", session, &input.request_id, &content).await?;
    authorize(api, id, "control", Some(session)).await?;
    loaded(api, sid)
        .map_err(|_| Failure(StatusCode::CONFLICT, "goal_conflict"))?
        .control_goal(sid, action)
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "goal_conflict"))?;
    let result = json!({"session_id": session, "state": "updated"});
    finish(api, "goal", session, &input.request_id, &result).await?;
    Ok(response(result))
}

pub(super) async fn set_mode(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: ModeChange = body(req).await?;
    request_id(&input.request_id)?;
    let mode = match input.mode {
        ModeName::Coding => crate::server::controller::SessionMode::Coding,
        ModeName::Planning => crate::server::controller::SessionMode::Planning,
    };
    if let Some(result) = prior(api, "mode", session, &input.request_id, mode.as_str()).await? {
        return Ok(response(result));
    }
    admit(api, id, "mode", session, &input.request_id, mode.as_str()).await?;
    authorize(api, id, "control", Some(session)).await?;
    loaded(api, sid)?
        .set_mode(sid, mode)
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "session_busy"))?;
    let result = json!({"session_id": session, "mode": mode.as_str()});
    finish(api, "mode", session, &input.request_id, &result).await?;
    Ok(response(result))
}

pub(super) async fn set_work_mode(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: WorkModeChange = body(req).await?;
    request_id(&input.request_id)?;
    let mode = work_mode(&input.work_mode)?;
    let op = "work_mode";
    if let Some(result) = prior(api, op, session, &input.request_id, mode.as_str()).await? {
        return Ok(response(result));
    }
    admit(api, id, op, session, &input.request_id, mode.as_str()).await?;
    authorize(api, id, "control", Some(session)).await?;
    let changed = match api.0.pool.get(sid) {
        Some(controller) => controller.set_work_mode(sid, mode).await,
        None => api.0.storage.set_session_work_mode(sid, mode).await,
    };
    changed.map_err(|error| {
        if error.is::<crate::server::controller::SessionBusy>() {
            Failure(StatusCode::CONFLICT, "session_busy")
        } else {
            Failure::internal()
        }
    })?;
    let result = json!({"session_id": session, "work_mode": mode.as_str()});
    finish(api, op, session, &input.request_id, &result).await?;
    Ok(response(result))
}

pub(super) async fn ask(context: SessionRequest, req: Request) -> Result<Response> {
    use crate::agent::side_question::SideQuestionError as Refusal;
    // The lock only guards admission: stopping the run must stay possible
    // while the model thinks about this answer.
    drop(context.mutation(MutationKind::Control).await?);
    let input: SideQuestion = body(req).await?;
    let not_loaded = || Failure(StatusCode::CONFLICT, "session_not_loaded");
    let controller = context
        .request
        .api
        .0
        .pool
        .get(context.sid)
        .ok_or_else(not_loaded)?;
    let answer = controller
        .ask(context.sid, &input.question)
        .await
        .ok_or_else(not_loaded)?
        .map_err(|refusal| {
            let status = match refusal {
                Refusal::Empty | Refusal::TooLong => StatusCode::BAD_REQUEST,
                Refusal::Busy | Refusal::NotReady | Refusal::Budget | Refusal::Stopped => {
                    StatusCode::CONFLICT
                }
                Refusal::NoAnswer | Refusal::Provider(_) => StatusCode::BAD_GATEWAY,
                Refusal::TimedOut => StatusCode::GATEWAY_TIMEOUT,
            };
            Failure(status, refusal.code())
        })?;
    Ok(response(
        json!({"session_id": context.sid.as_i64(), "answer": answer}),
    ))
}

pub(super) async fn rename(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: TitleChange = body(req).await?;
    request_id(&input.request_id)?;
    let title = crate::tool::set_session_title::user_session_title(&input.title)
        .map_err(|_| Failure(StatusCode::BAD_REQUEST, "invalid_title"))?;
    let op = "title";
    if let Some(result) = prior(api, op, session, &input.request_id, &title).await? {
        return Ok(response(result));
    }
    admit(api, id, op, session, &input.request_id, &title).await?;
    authorize(api, id, "control", Some(session)).await?;
    api.0
        .storage
        .rename_session(sid, &title)
        .await
        .map_err(|_| Failure::internal())?;
    let result = json!({"session_id": session, "title": title});
    finish(api, op, session, &input.request_id, &result).await?;
    Ok(response(result))
}

pub(super) async fn set_task_status(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: TaskStatus = body(req).await?;
    request_id(&input.request_id)?;
    use crate::plan::PlanTaskStatus;
    let status = match (input.done, input.status) {
        (Some(done), None) => {
            if done {
                PlanTaskStatus::Done
            } else {
                PlanTaskStatus::Todo
            }
        }
        (None, Some(status)) => status,
        _ => return Err(Failure(StatusCode::BAD_REQUEST, "invalid_task_status")),
    };
    let content = serde_json::to_string(&(input.revision, input.phase, input.index, status))
        .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(api, "plan_task", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    admit(api, id, "plan_task", session, &input.request_id, &content).await?;
    authorize(api, id, "control", Some(session)).await?;
    use crate::server::controller::TaskToggle;
    let revision = match loaded(api, sid)?
        .set_task_status(sid, input.revision, input.phase, input.index, status)
        .await
        .map_err(|_| Failure::internal())?
    {
        TaskToggle::Updated(revision) => revision,
        TaskToggle::Stale(_) => return Err(Failure(StatusCode::CONFLICT, "plan_changed")),
        TaskToggle::NoTask => return Err(Failure(StatusCode::BAD_REQUEST, "invalid_task")),
    };
    let result = json!({"session_id": session, "revision": revision, "done": status == PlanTaskStatus::Done, "status":status});
    finish(api, "plan_task", session, &input.request_id, &result).await?;
    Ok(response(result))
}

pub(super) async fn review(context: SessionRequest, req: Request, kind: &str) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let (request, audit, prompt, display, files, comments) = if kind == "fixes" {
        let input: ReviewFixes = body(req).await?;
        let (prompt, display, files) = input.messages()?;
        let comments = review_sources(input.comments.into_iter().map(|c| {
            let location = c.location();
            (c.source, c.intent, location, c.text, c.code)
        }))?;
        (
            input.request_id,
            "review_fixes",
            prompt,
            display,
            files,
            comments,
        )
    } else {
        let input: ReviewQuestions = body(req).await?;
        let (prompt, display) = input.messages()?;
        (
            input.request_id,
            "review_questions",
            prompt,
            display,
            Vec::new(),
            review_sources(
                input
                    .questions
                    .into_iter()
                    .map(|q| (q.source, ReviewIntent::Ask, q.location, q.text, q.code)),
            )?,
        )
    };
    request_id(&request)?;
    refresh_policy(api).await?;
    api.0
        .storage
        .api_audit(
            Some(&id.token.id),
            Some(session),
            None,
            &id.request,
            audit,
            "admit",
        )
        .await
        .map_err(|_| Failure::internal())?;
    authorize(api, id, "control", Some(session)).await?;
    let command = loaded(api, sid)?
        .admit_message(
            sid,
            &request,
            &prompt,
            crate::server::controller::MessageIntent::Review {
                display: &display,
                files: &files,
                comments: &comments,
            },
            Vec::new(),
        )
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "message_conflict"))?;
    Ok((
        StatusCode::ACCEPTED,
        axum::Json(json!({
            "run_id":command.run_id, "state":command.state
        })),
    )
        .into_response())
}

pub(super) async fn comment_plan(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: PlanCommentRequest = body(req).await?;
    request_id(&input.request_id)?;
    if !input.comment.is_valid() {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_plan_comment"));
    }
    api.0
        .storage
        .api_audit(
            Some(&id.token.id),
            Some(session),
            None,
            &id.request,
            "plan_comment",
            "admit",
        )
        .await
        .map_err(|_| Failure::internal())?;
    authorize(api, id, "control", Some(session)).await?;
    use crate::server::controller::PlanCommentResult;
    let command = match loaded(api, sid)?
        .comment_plan(sid, &input.request_id, &input.comment)
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "comment_conflict"))?
    {
        PlanCommentResult::Sent(command) => command,
        PlanCommentResult::Busy => {
            return Err(Failure(StatusCode::CONFLICT, "session_busy"));
        }
        PlanCommentResult::Stale => {
            return Err(Failure(StatusCode::CONFLICT, "plan_changed"));
        }
        PlanCommentResult::Invalid => {
            return Err(Failure(StatusCode::BAD_REQUEST, "invalid_plan_selection"));
        }
    };
    Ok((
        StatusCode::ACCEPTED,
        axum::Json(json!({"run_id":command.run_id,"state":command.state,"mode":"planning"})),
    )
        .into_response())
}

pub(super) async fn split_goal(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Admission).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let input: SplitGoalRequest = body(req).await?;
    request_id(&input.request_id)?;
    let goal = input.goal.trim();
    if goal.is_empty() {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_goal"));
    }
    authorize(api, id, "control", Some(sid.as_i64())).await?;
    let command = loaded(api, sid)?
        .split_goal(sid, &input.request_id, goal)
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "start_conflict"))?
        .ok_or(Failure(StatusCode::CONFLICT, "session_busy"))?;
    Ok((
        StatusCode::ACCEPTED,
        axum::Json(json!({"run_id":command.run_id,"state":command.state,"mode":"planning"})),
    )
        .into_response())
}

pub(super) async fn save_plan(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    authorize(api, id, "control", None).await?;
    let input: SavePlanRequest = body(req).await?;
    request_id(&input.request_id)?;
    let content = input.revision.to_string();
    if let Some(result) = prior(api, "plan_save", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    admit(api, id, "plan_save", session, &input.request_id, &content).await?;
    authorize(api, id, "control", None).await?;
    use crate::server::controller::PlanSave;
    let saved = match loaded(api, sid)?.save_plan(sid, input.revision).await {
        Ok(PlanSave::Saved(saved)) => saved,
        Ok(PlanSave::Stale) => return Err(Failure(StatusCode::CONFLICT, "plan_changed")),
        Ok(PlanSave::Empty) => return Err(Failure(StatusCode::BAD_REQUEST, "empty_plan")),
        Err(error) if error.is::<crate::storage::PlanSaveRolledBack>() => {
            return Err(Failure(StatusCode::CONFLICT, "plan_not_saved"));
        }
        Err(_) => return Err(Failure::internal()),
    };
    let result = json!({"saved_plan": saved_plan_summary(&saved), "revision": input.revision});
    finish(api, "plan_save", session, &input.request_id, &result).await?;
    Ok(response(result))
}

pub(super) async fn start_plan(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Admission).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: StartPlanRequest = body(req).await?;
    request_id(&input.request_id)?;
    authorize(api, id, "control", Some(session)).await?;
    use crate::server::controller::{PlanExtent, StartPlan};
    let extent = match (input.phase, input.parallel) {
        (None, false) => PlanExtent::Whole,
        (Some(phase), false) => PlanExtent::Phase(phase),
        (None, true) => PlanExtent::Parallel,
        (Some(_), true) => return Err(Failure(StatusCode::BAD_REQUEST, "invalid_phase")),
    };
    let command = match loaded(api, sid)?
        .start_plan(sid, &input.request_id, extent)
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "start_conflict"))?
    {
        StartPlan::Started(command) => command,
        StartPlan::Busy => return Err(Failure(StatusCode::CONFLICT, "session_busy")),
        StartPlan::NoPlan => return Err(Failure(StatusCode::CONFLICT, "no_plan")),
        StartPlan::NoPhase => {
            return Err(Failure(StatusCode::BAD_REQUEST, "invalid_phase"));
        }
        StartPlan::NotParallel => {
            return Err(Failure(StatusCode::CONFLICT, "plan_not_parallel"));
        }
    };
    Ok((
        StatusCode::ACCEPTED,
        axum::Json(json!({"run_id":command.run_id,"state":command.state,"mode":"coding"})),
    )
        .into_response())
}

pub(super) async fn resume_or_interrupt(
    context: SessionRequest,
    req: Request,
    op: &str,
) -> Result<Response> {
    let _lock = context
        .mutation(if op == "resume" {
            MutationKind::Admission
        } else {
            MutationKind::Control
        })
        .await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let summary = context.summary;
    let input: ResumeOrInterrupt = body(req).await?;
    request_id(&input.request_id)?;
    if (op == "interrupt" && input.isolation.is_some())
        || (op == "resume" && input.run_id.is_some())
    {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_json"));
    }
    let (isolation, content) = match input.isolation {
        Some(ResumeIsolation::Worktree) => (crate::server::pool::Isolation::Worktree, "worktree"),
        Some(ResumeIsolation::Checkout) => (crate::server::pool::Isolation::Checkout, "checkout"),
        None => (
            crate::server::pool::Isolation::Auto,
            input.run_id.as_deref().unwrap_or_default(),
        ),
    };
    authorize(api, id, "control", Some(session)).await?;
    if let Some(r) = prior(api, op, session, &input.request_id, content).await? {
        return Ok(response(r));
    }
    admit(api, id, op, session, &input.request_id, content).await?;
    authorize(api, id, "control", Some(session)).await?;
    if op == "resume" {
        // Loading never cancels another session's work: only idle
        // sessions are released to make room.
        let selection = SessionRunSelection {
            provider_id: summary.provider_id,
            model: summary.model,
            reasoning: summary.reasoning,
        };
        api.0
            .pool
            .resume_in(sid, &selection, isolation)
            .await
            .map_err(pool_failure)?;
    } else {
        loaded(api, sid)
            .map_err(|_| Failure(StatusCode::CONFLICT, "interrupt_conflict"))?
            .interrupt_run(sid, input.run_id.as_deref())
            .await
            .map_err(|_| Failure(StatusCode::CONFLICT, "interrupt_conflict"))?;
    }
    let result = json!({"session_id":session,"state":if op=="resume" {"resumed"} else {"cancellation_requested"}});
    finish(api, op, session, &input.request_id, &result).await?;
    Ok(response(result))
}

pub(super) async fn respond(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let request = context.path.interaction.as_deref().unwrap_or_default();
    let pending = request
        .parse::<u64>()
        .map_err(|_| Failure(StatusCode::BAD_REQUEST, "invalid_interaction"))?;
    let input: Answer = body(req).await?;
    request_id(&input.request_id)?;
    authorize(api, id, "respond", Some(session)).await?;
    let content = serde_json::to_string(&(&input.run_id, pending, &input.answer))
        .map_err(|_| Failure::internal())?;
    let operation = format!("interaction:{pending}");
    if let Some(result) = prior(api, &operation, session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    let outcome = input
        .answer
        .outcome()
        .map_err(|_| Failure(StatusCode::BAD_REQUEST, "invalid_decision"))?;
    // Durable request identity does not bypass the engine's single-use gate.
    admit(api, id, &operation, session, &input.request_id, &content).await?;
    api.0
        .storage
        .api_audit(
            Some(&id.token.id),
            Some(session),
            Some(&input.run_id),
            &id.request,
            "interaction",
            "respond",
        )
        .await
        .map_err(|_| Failure::internal())?;
    authorize(api, id, "respond", Some(session)).await?;
    loaded(api, sid)
        .map_err(|_| Failure(StatusCode::CONFLICT, "stale_interaction"))?
        .respond(sid, &input.run_id, pending, outcome)
        .await
        .map_err(|_| Failure(StatusCode::CONFLICT, "stale_interaction"))?;
    let result = json!({"state":"resolved"});
    finish(api, &operation, session, &input.request_id, &result).await?;
    Ok(response(result))
}

/// `POST /sessions/{id}/checks`: the project's own test or build commands, run
/// once with the session's permissions and reported without a model turn.
pub(super) async fn run_checks(context: SessionRequest, req: Request) -> Result<Response> {
    use crate::server::controller::{ChecksRefused, SessionBusy};
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: ChecksMutation = body(req).await?;
    request_id(&input.request_id)?;
    require_trust(api).await?;
    refresh_policy(api).await?;
    api.0
        .storage
        .api_audit(
            Some(&id.token.id),
            Some(session),
            None,
            &id.request,
            "checks",
            "admit",
        )
        .await
        .map_err(|_| Failure::internal())?;
    authorize(api, id, "control", Some(session)).await?;
    let command = loaded(api, sid)?
        .run_checks(sid, &input.request_id, input.kind)
        .await
        .map_err(|error| {
            Failure(
                StatusCode::CONFLICT,
                match error.downcast_ref::<ChecksRefused>() {
                    Some(ChecksRefused::Unavailable) => "checks_unavailable",
                    Some(ChecksRefused::PlanMode) => "checks_need_coding_agent",
                    None if error.is::<SessionBusy>() => "session_busy",
                    None => "message_conflict",
                },
            )
        })?;
    Ok((
        StatusCode::ACCEPTED,
        axum::Json(json!({"run_id":command.run_id, "state":command.state})),
    )
        .into_response())
}

/// `POST /sessions/{id}/finish`: one commit of exactly the files the user chose.
pub(super) async fn finish_commit(context: SessionRequest, req: Request) -> Result<Response> {
    use crate::finish::{CommitRequest, Destination};
    let lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    // A commit can hold any file in the checkout, not just this session's.
    authorize(api, id, "control", None).await?;
    let input: FinishMutation = body(req).await?;
    request_id(&input.request_id)?;
    let content =
        serde_json::to_string(&(&input.revision, &input.files, &input.message, &input.branch))
            .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(api, "finish", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    require_trust(api).await?;
    admit(api, id, "finish", session, &input.request_id, &content).await?;
    authorize(api, id, "control", None).await?;
    // Hooks can run for minutes. The pool allows one commit at a time, so
    // other agents' requests need not wait behind this one.
    drop(lock);
    let commit = CommitRequest {
        revision: input.revision,
        files: input.files,
        message: input.message,
        destination: input.branch.map_or(Destination::Current, Destination::New),
    };
    let receipt = match api.0.pool.finish(sid, &commit).await {
        Ok(receipt) => receipt,
        Err(error) => return finish_refusal(error, "finish_failed", &id.request),
    };
    let mut result = serde_json::to_value(receipt).map_err(|_| Failure::internal())?;
    result["session_id"] = json!(session);
    finish(api, "finish", session, &input.request_id, &result).await?;
    Ok(response(result))
}

/// `POST /sessions/{id}/publish`: the only request that sends anything to a
/// remote. It carries the revision of the destination the user was shown.
pub(super) async fn publish(context: SessionRequest, req: Request) -> Result<Response> {
    let lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    // The branch can hold more than this session's commits.
    authorize(api, id, "control", None).await?;
    let input: PublishMutation = body(req).await?;
    request_id(&input.request_id)?;
    let content =
        serde_json::to_string(&(&input.revision, &input.branch, &input.title, &input.body))
            .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(api, "publish", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    require_trust(api).await?;
    admit(api, id, "publish", session, &input.request_id, &content).await?;
    authorize(api, id, "control", None).await?;
    // Pre-push hooks and the network can take minutes.
    drop(lock);
    let request = crate::finish::PublishRequest {
        revision: input.revision,
        branch: input.branch,
        title: input.title,
        body: input.body,
    };
    let receipt = match api.0.pool.publish(sid, &request).await {
        Ok(receipt) => receipt,
        Err(error) => return finish_refusal(error, "publish_failed", &id.request),
    };
    let mut result = serde_json::to_value(receipt).map_err(|_| Failure::internal())?;
    result["session_id"] = json!(session);
    finish(api, "publish", session, &input.request_id, &result).await?;
    Ok(response(result))
}

/// What Git, a hook, GitHub or the check said is the answer.
pub(super) fn finish_refusal(
    error: PoolError,
    failed: &'static str,
    request: &str,
) -> Result<Response> {
    use crate::finish::FinishError;
    let (status, code, detail) = match error {
        PoolError::Finish(FinishError::Changed) => {
            return Err(Failure(StatusCode::CONFLICT, "changes_moved"));
        }
        PoolError::Finish(FinishError::Invalid(reason)) => {
            (StatusCode::BAD_REQUEST, "invalid_finish", reason)
        }
        PoolError::Finish(FinishError::Git(error)) | PoolError::Failed(error) => {
            (StatusCode::CONFLICT, failed, format!("{error:#}"))
        }
        error => return Err(pool_failure(error)),
    };
    let reason = crate::redact::redact(&detail);
    Ok(error_with(status, code, &reason, request))
}

pub(super) async fn land_worktree(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: WorktreeMutation = body(req).await?;
    request_id(&input.request_id)?;
    let landing = Landing::parse(&input.action)
        .ok_or(Failure(StatusCode::BAD_REQUEST, "invalid_worktree_action"))?;
    if let Some(result) = prior(api, "worktree", session, &input.request_id, &input.action).await? {
        return Ok(response(result));
    }
    admit(
        api,
        id,
        "worktree",
        session,
        &input.request_id,
        &input.action,
    )
    .await?;
    authorize(api, id, "control", Some(session)).await?;
    let message = match api.0.pool.land(sid, landing).await {
        Ok(message) => message,
        Err(PoolError::Failed(error)) => {
            // Git's reason (a conflict names the files) is the answer.
            let detail = format!("{error:#}");
            let reason = crate::redact::redact(&detail);
            return Ok(error_with(
                StatusCode::CONFLICT,
                "worktree_failed",
                &reason,
                &id.request,
            ));
        }
        Err(error) => return Err(pool_failure(error)),
    };
    let result = json!({"session_id": session, "action": input.action, "message": message});
    finish(api, "worktree", session, &input.request_id, &result).await?;
    Ok(response(result))
}

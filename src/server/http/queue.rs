//! Durable first-message queue endpoints.
use super::extract::SessionRequest;
use super::*;

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct QueueAdmissionGate(pub(crate) tokio::sync::Barrier);

pub(super) async fn enqueue(context: SessionRequest, req: Request) -> Result<Response> {
    let api = &context.request.api;
    let id = &context.request.id;
    let session = context.sid;
    let storage = &api.0.storage;
    let summary = &context.summary;
    #[cfg(test)]
    let admission_gate = req.extensions().get::<Arc<QueueAdmissionGate>>().cloned();
    let input: QueueStart = body(req).await?;
    request_id(&input.request_id)?;
    if input.text.len() > BODY_LIMIT {
        return Err(Failure(StatusCode::PAYLOAD_TOO_LARGE, "body_limit"));
    }
    if input.text.trim().is_empty() && (input.goal || input.images.is_empty()) {
        return Err(Failure(StatusCode::BAD_REQUEST, "empty_message"));
    }
    if input.goal && input.text.trim().chars().count() > 16_384 {
        return Err(Failure(StatusCode::BAD_REQUEST, "invalid_goal_action"));
    }
    // Decode under the shared limiter before taking the workspace write
    // lock. SessionRequest authorized the body. Recheck before admission.
    let images = match prepare_uploads(input.images).await? {
        Ok(images) => images,
        Err(error) => {
            return Ok(error_with(
                StatusCode::BAD_REQUEST,
                "invalid_images",
                &error.to_string(),
                &id.request,
            ));
        }
    };
    #[cfg(test)]
    if let Some(gate) = admission_gate {
        // Tell the test we hold the captured selection, then wait for its mutation.
        gate.0.wait().await;
        gate.0.wait().await;
    }
    let _lock = api.0.mutations.lock().await;
    authorize(api, id, "control", Some(session.as_i64())).await?;
    let ceiling = refresh_policy(api).await?;
    let spec = crate::server::queue::StartSpec {
        text: input.text,
        images: images.iter().map(|image| image.reference.clone()).collect(),
        goal: input.goal,
        mode: input.mode,
        isolation: input.isolation,
        max_autonomy: input.max_autonomy,
        selection: SessionRunSelection {
            provider_id: summary.provider_id.clone(),
            model: summary.model.clone(),
            reasoning: summary.reasoning,
        },
    };
    let maximum = spec
        .maximum()
        .map_err(|_| Failure(StatusCode::BAD_REQUEST, "unknown_level"))?;
    if maximum > ceiling {
        return Err(Failure(StatusCode::FORBIDDEN, "above_operator_level"));
    }
    let content = serde_json::to_string(&spec).map_err(|_| Failure::internal())?;
    if let Some(result) = prior(
        api,
        "queue_start",
        session.as_i64(),
        &input.request_id,
        &content,
    )
    .await?
    {
        return Ok(response(result));
    }
    // Reading the request and decoding images can overlap a model change.
    // Keep an existing receipt authoritative, but never redirect a new upload
    // to a selection the caller did not start with.
    let current = storage
        .session_summary(session)
        .await
        .map_err(|_| Failure::internal())?
        .filter(|current| current.project_path == api.0.root)
        .ok_or(Failure(StatusCode::NOT_FOUND, "not_found"))?;
    if current.provider_id != spec.selection.provider_id
        || current.model != spec.selection.model
        || current.reasoning != spec.selection.reasoning
    {
        return Err(Failure(StatusCode::CONFLICT, "session_changed"));
    }
    if !images.is_empty()
        && !crate::model_resolution::model_supports_vision(
            &api.0.registry,
            Some(&api.0.catalog),
            &summary.provider_id,
            &summary.model,
        )
    {
        return Ok(error_with(
            StatusCode::CONFLICT,
            "image_model_unsupported",
            &crate::server::images::UnsupportedModel.to_string(),
            &id.request,
        ));
    }
    if !storage
        .start_queue_is_fresh(session)
        .await
        .map_err(|_| Failure::internal())?
        || storage
            .current_goal(session)
            .await
            .map_err(|_| Failure::internal())?
            .is_some()
        || storage
            .queued_start(&api.0.root, session)
            .await
            .map_err(|_| Failure::internal())?
            .is_some_and(|entry| entry.state != "cancelled")
    {
        return Err(Failure(StatusCode::CONFLICT, "queue_conflict"));
    }
    if storage
        .pending_starts(&api.0.root)
        .await
        .map_err(|_| Failure::internal())?
        .len()
        >= 100
    {
        return Err(Failure(StatusCode::TOO_MANY_REQUESTS, "queue_full"));
    }
    let entry = crate::storage::QueuedStartRecord {
        id: auth::random_id().map_err(|_| Failure::internal())?,
        session_id: session,
        payload_json: content.clone(),
        token_digest: id.digest.clone(),
        queued_at_ms: crate::util::time::now_ms(),
        state: "queued".into(),
        reason: None,
        run_id: None,
    };
    admit(
        api,
        id,
        "queue_start",
        session.as_i64(),
        &input.request_id,
        &content,
    )
    .await?;
    storage
        .insert_queued_start(&api.0.root, &entry, &images)
        .await
        .map_err(|_| Failure::internal())?;
    let result = crate::server::queue::project(&entry).map_err(|_| Failure::internal())?;
    finish(
        api,
        "queue_start",
        session.as_i64(),
        &input.request_id,
        &result,
    )
    .await?;
    api.0.pool.queue.wake.notify_one();
    Ok((StatusCode::ACCEPTED, axum::Json(result)).into_response())
}
#[derive(Debug, Clone, Copy)]
enum QueueOperation {
    Cancel,
    Release,
}

pub(super) async fn cancel(context: SessionRequest, req: Request) -> Result<Response> {
    settle(context, req, QueueOperation::Cancel).await
}
pub(super) async fn release(context: SessionRequest, req: Request) -> Result<Response> {
    settle(context, req, QueueOperation::Release).await
}
async fn settle(
    context: SessionRequest,
    req: Request,
    operation: QueueOperation,
) -> Result<Response> {
    let api = &context.request.api;
    let id = &context.request.id;
    let session = context.sid;
    let _lock = api.0.mutations.lock().await;
    authorize(api, id, "control", Some(session.as_i64())).await?;
    let ceiling = refresh_policy(api).await?;
    let storage = &api.0.storage;
    let cancel = matches!(operation, QueueOperation::Cancel);
    let release = matches!(operation, QueueOperation::Release);
    let input: QueueAction = body(req).await?;
    request_id(&input.request_id)?;
    let operation = if cancel {
        "queue_cancel"
    } else {
        "queue_release"
    };
    let content = serde_json::to_string(&(&input.queue_id, &input.max_autonomy))
        .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(
        api,
        operation,
        session.as_i64(),
        &input.request_id,
        &content,
    )
    .await?
    {
        return Ok(response(result));
    }
    let entry = storage
        .queued_start(&api.0.root, session)
        .await
        .map_err(|_| Failure::internal())?
        .filter(|entry| entry.id == input.queue_id)
        .ok_or(Failure(StatusCode::CONFLICT, "queue_changed"))?;
    if !matches!(entry.state.as_str(), "queued" | "held") {
        return Err(Failure(StatusCode::CONFLICT, "queue_changed"));
    }
    if release && entry.state != "held" {
        return Err(Failure(StatusCode::CONFLICT, "queue_changed"));
    }
    let mut spec: crate::server::queue::StartSpec =
        serde_json::from_str(&entry.payload_json).map_err(|_| Failure::internal())?;
    if release {
        let value = input
            .max_autonomy
            .as_deref()
            .ok_or(Failure(StatusCode::BAD_REQUEST, "unknown_level"))?;
        let maximum = crate::tool::ApprovalLevel::parse(value)
            .filter(|level| level.label() == value)
            .ok_or(Failure(StatusCode::BAD_REQUEST, "unknown_level"))?;
        if maximum > ceiling {
            return Err(Failure(StatusCode::FORBIDDEN, "above_operator_level"));
        }
        let level = storage
            .session_approval_level(session)
            .await
            .map_err(|_| Failure::internal())?
            .unwrap_or(api.0.autonomy.level())
            .min(ceiling);
        if level > maximum {
            return Err(Failure(StatusCode::CONFLICT, "autonomy_changed"));
        }
        spec.max_autonomy = maximum.label().to_owned();
    }
    admit(
        api,
        id,
        operation,
        session.as_i64(),
        &input.request_id,
        &content,
    )
    .await?;
    if cancel {
        storage
            .cancel_queued_start(&entry.id, session, &spec.images)
            .await
            .map_err(|_| Failure::internal())?;
    } else {
        storage
            .release_queued_start(
                &entry.id,
                &serde_json::to_string(&spec).map_err(|_| Failure::internal())?,
                &id.digest,
            )
            .await
            .map_err(|_| Failure::internal())?;
    }
    let result = json!({"session_id": session.as_i64(), "queue_id": entry.id, "state": if cancel {"cancelled"} else {"queued"}});
    finish(api, operation, session.as_i64(), &input.request_id, &result).await?;
    api.0.pool.queue.wake.notify_one();
    Ok(response(result))
}

//! Reading and editing what a session sends to the model.
use super::extract::{MutationKind, SessionRequest};
use super::*;
use crate::server::controller::{ContextEdit, ContextEditOutcome, SessionBusy};

/// `POST /sessions/{id}/context`: the wanted state of one row, or a rewrite
/// of the whole conversation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextMutation {
    request_id: String,
    action: ContextAction,
    #[serde(default)]
    item: Option<String>,
    #[serde(default)]
    on: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum ContextAction {
    Pin,
    Shorten,
    LeaveOut,
    Restore,
    Compact,
}

pub(super) async fn get(context: SessionRequest) -> Result<Response> {
    let api = &context.request.api;
    let controller = loaded(api, context.sid)?;
    let view = controller
        .context_view(context.sid)
        .await
        .ok_or(Failure(StatusCode::CONFLICT, "session_not_loaded"))?;
    Ok(response(
        json!({"session_id": context.sid.as_i64(), "context": view}),
    ))
}

pub(super) async fn edit(context: SessionRequest, req: Request) -> Result<Response> {
    let _lock = context.mutation(MutationKind::Control).await?;
    let api = &context.request.api;
    let id = &context.request.id;
    let sid = context.sid;
    let session = sid.as_i64();
    let input: ContextMutation = body(req).await?;
    request_id(&input.request_id)?;
    let invalid = || Failure(StatusCode::BAD_REQUEST, "invalid_context_action");
    let edit = match (input.action, input.item.as_deref(), input.on) {
        (ContextAction::Pin, Some(_), Some(on)) => Some(ContextEdit::Pin(on)),
        (ContextAction::Shorten, Some(_), Some(on)) => Some(ContextEdit::Shorten(on)),
        (ContextAction::LeaveOut, Some(_), Some(on)) => Some(ContextEdit::LeaveOut(on)),
        (ContextAction::Restore, Some(_), None) => Some(ContextEdit::Restore),
        (ContextAction::Compact, None, None) => None,
        _ => return Err(invalid()),
    };
    if input.item.as_ref().is_some_and(|item| item.len() > 512) {
        return Err(invalid());
    }
    let content = serde_json::to_string(&(input.action, &input.item, input.on))
        .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(api, "context", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    let controller = loaded(api, sid)?;
    admit(api, id, "context", session, &input.request_id, &content).await?;
    authorize(api, id, "control", Some(session)).await?;
    match (edit, input.item.as_deref()) {
        (Some(edit), Some(item)) => {
            let outcome = controller
                .edit_context(sid, item, edit)
                .await
                .map_err(context_failure)?;
            if outcome == ContextEditOutcome::Refused {
                return Err(Failure(StatusCode::CONFLICT, "context_item_changed"));
            }
        }
        _ => controller.compact(sid).await.map_err(context_failure)?,
    }
    let view = controller.context_view(sid).await;
    let result = json!({"session_id": session, "compacting": edit.is_none(), "context": view});
    finish(api, "context", session, &input.request_id, &result).await?;
    Ok(response(result))
}

fn context_failure(error: anyhow::Error) -> Failure {
    if error.is::<SessionBusy>() {
        return Failure(StatusCode::CONFLICT, "session_busy");
    }
    tracing::warn!(error = %crate::redact::redact(&format!("{error:#}")), "context not changed");
    Failure(StatusCode::CONFLICT, "context_not_saved")
}

//! Reading and editing what a session sends to the model.
use super::extract::{MutationKind, SessionRequest};
use super::*;
use crate::context_view::ContextEdit;
use crate::server::controller::{ContextEditOutcome, SessionBusy};

/// Rows one request may change.
const MAX_ITEMS: usize = 200;

/// `POST /sessions/{id}/context`: the wanted state of some rows, or a rewrite
/// of the whole conversation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextMutation {
    request_id: String,
    action: ContextAction,
    #[serde(default)]
    items: Vec<String>,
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
    let edit = match (input.action, input.on) {
        (ContextAction::Pin, Some(on)) => Some(ContextEdit::Pin(on)),
        (ContextAction::Shorten, Some(on)) => Some(ContextEdit::Shorten(on)),
        (ContextAction::LeaveOut, Some(on)) => Some(ContextEdit::LeaveOut(on)),
        (ContextAction::Restore, None) => Some(ContextEdit::Restore),
        (ContextAction::Compact, None) => None,
        _ => return Err(invalid()),
    };
    // Every action but `compact` names its rows.
    if input.items.is_empty() == edit.is_some()
        || input.items.len() > MAX_ITEMS
        || input.items.iter().any(|item| item.len() > 512)
    {
        return Err(invalid());
    }
    let content = serde_json::to_string(&(input.action, &input.items, input.on))
        .map_err(|_| Failure::internal())?;
    if let Some(result) = prior(api, "context", session, &input.request_id, &content).await? {
        return Ok(response(result));
    }
    let controller = loaded(api, sid)?;
    admit(api, id, "context", session, &input.request_id, &content).await?;
    authorize(api, id, "control", Some(session)).await?;
    let changed = match edit {
        Some(edit) => match controller
            .edit_context(sid, &input.items, edit)
            .await
            .map_err(context_failure)?
        {
            ContextEditOutcome::Applied(changed) => changed,
            ContextEditOutcome::Refused => {
                return Err(Failure(StatusCode::CONFLICT, "context_item_changed"));
            }
        },
        None => {
            controller.compact(sid).await.map_err(context_failure)?;
            Vec::new()
        }
    };
    let view = controller.context_view(sid).await;
    let result = json!({
        "session_id": session,
        "compacting": edit.is_none(),
        "changed": changed,
        "context": view,
    });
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

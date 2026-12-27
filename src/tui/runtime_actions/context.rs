//! Context runtime actions.

use super::*;
use crate::tui::event::ContextAction;

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let tasks = &mut *context.tasks;
    let deps = &context.deps;
    match action {
        AppAction::Context(ContextAction::OpenContextModal) => {
            open_context_modal_with_preview(app, deps.agent.clone(), tasks.is_busy(), true).await;
        }
        AppAction::Context(ContextAction::ContextPinSelected) => {
            apply_context_control_action(app, deps.agent.clone(), ContextControlAction::TogglePin)
                .await;
        }
        AppAction::Context(ContextAction::ContextDropSelected) => {
            apply_context_control_action(
                app,
                deps.agent.clone(),
                ContextControlAction::ToggleDropNextTurn,
            )
            .await;
        }
        AppAction::Context(ContextAction::ContextStubSelected) => {
            apply_context_control_action(app, deps.agent.clone(), ContextControlAction::ToggleStub)
                .await;
        }
        AppAction::Context(ContextAction::ContextRestoreSelected) => {
            apply_context_control_action(
                app,
                deps.agent.clone(),
                ContextControlAction::RestoreSummarySource,
            )
            .await;
        }
        AppAction::Context(ContextAction::ContextUndo) => {
            undo_context_edit(app, deps.agent.clone()).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}

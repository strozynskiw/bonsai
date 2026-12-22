//! Mcp runtime actions.

use super::*;
use crate::tui::event::{ModalAction, ModalControlAction};

pub(super) async fn toggle_selected_mcp_server(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some((server, state, cursor)) = selected_mcp_server(app) else {
        return;
    };
    // Space flips the *persistent* state, matching the skills manager: the
    // server is not loaded at all on the next launch. `/mcp disable <server>
    // --session` remains the ephemeral variant.
    let request = if state == McpServerStateKind::Disabled {
        McpCommandRequest::Enable(server.clone())
    } else {
        McpCommandRequest::Disable {
            server: server.clone(),
            session_only: false,
        }
    };
    run_mcp_modal_command(app, deps, request, server, cursor).await;
}

pub(super) async fn reload_selected_mcp_server(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some((server, _state, cursor)) = selected_mcp_server(app) else {
        return;
    };
    run_mcp_modal_command(
        app,
        deps,
        McpCommandRequest::Reload(server.clone()),
        server,
        cursor,
    )
    .await;
}

pub(super) async fn authorize_selected_mcp_server(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
) {
    let Some((server, _state, _cursor)) = selected_mcp_server(app) else {
        return;
    };
    let persistence = app.credential_persistence;
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    let (hub, extensions, layers) = {
        let agent = deps.agent.lock().await;
        (
            agent.mcp_hub().cloned(),
            agent.extensions().clone(),
            agent.config().layers.clone(),
        )
    };
    let request = McpCommandRequest::Auth {
        server,
        persistence: Some(persistence),
    };
    let surface = crate::commands::McpSurface {
        hub: hub.as_deref(),
        extensions: extensions.as_ref(),
        layers: &layers,
    };
    match apply_mcp_command(request, surface).await {
        Ok(message) => push_command_message(app, CommandOutputKind::Status, &message),
        Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
    }
}

pub(super) fn selected_mcp_server(app: &AppState) -> Option<(String, McpServerStateKind, usize)> {
    let ModalKind::Manager(crate::tui::event::ManagerModal::McpServers { rows, cursor }) =
        app.modal.as_ref()?
    else {
        return None;
    };
    let cursor = (*cursor).min(rows.len().saturating_sub(1));
    let row = rows.get(cursor)?;
    Some((row.name.clone(), row.state, cursor))
}

pub(super) async fn run_mcp_modal_command(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
    request: McpCommandRequest,
    selected_server: String,
    fallback_cursor: usize,
) {
    let (hub, extensions, layers) = {
        let agent = deps.agent.lock().await;
        (
            agent.mcp_hub().cloned(),
            agent.extensions().clone(),
            agent.config().layers.clone(),
        )
    };
    let surface = crate::commands::McpSurface {
        hub: hub.as_deref(),
        extensions: extensions.as_ref(),
        layers: &layers,
    };
    let result = apply_mcp_command(request, surface).await;
    match result {
        Ok(message) => push_command_message(app, CommandOutputKind::Status, &message),
        Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
    }
    refresh_mcp_servers_modal(app, extensions.as_ref(), &selected_server, fallback_cursor);
}

pub(super) fn refresh_mcp_servers_modal(
    app: &mut AppState,
    extensions: &crate::extension::status::ExtensionRegistry,
    selected_server: &str,
    fallback_cursor: usize,
) {
    let rows = crate::tui::mcp::mcp_server_rows(extensions.mcp_snapshot());
    let cursor = rows
        .iter()
        .position(|row| row.name == selected_server)
        .unwrap_or_else(|| fallback_cursor.min(rows.len().saturating_sub(1)));
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::McpServers { rows, cursor }),
    )));
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Modal(ModalAction::Controls(ModalControlAction::McpServers(
            crate::tui::event::McpServersAction::Toggle,
        ))) => {
            toggle_selected_mcp_server(app, deps.clone()).await;
        }
        AppAction::Modal(ModalAction::Controls(ModalControlAction::McpServers(
            crate::tui::event::McpServersAction::Reload,
        ))) => {
            reload_selected_mcp_server(app, deps.clone()).await;
        }
        AppAction::Modal(ModalAction::Controls(ModalControlAction::McpServers(
            crate::tui::event::McpServersAction::Authorize,
        ))) => {
            authorize_selected_mcp_server(app, deps.clone()).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}

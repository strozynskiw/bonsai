//! One command menu per loaded session. A load always gets a snapshot.
//! Only the current runtime's MCP subscription may publish later changes.

use agent_client_protocol::Client;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AvailableCommand, AvailableCommandInput, AvailableCommandsUpdate, SessionId,
    SessionNotification, SessionUpdate, UnstructuredCommandInput,
};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

use crate::mcp::McpHub;
use crate::resource::command::CommandRegistry;

type Connection = ConnectionTo<Client>;
type Candidates = Vec<(String, String)>;

struct Binding {
    hub: Option<Arc<McpHub>>,
    lifecycle: CancellationToken,
    watcher: Option<tokio::task::JoinHandle<()>>,
    connection: Option<Connection>,
    last_remote: Candidates,
}

impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(task) = self.watcher.take() {
            task.abort();
        }
    }
}

pub(super) struct CommandMenu {
    id: SessionId,
    local: Arc<CommandRegistry>,
    binding: Mutex<Binding>,
}

impl CommandMenu {
    pub(super) fn new(
        id: SessionId,
        local: Arc<CommandRegistry>,
        hub: Option<Arc<McpHub>>,
        lifecycle: CancellationToken,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            local,
            binding: Mutex::new(Binding {
                hub,
                lifecycle,
                connection: None,
                watcher: None,
                last_remote: Vec::new(),
            }),
        })
    }

    /// The client must receive the session ID before its initial menu.
    pub(super) fn announce(self: &Arc<Self>, connection: &Connection) {
        let mut state = self
            .binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.connection = Some(connection.clone());
        self.subscribe(&mut state);
        self.publish(&mut state, true);
    }

    pub(super) fn rebind(self: &Arc<Self>, hub: Option<Arc<McpHub>>, lifecycle: CancellationToken) {
        let mut state = self
            .binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(task) = state.watcher.take() {
            task.abort();
        }
        state.hub = hub;
        state.lifecycle = lifecycle;
        if state.connection.is_some() {
            self.subscribe(&mut state);
            self.publish(&mut state, false);
        }
    }

    fn subscribe(self: &Arc<Self>, state: &mut Binding) {
        let Some(hub) = &state.hub else { return };
        if state.watcher.is_some() || state.lifecycle.is_cancelled() {
            return;
        }
        let mut changes = hub.changes.subscribe();
        let owner = state.lifecycle.clone();
        let menu = Arc::downgrade(self);
        state.watcher = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = owner.cancelled() => break,
                    result = changes.changed() => if result.is_err() { break; },
                }
                let Some(menu) = menu.upgrade() else { break };
                let mut state = menu
                    .binding
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // A notification can race both cancellation and replacement.
                if owner.is_cancelled()
                    || state
                        .watcher
                        .as_ref()
                        .is_none_or(|task| task.id() != tokio::task::id())
                {
                    break;
                }
                menu.publish(&mut state, false);
            }
        }));
    }

    fn publish(&self, state: &mut Binding, initial: bool) {
        let Some(connection) = &state.connection else {
            return;
        };
        if state.lifecycle.is_cancelled() {
            return;
        }
        let remote = state
            .hub
            .as_ref()
            .map(|hub| hub.prompt_candidates())
            .unwrap_or_default();
        if !initial && state.last_remote == remote {
            return;
        }
        if remote.is_empty() && self.local.is_empty() && state.last_remote.is_empty() {
            return;
        }
        // A transition to an empty list removes stale remote commands.
        let update = command_update(&self.local, &remote);
        match connection.send_notification(SessionNotification::new(self.id.clone(), update)) {
            Ok(_) => state.last_remote = remote,
            Err(error) => tracing::debug!(%error, "failed to announce ACP commands"),
        }
    }
}

fn command_update(local: &CommandRegistry, remote: &[(String, String)]) -> SessionUpdate {
    let mut commands: Vec<AvailableCommand> = local
        .iter()
        .map(|def| {
            let command = AvailableCommand::new(def.name.clone(), def.description.clone());
            match &def.argument_hint {
                Some(hint) => command.input(AvailableCommandInput::Unstructured(
                    UnstructuredCommandInput::new(hint.clone()),
                )),
                None => command,
            }
        })
        .collect();
    commands.extend(remote.iter().map(|(name, description)| {
        AvailableCommand::new(name.trim_start_matches('/'), description.clone()).input(
            AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
                "name=value ... or JSON argument object",
            )),
        )
    }));
    SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands))
}

//! Shared, runtime-mutable status store for every configured extension. The
//! `/mcp` and `/hooks` surfaces render these entries directly. Session toggles
//! and connection failures update them live; bootstrap seeds config state.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::RwLock;

use crate::config::{ConfigSource, DeclaredCapabilities};

use super::ExtensionId;

/// Why an extension is `Disabled`. Distinct from `Failed`/`Degraded`: a
/// disabled extension was never attempted (or was explicitly turned off),
/// while `Failed`/`Degraded` describe an attempt that didn't fully succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DisableReason {
    /// `enabled = false` in config: the entry is parked, so it never appears in
    /// `/mcp` (a hook keeps its status entry instead, so `/hooks` can show it).
    Config,
    /// Turned off for this session via a `/mcp`/`/hooks` toggle.
    Session,
    /// Turned off **for good** through a persisted disable list:
    /// `<project>/.bonsai/mcp.disabled` / `<$BONSAI_HOME>/mcp.disabled` for an
    /// MCP server, or a resource `.disabled` list. Read again on every launch,
    /// so the server stays off until it is explicitly re-enabled.
    Persisted,
    /// The user denied the one-time trust prompt for a project-config hook.
    PermissionDenied,
}

/// One extension's current lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExtensionState {
    /// Background MCP discovery is still in progress; no tools are callable.
    Loading,
    Enabled,
    Disabled {
        reason: DisableReason,
    },
    /// Load/spawn/handshake/validation failed — visible, never fatal to the
    /// agent loop.
    Failed {
        error: String,
    },
    /// Working, with a caveat (e.g. a tool skipped on a wire-name collision).
    Degraded {
        warning: String,
    },
}

impl ExtensionState {
    /// A one-line human label for `/mcp`/`/hooks` listings.
    pub(crate) fn label(&self) -> String {
        match self {
            ExtensionState::Loading => "loading tools".to_string(),
            ExtensionState::Enabled => "enabled".to_string(),
            ExtensionState::Disabled { reason } => format!("disabled ({reason:?})"),
            ExtensionState::Failed { error } => format!("failed: {error}"),
            ExtensionState::Degraded { warning } => format!("degraded: {warning}"),
        }
    }
}

/// One discovered MCP tool, retained so `/mcp tools <server>` can list the
/// callable surface after bootstrap discards the rmcp tool list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscoveredTool {
    /// Remote (un-namespaced) tool name, e.g. `create_issue`.
    pub name: String,
    /// First line of the remote description; empty when the server omits one.
    pub description: String,
}

/// A display-ready snapshot of one extension for `/mcp`/`/hooks`/`/config`.
#[derive(Debug, Clone)]
pub(crate) struct ExtensionStatus {
    pub id: ExtensionId,
    pub source: ConfigSource,
    pub capabilities: DeclaredCapabilities,
    pub state: ExtensionState,
    /// Free-form detail line, e.g. `"14 tools"`, `"PostFileWrite · shell"`.
    pub detail: String,
    /// Discovered tool inventory — MCP servers only; always empty for hooks.
    pub tools: Vec<DiscoveredTool>,
}

/// Shared status store, cheap to clone-share via `Arc` and safe to update
/// from any task (a connection failure, a session toggle) without a mutable
/// borrow of the owner.
#[derive(Default)]
pub(crate) struct ExtensionRegistry {
    entries: RwLock<BTreeMap<ExtensionId, RegistryEntry>>,
}

/// Operator toggles take precedence over live transport updates.
struct RegistryEntry {
    status: ExtensionStatus,
    disabled: Option<DisableReason>,
    tool_warning: Option<String>,
}

impl ExtensionRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Insert or replace an extension's status entry.
    pub(crate) fn upsert(&self, status: ExtensionStatus) {
        let Ok(mut entries) = self.entries.write() else {
            return;
        };
        let entry = entries.get(&status.id);
        let disabled = entry.and_then(|entry| entry.disabled.clone());
        let tool_warning = entry.and_then(|entry| entry.tool_warning.clone());
        entries.insert(
            status.id.clone(),
            RegistryEntry {
                status,
                disabled,
                tool_warning,
            },
        );
    }

    /// Update just the state of an already-registered extension. A no-op if
    /// `id` was never registered.
    pub(crate) fn set_state(&self, id: &ExtensionId, state: ExtensionState) {
        let Ok(mut entries) = self.entries.write() else {
            return;
        };
        if let Some(entry) = entries.get_mut(id) {
            entry.status.state = state;
        }
    }

    /// Report a failure in a subset of tools without disabling the server.
    pub(crate) fn set_tool_warning(&self, id: &ExtensionId, warning: Option<String>) {
        if let Ok(mut entries) = self.entries.write()
            && let Some(entry) = entries.get_mut(id)
        {
            entry.tool_warning = warning;
        }
    }

    pub(crate) fn set_mcp_disable_reason(&self, id: &ExtensionId, reason: Option<DisableReason>) {
        if let Ok(mut entries) = self.entries.write()
            && let Some(entry) = entries.get_mut(id)
        {
            if entry.disabled == Some(DisableReason::Persisted)
                && reason == Some(DisableReason::Session)
            {
                return;
            }
            entry.disabled = reason;
        }
    }

    pub(crate) fn is_mcp_disabled(&self, id: &ExtensionId) -> bool {
        self.entries.read().map_or(true, |entries| {
            entries.get(id).is_some_and(|entry| {
                entry.disabled.is_some()
                    || matches!(entry.status.state, ExtensionState::Disabled { .. })
            })
        })
    }

    pub(crate) fn disabled_mcp_servers(&self) -> BTreeSet<String> {
        self.snapshot()
            .into_iter()
            .filter_map(|status| match (status.id, status.state) {
                (ExtensionId::McpServer(name), ExtensionState::Disabled { .. }) => Some(name),
                _ => None,
            })
            .collect()
    }

    /// Drop one tool from an extension's discovered inventory — used when a
    /// wire-name collision skips that tool at registration, so `/mcp tools`
    /// never lists a tool that isn't actually callable. A no-op if the entry
    /// or the named tool is absent.
    pub(crate) fn remove_discovered_tool(&self, id: &ExtensionId, remote_name: &str) {
        let Ok(mut entries) = self.entries.write() else {
            return;
        };
        if let Some(entry) = entries.get_mut(id) {
            entry.status.tools.retain(|tool| tool.name != remote_name);
        }
    }

    /// Number of enabled MCP servers still discovering tools.
    pub(crate) fn loading_mcp_count(&self) -> usize {
        self.entries.read().map_or(0, |entries| {
            entries
                .values()
                .filter(|entry| {
                    matches!(entry.status.id, ExtensionId::McpServer(_))
                        && entry.disabled.is_none()
                        && entry.status.state == ExtensionState::Loading
                })
                .count()
        })
    }

    /// All entries, in `ExtensionId` order — byte-stable for `/mcp`/`/hooks`
    /// listing order across runs.
    pub(crate) fn snapshot(&self) -> Vec<ExtensionStatus> {
        self.snapshot_matching(|_| true)
    }

    /// Take one ordered MCP snapshot, including live overrides, without
    /// cloning unrelated hook and skill entries.
    pub(crate) fn mcp_snapshot(&self) -> Vec<ExtensionStatus> {
        self.snapshot_matching(|id| matches!(id, ExtensionId::McpServer(_)))
    }

    fn snapshot_matching(&self, include: impl Fn(&ExtensionId) -> bool) -> Vec<ExtensionStatus> {
        self.entries
            .read()
            .map(|entries| {
                entries
                    .values()
                    .filter(|entry| include(&entry.status.id))
                    .map(|entry| {
                        let mut status = entry.status.clone();
                        if let Some(reason) = &entry.disabled {
                            status.state = ExtensionState::Disabled {
                                reason: reason.clone(),
                            };
                        } else if status.state == ExtensionState::Enabled
                            && let Some(warning) = &entry.tool_warning
                        {
                            status.state = ExtensionState::Degraded {
                                warning: warning.clone(),
                            };
                        }
                        status
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether `id` is registered and currently `Enabled`. `false` for an
    /// unknown id, matching the fail-closed posture the gate relies on.
    pub(crate) fn is_enabled(&self, id: &ExtensionId) -> bool {
        self.entries
            .read()
            .ok()
            .and_then(|entries| {
                entries.get(id).map(|entry| {
                    entry.disabled.is_none() && entry.status.state == ExtensionState::Enabled
                })
            })
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(id: ExtensionId, state: ExtensionState) -> ExtensionStatus {
        ExtensionStatus {
            id,
            source: ConfigSource::Project,
            capabilities: DeclaredCapabilities::default(),
            state,
            detail: String::new(),
            tools: Vec::new(),
        }
    }

    #[test]
    fn upsert_and_snapshot_round_trip() {
        let registry = ExtensionRegistry::new();
        let id = ExtensionId::McpServer("github".to_string());
        registry.upsert(status(id.clone(), ExtensionState::Enabled));

        let snapshot = registry.snapshot();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].id, id);
        assert!(registry.is_enabled(&id));
    }

    #[test]
    fn set_state_updates_an_existing_entry_only() {
        let registry = ExtensionRegistry::new();
        let id = ExtensionId::McpServer("github".to_string());
        registry.upsert(status(id.clone(), ExtensionState::Enabled));

        registry.set_state(
            &id,
            ExtensionState::Degraded {
                warning: "tool name collision".to_string(),
            },
        );
        assert!(!registry.is_enabled(&id));

        // Setting the state of a never-registered id is a harmless no-op.
        let unknown = ExtensionId::McpServer("unknown".to_string());
        registry.set_state(&unknown, ExtensionState::Enabled);
        assert_eq!(registry.snapshot().len(), 1);
    }

    #[test]
    fn unknown_id_is_not_enabled() {
        let registry = ExtensionRegistry::new();
        assert!(!registry.is_enabled(&ExtensionId::McpServer("ghost".to_string())));
    }
}

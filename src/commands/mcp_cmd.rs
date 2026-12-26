//! `/mcp` — status and session control for configured MCP servers.
//! `/mcp tools <server>` lists the tools discovered on one server, read from
//! the inventory `attempt_and_register` threads through `ExtensionStatus`.

use std::path::Path;

use super::mcp_import::{self, ImportRequest};
use crate::config::ConfigSource;
use crate::extension::ExtensionId;
use crate::extension::status::{DisableReason, ExtensionRegistry, ExtensionState};
use crate::extension::truncate_to_char_boundary;
use crate::mcp::{
    McpAuthorizationCompletion, McpHub, McpRevocationOutcome, disabled as mcp_disabled,
};
use crate::session::CredentialPersistence;

pub(crate) const MCP_USAGE: &str = "Usage: /mcp [import [<server>... | all] [--from claude|codex] [--global | --project] | tools <server> | resources <server> | prompts <server> | enable <server> | disable <server> [--session] | reload <server> | revoke <server> | auth <server> [file|keyring|session] | callback <server> <redirect-url>]";

/// Cap for one rendered description line; the stored first line is complete.
const TOOL_DESCRIPTION_MAX: usize = 100;

/// Everything `/mcp` acts through: the live hub (absent when MCP could not be
/// initialized), the shared status registry `/mcp` renders, and the two
/// directories a permanent disable is written under.
#[derive(Clone, Copy)]
pub(crate) struct McpSurface<'a> {
    pub hub: Option<&'a McpHub>,
    pub extensions: &'a ExtensionRegistry,
    pub layers: &'a crate::config::ConfigLayers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpCommandRequest {
    View,
    Tools(String),
    Resources(String),
    Prompts(String),
    Enable(String),
    Disable {
        server: String,
        /// Park it for this session only; the persisted disable list (the
        /// default) is what survives a restart.
        session_only: bool,
    },
    Reload(String),
    Auth {
        server: String,
        persistence: Option<CredentialPersistence>,
    },
    Callback {
        server: String,
        callback_url: String,
    },
    Revoke(String),
    /// Add servers set up in Claude Code or Codex.
    Import(ImportRequest),
}

pub(crate) fn parse_mcp_command(input: &str) -> Result<McpCommandRequest, String> {
    let args = super::command_args(input, "/mcp", MCP_USAGE)?;
    match args.as_slice() {
        [] => Ok(McpCommandRequest::View),
        ["import", rest @ ..] => ImportRequest::parse(rest)
            .map(McpCommandRequest::Import)
            .ok_or_else(|| MCP_USAGE.to_string()),
        ["resources", server] => Ok(McpCommandRequest::Resources((*server).to_string())),
        ["prompts", server] => Ok(McpCommandRequest::Prompts((*server).to_string())),
        ["tools", server] => Ok(McpCommandRequest::Tools((*server).to_string())),
        ["enable", server] => Ok(McpCommandRequest::Enable((*server).to_string())),
        ["disable", server] => Ok(McpCommandRequest::Disable {
            server: (*server).to_string(),
            session_only: false,
        }),
        ["disable", server, "--session"] => Ok(McpCommandRequest::Disable {
            server: (*server).to_string(),
            session_only: true,
        }),
        ["reload", server] => Ok(McpCommandRequest::Reload((*server).to_string())),
        ["auth", server] => Ok(McpCommandRequest::Auth {
            server: (*server).to_string(),
            persistence: None,
        }),
        ["auth", server, persistence] => {
            let persistence = CredentialPersistence::parse(persistence).ok_or_else(|| {
                "MCP credential storage must be file, keyring, or session.".to_string()
            })?;
            Ok(McpCommandRequest::Auth {
                server: (*server).to_string(),
                persistence: Some(persistence),
            })
        }
        ["callback", server, callback_url] => Ok(McpCommandRequest::Callback {
            server: (*server).to_string(),
            callback_url: (*callback_url).to_string(),
        }),
        ["revoke", server] => Ok(McpCommandRequest::Revoke((*server).to_string())),
        _ => Err(MCP_USAGE.to_string()),
    }
}

/// One line per configured server: name, state, provenance, capabilities,
/// tool count, transport.
pub(crate) fn format_mcp_view(extensions: &ExtensionRegistry) -> String {
    let servers: Vec<_> = extensions
        .snapshot()
        .into_iter()
        .filter(|status| matches!(status.id, ExtensionId::McpServer(_)))
        .collect();
    if servers.is_empty() {
        return "MCP servers: none configured.".to_string();
    }
    let mut lines = vec!["MCP servers:".to_string()];
    for status in servers {
        let ExtensionId::McpServer(name) = &status.id else {
            continue;
        };
        let state = status.state.label();
        let capabilities = if status.capabilities.capabilities.is_empty() {
            "undeclared".to_string()
        } else {
            status
                .capabilities
                .capabilities
                .iter()
                .map(|c| crate::extension::capabilities::capability_label(*c))
                .collect::<Vec<_>>()
                .join(",")
        };
        lines.push(format!(
            "  {name} — {state}, capabilities=[{capabilities}], {} ({})",
            status.detail,
            status.source.label()
        ));
    }
    lines.join("\n")
}

/// The per-server inventory for `/mcp tools <server>`: one line per discovered
/// tool — remote name plus the first line of its description. Reads the
/// registry snapshot only, so it stays hub-independent like `View`.
pub(crate) fn format_mcp_tools_view(
    server: &str,
    extensions: &ExtensionRegistry,
) -> Result<String, String> {
    let snapshot = extensions.snapshot();
    let status = snapshot
        .iter()
        .find(|status| matches!(&status.id, ExtensionId::McpServer(name) if name == server));
    let Some(status) = status else {
        let known: Vec<String> = snapshot
            .iter()
            .filter_map(|status| match &status.id {
                ExtensionId::McpServer(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        return Err(unknown_server_message(server, &known));
    };

    if let ExtensionState::Failed { error } = &status.state {
        return Err(format!(
            "'{server}' failed: {error}. No tools are available; try /mcp reload {server}."
        ));
    }
    if status.tools.is_empty() {
        return Ok(format!(
            "No tools discovered on '{server}' (the server returned none, or allow_tools filtered them all)."
        ));
    }

    let state_note = match &status.state {
        ExtensionState::Enabled => String::new(),
        other => format!(" — {}", other.label()),
    };
    let mut lines = vec![format!(
        "MCP tools on '{server}' ({}){state_note}:",
        status.tools.len()
    )];
    for tool in &status.tools {
        if tool.description.is_empty() {
            lines.push(format!("  {}", tool.name));
        } else {
            let description = truncate_to_char_boundary(&tool.description, TOOL_DESCRIPTION_MAX);
            let ellipsis = if description.len() < tool.description.len() {
                "…"
            } else {
                ""
            };
            lines.push(format!("  {} — {description}{ellipsis}", tool.name));
        }
    }
    Ok(lines.join("\n"))
}

pub(crate) async fn apply_mcp_command(
    request: McpCommandRequest,
    surface: McpSurface<'_>,
) -> Result<String, String> {
    let McpSurface {
        hub, extensions, ..
    } = surface;
    match request {
        McpCommandRequest::View => Ok(format_mcp_view(extensions)),
        McpCommandRequest::Tools(server) => format_mcp_tools_view(&server, extensions),
        McpCommandRequest::Resources(server) => hub
            .ok_or("MCP unavailable")?
            .resources(&server)
            .await
            .map_err(|error| error.to_string()),
        McpCommandRequest::Prompts(server) => hub
            .ok_or("MCP unavailable")?
            .prompts(&server)
            .await
            .map_err(|error| error.to_string()),
        McpCommandRequest::Enable(_) | McpCommandRequest::Disable { .. }
            if hub.is_none() && known_server_names(extensions).is_empty() =>
        {
            Err("MCP is unavailable in this session.".to_string())
        }
        McpCommandRequest::Enable(server) => enable_server(surface, &server),
        McpCommandRequest::Disable {
            server,
            session_only,
        } => disable_server(surface, &server, session_only),
        McpCommandRequest::Reload(server) => reload_server(surface, &server).await,
        McpCommandRequest::Auth {
            server,
            persistence,
        } => auth_server(surface, &server, persistence).await,
        McpCommandRequest::Callback {
            server,
            callback_url,
        } => callback_server(surface, &server, &callback_url).await,
        McpCommandRequest::Revoke(server) => revoke_server(surface, &server).await,
        McpCommandRequest::Import(request) => mcp_import::run(&request, surface.layers).await,
    }
}

fn enable_server(surface: McpSurface<'_>, server: &str) -> Result<String, String> {
    let McpSurface {
        hub,
        extensions,
        layers,
    } = surface;
    let project_root = &layers.project_root;
    let bonsai_home = &layers.bonsai_home;

    if server_source(extensions, server).is_none() {
        return Err(unknown_server_message(
            server,
            &known_server_names(extensions),
        ));
    }
    clear_persisted(project_root, bonsai_home, layers.include_project, server)?;
    // Only a server whose handle this session already opened can come
    // back live; one disabled at startup has no place in the frozen
    // tool registries, so its tools arrive on the next launch. Say so
    // in `/mcp` too — leaving the row on "disabled for good" would
    // contradict the message and the list the user just cleared.
    if hub.is_some_and(|hub| hub.set_disable_reason(server, None)) {
        return Ok(format!("Enabled '{server}'."));
    }
    if let Some(status) = server_status(extensions, server) {
        extensions.upsert(crate::extension::status::ExtensionStatus {
            state: ExtensionState::Degraded {
                warning: "reconnects on the next launch".to_string(),
            },
            detail: "enabled — reconnects on the next launch".to_string(),
            ..status
        });
    }
    Ok(format!(
        "Enabled '{server}'. Restart bonsai to connect it and register its tools."
    ))
}
fn disable_server(
    surface: McpSurface<'_>,
    server: &str,
    session_only: bool,
) -> Result<String, String> {
    let McpSurface {
        hub,
        extensions,
        layers,
    } = surface;
    let project_root = &layers.project_root;
    let bonsai_home = &layers.bonsai_home;

    let Some(status) = server_status(extensions, server) else {
        return Err(unknown_server_message(
            server,
            &known_server_names(extensions),
        ));
    };
    let source = status.source;
    if session_only {
        if matches!(
            status.state,
            ExtensionState::Disabled {
                reason: DisableReason::Persisted
            }
        ) {
            return Ok(format!("'{server}' is already disabled for good."));
        }
        let Some(hub) = hub else {
            return Err("MCP is unavailable in this session.".to_string());
        };
        if !hub.set_disable_reason(server, Some(DisableReason::Session)) {
            return Err(format!(
                "'{server}' is not connected in this session, so it can only be disabled for good."
            ));
        }
        return Ok(format!(
            "Disabled '{server}' for this session; calls to its tools will fail visibly."
        ));
    }
    let Some(path) = mcp_disabled::path_for_source(source, project_root, bonsai_home) else {
        return Err(format!(
            "'{server}' is declared in the {} config, which bonsai does not rewrite. Remove the entry there, or run `/mcp disable {server} --session`.",
            source.label()
        ));
    };
    let changed = mcp_disabled::set_disabled(&path, server, true)
        .map_err(|err| format!("Could not update {}: {err}", path.display()))?;
    // Fail closed now as well: the tools are still in the (frozen)
    // registries, so the live gate is what stops them this session.
    if !hub.is_some_and(|hub| hub.set_disable_reason(server, Some(DisableReason::Persisted)))
        && let Some(mut status) = server_status(extensions, server)
    {
        status.state = ExtensionState::Disabled {
            reason: DisableReason::Persisted,
        };
        status.detail = "not connected — listed in mcp.disabled".to_string();
        extensions.upsert(status);
    }
    if changed {
        Ok(format!(
            "Disabled '{server}' for good — written to {}. Its tools fail closed now and are not loaded on the next launch; `/mcp enable {server}` undoes it.",
            path.display()
        ))
    } else {
        Ok(format!(
            "'{server}' was already disabled for good in {}.",
            path.display()
        ))
    }
}
async fn reload_server(surface: McpSurface<'_>, server: &str) -> Result<String, String> {
    let hub = surface.hub;
    let Some(hub) = hub else {
        return Err("MCP is unavailable in this session.".to_string());
    };
    match hub.reload(server).await {
        Ok(()) => Ok(format!(
            "Reconnected '{server}'. A tool schema change on the remote side needs a restart to take effect."
        )),
        Err(err) => Err(format!(
            "Failed to reload '{server}': {}",
            redacted_error(&err)
        )),
    }
}
async fn auth_server(
    surface: McpSurface<'_>,
    server: &str,
    persistence: Option<CredentialPersistence>,
) -> Result<String, String> {
    let hub = surface.hub;
    let Some(hub) = hub else {
        return Err("MCP is unavailable in this session.".to_string());
    };
    let persistence = persistence.unwrap_or_else(|| hub.credential_persistence());
    match hub.begin_authorization(server, persistence).await {
        Ok(start) => Ok(format!(
            "OAuth authorization for '{server}' is ready ({storage}).\nOpen this URL in a browser:\n{url}\n\nA loopback callback is listening at {redirect}. If the browser is on another device, copy its final redirect URL and run `/mcp callback {server} <redirect-url>`.",
            storage = start.persistence.label(),
            url = start.authorization_url,
            redirect = start.redirect_uri,
        )),
        Err(error) => Err(format!(
            "Failed to start OAuth authorization for '{server}': {}",
            redacted_error(&error)
        )),
    }
}
async fn callback_server(
    surface: McpSurface<'_>,
    server: &str,
    callback_url: &str,
) -> Result<String, String> {
    let hub = surface.hub;
    let Some(hub) = hub else {
        return Err("MCP is unavailable in this session.".to_string());
    };
    match hub.complete_authorization(server, callback_url).await {
        Ok(McpAuthorizationCompletion::Reconnected {
            persistence,
            fell_back,
        }) => Ok(format!(
            "Authorized and reconnected '{server}' using {}{}.",
            persistence.label(),
            credential_fallback_note(fell_back)
        )),
        Ok(McpAuthorizationCompletion::RestartRequired {
            discovered_tools,
            persistence,
            fell_back,
        }) => Ok(format!(
            "Authorized '{server}' using {}{}. Restart bonsai to register {discovered_tools} discovered tool(s).",
            persistence.label(),
            credential_fallback_note(fell_back)
        )),
        Err(error) => Err(format!(
            "Failed to complete OAuth authorization for '{server}': {}",
            redacted_error(&error)
        )),
    }
}
async fn revoke_server(surface: McpSurface<'_>, server: &str) -> Result<String, String> {
    let hub = surface.hub;
    let Some(hub) = hub else {
        return Err("MCP is unavailable in this session.".to_string());
    };
    match hub.revoke_authorization(server).await {
        Ok(McpRevocationOutcome::RevokedRemotely) => Ok(format!(
            "Revoked '{server}' at the authorization server and cleared its local login."
        )),
        Ok(McpRevocationOutcome::ClearedLocally) => Ok(format!(
            "Cleared the local login for '{server}'; its authorization server does not advertise token revocation."
        )),
        Ok(McpRevocationOutcome::ClearedLocallyBySandbox) => Ok(format!(
            "Cleared the local login for '{server}'. Remote revocation was skipped because sandbox network access is denied."
        )),
        Ok(McpRevocationOutcome::ClearedLocallyAfterRemoteFailure(error)) => Ok(format!(
            "Cleared the local login for '{server}', but remote revocation failed: {error}"
        )),
        Ok(McpRevocationOutcome::NotAuthorized) => {
            Ok(format!("'{server}' has no stored OAuth login."))
        }
        Err(error) => Err(format!(
            "Failed to revoke OAuth authorization for '{server}': {}",
            redacted_error(&error)
        )),
    }
}

fn redacted_error(error: &anyhow::Error) -> String {
    crate::redact::redact(&format!("{error:#}")).into_owned()
}

/// The config layer that declared `server`, so a persisted disable lands in the
/// matching scope. `None` for a server `/mcp` does not know about.
fn server_source(extensions: &ExtensionRegistry, server: &str) -> Option<ConfigSource> {
    server_status(extensions, server).map(|status| status.source)
}

/// One server's status entry — configured servers and persisted-disabled ones
/// alike have one, which is what makes `/mcp` able to name them.
fn server_status(
    extensions: &ExtensionRegistry,
    server: &str,
) -> Option<crate::extension::status::ExtensionStatus> {
    extensions
        .snapshot()
        .into_iter()
        .find(|status| matches!(&status.id, ExtensionId::McpServer(name) if name == server))
}

/// Every MCP server `/mcp` can name this session — configured and persisted-
/// disabled alike, since both have a status entry.
fn known_server_names(extensions: &ExtensionRegistry) -> Vec<String> {
    extensions
        .snapshot()
        .into_iter()
        .filter_map(|status| match status.id {
            ExtensionId::McpServer(name) => Some(name),
            _ => None,
        })
        .collect()
}

/// Drop `server` from both persisted disable lists. A name can appear in either
/// scope (or both, after a config move), so a re-enable always clears both.
fn clear_persisted(
    project_root: &Path,
    bonsai_home: &Path,
    include_project: bool,
    server: &str,
) -> Result<(), String> {
    let mut paths = Vec::new();
    if include_project {
        paths.push(mcp_disabled::project_path(project_root));
    }
    if !bonsai_home.as_os_str().is_empty() {
        paths.push(mcp_disabled::global_path(bonsai_home));
    }
    for path in paths {
        mcp_disabled::set_disabled(&path, server, false)
            .map_err(|err| format!("Could not update {}: {err}", path.display()))?;
    }
    Ok(())
}

fn credential_fallback_note(fell_back: bool) -> &'static str {
    if fell_back {
        " (requested storage unavailable; session-only fallback)"
    } else {
        ""
    }
}

fn unknown_server_message(server: &str, known: &[String]) -> String {
    if known.is_empty() {
        format!("Unknown MCP server '{server}'. No servers are configured.")
    } else {
        format!(
            "Unknown MCP server '{server}'. Configured: {}.",
            known.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigSource, DeclaredCapabilities};
    use crate::extension::status::{DisableReason, DiscoveredTool, ExtensionStatus};

    fn tool(name: &str, description: &str) -> DiscoveredTool {
        DiscoveredTool {
            name: name.to_string(),
            description: description.to_string(),
        }
    }

    fn mcp_status(
        name: &str,
        state: ExtensionState,
        tools: Vec<DiscoveredTool>,
    ) -> ExtensionStatus {
        ExtensionStatus {
            id: ExtensionId::McpServer(name.to_string()),
            source: ConfigSource::Project,
            capabilities: DeclaredCapabilities::default(),
            state,
            detail: format!("{} tool(s)", tools.len()),
            tools,
        }
    }

    #[test]
    fn parses_view_and_toggle_variants() {
        assert_eq!(parse_mcp_command("/mcp"), Ok(McpCommandRequest::View));
        assert_eq!(
            parse_mcp_command("/mcp tools github"),
            Ok(McpCommandRequest::Tools("github".to_string()))
        );
        assert_eq!(
            parse_mcp_command("/mcp enable github"),
            Ok(McpCommandRequest::Enable("github".to_string()))
        );
        assert_eq!(
            parse_mcp_command("/mcp disable github"),
            Ok(McpCommandRequest::Disable {
                server: "github".to_string(),
                session_only: false,
            })
        );
        assert_eq!(
            parse_mcp_command("/mcp disable github --session"),
            Ok(McpCommandRequest::Disable {
                server: "github".to_string(),
                session_only: true,
            })
        );
        assert_eq!(
            parse_mcp_command("/mcp reload github"),
            Ok(McpCommandRequest::Reload("github".to_string()))
        );
        assert_eq!(
            parse_mcp_command("/mcp auth github"),
            Ok(McpCommandRequest::Auth {
                server: "github".to_string(),
                persistence: None,
            })
        );
        assert_eq!(
            parse_mcp_command("/mcp auth github session"),
            Ok(McpCommandRequest::Auth {
                server: "github".to_string(),
                persistence: Some(CredentialPersistence::Session),
            })
        );
        assert_eq!(
            parse_mcp_command("/mcp callback github http://127.0.0.1/callback?code=x&state=y"),
            Ok(McpCommandRequest::Callback {
                server: "github".to_string(),
                callback_url: "http://127.0.0.1/callback?code=x&state=y".to_string(),
            })
        );
        assert_eq!(
            parse_mcp_command("/mcp revoke github"),
            Ok(McpCommandRequest::Revoke("github".to_string()))
        );
        assert!(parse_mcp_command("/mcp bogus").is_err());
        assert!(parse_mcp_command("/mcp auth github disk").is_err());
        assert!(parse_mcp_command("/mcp enable").is_err());
        assert!(parse_mcp_command("/mcp tools").is_err());
    }

    #[test]
    fn view_reports_no_servers() {
        let extensions = ExtensionRegistry::new();
        assert_eq!(
            format_mcp_view(&extensions),
            "MCP servers: none configured."
        );
    }

    #[test]
    fn tools_lists_inventory_with_descriptions() {
        let extensions = ExtensionRegistry::new();
        extensions.upsert(mcp_status(
            "github",
            ExtensionState::Enabled,
            vec![
                tool("create_issue", "Create a new issue in a repository"),
                tool("ping", ""),
            ],
        ));
        assert_eq!(
            format_mcp_tools_view("github", &extensions),
            Ok("MCP tools on 'github' (2):\n  create_issue — Create a new issue in a repository\n  ping".to_string())
        );
    }

    #[test]
    fn tools_truncates_a_long_description() {
        let extensions = ExtensionRegistry::new();
        let long = "x".repeat(TOOL_DESCRIPTION_MAX + 20);
        extensions.upsert(mcp_status(
            "github",
            ExtensionState::Enabled,
            vec![tool("wordy", &long)],
        ));
        let rendered = format_mcp_tools_view("github", &extensions).unwrap();
        let expected_body = "x".repeat(TOOL_DESCRIPTION_MAX);
        assert!(rendered.ends_with(&format!("  wordy — {expected_body}…")));
    }

    #[test]
    fn tools_reports_unknown_server_with_known_names() {
        let extensions = ExtensionRegistry::new();
        assert_eq!(
            format_mcp_tools_view("ghost", &extensions),
            Err("Unknown MCP server 'ghost'. No servers are configured.".to_string())
        );

        extensions.upsert(mcp_status(
            "fake",
            ExtensionState::Enabled,
            vec![tool("echo", "")],
        ));
        let err = format_mcp_tools_view("ghost", &extensions).unwrap_err();
        assert!(err.contains("Configured: fake"), "got: {err}");
    }

    #[test]
    fn tools_reports_failed_server_as_error() {
        let extensions = ExtensionRegistry::new();
        extensions.upsert(mcp_status(
            "github",
            ExtensionState::Failed {
                error: "handshake timed out".to_string(),
            },
            Vec::new(),
        ));
        let err = format_mcp_tools_view("github", &extensions).unwrap_err();
        assert!(
            err.contains("'github' failed: handshake timed out"),
            "got: {err}"
        );
        assert!(err.contains("/mcp reload github"), "got: {err}");
    }

    #[test]
    fn tools_reports_empty_inventory() {
        let extensions = ExtensionRegistry::new();
        extensions.upsert(mcp_status("github", ExtensionState::Enabled, Vec::new()));
        let msg = format_mcp_tools_view("github", &extensions).unwrap();
        assert!(
            msg.contains("No tools discovered on 'github'"),
            "got: {msg}"
        );
    }

    #[test]
    fn tools_header_notes_disabled_state() {
        let extensions = ExtensionRegistry::new();
        extensions.upsert(mcp_status(
            "github",
            ExtensionState::Disabled {
                reason: DisableReason::Session,
            },
            vec![tool("echo", "Echo the input")],
        ));
        let rendered = format_mcp_tools_view("github", &extensions).unwrap();
        assert!(
            rendered.starts_with("MCP tools on 'github' (1) — disabled (Session):"),
            "got: {rendered}"
        );
    }

    /// `/mcp disable` must persist where the next launch reads it, and
    /// `/mcp enable` must clear it — the whole point of the disable list.
    #[tokio::test]
    async fn disable_and_enable_round_trip_through_the_project_list() {
        let root = tempfile::TempDir::new().expect("temp");
        let home = tempfile::TempDir::new().expect("temp");
        let extensions = ExtensionRegistry::new();
        extensions.upsert(mcp_status("github", ExtensionState::Enabled, Vec::new()));
        let surface = McpSurface {
            // No live handle: a server disabled in an earlier launch is exactly
            // this shape, and it must still be re-enablable.
            hub: None,
            extensions: &extensions,
            layers: &crate::config::ConfigLayers {
                project_root: root.path().into(),
                bonsai_home: home.path().into(),
                include_project: true,
                ..Default::default()
            },
        };

        let message = apply_mcp_command(
            McpCommandRequest::Disable {
                server: "github".to_string(),
                session_only: false,
            },
            surface,
        )
        .await
        .expect("disable");
        assert!(message.contains("for good"), "got: {message}");
        assert!(
            crate::mcp::disabled::disabled_servers(root.path(), home.path(), true)
                .contains("github"),
            "the next launch must not load it"
        );

        let message = apply_mcp_command(McpCommandRequest::Enable("github".to_string()), surface)
            .await
            .expect("enable");
        assert!(message.contains("Restart bonsai"), "got: {message}");
        assert!(
            crate::mcp::disabled::disabled_servers(root.path(), home.path(), true).is_empty(),
            "the next launch must load it again"
        );
        // The row must stop reporting a disable the user just cleared.
        let status = server_status(&extensions, "github").expect("status entry");
        assert!(
            matches!(status.state, ExtensionState::Degraded { .. }),
            "got: {:?}",
            status.state
        );
        assert!(status.detail.contains("reconnects on the next launch"));
        apply_mcp_command(
            McpCommandRequest::Disable {
                server: "github".into(),
                session_only: false,
            },
            surface,
        )
        .await
        .expect("disable before restart");
        assert_eq!(
            server_status(&extensions, "github").unwrap().state,
            ExtensionState::Disabled {
                reason: DisableReason::Persisted
            }
        );
    }

    #[tokio::test]
    async fn enable_disable_without_a_hub_reports_unavailable() {
        let extensions = ExtensionRegistry::new();
        let root = tempfile::TempDir::new().expect("temp");
        let home = tempfile::TempDir::new().expect("temp");
        let surface = McpSurface {
            hub: None,
            extensions: &extensions,
            layers: &crate::config::ConfigLayers {
                project_root: root.path().into(),
                bonsai_home: home.path().into(),
                include_project: true,
                ..Default::default()
            },
        };
        let result =
            apply_mcp_command(McpCommandRequest::Enable("github".to_string()), surface).await;
        assert_eq!(
            result,
            Err("MCP is unavailable in this session.".to_string())
        );
    }

    #[test]
    fn restricted_enable_ignores_an_unreadable_project_list() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(mcp_disabled::project_path(root.path())).unwrap();
        let global = mcp_disabled::global_path(home.path());
        mcp_disabled::set_disabled(&global, "docs", true).unwrap();
        clear_persisted(root.path(), home.path(), false, "docs").unwrap();
        assert_eq!(std::fs::read_to_string(global).unwrap(), "");
    }

    /// `/mcp disable` is the whole point of the persisted list: it must write
    /// `github` where the *next* launch reads it, matching the layer that
    /// declared the server, and `/mcp enable` must clear it again.
    #[test]
    fn persisted_disable_writes_the_declaring_scope() {
        let root = tempfile::TempDir::new().expect("temp");
        let home = tempfile::TempDir::new().expect("temp");
        let project_list = crate::mcp::disabled::project_path(root.path());
        let global_list = crate::mcp::disabled::global_path(home.path());

        // A project-declared server parks in the project's list...
        assert_eq!(
            mcp_disabled::path_for_source(ConfigSource::Project, root.path(), home.path()),
            Some(project_list.clone())
        );
        mcp_disabled::set_disabled(&project_list, "github", true).expect("disable");
        assert!(
            mcp_disabled::disabled_servers(root.path(), home.path(), true).contains("github"),
            "the next launch must see the disable"
        );
        // ...and re-enabling clears it from both scopes, so a moved entry cannot
        // leave a stale name behind in the other list.
        clear_persisted(root.path(), home.path(), true, "github").expect("enable");
        assert!(
            mcp_disabled::disabled_servers(root.path(), home.path(), true).is_empty(),
            "the next launch must load the server again"
        );
        // A global server parks in the global list instead.
        assert_eq!(
            mcp_disabled::path_for_source(ConfigSource::Global, root.path(), home.path()),
            Some(global_list)
        );
    }
}

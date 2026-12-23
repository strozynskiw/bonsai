//! MCP servers: what is configured, whether it answers, and adding one.
use super::*;
use crate::config::edit::{
    ConfigEditError, NewMcpServer, NewMcpTransport, append_mcp_server, delete_mcp_server,
};
use crate::config::schema::{McpServerConfig, McpTransportConfig};
use crate::config::{Config, ConfigSource};
use crate::resource::repository;

/// Starting a server may download it first, but the request itself has a
/// 30-second limit.
const CHECK_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum ServerChange {
    Enable {
        name: String,
        on: bool,
    },
    /// Connect once and list the tools.
    Check {
        name: String,
    },
    Add {
        scope: Scope,
        name: String,
        server: NewServer,
        /// The operator saw the command and agreed to run it.
        #[serde(default)]
        confirmed: bool,
    },
    /// Take the entry out of the settings file that defines it.
    Delete {
        name: String,
    },
}

/// Secrets are named, never sent: values come from the environment variables
/// listed here when the server starts.
#[derive(Debug, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case", deny_unknown_fields)]
enum NewServer {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: Vec<String>,
    },
    Http {
        url: String,
        #[serde(default)]
        token_env: Option<String>,
    },
}

pub(in crate::server::http) async fn list(context: ApiRequest) -> Result<Response> {
    let library = Library::open(&context).await?;
    Ok(response(catalog(&library).await?))
}

pub(in crate::server::http) async fn change(context: ApiRequest, req: Request) -> Result<Response> {
    let api = &context.api;
    let library = Library::open(&context).await?;
    let change = body::<ServerChange>(req).await?;
    if let ServerChange::Check { name } = &change {
        return check(api, &library, name).await;
    }
    let _lock = api.0.mutations.lock().await;
    match change {
        ServerChange::Check { .. } => {}
        ServerChange::Enable { name, on } => {
            let (_, source) = configured(&library, &name).await?;
            let path = crate::mcp::disabled::path_for_source(source, &library.root, &library.home)
                .ok_or(Failure(StatusCode::CONFLICT, "server_not_switchable"))?;
            blocking(move || crate::mcp::disabled::set_disabled(&path, &name, !on))
                .await?
                .map_err(not_saved)?;
        }
        ServerChange::Add {
            scope,
            name,
            server,
            confirmed,
        } => {
            let transport = match server {
                NewServer::Stdio { .. } if !confirmed => {
                    return Err(Failure(StatusCode::CONFLICT, "confirmation_required"));
                }
                NewServer::Stdio { command, args, env } => {
                    NewMcpTransport::Stdio { command, args, env }
                }
                NewServer::Http { url, token_env } => NewMcpTransport::Http { url, token_env },
            };
            let path = library.dir(scope)?.join("config.toml");
            if config(&library).await?.mcp_servers.contains_key(&name) {
                return Err(Failure(StatusCode::CONFLICT, "library_name_taken"));
            }
            let server = NewMcpServer { name, transport };
            if let Err(error) = edit(path, move |text| append_mcp_server(text, &server)).await? {
                return Ok(refused(&context, &error));
            }
        }
        ServerChange::Delete { name } => {
            let (_, source) = configured(&library, &name).await?;
            let scope = match source {
                ConfigSource::Global => Scope::Global,
                ConfigSource::Project => Scope::Project,
                ConfigSource::Env => {
                    return Err(Failure(StatusCode::CONFLICT, "server_not_switchable"));
                }
            };
            let path = library.dir(scope)?.join("config.toml");
            let entry = name.clone();
            if let Err(error) = edit(path, move |text| delete_mcp_server(text, &entry)).await? {
                return Ok(refused(&context, &error));
            }
            // A later server of the same name must not start out turned off.
            if let Some(path) =
                crate::mcp::disabled::path_for_source(source, &library.root, &library.home)
            {
                blocking(move || crate::mcp::disabled::set_disabled(&path, &name, false))
                    .await?
                    .map_err(not_saved)?;
            }
        }
    }
    Ok(response(catalog(&library).await?))
}

/// Rewrite one settings file, or leave it alone and say why.
async fn edit(
    path: PathBuf,
    change: impl FnOnce(&str) -> std::result::Result<String, ConfigEditError> + Send + 'static,
) -> Result<std::result::Result<(), ConfigEditError>> {
    blocking(move || {
        repository::update_text(&path, |existing| {
            Ok(match change(existing) {
                Ok(text) => (Some(text), Ok(())),
                Err(error) => (None, Err(error)),
            })
        })
    })
    .await?
    .map_err(not_saved)
}

fn refused(context: &ApiRequest, error: &ConfigEditError) -> Response {
    let (status, code) = error.wire();
    error_with(status, code, &error.to_string(), &context.id.request)
}

async fn config(library: &Library) -> Result<Config> {
    let library = library.clone();
    blocking(move || {
        if library.trusted {
            crate::config::load(&library.root, &library.home)
        } else {
            crate::config::load_without_project_config(&library.root, &library.home)
        }
    })
    .await
}

async fn configured(library: &Library, name: &str) -> Result<(McpServerConfig, ConfigSource)> {
    config(library)
        .await?
        .mcp_servers
        .remove(name)
        .ok_or(Failure(StatusCode::NOT_FOUND, "server_not_found"))
}

async fn catalog(library: &Library) -> Result<Value> {
    let config = config(library).await?;
    let (root, home, trusted) = (library.root.clone(), library.home.clone(), library.trusted);
    let disabled =
        blocking(move || crate::mcp::disabled::try_disabled_servers(&root, &home, trusted))
            .await?
            .map_err(|_| Failure(StatusCode::CONFLICT, "server_list_unreadable"))?;
    let servers: Vec<_> = config
        .mcp_servers
        .iter()
        .map(|(name, (server, source))| {
            let mut row = json!({"name": name, "origin": match source {
                    ConfigSource::Global => "global",
                    ConfigSource::Project => "project",
                    ConfigSource::Env => "env",
                },
                "enabled": server.enabled && !disabled.contains(name),
                // Turned off inside the settings file, or in a file bonsai must not edit.
                "switchable": server.enabled && *source != ConfigSource::Env,
                "allow_tools": server.allow_tools});
            let detail = match &server.transport {
                McpTransportConfig::Stdio {
                    command, args, env, ..
                } => json!({
                    "transport": "stdio",
                    "target": shown(std::iter::once(command).chain(args)),
                    "secrets": env.keys().collect::<Vec<_>>()}),
                McpTransportConfig::Http { url, headers, .. } => json!({
                    "transport": "http",
                    "target": shown(std::iter::once(url)),
                    "secrets": headers.keys().collect::<Vec<_>>()}),
            };
            if let (Some(row), Value::Object(detail)) = (row.as_object_mut(), detail) {
                row.extend(detail);
            }
            row
        })
        .collect();
    let problems: Vec<_> = config
        .diagnostics
        .iter()
        .filter(|problem| problem.scope.starts_with("mcp") || problem.scope == "<file>")
        .map(|problem| {
            json!({"scope": problem.scope, "place": library.place(&problem.path),
                "message": crate::redact::redact(&problem.message)})
        })
        .collect();
    Ok(json!({"trusted": library.trusted, "servers": servers, "problems": problems}))
}

/// A command or address as text, with anything that looks like a secret cut.
fn shown<'a>(parts: impl Iterator<Item = &'a String>) -> String {
    let text = parts
        .map(|part| {
            if part.is_empty() || part.contains(char::is_whitespace) {
                format!("\"{part}\"")
            } else {
                part.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    crate::redact::redact(&text).into_owned()
}

async fn check(api: &Api, library: &Library, name: &str) -> Result<Response> {
    let (server, _) = configured(library, name).await?;
    let config = config(library).await?;
    let storage = &api.0.storage;
    let persistence = storage
        .credential_persistence()
        .await
        .map_err(|_| Failure::internal())?
        .unwrap_or_default();
    let sandbox = crate::sandbox::CommandSandbox::from_config(
        crate::sandbox::detect_backend(),
        &library.root,
        &config.sandbox,
    );
    // Check under the rules a chat would start the server with.
    crate::runtime::restore_interactive_sandbox_preferences(storage, &config, &sandbox).await;
    let result = tokio::time::timeout(
        CHECK_TIMEOUT,
        crate::mcp::check_server(
            name,
            &server,
            &sandbox,
            &library.root,
            crate::session::CredentialStore::with_home(&library.home),
            persistence,
        ),
    )
    .await;
    Ok(response(match result {
        Ok(Ok(tools)) => json!({"name": name, "status": "connected", "tools": tools}),
        Ok(Err(message)) => json!({"name": name, "status": "failed", "message": message}),
        Err(_) => json!({"name": name, "status": "failed",
            "message": "It did not answer within 25 seconds."}),
    }))
}

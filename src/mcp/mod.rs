//! MCP inventories are published in the background on first launch. Cached
//! inventories are available immediately and connect on first approved use.
//! Each model turn freezes the currently loaded tools; undiscovered tools
//! cannot be called, and every published tool retains the extension gate.

mod auth;
mod cache;
mod call;
#[cfg(test)]
mod call_tests;
mod client;
pub(crate) mod disabled;
pub(crate) mod import;
mod question;
mod surface;
#[cfg(test)]
pub(crate) mod surface_tests;
mod tool;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::config::{Config, ConfigSource, McpServerConfig, McpTransportConfig};
use crate::extension::gate::ExtensionGate;
use crate::extension::status::{
    DisableReason, DiscoveredTool, ExtensionRegistry, ExtensionState, ExtensionStatus,
};
use crate::extension::{ExtensionId, register_or_degrade};
use crate::sandbox::CommandSandbox;
use crate::session::{CredentialPersistence, CredentialStore};
use crate::tool::{Tool, ToolRegistry};
use auth::{CredentialStorageOutcome, McpOAuthStore, PendingAuthorization, RemoteRevocation};

pub(crate) use client::McpConnection;
pub(crate) use tool::McpTool;

/// Wall-clock budget for one server's connect-plus-discover attempt. A slow
/// or hung server contributes zero tools plus a `Failed` status rather than
/// blocking every other server (and startup itself) indefinitely.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);

/// A browser callback remains live long enough for an ordinary sign-in while
/// still releasing its loopback listener and PKCE state if abandoned.
const AUTHORIZATION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const AUTHORIZATION_SETUP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CALLBACK_REQUEST_BYTES: usize = 16 * 1024;

/// One configured server's live (or last-known) connection, shared between
/// the hub and every [`McpTool`] the server contributed.
pub(crate) struct McpServerHandle {
    config: McpServerConfig,
    gate: Arc<ExtensionGate>,
    runtime_deps: McpRuntime,
    source: ConfigSource,
    publication: std::sync::Mutex<std::sync::Weak<crate::tool::ToolPublication>>,
    catalog: std::sync::RwLock<surface::Catalog>,
    monitor: std::sync::Mutex<Option<surface::Monitor>>,
    sandbox: CommandSandbox,
    project_root: PathBuf,
    extension_id: ExtensionId,
    extensions: Arc<ExtensionRegistry>,
    /// `None` after a connection failure or an explicit disable; `call_tool`
    /// reports "server unavailable" rather than panicking.
    connection: Mutex<Option<Arc<McpConnection>>>,
    missing_browser: std::sync::Mutex<Option<&'static str>>,
    cached_inventory: OnceLock<cache::Inventory>,
    oauth_store: Arc<McpOAuthStore>,
    questions: Arc<question::ServerQuestions>,
    pending_authorization: Mutex<Option<PendingAuthorization>>,
    authorization_generation: AtomicU64,
    authorization_cancellation: Mutex<CancellationToken>,
}

#[derive(Debug, Clone, Copy)]
struct McpHttpTransport<'a> {
    url: &'a str,
    headers: &'a BTreeMap<String, String>,
    client_id: Option<&'a str>,
    scopes: &'a [String],
}

impl McpServerHandle {
    fn publication(&self) -> Arc<crate::tool::ToolPublication> {
        let mut slot = self
            .publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(publication) = slot.upgrade() {
            return publication;
        }
        let publication = Arc::new(crate::tool::ToolPublication::default());
        *slot = Arc::downgrade(&publication);
        publication
    }

    fn runtime(&self) -> McpRuntime {
        self.runtime_deps.clone()
    }
    fn new(
        config: McpServerConfig,
        source: ConfigSource,
        runtime: &McpRuntime,
        extension_id: ExtensionId,
        oauth_store: Arc<McpOAuthStore>,
        connection: Option<McpConnection>,
    ) -> Self {
        let questions = Arc::new(question::ServerQuestions::new(
            mcp_server_name(&extension_id),
            runtime.gate.interaction().clone(),
        ));
        Self {
            questions,
            config,
            source,
            gate: runtime.gate.clone(),
            runtime_deps: runtime.clone(),
            publication: std::sync::Mutex::new(std::sync::Weak::new()),
            catalog: std::sync::RwLock::new(surface::Catalog::default()),
            monitor: std::sync::Mutex::new(None),
            sandbox: runtime.sandbox.clone(),
            project_root: runtime.project_root.clone(),
            extension_id,
            extensions: runtime.extensions.clone(),
            connection: Mutex::new(connection.map(Arc::new)),
            missing_browser: std::sync::Mutex::new(None),
            cached_inventory: OnceLock::new(),
            oauth_store,
            pending_authorization: Mutex::new(None),
            authorization_generation: AtomicU64::new(0),
            authorization_cancellation: Mutex::new(CancellationToken::new()),
        }
    }

    fn clear_browser_warning(&self) {
        let mut missing = self
            .missing_browser
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if missing.take().is_some() {
            self.extensions.set_tool_warning(&self.extension_id, None);
        }
    }

    async fn connection(&self) -> Option<Arc<McpConnection>> {
        self.connection.lock().await.clone()
    }

    async fn connect_validated(&self) -> Result<McpConnection> {
        let (connection, tools) = connect_and_list(
            &self.config,
            &self.sandbox,
            &self.project_root,
            &self.oauth_store,
            &self.questions,
        )
        .await?;
        let _ = tools;
        Ok(connection)
    }

    /// Connect only after the tool's normal permission gate has approved it.
    async fn connection_for_tool(self: &Arc<Self>) -> Result<Arc<McpConnection>> {
        let mut current = self.connection.lock().await;
        if let Some(connection) = current.as_ref() {
            return Ok(connection.clone());
        }
        if self.cached_inventory.get().is_none() {
            anyhow::bail!("MCP server is unavailable; reload it with /mcp reload");
        }
        self.ensure_active()?;
        let result = tokio::time::timeout(STARTUP_TIMEOUT, self.connect_validated())
            .await
            .unwrap_or_else(|_| {
                Err(anyhow::anyhow!(
                    "MCP connection timed out after {STARTUP_TIMEOUT:?}"
                ))
            });
        match result {
            Ok(connection) => {
                self.ensure_active()?;
                let connection = Arc::new(connection);
                surface::refresh(self, &connection, None).await?;
                surface::start_monitor(self, connection.clone());
                *current = Some(connection.clone());
                Ok(connection)
            }
            Err(error) => {
                self.extensions.set_state(
                    &self.extension_id,
                    ExtensionState::Failed {
                        error: redacted_error(&error),
                    },
                );
                Err(error)
            }
        }
    }
}

pub(crate) struct McpHub {
    _publications: Arc<crate::tool::DeferredTools>,
    pub(crate) changes: tokio::sync::watch::Sender<u64>,
    servers: BTreeMap<String, Arc<McpServerHandle>>,
    _discovery_tasks: tokio::task::JoinSet<()>,
    credential_persistence: std::sync::RwLock<CredentialPersistence>,
}

/// Secret-free result of explicitly probing enabled MCP servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpReachabilityReport {
    pub(crate) enabled: usize,
    pub(crate) reachable: usize,
    pub(crate) failed_servers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpAuthorizationStart {
    pub authorization_url: String,
    pub redirect_uri: String,
    pub persistence: CredentialPersistence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpAuthorizationCompletion {
    Reconnected {
        persistence: CredentialPersistence,
        fell_back: bool,
    },
    RestartRequired {
        discovered_tools: usize,
        persistence: CredentialPersistence,
        fell_back: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpRevocationOutcome {
    RevokedRemotely,
    ClearedLocally,
    ClearedLocallyBySandbox,
    ClearedLocallyAfterRemoteFailure(String),
    NotAuthorized,
}

/// Shared runtime dependencies for MCP server discovery and reloads.
///
/// Keeping these together makes the startup trust boundary explicit: every
/// transport receives the same extension gate, command sandbox, and workspace
/// root that the session was initialized with.
#[derive(Clone)]
pub(crate) struct McpRuntime {
    changes: tokio::sync::watch::Sender<u64>,
    gate: Arc<ExtensionGate>,
    extensions: Arc<ExtensionRegistry>,
    sandbox: CommandSandbox,
    project_root: PathBuf,
    credentials: CredentialStore,
    credential_persistence: CredentialPersistence,
}

impl McpRuntime {
    pub(crate) fn new(
        gate: Arc<ExtensionGate>,
        extensions: Arc<ExtensionRegistry>,
        sandbox: CommandSandbox,
        project_root: PathBuf,
        credentials: CredentialStore,
        credential_persistence: CredentialPersistence,
    ) -> Self {
        Self {
            changes: tokio::sync::watch::channel(0).0,
            gate,
            extensions,
            sandbox,
            project_root,
            credentials,
            credential_persistence,
        }
    }
}

impl McpHub {
    /// Load cached inventories and start background discovery for uncached servers.
    /// Never await a server process, credential store or network during startup.
    /// Return the hub plus shared publication slots attached to each registry.
    ///
    /// Inventories are sorted by server/tool independent of completion order.
    /// Cached servers connect on first approved use and validate live schemas
    /// before dispatch. Dropping the hub cancels outstanding discovery tasks.
    ///
    /// A server named in a persisted disable list ([`disabled`]) is not
    /// connected at all: it keeps a `Disabled { Persisted }` status entry — so
    /// `/mcp` still lists it and `/mcp enable <server>` can undo the disable —
    /// but contributes no handle and no tools, exactly like a server left
    /// `enabled = false` in config. The project config layer follows the workspace
    /// trust boundary: an untrusted repository's `.bonsai/mcp.disabled` is
    /// ignored, so merely opening it cannot switch off a global server.
    pub(crate) async fn start_discovery(
        config: &Config,
        runtime: McpRuntime,
    ) -> (Arc<McpHub>, Arc<crate::tool::DeferredTools>) {
        let project_root = runtime.project_root.clone();
        let disabled = disabled::try_disabled_servers(
            &project_root,
            &config.layers.bonsai_home,
            config.layers.include_project,
        );
        let disabled = match disabled {
            Ok(disabled) => disabled,
            Err(error) => {
                let error = format!("{error:#}");
                tracing::warn!("{error}");
                for (name, (server, source)) in &config.mcp_servers {
                    if server.enabled {
                        runtime.extensions.upsert(ExtensionStatus {
                            id: ExtensionId::McpServer(name.clone()),
                            source: *source,
                            capabilities: server.declared.clone(),
                            state: ExtensionState::Failed {
                                error: error.clone(),
                            },
                            detail: "connection deferred until disable lists can be read"
                                .to_string(),
                            tools: Vec::new(),
                        });
                    }
                }
                return (
                    Arc::new(McpHub {
                        _publications: Arc::new(crate::tool::DeferredTools::default()),
                        changes: runtime.changes.clone(),
                        servers: BTreeMap::new(),
                        _discovery_tasks: tokio::task::JoinSet::new(),
                        credential_persistence: std::sync::RwLock::new(
                            runtime.credential_persistence,
                        ),
                    }),
                    Arc::new(crate::tool::DeferredTools::default()),
                );
            }
        };
        let enabled: Vec<(String, McpServerConfig, ConfigSource)> = config
            .mcp_servers
            .iter()
            .filter(|(name, (server, _))| server.enabled && !disabled.contains(*name))
            .map(|(name, (server, source))| (name.clone(), server.clone(), *source))
            .collect();

        // Register the persisted disables before connecting: a listed server
        // never gets a handle, so without this entry `/mcp` would not know it
        // exists and could not re-enable it.
        for (name, (server, source)) in &config.mcp_servers {
            if !server.enabled || !disabled.contains(name) {
                continue;
            }
            runtime.extensions.upsert(ExtensionStatus {
                id: ExtensionId::McpServer(name.clone()),
                source: *source,
                capabilities: server.declared.clone(),
                state: ExtensionState::Disabled {
                    reason: DisableReason::Persisted,
                },
                detail: "not connected — listed in mcp.disabled".to_string(),
                tools: Vec::new(),
            });
        }
        let mut servers = BTreeMap::new();
        let mut deferred = crate::tool::DeferredTools {
            extensions: Some(runtime.extensions.clone()),
            ..Default::default()
        };
        let mut discovery_tasks = tokio::task::JoinSet::new();
        for (name, server_config, source) in enabled {
            let cache_path = cache::path(
                &config.layers.bonsai_home,
                &project_root,
                &name,
                &server_config,
                source,
            );
            let oauth_store = Arc::new(McpOAuthStore::new(
                runtime.credentials.clone(),
                &name,
                mcp_credential_resource(&server_config),
                runtime.credential_persistence,
            ));
            if let Some(inventory) = cache::load(cache_path.clone()) {
                let ((name, handle), tools) = register_discovered(
                    name,
                    server_config,
                    source,
                    runtime.clone(),
                    oauth_store,
                    DiscoveredServer::Cached(inventory),
                )
                .await;
                let slot = handle.publication();
                deferred.servers.push(slot.clone());
                let mut registry = ToolRegistry::new();
                register_mcp_tools(&mut registry, &tools, &runtime.extensions);
                let _ = slot.set(registry);
                servers.insert(name, handle);
                continue;
            }
            let id = ExtensionId::McpServer(name.clone());
            runtime.extensions.upsert(ExtensionStatus {
                id: id.clone(),
                source,
                capabilities: server_config.declared.clone(),
                state: ExtensionState::Loading,
                detail: "discovering tools in the background".to_string(),
                tools: Vec::new(),
            });
            let handle = Arc::new(McpServerHandle::new(
                server_config,
                source,
                &runtime,
                id,
                oauth_store,
                None,
            ));
            let slot = handle.publication();
            deferred.servers.push(slot.clone());
            servers.insert(name.clone(), handle.clone());
            let runtime = runtime.clone();
            discovery_tasks.spawn(async move {
                discover_in_background(name, source, runtime, handle, cache_path, slot).await;
            });
        }
        let deferred = Arc::new(deferred);
        (
            Arc::new(McpHub {
                _publications: deferred.clone(),
                changes: runtime.changes.clone(),
                servers,
                _discovery_tasks: discovery_tasks,
                credential_persistence: std::sync::RwLock::new(runtime.credential_persistence),
            }),
            deferred,
        )
    }

    #[cfg(test)]
    async fn connect_and_discover(
        config: &Config,
        runtime: McpRuntime,
    ) -> (Arc<McpHub>, Vec<Arc<McpTool>>) {
        let (hub, deferred) = Self::start_discovery(config, runtime.clone()).await;
        tokio::time::timeout(STARTUP_TIMEOUT + Duration::from_secs(1), async {
            while deferred.servers.iter().any(|slot| slot.get().is_none()) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("background discovery completes");
        let mut tools = Vec::new();
        for (name, handle) in &hub.servers {
            if let Some(inventory) = handle.cached_inventory.get() {
                tools.extend(inventory.tools.iter().map(|tool| {
                    Arc::new(McpTool::from_discovered_tool(
                        name,
                        tool,
                        handle.clone(),
                        runtime.gate.clone(),
                    ))
                }));
            }
        }
        (hub, tools)
    }

    fn ensure_discovered(&self, handle: &McpServerHandle) -> Result<()> {
        let loading = self
            .extensions_state(handle)
            .is_some_and(|state| state == ExtensionState::Loading);
        anyhow::ensure!(
            !loading,
            "MCP server is still loading tools; wait for discovery to finish"
        );
        Ok(())
    }

    fn extensions_state(&self, handle: &McpServerHandle) -> Option<ExtensionState> {
        handle
            .extensions
            .snapshot()
            .into_iter()
            .find(|status| status.id == handle.extension_id)
            .map(|status| status.state)
    }

    /// Recheck every server configured as enabled when this hub was built.
    /// Failed startup connections are retried without mutating the live hub.
    pub(crate) async fn probe_reachability(&self) -> McpReachabilityReport {
        let attempts = self
            .servers
            .iter()
            .filter(|(_, handle)| !handle.extensions.is_mcp_disabled(&handle.extension_id))
            .map(|(name, handle)| async move {
                let reachable = match handle.connection().await {
                    Some(connection) => {
                        tokio::time::timeout(STARTUP_TIMEOUT, connection.list_tools())
                            .await
                            .is_ok_and(|result| result.is_ok())
                    }
                    None => tokio::time::timeout(
                        STARTUP_TIMEOUT,
                        connect_and_list(
                            &handle.config,
                            &handle.sandbox,
                            &handle.project_root,
                            &handle.oauth_store,
                            &handle.questions,
                        ),
                    )
                    .await
                    .is_ok_and(|result| result.is_ok()),
                };
                (name.clone(), reachable)
            });
        reachability_report(futures::future::join_all(attempts).await)
    }

    /// Apply an operator toggle without losing the underlying transport state.
    pub(crate) fn set_disable_reason(&self, server: &str, reason: Option<DisableReason>) -> bool {
        let Some(handle) = self.servers.get(server) else {
            return false;
        };
        handle
            .extensions
            .set_mcp_disable_reason(&handle.extension_id, reason);
        true
    }

    /// Reconnect one server and publish its latest catalog for the next turn.
    pub(crate) async fn reload(&self, server: &str) -> Result<()> {
        let Some(handle) = self.servers.get(server) else {
            anyhow::bail!("unknown MCP server '{server}'");
        };
        handle.ensure_active()?;
        self.ensure_discovered(handle)?;
        anyhow::ensure!(
            handle.cached_inventory.get().is_some(),
            "MCP discovery failed; restart Bonsai to retry loading tools"
        );
        if let Ok(mut monitor) = handle.monitor.lock() {
            *monitor = None;
        }
        *handle.connection.lock().await = None;
        let result = tokio::time::timeout(
            STARTUP_TIMEOUT,
            connect_and_list(
                &handle.config,
                &handle.sandbox,
                &handle.project_root,
                &handle.oauth_store,
                &handle.questions,
            ),
        )
        .await
        .context("MCP reload timed out")?;
        match result {
            Ok((connection, tools)) => {
                let connection = Arc::new(connection);
                surface::refresh(handle, &connection, Some(tools)).await?;
                handle.clear_browser_warning();
                *handle.connection.lock().await = Some(connection.clone());
                surface::start_monitor(handle, connection);
                Ok(())
            }
            Err(error) => {
                handle.extensions.set_state(
                    &handle.extension_id,
                    ExtensionState::Failed {
                        error: redacted_error(&error),
                    },
                );
                Err(error)
            }
        }
    }

    /// Start OAuth 2.1 authorization for one configured HTTP server. A
    /// short-lived loopback callback listener completes normal browser flows;
    /// `/mcp callback` can submit the same redirect URL when the browser runs
    /// on another device.
    pub(crate) async fn begin_authorization(
        &self,
        server: &str,
        persistence: CredentialPersistence,
    ) -> Result<McpAuthorizationStart> {
        let handle = self.server(server)?;
        handle.ensure_active()?;
        self.ensure_discovered(&handle)?;
        let http = handle.http_transport()?;
        if has_authorization_header(http.headers) {
            anyhow::bail!(
                "MCP server '{server}' already has a static Authorization header; remove it before using OAuth"
            );
        }
        if handle.sandbox.is_active() && handle.sandbox.deny_network() {
            anyhow::bail!(
                "MCP OAuth for '{server}' is blocked because the command sandbox has network denied. Allow network with `/sandbox net off` before authorizing."
            );
        }

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .context("failed to bind the MCP OAuth loopback callback")?;
        let callback_address = listener
            .local_addr()
            .context("failed to read the MCP OAuth callback address")?;
        let redirect_uri = format!("http://{callback_address}/callback");
        let generation = handle
            .authorization_generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        handle.oauth_store.set_persistence(persistence).await;
        let (pending, authorization_url) = tokio::time::timeout(
            AUTHORIZATION_SETUP_TIMEOUT,
            PendingAuthorization::begin(
                http.url,
                &redirect_uri,
                http.client_id,
                http.scopes,
                persistence,
                generation,
            ),
        )
        .await
        .with_context(|| {
            format!("MCP OAuth discovery did not complete within {AUTHORIZATION_SETUP_TIMEOUT:?}")
        })??;
        *handle.pending_authorization.lock().await = Some(pending);
        let cancellation = CancellationToken::new();
        {
            let mut current = handle.authorization_cancellation.lock().await;
            current.cancel();
            *current = cancellation.clone();
        }
        handle.extensions.set_state(
            &handle.extension_id,
            ExtensionState::Degraded {
                warning: format!(
                    "OAuth authorization pending; finish in the browser or run /mcp callback {server} <redirect-url>"
                ),
            },
        );

        let weak_handle = Arc::downgrade(&handle);
        tokio::spawn(async move {
            run_oauth_callback_listener(
                weak_handle,
                listener,
                generation,
                callback_address,
                cancellation,
            )
            .await;
        });

        Ok(McpAuthorizationStart {
            authorization_url,
            redirect_uri,
            persistence,
        })
    }

    /// Complete a pending OAuth flow from a pasted redirect URL. This is the
    /// headless/remote-browser fallback for the loopback listener above.
    pub(crate) async fn complete_authorization(
        &self,
        server: &str,
        callback_url: &str,
    ) -> Result<McpAuthorizationCompletion> {
        let handle = self.server(server)?;
        let generation = handle
            .pending_authorization
            .lock()
            .await
            .as_ref()
            .map(|pending| pending.generation)
            .with_context(|| {
                format!("no OAuth authorization is pending for MCP server '{server}'")
            })?;
        handle
            .complete_authorization(generation, callback_url)
            .await
    }

    /// Best-effort RFC 7009 revocation followed by unconditional local token
    /// removal. The server remains configured but visibly requires a new login.
    pub(crate) async fn revoke_authorization(&self, server: &str) -> Result<McpRevocationOutcome> {
        let handle = self.server(server)?;
        self.ensure_discovered(&handle)?;
        let http = handle.http_transport()?;
        if has_authorization_header(http.headers) {
            anyhow::bail!(
                "MCP server '{server}' uses a static Authorization header; remove or rotate it in config"
            );
        }
        handle
            .authorization_generation
            .fetch_add(1, Ordering::Relaxed);
        handle.authorization_cancellation.lock().await.cancel();
        *handle.pending_authorization.lock().await = None;
        if let Ok(mut monitor) = handle.monitor.lock() {
            *monitor = None;
        }
        *handle.connection.lock().await = None;
        handle.extensions.set_state(
            &handle.extension_id,
            ExtensionState::Failed {
                error: format!(
                    "OAuth authorization is not available; run /mcp auth {server} to sign in"
                ),
            },
        );
        let outcome = if handle.sandbox.is_active() && handle.sandbox.deny_network() {
            auth::clear_local(&handle.oauth_store).await?;
            RemoteRevocation::SkippedBySandbox
        } else {
            auth::revoke(http.url, &handle.oauth_store).await?
        };
        Ok(match outcome {
            RemoteRevocation::Completed => McpRevocationOutcome::RevokedRemotely,
            RemoteRevocation::Unsupported => McpRevocationOutcome::ClearedLocally,
            RemoteRevocation::SkippedBySandbox => McpRevocationOutcome::ClearedLocallyBySandbox,
            RemoteRevocation::Failed(error) => {
                McpRevocationOutcome::ClearedLocallyAfterRemoteFailure(error)
            }
            RemoteRevocation::NotAuthorized => McpRevocationOutcome::NotAuthorized,
        })
    }

    /// Server names known to the hub (configured and enabled at startup),
    /// for `/mcp`'s usage errors.
    pub(crate) fn server_names(&self) -> Vec<&str> {
        self.servers.keys().map(String::as_str).collect()
    }

    pub(crate) fn credential_persistence(&self) -> CredentialPersistence {
        *self
            .credential_persistence
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn set_credential_persistence(&self, persistence: CredentialPersistence) {
        *self
            .credential_persistence
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = persistence;
    }

    fn server(&self, server: &str) -> Result<Arc<McpServerHandle>> {
        self.servers
            .get(server)
            .cloned()
            .with_context(|| unknown_server_error(server, &self.server_names()))
    }
}

/// Probe enabled MCP configuration without constructing the full extension runtime.
pub(crate) async fn probe_configured_reachability(
    config: &Config,
    disabled: &std::collections::BTreeSet<String>,
    sandbox: &CommandSandbox,
    project_root: &Path,
    credentials: CredentialStore,
    credential_persistence: CredentialPersistence,
) -> McpReachabilityReport {
    let attempts = config
        .mcp_servers
        .iter()
        .filter(|(name, (server, _))| server.enabled && !disabled.contains(*name))
        .map(|(name, (server, _))| {
            let name = name.clone();
            let server = server.clone();
            let oauth_store = McpOAuthStore::new(
                credentials.clone(),
                &name,
                mcp_credential_resource(&server),
                credential_persistence,
            );
            async move {
                let reachable = tokio::time::timeout(
                    STARTUP_TIMEOUT,
                    connect_and_list(
                        &server,
                        sandbox,
                        project_root,
                        &oauth_store,
                        &Arc::new(question::ServerQuestions::unavailable()),
                    ),
                )
                .await
                .is_ok_and(|result| result.is_ok());
                (name, reachable)
            }
        });
    reachability_report(futures::future::join_all(attempts).await)
}

/// Connect to one configured server and name the tools it offers, without
/// registering anything. The connection closes when this returns.
///
/// # Errors
///
/// Fails with a redacted message the operator can act on.
pub(crate) async fn check_server(
    name: &str,
    server: &McpServerConfig,
    sandbox: &CommandSandbox,
    project_root: &Path,
    credentials: CredentialStore,
    credential_persistence: CredentialPersistence,
) -> std::result::Result<Vec<String>, String> {
    let oauth_store = McpOAuthStore::new(
        credentials,
        name,
        mcp_credential_resource(server),
        credential_persistence,
    );
    connect_and_list(
        server,
        sandbox,
        project_root,
        &oauth_store,
        &Arc::new(question::ServerQuestions::unavailable()),
    )
    .await
    .map(|(_connection, tools)| {
        tools
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect()
    })
    .map_err(|error| connection_failure_message(name, server, &error))
}

fn reachability_report(attempts: Vec<(String, bool)>) -> McpReachabilityReport {
    let enabled = attempts.len();
    let reachable = attempts.iter().filter(|(_, reachable)| *reachable).count();
    let mut failed_servers = attempts
        .into_iter()
        .filter_map(|(name, reachable)| (!reachable).then_some(name))
        .collect::<Vec<_>>();
    failed_servers.sort();
    McpReachabilityReport {
        enabled,
        reachable,
        failed_servers,
    }
}

impl McpServerHandle {
    fn ensure_active(&self) -> Result<()> {
        anyhow::ensure!(
            !self.extensions.is_mcp_disabled(&self.extension_id),
            "MCP server '{}' is disabled",
            mcp_server_name(&self.extension_id)
        );
        Ok(())
    }

    fn http_transport(&self) -> Result<McpHttpTransport<'_>> {
        match &self.config.transport {
            McpTransportConfig::Http {
                url,
                headers,
                oauth_client_id,
                oauth_scopes,
            } => Ok(McpHttpTransport {
                url,
                headers,
                client_id: oauth_client_id.as_deref(),
                scopes: oauth_scopes,
            }),
            McpTransportConfig::Stdio { .. } => {
                anyhow::bail!("OAuth authorization is available only for HTTP MCP servers")
            }
        }
    }

    async fn complete_authorization(
        self: &Arc<Self>,
        generation: u64,
        callback_url: &str,
    ) -> Result<McpAuthorizationCompletion> {
        if self.sandbox.is_active() && self.sandbox.deny_network() {
            anyhow::bail!(
                "MCP OAuth callback is blocked because the command sandbox has network denied. Allow network with `/sandbox net off`, then submit the callback again."
            );
        }
        self.ensure_active()?;
        let pending = {
            let mut guard = self.pending_authorization.lock().await;
            let is_current = guard
                .as_ref()
                .is_some_and(|pending| pending.generation == generation);
            if !is_current {
                anyhow::bail!("this MCP OAuth callback is stale or already completed");
            }
            guard.take().context("MCP OAuth state disappeared")?
        };
        self.authorization_cancellation.lock().await.cancel();
        let mut pending = pending;
        let storage = match pending.complete(callback_url, &self.oauth_store).await {
            Ok(storage) => storage,
            Err(error) => {
                self.extensions.set_state(
                    &self.extension_id,
                    ExtensionState::Failed {
                        error: format!(
                            "OAuth callback failed; run /mcp auth {} to start again",
                            mcp_server_name(&self.extension_id)
                        ),
                    },
                );
                return Err(error);
            }
        };

        self.reconnect_after_authorization(storage).await
    }

    async fn reconnect_after_authorization(
        self: &Arc<Self>,
        storage: CredentialStorageOutcome,
    ) -> Result<McpAuthorizationCompletion> {
        self.ensure_active()?;
        let outcome = tokio::time::timeout(
            STARTUP_TIMEOUT,
            connect_and_list(
                &self.config,
                &self.sandbox,
                &self.project_root,
                &self.oauth_store,
                &self.questions,
            ),
        )
        .await
        .unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "did not respond within {STARTUP_TIMEOUT:?}"
            ))
        });
        let (connection, discovered) = match outcome {
            Ok(value) => value,
            Err(error) => {
                let redacted_error = redacted_error(&error);
                self.extensions.set_state(
                    &self.extension_id,
                    ExtensionState::Failed {
                        error: format!(
                            "OAuth login was saved, but reconnect failed: {redacted_error}. Try /mcp reload {}",
                            mcp_server_name(&self.extension_id)
                        ),
                    },
                );
                return Err(error).context("MCP OAuth login succeeded but reconnect failed");
            }
        };
        let connection = Arc::new(connection);
        surface::refresh(self, &connection, Some(discovered.clone())).await?;
        *self.connection.lock().await = Some(connection.clone());
        surface::start_monitor(self, connection);

        let registered_tools = self
            .extensions
            .snapshot()
            .into_iter()
            .find(|status| status.id == self.extension_id)
            .map(|status| status.tools.len())
            .unwrap_or(0);
        let fell_back = storage.actual != storage.requested;
        if registered_tools == 0 && !discovered.is_empty() {
            let storage_note = if fell_back {
                "; the requested credential store was unavailable, so this login is session-only"
            } else {
                ""
            };
            self.extensions.set_state(
                &self.extension_id,
                ExtensionState::Degraded {
                    warning: format!(
                        "authorized; restart bonsai to register {} discovered tool(s){storage_note}",
                        discovered.len(),
                    ),
                },
            );
            Ok(McpAuthorizationCompletion::RestartRequired {
                discovered_tools: discovered.len(),
                persistence: storage.actual,
                fell_back,
            })
        } else if fell_back {
            self.extensions.set_state(
                &self.extension_id,
                ExtensionState::Degraded {
                    warning:
                        "connected; the requested credential store was unavailable, so this login is session-only"
                            .to_string(),
                },
            );
            Ok(McpAuthorizationCompletion::Reconnected {
                persistence: storage.actual,
                fell_back,
            })
        } else {
            self.extensions
                .set_state(&self.extension_id, ExtensionState::Enabled);
            Ok(McpAuthorizationCompletion::Reconnected {
                persistence: storage.actual,
                fell_back,
            })
        }
    }

    async fn expire_authorization(&self, generation: u64) {
        let expired = {
            let mut guard = self.pending_authorization.lock().await;
            if guard
                .as_ref()
                .is_some_and(|pending| pending.generation == generation)
            {
                guard.take();
                true
            } else {
                false
            }
        };
        if expired {
            self.extensions.set_state(
                &self.extension_id,
                ExtensionState::Failed {
                    error: format!(
                        "OAuth authorization timed out; run /mcp auth {} to try again",
                        mcp_server_name(&self.extension_id)
                    ),
                },
            );
        }
    }
}

fn unknown_server_error(server: &str, known: &[&str]) -> String {
    if known.is_empty() {
        format!("unknown MCP server '{server}'; no servers are configured")
    } else {
        format!(
            "unknown MCP server '{server}'; configured: {}",
            known.join(", ")
        )
    }
}

fn mcp_server_name(id: &ExtensionId) -> &str {
    match id {
        ExtensionId::McpServer(name) => name,
        _ => "unknown",
    }
}

async fn run_oauth_callback_listener(
    handle: Weak<McpServerHandle>,
    listener: TcpListener,
    generation: u64,
    callback_address: std::net::SocketAddr,
    cancellation: CancellationToken,
) {
    let accepted = tokio::select! {
        () = cancellation.cancelled() => return,
        accepted = tokio::time::timeout(AUTHORIZATION_TIMEOUT, listener.accept()) => accepted,
    };
    let Some(handle) = handle.upgrade() else {
        return;
    };
    let (mut stream, _) = match accepted {
        Ok(Ok(connection)) => connection,
        Ok(Err(error)) => {
            tracing::warn!(%error, "MCP OAuth callback listener failed");
            handle.expire_authorization(generation).await;
            return;
        }
        Err(_) => {
            handle.expire_authorization(generation).await;
            return;
        }
    };

    let result = match read_callback_url(&mut stream, callback_address).await {
        Ok(callback_url) => {
            handle
                .complete_authorization(generation, &callback_url)
                .await
        }
        Err(error) => Err(error),
    };
    let body = match &result {
        Ok(McpAuthorizationCompletion::Reconnected {
            persistence,
            fell_back,
        }) => format!(
            "Authorization complete. The MCP server is connected; the login uses {}{}. You can close this page.",
            persistence.label(),
            if *fell_back { " (fallback)" } else { "" }
        ),
        Ok(McpAuthorizationCompletion::RestartRequired {
            discovered_tools,
            persistence,
            fell_back,
        }) => format!(
            "Authorization complete; the login uses {}{}. Restart bonsai to register {discovered_tools} discovered MCP tool(s). You can close this page.",
            persistence.label(),
            if *fell_back { " (fallback)" } else { "" }
        ),
        Err(_) => {
            "Authorization could not be completed. Return to bonsai and start authorization again."
                .to_string()
        }
    };
    if let Err(error) = write_callback_response(&mut stream, result.is_ok(), &body).await {
        tracing::debug!(%error, "failed to write MCP OAuth browser response");
    }
}

async fn read_callback_url(
    stream: &mut TcpStream,
    callback_address: std::net::SocketAddr,
) -> Result<String> {
    let mut request = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    loop {
        let read = stream
            .read(&mut chunk)
            .await
            .context("failed to read MCP OAuth callback")?;
        if read == 0 {
            anyhow::bail!("MCP OAuth callback closed before sending a request");
        }
        request.extend_from_slice(&chunk[..read]);
        if request.len() > MAX_CALLBACK_REQUEST_BYTES {
            anyhow::bail!("MCP OAuth callback request is too large");
        }
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let request = std::str::from_utf8(&request).context("MCP OAuth callback is not UTF-8")?;
    let request_line = request
        .lines()
        .next()
        .context("MCP OAuth callback request is empty")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let version = parts.next().unwrap_or_default();
    if method != "GET" || !version.starts_with("HTTP/") || parts.next().is_some() {
        anyhow::bail!("invalid MCP OAuth callback request line");
    }
    if target != "/callback" && !target.starts_with("/callback?") {
        anyhow::bail!("invalid MCP OAuth callback path");
    }
    Ok(format!("http://{callback_address}{target}"))
}

async fn write_callback_response(stream: &mut TcpStream, success: bool, body: &str) -> Result<()> {
    let status = if success { "200 OK" } else { "400 Bad Request" };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .await
        .context("failed to write MCP OAuth callback response")?;
    stream
        .shutdown()
        .await
        .context("failed to close MCP OAuth callback response")
}

/// Register every discovered MCP tool into `registry`, in `(server, tool)`
/// order, immediately after `webfetch` — the byte-stable append-last seam
/// (`src/bootstrap.rs`). A wire-name collision (a builtin, or an earlier
/// extension) marks the *owning server* `Degraded` in `extensions` and skips
/// just that tool; the builtin (or earlier registrant) always wins and
/// registration order for the rest is unaffected.
pub(crate) fn register_mcp_tools(
    registry: &mut ToolRegistry,
    tools: &[Arc<McpTool>],
    extensions: &ExtensionRegistry,
) {
    for tool in tools {
        if let Err(warning) = register_or_degrade(registry, tool.clone() as Arc<dyn Tool>) {
            let id = ExtensionId::McpServer(tool.server_name().to_string());
            // The skipped tool isn't callable, so drop it from the inventory
            // `/mcp tools` reads before marking the owning server degraded.
            extensions.remove_discovered_tool(&id, tool.remote_name());
            extensions.set_state(&id, ExtensionState::Degraded { warning });
        }
    }
}

/// One server's connect-plus-discover attempt, bounded by [`STARTUP_TIMEOUT`]
/// and folded into an `ExtensionStatus`. `connect` is a parameter (rather
/// than dispatching on `server_config.transport` here) so `src/mcp/tests.rs`
/// can drive this exact registration/collision/capability logic against an
/// in-process fake server, without a real stdio/HTTP transport.
#[cfg(test)]
async fn attempt_and_register(
    name: String,
    server_config: McpServerConfig,
    source: ConfigSource,
    runtime: McpRuntime,
    oauth_store: Arc<McpOAuthStore>,
    connect: impl std::future::Future<Output = Result<(McpConnection, Vec<rmcp::model::Tool>)>>,
) -> ((String, Arc<McpServerHandle>), Vec<Arc<McpTool>>) {
    let outcome = tokio::time::timeout(STARTUP_TIMEOUT, connect)
        .await
        .unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "did not respond within {STARTUP_TIMEOUT:?}"
            ))
        });
    let extension_id = ExtensionId::McpServer(name.clone());
    match outcome {
        Ok((connection, discovered)) => {
            register_discovered(
                name,
                server_config,
                source,
                runtime,
                oauth_store,
                DiscoveredServer::Connected(connection, discovered),
            )
            .await
        }
        Err(err) => {
            let error = connection_failure_message(&name, &server_config, &err);
            runtime.extensions.upsert(ExtensionStatus {
                id: extension_id.clone(),
                source,
                capabilities: server_config.declared.clone(),
                state: ExtensionState::Failed { error },
                detail: String::new(),
                tools: Vec::new(),
            });
            let handle = Arc::new(McpServerHandle::new(
                server_config,
                source,
                &runtime,
                extension_id,
                oauth_store,
                None,
            ));
            ((name, handle), Vec::new())
        }
    }
}

enum DiscoveredServer {
    #[cfg(test)]
    Connected(McpConnection, Vec<rmcp::model::Tool>),
    Cached(cache::Inventory),
}

fn allowed_tools(
    config: &McpServerConfig,
    mut tools: Vec<rmcp::model::Tool>,
) -> Vec<rmcp::model::Tool> {
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    tools.retain(|tool| {
        config.allow_tools.is_empty()
            || config
                .allow_tools
                .iter()
                .any(|name| name.as_str() == tool.name.as_ref())
    });
    tools
}

async fn register_discovered(
    name: String,
    server_config: McpServerConfig,
    source: ConfigSource,
    runtime: McpRuntime,
    oauth_store: Arc<McpOAuthStore>,
    discovered: DiscoveredServer,
) -> ((String, Arc<McpServerHandle>), Vec<Arc<McpTool>>) {
    let extension_id = ExtensionId::McpServer(name.clone());
    let (connection, discovered, cached_inventory) = match discovered {
        #[cfg(test)]
        DiscoveredServer::Connected(connection, tools) => {
            (Some(connection), allowed_tools(&server_config, tools), None)
        }
        DiscoveredServer::Cached(mut inventory) => {
            inventory.tools = allowed_tools(&server_config, inventory.tools);
            let tools = inventory.tools.clone();
            (None, tools, Some(inventory))
        }
    };
    let handle = McpServerHandle::new(
        server_config.clone(),
        source,
        &runtime,
        extension_id.clone(),
        oauth_store.clone(),
        connection,
    );
    if let Some(inventory) = cached_inventory {
        let _ = handle.cached_inventory.set(inventory);
    }
    if handle.cached_inventory.get().is_none() {
        let _ = handle.cached_inventory.set(cache::Inventory {
            path: PathBuf::new(),
            tools: discovered,
        });
    }
    let handle = Arc::new(handle);
    let tools = publish_tools(&name, source, &runtime, &handle).await;
    ((name, handle), tools)
}

async fn publish_tools(
    name: &str,
    source: ConfigSource,
    runtime: &McpRuntime,
    handle: &Arc<McpServerHandle>,
) -> Vec<Arc<McpTool>> {
    let discovered = handle.current_tools();
    let mut tools = Vec::new();
    let mut inventory = Vec::new();
    for remote_tool in &discovered {
        inventory.push(DiscoveredTool {
            name: remote_tool.name.to_string(),
            description: remote_tool
                .description
                .as_deref()
                .unwrap_or_default()
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string(),
        });
        tools.push(Arc::new(McpTool::from_discovered_tool(
            name,
            remote_tool,
            handle.clone(),
            runtime.gate.clone(),
        )));
    }
    let deferred = handle
        .catalog
        .read()
        .map_or(true, |catalog| catalog.tools.is_none());
    let auth_detail = match &handle.config.transport {
        McpTransportConfig::Http { headers, .. } if has_authorization_header(headers) => {
            ", static auth".to_string()
        }
        McpTransportConfig::Http { .. }
            if !deferred && handle.oauth_store.has_cached_credentials().await =>
        {
            format!(
                ", OAuth ({})",
                handle.oauth_store.persistence().await.label()
            )
        }
        _ => String::new(),
    };
    runtime.extensions.upsert(ExtensionStatus {
        id: handle.extension_id.clone(),
        source,
        capabilities: handle.config.declared.clone(),
        state: ExtensionState::Enabled,
        detail: format!(
            "{} tool(s), {} resource(s), {} prompt(s){auth_detail}{}",
            discovered.len(),
            handle
                .catalog
                .read()
                .map_or(0, |catalog| catalog.resources.len()),
            handle
                .catalog
                .read()
                .map_or(0, |catalog| catalog.prompts.len()),
            if deferred {
                ", connection deferred until first approved tool call"
            } else {
                ""
            }
        ),
        tools: inventory,
    });
    tools
}

async fn discover_in_background(
    name: String,
    _source: ConfigSource,
    runtime: McpRuntime,
    handle: Arc<McpServerHandle>,
    cache_path: PathBuf,
    slot: Arc<crate::tool::ToolPublication>,
) {
    let outcome = tokio::time::timeout(STARTUP_TIMEOUT, async {
        handle.ensure_active()?;
        let (connection, tools) = connect_and_list(
            &handle.config,
            &handle.sandbox,
            &handle.project_root,
            &handle.oauth_store,
            &handle.questions,
        )
        .await?;
        let tools = allowed_tools(&handle.config, tools);
        if let Err(error) = cache::save(&cache_path, &tools) {
            tracing::warn!(%error, "failed to cache MCP tool inventory");
        }
        let _ = handle.cached_inventory.set(cache::Inventory {
            path: cache_path,
            tools,
        });
        *handle.connection.lock().await = Some(Arc::new(connection));
        Ok::<_, anyhow::Error>(())
    })
    .await
    .unwrap_or_else(|_| {
        Err(anyhow::anyhow!(
            "did not respond within {STARTUP_TIMEOUT:?}"
        ))
    });
    match outcome {
        Ok(()) => {
            let connection = handle.connection().await;
            if let Some(connection) = connection {
                if let Err(error) =
                    surface::refresh(&handle, &connection, Some(handle.current_tools())).await
                {
                    handle.extensions.set_state(
                        &handle.extension_id,
                        ExtensionState::Failed {
                            error: redacted_error(&error),
                        },
                    );
                    let _ = slot.set(ToolRegistry::new());
                } else {
                    surface::start_monitor(&handle, connection);
                }
            }
        }
        Err(error) => {
            runtime.extensions.set_state(
                &handle.extension_id,
                ExtensionState::Failed {
                    error: connection_failure_message(&name, &handle.config, &error),
                },
            );
            let _ = slot.set(ToolRegistry::new());
        }
    }
}

async fn connect_and_list(
    config: &McpServerConfig,
    sandbox: &CommandSandbox,
    project_root: &Path,
    oauth_store: &McpOAuthStore,
    questions: &Arc<question::ServerQuestions>,
) -> Result<(McpConnection, Vec<rmcp::model::Tool>)> {
    let questions = questions.clone();
    let connection = match &config.transport {
        McpTransportConfig::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            let args = playwright_browser_defaults(command, args, env);
            McpConnection::connect_stdio(
                command,
                &args,
                env,
                cwd.as_deref(),
                sandbox,
                project_root,
                questions,
            )
            .await?
        }
        McpTransportConfig::Http { url, headers, .. } => {
            if sandbox.is_active() && sandbox.deny_network() {
                anyhow::bail!(
                    "MCP HTTP server '{url}' is blocked: the command sandbox has network denied. Allow network with `/sandbox net off` before connecting."
                );
            }
            if has_authorization_header(headers) || !oauth_store.has_credentials().await? {
                McpConnection::connect_http(url, headers, questions).await?
            } else {
                McpConnection::connect_http_authorized(url, headers, oauth_store, questions).await?
            }
        }
    };
    let tools = connection.list_tools().await?;
    Ok((connection, tools))
}

fn playwright_browser_defaults<'a>(
    command: &str,
    args: &'a [String],
    env: &BTreeMap<String, String>,
) -> std::borrow::Cow<'a, [String]> {
    let is_playwright = Path::new(command)
        .file_stem()
        .and_then(|name| name.to_str())
        == Some("playwright-mcp")
        || args
            .iter()
            .any(|arg| arg == "@playwright/mcp" || arg.starts_with("@playwright/mcp@"));
    let browser_options = [
        "--browser",
        "--config",
        "--extension",
        "--cdp-endpoint",
        "--executable-path",
    ];
    if !is_playwright
        || args.iter().any(|arg| {
            browser_options.iter().any(|flag| {
                arg == flag
                    || arg
                        .strip_prefix(flag)
                        .is_some_and(|tail| tail.starts_with('='))
            })
        })
        || [
            "PLAYWRIGHT_MCP_BROWSER",
            "PLAYWRIGHT_MCP_CONFIG",
            "PLAYWRIGHT_MCP_CDP_ENDPOINT",
            "PLAYWRIGHT_MCP_EXECUTABLE_PATH",
        ]
        .iter()
        .any(|key| env.contains_key(*key) || std::env::var_os(key).is_some())
    {
        return std::borrow::Cow::Borrowed(args);
    }
    let mut args = args.to_vec();
    args.extend(["--browser".to_string(), "chromium".to_string()]);
    std::borrow::Cow::Owned(args)
}

fn has_authorization_header(headers: &BTreeMap<String, String>) -> bool {
    headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("authorization"))
}

fn mcp_credential_resource(config: &McpServerConfig) -> &str {
    match &config.transport {
        McpTransportConfig::Http { url, .. } => url,
        McpTransportConfig::Stdio { .. } => "stdio",
    }
}

fn connection_failure_message(
    name: &str,
    config: &McpServerConfig,
    error: &anyhow::Error,
) -> String {
    let mut message = redacted_error(error);
    if let McpTransportConfig::Http { headers, .. } = &config.transport
        && !has_authorization_header(headers)
    {
        message.push_str(&format!(
            ". If this server requires OAuth, run /mcp auth {name}"
        ));
    }
    message
}

fn redacted_error(error: &anyhow::Error) -> String {
    crate::redact::redact(&format!("{error:#}")).into_owned()
}

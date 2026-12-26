//! One live connection to an MCP server. `rmcp` owns the request/response
//! correlation and the wire protocol; this wraps it with bonsai's config
//! shape (stdio env/cwd, HTTP headers, `${VAR}` expansion) and a call
//! timeout.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use rmcp::model::{
    ClientConfig, ElicitRequestParams, ElicitResult, ElicitationCapability,
    FormElicitationCapability, JsonObject, ProtocolVersion, TASKS_EXTENSION_ID, Tool as RmcpTool,
};
use rmcp::service::{NotificationContext, RequestContext, RoleClient, RunningService};
use rmcp::transport::auth::AuthClient;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{ClientHandler, ServiceExt};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Notify;

use super::auth::McpOAuthStore;
use super::question::ServerQuestions;
use crate::sandbox::CommandSandbox;

/// How many trailing stderr lines of one server are retained for failure
/// messages, and how long a single line may be before it is truncated.
const STDERR_TAIL_LINES: usize = 20;
const STDERR_LINE_CHARS: usize = 2_000;

/// How long a failed handshake waits for the child's stderr drain before
/// reporting, so the tail is complete rather than raced. The child has already
/// exited by then (its stdout reached EOF), so this is a cap, not a delay.
const STDERR_DRAIN_GRACE: Duration = Duration::from_millis(250);

/// Bounded, coalescing change signal shared by legacy callbacks and listen streams.
#[derive(Default)]
pub(super) struct CatalogEvents {
    pub dirty: AtomicBool,
    pub generation: AtomicU64,
    pub applied: AtomicU64,
    pub notify: Notify,
}
impl CatalogEvents {
    pub(super) fn changed(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.dirty.store(true, Ordering::Release);
        self.notify.notify_one();
    }
}

/// Bonsai's side of one connection: catalog changes and server questions.
pub(super) struct McpClient {
    events: Arc<CatalogEvents>,
    questions: Arc<ServerQuestions>,
}

impl McpClient {
    pub(super) fn new(questions: Arc<ServerQuestions>) -> Self {
        Self {
            events: Arc::default(),
            questions,
        }
    }
}

impl ClientHandler for McpClient {
    /// Pin the client handshake to the newest protocol version that still uses
    /// `initialize` + `notifications/initialized`. `rmcp` defaults to
    /// `2026-07-28`; servers such as GitHub's MCP endpoint negotiate that down
    /// to `2025-11-25` but then reject the session id they issued, so the
    /// handshake must advertise `2025-11-25` up front.
    ///
    /// Questions are offered only where someone can answer them, so a server
    /// can take another path in a script. Web links, sampling and roots are
    /// never offered.
    fn get_info(&self) -> ClientConfig {
        let mut config =
            ClientConfig::default().with_protocol_version(ProtocolVersion::V_2025_11_25);
        config.capabilities.elicitation = self
            .questions
            .offered()
            .then(|| ElicitationCapability::new().with_form(FormElicitationCapability::default()));
        config
            .capabilities
            .extensions
            .get_or_insert_default()
            .insert(TASKS_EXTENSION_ID.to_owned(), JsonObject::new());
        config
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, rmcp::ErrorData> {
        Ok(self.questions.answer(request, &context.ct).await)
    }

    async fn on_tool_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.events.changed();
    }
    async fn on_resource_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.events.changed();
    }
    async fn on_prompt_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.events.changed();
    }
}

/// One connection's peer, catalog notifications and questions. Sampling and
/// roots retain the SDK's unsupported defaults.
pub(crate) struct McpConnection {
    pub(super) peer: RunningService<RoleClient, McpClient>,
    pub(super) events: Arc<CatalogEvents>,
    pub(super) questions: Arc<ServerQuestions>,
}

impl McpConnection {
    /// Wrap an already-handshaked peer. Tests also use this to drive the client
    /// against an in-process fake server instead of a real transport.
    pub(super) fn from_peer(peer: RunningService<RoleClient, McpClient>) -> Self {
        let client = peer.service();
        Self {
            events: client.events.clone(),
            questions: client.questions.clone(),
            peer,
        }
    }

    pub(super) async fn connect_stdio(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: Option<&Path>,
        sandbox: &CommandSandbox,
        project_root: &Path,
        questions: Arc<ServerQuestions>,
    ) -> Result<Self> {
        let cwd = cwd.unwrap_or(project_root);
        let mut cmd = if sandbox.is_active() {
            let script = shell_command(command, args);
            let (cmd, decision) = sandbox.command("sh", &script, cwd);
            decision.log();
            cmd
        } else {
            let mut cmd = tokio::process::Command::new(command);
            cmd.args(args).current_dir(cwd);
            cmd
        };
        for (key, value) in env {
            cmd.env(key, crate::util::env::expand_env_vars(value));
        }
        // `TokioChildProcess` inherits stderr by default, which lets any MCP
        // server's logging write straight into the terminal bonsai's TUI owns
        // and shred the frame. Pipe it instead, drain it for the life of the
        // connection, and keep only a bounded tail for diagnostics.
        let (transport, stderr) = TokioChildProcess::builder(cmd)
            .stderr(Stdio::piped())
            .spawn()
            .context("failed to spawn the MCP server process")?;
        let tail = StderrTail::default();
        let drain = stderr.map(|stderr| drain_stderr(stderr, command.to_string(), tail.clone()));
        let peer = match McpClient::new(questions).serve(transport).await {
            Ok(peer) => peer,
            Err(err) => {
                // The child is gone (its stdout hit EOF), so the drain finishes
                // promptly; the cap only bounds a server that is still running.
                if let Some(drain) = drain {
                    let _ = tokio::time::timeout(STDERR_DRAIN_GRACE, drain).await;
                }
                let mut context = String::from("MCP stdio handshake failed");
                if let Some(tail) = tail.text() {
                    context.push_str(&format!("\nserver stderr:\n{tail}"));
                }
                return Err(anyhow::Error::new(err).context(context));
            }
        };
        Ok(Self::from_peer(peer))
    }

    pub(super) async fn connect_http(
        url: &str,
        headers: &BTreeMap<String, String>,
        questions: Arc<ServerQuestions>,
    ) -> Result<Self> {
        let config = http_transport_config(url, headers)?;
        let transport =
            StreamableHttpClientTransport::with_client(crate::provider::http_client(), config);
        let peer = McpClient::new(questions)
            .serve(transport)
            .await
            .context("MCP HTTP handshake failed")?;
        Ok(Self::from_peer(peer))
    }

    pub(super) async fn connect_http_authorized(
        url: &str,
        headers: &BTreeMap<String, String>,
        store: &McpOAuthStore,
        questions: Arc<ServerQuestions>,
    ) -> Result<Self> {
        let manager = super::auth::stored_authorization_manager(url, store)
            .await?
            .context(
                "Cannot restore the saved MCP OAuth login for this server. Please authorize again",
            )?;
        let http_client = super::auth::pinned_resource_client(url).await?;
        let client = AuthClient::new(http_client, manager);
        let config = http_transport_config(url, headers)?;
        let transport = StreamableHttpClientTransport::with_client(client, config);
        let peer = McpClient::new(questions).serve(transport).await.context(
            "MCP OAuth handshake failed; the login may be expired or revoked — authorize again",
        )?;
        Ok(Self::from_peer(peer))
    }

    pub(crate) async fn list_tools(&self) -> Result<Vec<RmcpTool>> {
        if self
            .peer
            .peer_info()
            .is_some_and(|info| info.capabilities.tools.is_none())
        {
            return Ok(Vec::new());
        }
        Ok(self
            .peer
            .list_all_tools_with_max_pages(32)
            .await
            .context("failed to list MCP tools")?
            .items)
    }

    pub(super) async fn list_resources(&self) -> Result<Vec<rmcp::model::Resource>> {
        if self
            .peer
            .peer_info()
            .is_none_or(|info| info.capabilities.resources.is_none())
        {
            return Ok(Vec::new());
        }
        Ok(self.peer.list_all_resources_with_max_pages(32).await?.items)
    }
    pub(super) async fn list_prompts(&self) -> Result<Vec<rmcp::model::Prompt>> {
        if self
            .peer
            .peer_info()
            .is_none_or(|info| info.capabilities.prompts.is_none())
        {
            return Ok(Vec::new());
        }
        Ok(self.peer.list_all_prompts_with_max_pages(32).await?.items)
    }
    pub(super) async fn read_resource(&self, uri: &str) -> Result<rmcp::model::ReadResourceResult> {
        Ok(self
            .peer
            .read_resource(rmcp::model::ReadResourceRequestParams::new(uri))
            .await?)
    }
    pub(super) async fn get_prompt(
        &self,
        name: &str,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Result<rmcp::model::GetPromptResult> {
        let mut params = rmcp::model::GetPromptRequestParams::new(name);
        params.arguments = Some(arguments);
        Ok(self.peer.get_prompt(params).await?)
    }
    pub(super) async fn listen(&self) -> Result<Option<rmcp::service::Subscription>> {
        use rmcp::model::SubscriptionFilter;
        if self
            .peer
            .peer_info()
            .is_none_or(|info| info.protocol_version < ProtocolVersion::V_2026_07_28)
        {
            return Ok(None);
        }
        let Some(info) = self.peer.peer_info() else {
            return Ok(None);
        };
        if !info
            .capabilities
            .tools
            .as_ref()
            .is_some_and(|cap| cap.list_changed == Some(true))
            && !info
                .capabilities
                .resources
                .as_ref()
                .is_some_and(|cap| cap.list_changed == Some(true))
            && !info
                .capabilities
                .prompts
                .as_ref()
                .is_some_and(|cap| cap.list_changed == Some(true))
        {
            return Ok(None);
        }
        let mut filter = SubscriptionFilter::builder();
        if info
            .capabilities
            .tools
            .as_ref()
            .is_some_and(|cap| cap.list_changed == Some(true))
        {
            filter = filter.tools_list_changed();
        }
        if info
            .capabilities
            .resources
            .as_ref()
            .is_some_and(|cap| cap.list_changed == Some(true))
        {
            filter = filter.resources_list_changed();
        }
        if info
            .capabilities
            .prompts
            .as_ref()
            .is_some_and(|cap| cap.list_changed == Some(true))
        {
            filter = filter.prompts_list_changed();
        }
        let filter = filter.build();
        Ok(Some(self.peer.listen(filter).await?))
    }
}

/// Bounded tail of one server's stderr, filled by [`drain_stderr`] and shared
/// with the connection attempt so a failed handshake can explain itself.
#[derive(Debug, Clone, Default)]
struct StderrTail {
    lines: Arc<Mutex<VecDeque<String>>>,
}

impl StderrTail {
    fn push(&self, line: String) {
        let Ok(mut lines) = self.lines.lock() else {
            return;
        };
        if lines.len() == STDERR_TAIL_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    /// The retained tail, or `None` when the server wrote nothing to stderr.
    fn text(&self) -> Option<String> {
        let lines = self.lines.lock().ok()?;
        if lines.is_empty() {
            return None;
        }
        Some(lines.iter().cloned().collect::<Vec<_>>().join("\n"))
    }
}

/// Drain a child's stderr off-thread for the life of the process: forwarded to
/// the debug log (redacted, truncated) and folded into the retained tail. An
/// undrained pipe would eventually block a chatty server.
fn drain_stderr(
    stderr: tokio::process::ChildStderr,
    label: String,
    tail: StderrTail,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    let line = crate::redact::redact(&line).into_owned();
                    let line = truncate_line(&line);
                    tracing::debug!(server = %label, "{line}");
                    tail.push(line);
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::debug!(server = %label, %error, "MCP server stderr closed");
                    break;
                }
            }
        }
    })
}

fn truncate_line(line: &str) -> String {
    if line.chars().count() <= STDERR_LINE_CHARS {
        return line.to_string();
    }
    let mut truncated: String = line.chars().take(STDERR_LINE_CHARS).collect();
    truncated.push('…');
    truncated
}

fn http_transport_config(
    url: &str,
    headers: &BTreeMap<String, String>,
) -> Result<StreamableHttpClientTransportConfig> {
    let mut header_map = std::collections::HashMap::new();
    for (key, value) in headers {
        let name = reqwest::header::HeaderName::from_bytes(key.as_bytes())
            .with_context(|| format!("invalid MCP header name '{key}'"))?;
        let value =
            reqwest::header::HeaderValue::from_str(&crate::util::env::expand_env_vars(value))
                .with_context(|| format!("invalid MCP header value for '{key}'"))?;
        header_map.insert(name, value);
    }
    Ok(StreamableHttpClientTransportConfig::with_uri(url).custom_headers(header_map))
}

/// Quote an executable and its argv into a POSIX-shell program without letting
/// config values become shell syntax. This wrapper is used only when an active
/// [`CommandSandbox`] needs the common `sh -c` launch shape; unconfined hosts
/// retain the direct `Command::new(program).args(argv)` spawn above.
fn shell_command(command: &str, args: &[String]) -> String {
    std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_wrapper_quotes_every_argv_value() {
        let script = shell_command(
            "tool; echo pwned",
            &["two words".to_string(), "'".to_string()],
        );
        assert_eq!(script, "'tool; echo pwned' 'two words' ''\"'\"''");
    }

    #[test]
    fn client_handshake_pins_classic_protocol_version() {
        let info = McpClient::new(Arc::new(ServerQuestions::unavailable())).get_info();
        assert_eq!(info.protocol_version, ProtocolVersion::V_2025_11_25);
    }

    #[test]
    fn stderr_tail_keeps_only_the_most_recent_lines() {
        let tail = StderrTail::default();
        for index in 0..STDERR_TAIL_LINES + 3 {
            tail.push(format!("line {index}"));
        }
        let text = tail.text().expect("a non-empty tail");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), STDERR_TAIL_LINES);
        assert_eq!(lines.first().copied(), Some("line 3"));
        assert_eq!(
            lines.last().copied(),
            Some(format!("line {}", STDERR_TAIL_LINES + 2).as_str())
        );
        assert_eq!(StderrTail::default().text(), None);
    }

    /// The regression for a server whose logging used to land in the terminal
    /// bonsai's TUI owns: stderr must be piped, not inherited, and a failed
    /// handshake must be able to quote what the server said.
    #[tokio::test]
    async fn stdio_stderr_is_captured_for_failure_diagnostics() {
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            McpConnection::connect_stdio(
                "sh",
                &[
                    "-c".to_string(),
                    "echo 'blender says: starting' >&2; exit 3".to_string(),
                ],
                &BTreeMap::new(),
                None,
                &CommandSandbox::disabled(),
                &std::env::temp_dir(),
                Arc::new(ServerQuestions::unavailable()),
            ),
        )
        .await
        .expect("a child that never speaks MCP must fail the handshake promptly");
        let Err(error) = outcome else {
            panic!("a process that never speaks MCP cannot handshake");
        };
        let message = format!("{error:#}");
        assert!(message.contains("MCP stdio handshake failed"), "{message}");
        assert!(message.contains("blender says: starting"), "{message}");
    }
}

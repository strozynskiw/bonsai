//! Single-flight ACP v1 client. Use the same wire types as the inbound server,
//! but limit bytes *before* decoding a line from the external process.
use std::path::Path;
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, InitializeResponse, NewSessionRequest,
    NewSessionResponse, PromptRequest, PromptResponse, RequestPermissionOutcome,
    RequestPermissionResponse, SessionId, SessionNotification, SessionUpdate, StopReason,
    TextContent,
};
use anyhow::{Context, Result, bail, ensure};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{Reviewer, sandbox};
use crate::process_group::{self, ProcessGroupGuard};

const MAX_FRAME: u64 = 128 * 1024;
const MAX_WIRE: usize = 512 * 1024;
const MAX_TEXT: usize = 32 * 1024;
const GRACE: Duration = Duration::from_millis(150);

struct Client {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    remaining: usize,
    session: Option<SessionId>,
    text: String,
}

pub(super) async fn review(
    reviewer: &Reviewer,
    root: &Path,
    prompt: &str,
    cancel: CancellationToken,
) -> Result<String> {
    // Don't use a possibly project-selected TMPDIR from dotenv.
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let temp = builder.prefix("bonsai-review-").tempdir_in("/tmp")?;
    let scratch = temp.path().canonicalize()?;
    let mut child = sandbox::command(reviewer, &scratch, root)?
        .spawn()
        .context(
            "cannot launch isolated reviewer (requires sandbox-exec on macOS or bwrap on Linux)",
        )?;
    let mut group = ProcessGroupGuard::new(child.id());
    let mut client = Client {
        input: child.stdin.take().context("missing ACP stdin")?,
        output: BufReader::new(child.stdout.take().context("missing ACP stdout")?),
        remaining: MAX_WIRE,
        session: None,
        text: String::new(),
    };
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(anyhow::anyhow!("external review cancelled")),
        answer = timeout(Duration::from_secs(reviewer.timeout_seconds), client.run(&scratch, prompt)) =>
            answer.unwrap_or_else(|_| Err(anyhow::anyhow!("external review timed out"))),
    };
    if result.is_err()
        && let Some(id) = client.session.take()
    {
        let _ = timeout(
            GRACE,
            client.send(json!({
                "jsonrpc":"2.0", "method":"session/cancel", "params":CancelNotification::new(id)
            })),
        )
        .await;
        tokio::time::sleep(GRACE).await;
    }
    drop(client);
    // Always reap the whole group, including on a *successful* response.
    process_group::force_kill(&mut child).await;
    group.disarm();
    timeout(Duration::from_secs(2), child.wait())
        .await
        .context("reviewer did not exit")??;
    result
}

impl Client {
    async fn run(&mut self, scratch: &Path, prompt: &str) -> Result<String> {
        let init: InitializeResponse = self
            .request(1, "initialize", InitializeRequest::new(ProtocolVersion::V1))
            .await?;
        ensure!(
            init.protocol_version == ProtocolVersion::V1,
            "reviewer does not support ACP v1"
        );
        let session: NewSessionResponse = self
            .request(2, "session/new", NewSessionRequest::new(scratch.to_owned()))
            .await?;
        let id = session.session_id;
        ensure!(
            !id.0.is_empty() && id.0.len() <= 1024,
            "invalid external session ID"
        );
        self.session = Some(id.clone());
        let reply: PromptResponse = self
            .request(
                3,
                "session/prompt",
                PromptRequest::new(id, vec![ContentBlock::Text(TextContent::new(prompt))]),
            )
            .await?;
        ensure!(
            reply.stop_reason == StopReason::EndTurn,
            "incomplete external review"
        );
        ensure!(!self.text.trim().is_empty(), "reviewer returned no text");
        Ok(std::mem::take(&mut self.text))
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        Ok(())
    }

    async fn request<T: DeserializeOwned>(
        &mut self,
        id: u32,
        method: &str,
        params: impl serde::Serialize,
    ) -> Result<T> {
        self.send(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
            .await?;
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = (&mut self.output)
                .take(MAX_FRAME + 1)
                .read_until(b'\n', &mut line)
                .await?;
            ensure!(
                n != 0,
                "reviewer exited during {method} (check isolation and executable)"
            );
            ensure!(
                n as u64 <= MAX_FRAME && n <= self.remaining,
                "ACP output limit exceeded"
            );
            self.remaining -= n;
            ensure!(line.last() == Some(&b'\n'), "truncated ACP message");
            let mut msg: Value = serde_json::from_slice(&line).context("invalid ACP JSON")?;
            ensure!(msg["jsonrpc"] == "2.0", "invalid ACP JSON-RPC version");
            if let Some(name) = msg.get("method") {
                ensure!(
                    msg.get("result").is_none() && msg.get("error").is_none(),
                    "invalid ACP request"
                );
                let name = name.as_str().context("invalid ACP method")?;
                if let Some(peer_id) = msg.get("id") {
                    ensure!(
                        peer_id.is_string() || peer_id.is_number(),
                        "invalid ACP request ID"
                    );
                    // No fs, terminal, extension or permission path leads back to Bonsai.
                    let answer = if name == "session/request_permission" {
                        json!({"jsonrpc":"2.0","id":peer_id,
                            "result":RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)})
                    } else {
                        json!({"jsonrpc":"2.0","id":peer_id,
                            "error":{"code":-32601,"message":"Unsupported client method"}})
                    };
                    self.send(answer).await?;
                } else if name == "session/update" && self.session.is_some() {
                    // Some agents advertise commands before session/new replies.
                    // Do not collect any output until our session is established.
                    self.update(msg["params"].take())?;
                }
                continue;
            }
            ensure!(msg["id"] == id, "unexpected ACP response ID");
            // Do not surface arbitrary peer error text, data or stderr.
            ensure!(
                msg.get("error").is_none(),
                "external reviewer rejected {method}"
            );
            return serde_json::from_value(msg["result"].take())
                .map_err(|_| anyhow::anyhow!("malformed ACP response to {method}"));
        }
    }

    fn update(&mut self, params: Value) -> Result<()> {
        let notification: SessionNotification = serde_json::from_value(params)
            .map_err(|_| anyhow::anyhow!("invalid ACP session update"))?;
        ensure!(
            self.session.as_ref() == Some(&notification.session_id),
            "unexpected ACP session"
        );
        if let SessionUpdate::AgentMessageChunk(chunk) = notification.update {
            let ContentBlock::Text(text) = chunk.content else {
                bail!("external review supports text only");
            };
            ensure!(
                self.text.len() + text.text.len() <= MAX_TEXT,
                "review text limit exceeded"
            );
            self.text.push_str(&text.text);
        }
        Ok(())
    }
}

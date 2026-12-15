//! MCP data surfaces and background catalog refresh. All returned content is
//! third-party data; resource URIs are never interpreted as local paths.
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result};
use rmcp::model::{Prompt, Resource, Tool as RemoteTool};

use super::{
    McpConnection, McpHub, McpServerHandle, allowed_tools, cache, publish_tools, register_mcp_tools,
};
use crate::tool::ToolRegistry;

const CONTENT_LIMIT: usize = 64 * 1024;
const TOTAL_LIMIT: usize = 256 * 1024;

#[derive(Debug, Clone, Default)]
pub(super) struct Catalog {
    pub tools: Option<Vec<RemoteTool>>,
    pub resources: Vec<Resource>,
    pub prompts: Vec<Prompt>,
    pub errors: Vec<String>,
}

pub(super) struct Monitor(pub tokio::task::JoinHandle<()>);
impl Drop for Monitor {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) async fn refresh(
    handle: &Arc<McpServerHandle>,
    connection: &Arc<McpConnection>,
    tools: Option<Vec<RemoteTool>>,
) -> Result<()> {
    let (tools, resources, prompts) = tokio::join!(
        async {
            match tools {
                Some(tools) => Ok(tools),
                None => tokio::time::timeout(super::STARTUP_TIMEOUT, connection.list_tools())
                    .await
                    .context("MCP tool discovery timed out")?,
            }
        },
        async {
            tokio::time::timeout(super::STARTUP_TIMEOUT, connection.list_resources())
                .await
                .context("MCP resource discovery timed out")?
        },
        async {
            tokio::time::timeout(super::STARTUP_TIMEOUT, connection.list_prompts())
                .await
                .context("MCP prompt discovery timed out")?
        }
    );
    let tools = allowed_tools(&handle.config, tools?);
    let mut catalog = handle
        .catalog
        .read()
        .map_err(|_| anyhow::anyhow!("MCP catalog lock poisoned"))?
        .clone();
    catalog.tools = Some(tools.clone());
    catalog.errors.clear();
    anyhow::ensure!(
        serde_json::to_vec(&tools)?.len() <= 8 * 1024 * 1024,
        "MCP tools exceed metadata size limit"
    );
    match resources {
        Ok(resources) if serde_json::to_vec(&resources)?.len() <= 8 * 1024 * 1024 => {
            catalog.resources = resources
        }
        Ok(_) => catalog
            .errors
            .push("resources: metadata exceeds 8 MiB".into()),
        Err(error) => catalog
            .errors
            .push(format!("resources: {}", super::redacted_error(&error))),
    }
    match prompts {
        Ok(prompts) if serde_json::to_vec(&prompts)?.len() <= 8 * 1024 * 1024 => {
            catalog.prompts = prompts
        }
        Ok(_) => catalog
            .errors
            .push("prompts: metadata exceeds 8 MiB".into()),
        Err(error) => catalog
            .errors
            .push(format!("prompts: {}", super::redacted_error(&error))),
    }
    if let Some(inventory) = handle.cached_inventory.get()
        && !inventory.path.as_os_str().is_empty()
        && let Err(error) = cache::save(&inventory.path, &tools)
    {
        tracing::warn!(%error, "failed to cache refreshed MCP tools");
    }
    *handle
        .catalog
        .write()
        .map_err(|_| anyhow::anyhow!("MCP catalog lock poisoned"))? = catalog;
    publish_catalog(handle).await
}
async fn publish_catalog(handle: &Arc<McpServerHandle>) -> Result<()> {
    let runtime = handle.runtime();
    let tools = publish_tools(
        super::mcp_server_name(&handle.extension_id),
        handle.source,
        &runtime,
        handle,
    )
    .await;
    let mut registry = ToolRegistry::new();
    register_mcp_tools(&mut registry, &tools, &handle.extensions);
    if let Some(publication) = handle
        .publication
        .lock()
        .map_err(|_| anyhow::anyhow!("MCP publication lock poisoned"))?
        .upgrade()
    {
        publication
            .set(registry)
            .map_err(|_| anyhow::anyhow!("MCP publication lock poisoned"))?;
    }
    handle
        .runtime_deps
        .changes
        .send_modify(|generation| *generation = generation.wrapping_add(1));
    Ok(())
}

pub(super) fn start_monitor(handle: &Arc<McpServerHandle>, connection: Arc<McpConnection>) {
    let weak = Arc::downgrade(handle);
    let task = tokio::spawn(async move {
        let subscription =
            match tokio::time::timeout(Duration::from_secs(5), connection.listen()).await {
                Ok(Ok(subscription)) => subscription,
                result => {
                    tracing::debug!(?result, "MCP subscription unavailable");
                    None
                }
            };
        // Drain modern subscriptions independently, so a change arriving during
        // an RPC invalidates dispatch immediately, just like a legacy callback.
        let _subscription_reader = subscription.map(|mut stream| {
            let connection = connection.clone();
            Monitor(tokio::spawn(async move {
                loop {
                    match stream.next().await {
                        Ok(Some(_)) => connection.events.changed(),
                        _ => {
                            connection.events.changed();
                            loop {
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                match tokio::time::timeout(
                                    Duration::from_secs(5),
                                    connection.listen(),
                                )
                                .await
                                {
                                    Ok(Ok(Some(replacement))) => {
                                        stream = replacement;
                                        connection.events.changed();
                                        break;
                                    }
                                    Ok(Ok(None)) => return,
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }))
        });
        loop {
            if !connection.events.dirty.load(Ordering::Acquire) {
                connection.events.notify.notified().await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            let epoch = connection.events.generation.load(Ordering::Acquire);
            let Some(handle) = weak.upgrade() else {
                break;
            };
            if handle.ensure_active().is_err() {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            if let Err(error) = refresh(&handle, &connection, None).await {
                connection.events.dirty.store(true, Ordering::Release);
                tracing::warn!(error = %super::redacted_error(&error), "MCP catalog refresh failed; stale tools blocked");
                // Bound retries even when a server repeatedly sends notifications.
                tokio::time::sleep(Duration::from_secs(1)).await;
            } else {
                connection.events.applied.store(epoch, Ordering::Release);
                connection.events.dirty.store(false, Ordering::Release);
                if connection.events.generation.load(Ordering::Acquire) != epoch {
                    connection.events.dirty.store(true, Ordering::Release);
                }
            }
        }
    });
    if let Ok(mut monitor) = handle.monitor.lock() {
        *monitor = Some(Monitor(task));
    }
}

impl McpServerHandle {
    pub(super) fn current_tools(&self) -> Vec<RemoteTool> {
        self.catalog
            .read()
            .ok()
            .and_then(|catalog| catalog.tools.clone())
            .or_else(|| {
                self.cached_inventory
                    .get()
                    .map(|inventory| inventory.tools.clone())
            })
            .unwrap_or_default()
    }

    pub(super) fn ensure_tool_current(
        &self,
        name: &str,
        schema: &serde_json::Value,
        connection: &McpConnection,
    ) -> Result<()> {
        self.ensure_active()?;
        anyhow::ensure!(
            !connection.events.dirty.load(Ordering::Acquire)
                && connection.events.generation.load(Ordering::Acquire)
                    == connection.events.applied.load(Ordering::Acquire),
            "MCP tools are refreshing; retry after the catalog update"
        );
        let tools = self.current_tools();
        let current = tools.iter().find(|tool| tool.name.as_ref() == name);
        anyhow::ensure!(
            current.is_some_and(
                |tool| serde_json::Value::Object((*tool.input_schema).clone()) == *schema
            ),
            "MCP tool was removed or its schema changed; retry with the refreshed tool catalog"
        );
        Ok(())
    }

    async fn authorize_surface(&self, operation: &str, identity: &str) -> Result<()> {
        self.ensure_active()?;
        let id = format!(
            "mcp.{}.{operation}",
            super::mcp_server_name(&self.extension_id)
        );
        let key = format!(
            "{id}@{operation}:{}",
            blake3::hash(format!("{:?}:{identity}", self.config.declared).as_bytes()).to_hex()
        );
        self.gate
            .authorize(
                &id,
                &key,
                super::mcp_server_name(&self.extension_id),
                &self.config.declared,
                &crate::redact::redact(&identity.chars().take(200).collect::<String>()),
            )
            .await?;
        self.ensure_active()
    }
}

impl McpHub {
    pub(crate) fn resource_candidates(&self) -> Vec<(String, String, String)> {
        self.servers
            .iter()
            .filter(|(_, handle)| handle.ensure_active().is_ok())
            .flat_map(|(name, handle)| {
                handle
                    .catalog
                    .read()
                    .map(|catalog| {
                        catalog
                            .resources
                            .iter()
                            .map(|resource| {
                                (name.clone(), resource.uri.clone(), resource.name.clone())
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .collect()
    }
    pub(crate) fn prompt_candidates(&self) -> Vec<(String, String)> {
        self.servers
            .iter()
            .filter(|(_, handle)| handle.ensure_active().is_ok())
            .flat_map(|(name, handle)| {
                handle
                    .catalog
                    .read()
                    .map(|catalog| {
                        catalog
                            .prompts
                            .iter()
                            .map(|prompt| {
                                (
                                    format!("/mcp:{name}:{}", prompt.name),
                                    prompt.description.clone().unwrap_or_default(),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .collect()
    }
    pub(crate) async fn resources(&self, server: &str) -> Result<String> {
        let handle = self.server(server)?;
        let _ = handle.connection_for_tool().await?;
        let catalog = handle
            .catalog
            .read()
            .map_err(|_| anyhow::anyhow!("MCP catalog lock poisoned"))?;
        let errors = catalog
            .errors
            .iter()
            .filter(|error| error.starts_with("resources:"))
            .cloned()
            .collect::<Vec<_>>();
        anyhow::ensure!(errors.is_empty(), "{}", errors.join("; "));
        Ok(format!(
            "Resources for {server}:\n{}",
            catalog
                .resources
                .iter()
                .map(|resource| format!("  @{}:{} — {}", server, resource.uri, resource.name))
                .collect::<Vec<_>>()
                .join("\n")
        ))
    }
    pub(crate) async fn prompts(&self, server: &str) -> Result<String> {
        let handle = self.server(server)?;
        let _ = handle.connection_for_tool().await?;
        let catalog = handle
            .catalog
            .read()
            .map_err(|_| anyhow::anyhow!("MCP catalog lock poisoned"))?;
        let errors = catalog
            .errors
            .iter()
            .filter(|error| error.starts_with("prompts:"))
            .cloned()
            .collect::<Vec<_>>();
        anyhow::ensure!(errors.is_empty(), "{}", errors.join("; "));
        Ok(format!(
            "Prompts for {server}:\n{}",
            catalog
                .prompts
                .iter()
                .map(|prompt| format!(
                    "  /mcp:{}:{} {}",
                    server,
                    prompt.name,
                    prompt
                        .arguments
                        .as_deref()
                        .unwrap_or_default()
                        .iter()
                        .map(|arg| if arg.required == Some(true) {
                            format!("{}=<required>", arg.name)
                        } else {
                            format!("[{}]", arg.name)
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                ))
                .collect::<Vec<_>>()
                .join("\n")
        ))
    }
    pub(crate) async fn read_resource(&self, server: &str, uri: &str) -> Result<String> {
        let handle = self.server(server)?;
        handle.authorize_surface("resource", uri).await?;
        let connection = handle.connection_for_tool().await?;
        let result = tokio::time::timeout(
            Duration::from_secs(handle.config.timeout_secs),
            connection.read_resource(uri),
        )
        .await
        .context("MCP resource read timed out")??;
        handle.ensure_active()?;
        let value = serde_json::to_value(result)?;
        let mut output = String::new();
        for content in value["contents"]
            .as_array()
            .context("MCP resource omitted contents")?
        {
            let text = content
                .get("text")
                .and_then(|text| text.as_str())
                .context("binary MCP resource content is not supported; select a text resource")?;
            anyhow::ensure!(
                output.len().saturating_add(text.len()) <= CONTENT_LIMIT,
                "MCP resource exceeds the 64 KiB attachment limit"
            );
            output.push_str(text);
            output.push('\n');
        }
        Ok(crate::tool::wrap_untrusted_content(
            &format!("mcp-resource:{server}:{uri}"),
            &output,
        ))
    }
    /// Resolve qualified mentions before file expansion, so server URIs never
    /// create local read evidence or filesystem grants.
    pub(crate) async fn expand_resources(&self, text: &str) -> Result<String> {
        let mut result = String::new();
        let mentions = crate::mention::qualified_mentions(text);
        let mut total = 0usize;
        for (_raw, server, uri) in mentions {
            anyhow::ensure!(
                self.servers.contains_key(&server),
                "unknown MCP server '{server}'"
            );
            let body = self.read_resource(&server, &uri).await?;
            total = total.saturating_add(body.len());
            anyhow::ensure!(
                total <= TOTAL_LIMIT,
                "MCP attachments exceed the 256 KiB turn limit"
            );
            result.push_str("\n\n");
            result.push_str(&body);
        }
        Ok(result)
    }
    pub(crate) async fn prompt_draft(&self, input: &str) -> Result<String> {
        let (command, args) = input
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((input.trim(), ""));
        let (server, name) = command
            .strip_prefix("/mcp:")
            .and_then(|rest| rest.split_once(':'))
            .context("Use /mcp:<server>:<prompt> [name=value ...] or a JSON argument object")?;
        let handle = self.server(server)?;
        let connection = handle.connection_for_tool().await?;
        let arguments = Self::prompt_arguments(&handle, name, args)?;
        handle
            .authorize_surface(
                "prompt",
                &format!("{name}:{}", serde_json::to_string(&arguments)?),
            )
            .await?;
        let prompt = tokio::time::timeout(
            Duration::from_secs(handle.config.timeout_secs),
            connection.get_prompt(name, arguments),
        )
        .await
        .context("MCP prompt timed out")??;
        handle.ensure_active()?;
        let value = serde_json::to_value(prompt)?;
        let mut draft = format!("MCP prompt from {server}:{name}\n\n");
        for message in value["messages"]
            .as_array()
            .context("MCP prompt omitted messages")?
        {
            let text = message["content"]["text"].as_str().context(
                "this prompt contains unsupported non-text content; it was not submitted",
            )?;
            anyhow::ensure!(
                draft.len().saturating_add(text.len()) <= CONTENT_LIMIT,
                "MCP prompt exceeds 64 KiB"
            );
            // Roles are rendered as template text, never inserted into history
            // as fabricated assistant/system turns. The user reviews this draft.
            if message["role"] == "assistant" {
                draft.push_str("[Template assistant example]\n");
            }
            draft.push_str(text);
            draft.push_str("\n\n");
        }
        Ok(draft)
    }
    fn prompt_arguments(
        handle: &McpServerHandle,
        name: &str,
        args: &str,
    ) -> Result<serde_json::Map<String, serde_json::Value>> {
        let mut arguments = serde_json::Map::new();
        if args.starts_with('{') {
            arguments = serde_json::from_str(args)
                .context("invalid MCP prompt arguments; expected a JSON object of strings")?;
        } else {
            for arg in args.split_whitespace() {
                let (name, value) = arg.split_once('=').context(
                    "prompt arguments use name=value; use JSON for values containing spaces",
                )?;
                anyhow::ensure!(
                    arguments
                        .insert(
                            name.to_string(),
                            serde_json::Value::String(value.to_string())
                        )
                        .is_none(),
                    "duplicate prompt argument '{name}'"
                );
            }
        }
        {
            let catalog = handle
                .catalog
                .read()
                .map_err(|_| anyhow::anyhow!("MCP catalog lock poisoned"))?;
            let prompt = catalog
                .prompts
                .iter()
                .find(|prompt| prompt.name == name)
                .context("unknown MCP prompt; list available prompts with /mcp prompts <server>")?;
            for arg in prompt.arguments.as_deref().unwrap_or_default() {
                anyhow::ensure!(
                    arg.required != Some(true) || arguments.contains_key(&arg.name),
                    "missing required prompt argument '{}'",
                    arg.name
                );
            }
            for (key, value) in &arguments {
                anyhow::ensure!(
                    value.is_string()
                        && prompt
                            .arguments
                            .as_deref()
                            .unwrap_or_default()
                            .iter()
                            .any(|arg| arg.name == *key),
                    "unknown or non-string prompt argument '{key}'"
                );
            }
        }
        Ok(arguments)
    }
}

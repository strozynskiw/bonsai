use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::batch::{Results, TaskArgs, declares_batch, tasks_schema};
use super::catalog::{
    SubagentRunLimits, builtin_agent, builtin_settings_model_chain, custom_subagent_limits,
    frontmatter_model_chain, grantable_agent_tool, merged_agent_entries, registry_grants_mutation,
    registry_is_read_only, writing_registry,
};
use super::runner::{SubagentRunSpec, SubagentRunner};
use crate::agent::ExecutionLaneKind;
use crate::subagent::SubagentModelChain;
use crate::tool::schema::{
    boolean_property, closed_object, parse_args, rejected_args, string_property,
};
use crate::tool::{
    ParallelPolicy, StartedBy, Tool, ToolExecutionContext, ToolOutput, ToolRegistry,
};

pub struct AgentTool {
    name: &'static str,
    pub(super) runner: SubagentRunner,
    /// User-defined custom agents. Reserved built-in ids resolve first;
    /// every other name is read from this hot-swappable registry so the TUI can
    /// add or remove definitions mid-session.
    custom_agents: crate::resource::agent::SharedAgentRegistry,
    batch_agents: Option<Arc<crate::resource::agent::AgentRegistry>>,
    builtin_settings: crate::subagent::SharedBuiltinSubagentSettings,
}

impl std::fmt::Debug for AgentTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentTool").finish_non_exhaustive()
    }
}

impl AgentTool {
    #[cfg(test)]
    pub(crate) fn new(
        runner: SubagentRunner,
        custom_agents: crate::resource::agent::SharedAgentRegistry,
    ) -> Self {
        Self::new_with_settings(
            runner,
            custom_agents,
            crate::subagent::SharedBuiltinSubagentSettings::default(),
        )
    }

    pub(crate) fn new_with_settings(
        runner: SubagentRunner,
        custom_agents: crate::resource::agent::SharedAgentRegistry,
        builtin_settings: crate::subagent::SharedBuiltinSubagentSettings,
    ) -> Self {
        Self::new_named_with_settings("agent", runner, custom_agents, builtin_settings)
    }

    fn new_named_with_settings(
        name: &'static str,
        runner: SubagentRunner,
        custom_agents: crate::resource::agent::SharedAgentRegistry,
        builtin_settings: crate::subagent::SharedBuiltinSubagentSettings,
    ) -> Self {
        Self {
            name,
            runner,
            custom_agents,
            batch_agents: None,
            builtin_settings,
        }
    }

    /// Resolve and run the requested subagent, carrying its token usage back even
    /// on error/timeout and surfacing any run error as the tool result (rather
    /// than an `Err` that would strand the subagent's spend).
    async fn run_delegation(
        &self,
        args: serde_json::Value,
        cancellation: CancellationToken,
        child_budget: crate::run_budget::ChildBudget,
        effect_observer: Option<crate::output::SharedSink>,
        started_by: StartedBy,
    ) -> Result<ToolOutput> {
        let payload = args.to_string();
        let AgentToolArgs {
            agent,
            prompt,
            run_in_background,
            tasks,
        } = parse_args(self.name, args)?;
        // Some models fill in every optional field, so blank means absent.
        let given = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
        let tasks = tasks.filter(|tasks| !tasks.is_empty());
        let agent = given(agent);
        let mut names = agent
            .iter()
            .chain(tasks.iter().flatten().map(|task| &task.agent));
        if started_by == StartedBy::Model
            && let Some(name) = names.find(|name| {
                builtin_agent(name).is_some_and(|spec| spec.started_by == StartedBy::Bonsai)
            })
        {
            anyhow::bail!(
                "Only the user starts '{name}' agents, with a plan and `/batch`. Pick another agent."
            );
        }
        let (agent, prompt) = match (agent, given(prompt), tasks) {
            (Some(agent), Some(prompt), None) => (agent, prompt),
            (None, None, Some(_)) if run_in_background => anyhow::bail!(
                "`tasks` always run in the foreground. Leave out `run_in_background`."
            ),
            (None, None, Some(tasks)) => {
                let results = match started_by {
                    StartedBy::Model => Results::Separate,
                    StartedBy::Bonsai => Results::Combined,
                };
                return self
                    .run_batch(tasks, results, cancellation, child_budget, effect_observer)
                    .await;
            }
            _ => {
                return Err(rejected_args(
                    self.name,
                    &payload,
                    "give either `agent` and `prompt` for one task, or `tasks` for several",
                ));
            }
        };
        let resolved = self.resolve_for(&agent, &prompt)?;
        let grants_mutation = registry_grants_mutation(&resolved.registry);
        if run_in_background
            && !self.runner.has_background_wake()
            && let Some(sink) = effect_observer.as_ref()
        {
            sink.status(
                "Background subagents are unavailable in this session; running synchronously.",
            );
        }
        if run_in_background && self.runner.has_background_wake() {
            return self.start_background(resolved, prompt, child_budget, effect_observer);
        }
        let (result, usage, usage_turns, delegated_read_evidence) = self
            .runner
            .run_new_with_budget(
                resolved.into_run_spec(prompt),
                cancellation,
                child_budget,
                effect_observer,
            )
            .await;
        let (text, status) = match result {
            Ok(text) => (text, crate::output::ToolExecutionStatus::Succeeded),
            Err(err) => (
                format!("Error: {err}"),
                crate::output::ToolExecutionStatus::Failed,
            ),
        };
        Ok(ToolOutput::TextWithUsage {
            text,
            status,
            usage,
            usage_turns,
            delegated_read_evidence,
            workspace_effect: if grants_mutation {
                crate::tool::ToolWorkspaceEffect::Unscoped
            } else {
                crate::tool::ToolWorkspaceEffect::NoMutation
            },
        })
    }

    /// Resolve an agent for one task, and check the task before anything is
    /// launched, so a bad name, tool list or path fails fast.
    pub(super) fn resolve_for(&self, agent: &str, prompt: &str) -> Result<ResolvedAgent> {
        if let Some(batch_agents) = &self.batch_agents {
            let current = crate::resource::agent::snapshot(&self.custom_agents);
            if !Arc::ptr_eq(batch_agents, &current) && batch_agents.get(agent) != current.get(agent)
            {
                anyhow::bail!(
                    "Subagent definitions changed after this batch was planned. Retry the delegation using the current definitions."
                );
            }
        }
        let resolved = self.resolve(agent)?;
        if let Some(path) = outside_project_path_in_prompt(prompt, &self.runner.project_root) {
            anyhow::bail!(
                "Subagent task references existing path '{}' outside the current project root '{}'. Subagents are confined to the current project and cannot inspect it. Launch Bonsai from that project instead of retrying this delegation or falling back to shell commands in the current scope.",
                path.display(),
                self.runner.project_root.display(),
            );
        }
        Ok(resolved)
    }

    fn start_background(
        &self,
        resolved: ResolvedAgent,
        prompt: String,
        child_budget: crate::run_budget::ChildBudget,
        effect_observer: Option<crate::output::SharedSink>,
    ) -> Result<ToolOutput> {
        if child_budget.cost_micros.is_some() || child_budget.incomplete {
            anyhow::bail!(
                "run_in_background is unavailable with a session cost limit or incomplete budget accounting. Run the subagent synchronously."
            );
        }
        if child_budget.billed_tokens.is_some() {
            anyhow::bail!(
                "run_in_background is unavailable while a cumulative billed-token hard limit is configured; run the subagent synchronously so its allowance can be enforced and absorbed before more work starts."
            );
        }
        if let Some(name) = &resolved.unresolved_grant {
            anyhow::bail!(
                "Cannot confirm read-only access for unavailable tool '{name}'. Run the subagent synchronously."
            );
        }
        if !registry_is_read_only(&resolved.registry) {
            anyhow::bail!(
                "run_in_background is only supported for read-only subagents; run mutating subagents synchronously so permission prompts and edits stay in the active turn."
            );
        }
        let name = resolved.name.clone();
        let subtask_id = self
            .runner
            .run_in_background(resolved.into_run_spec(prompt), effect_observer);
        let message = format!(
            "Started background subagent {subtask_id} ({}). I will resume when it finishes.",
            name
        );
        Ok(ToolOutput::SubagentStarted {
            subtask_id,
            message,
        })
    }

    /// Resolve an agent name to its framing + scoped tool registry. Built-in ids
    /// are reserved. A legacy same-name file may retain model and enabled
    /// settings, but cannot replace the compiled prompt, tools, or run limits.
    pub(super) fn resolve(&self, name: &str) -> Result<ResolvedAgent> {
        // Snapshot the live registry (the composer may swap it mid-session).
        let custom_agents = self
            .batch_agents
            .clone()
            .unwrap_or_else(|| crate::resource::agent::snapshot(&self.custom_agents));
        if let Some(spec) = builtin_agent(name) {
            let settings = self.builtin_settings.get(spec.id);
            // Pre-DB releases stored built-in model/enable edits in a same-name
            // Markdown file. Every resolver mode may consume only those legacy
            // settings; prompt, tools, and limits always remain compiled.
            let legacy = if settings.is_none() {
                custom_agents.get(name)
            } else {
                None
            };
            let enabled = settings
                .as_ref()
                .map(|settings| settings.enabled)
                .or_else(|| legacy.map(|def| def.enabled))
                .unwrap_or(true);
            if !enabled {
                return Err(anyhow!("Agent '{name}' is disabled."));
            }
            return Ok(ResolvedAgent {
                name: spec.name.to_string(),
                instructions: spec.instructions.to_string(),
                registry: match spec.started_by {
                    StartedBy::Model => self.runner.read_only_registry().clone(),
                    StartedBy::Bonsai => writing_registry(self.runner.full_registry()),
                },
                unresolved_grant: None,
                model_chain: settings
                    .as_ref()
                    .map(builtin_settings_model_chain)
                    .or_else(|| legacy.map(frontmatter_model_chain))
                    .unwrap_or_default(),
                limits: spec.budget.limits(),
            });
        }
        match custom_agents.get(name) {
            Some(def) if def.enabled && def.allows_subagent() => {
                let (registry, unresolved_grant) = self.scoped_registry(def.tools.as_deref())?;
                return Ok(ResolvedAgent {
                    name: def.name.clone(),
                    instructions: def.instructions.clone(),
                    registry,
                    unresolved_grant,
                    model_chain: frontmatter_model_chain(def),
                    limits: custom_subagent_limits(def.max_turns),
                });
            }
            Some(def) if !def.enabled => {
                return Err(anyhow!("Agent '{name}' is disabled."));
            }
            Some(_) => {
                return Err(anyhow!(
                    "Agent '{name}' is not available as a delegated subagent."
                ));
            }
            None => {}
        }
        let available: Vec<String> =
            merged_agent_entries(&custom_agents, &self.builtin_settings.snapshot())
                .into_iter()
                .map(|(name, _)| name)
                .collect();
        Err(anyhow!(
            "Unknown agent '{name}'. Available: {}.",
            available.join(", ")
        ))
    }

    /// Build a scoped registry from a custom agent's declared `tools:`, filtering
    /// the full grantable registry. `None` keeps the read-only default set (so an
    /// unscoped delegation stays safe). A declared name that isn't grantable, or
    /// isn't in the subagent's full registry, is skipped (surfaced separately by
    /// `/agents`) rather than failing the whole delegation.
    fn scoped_registry(
        &self,
        tools: Option<&[String]>,
    ) -> Result<(Arc<ToolRegistry>, Option<String>)> {
        let Some(tools) = tools else {
            return Ok((self.runner.read_only_registry().clone(), None));
        };
        let full_registry = self.runner.full_registry();
        let mut registry = ToolRegistry::new();
        let mut unresolved = None;
        for name in tools {
            if let Some(tool) = grantable_agent_tool(full_registry, name) {
                registry.register(tool);
            } else if crate::extension::is_mcp_tool_grant_name(name)
                && full_registry.extensions_loading()
            {
                anyhow::bail!(
                    "MCP tools are still loading; retry this delegation after discovery finishes"
                );
            } else {
                unresolved.get_or_insert_with(|| name.clone());
            }
        }
        Ok((Arc::new(registry), unresolved))
    }
}
pub(super) fn outside_project_path_in_prompt(prompt: &str, project_root: &Path) -> Option<PathBuf> {
    let canonical_root = project_root.canonicalize().ok()?;
    prompt.split_whitespace().find_map(|token| {
        let token = token.trim_matches(|character: char| {
            matches!(
                character,
                '`' | '\''
                    | '"'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '<'
                    | '>'
                    | ','
                    | ';'
                    | ':'
                    | '.'
                    | '!'
                    | '?'
            )
        });
        let path = Path::new(token);
        if !path.is_absolute() {
            return None;
        }
        // Skip filesystem root and known top-level system directories —
        // these appear in generated prompt content, never as real delegation
        // targets. Check the original token before canonicalization, because
        // canonicalize resolves symlinks (e.g. /Users → /System/Volumes/Data/Users
        // on macOS).
        if is_harmless_system_path(path) {
            return None;
        }
        let canonical = match path.canonicalize() {
            Ok(canonical) => canonical,
            Err(_) => {
                let without_location = trim_source_location(token);
                if without_location == token {
                    return None;
                }
                let trimmed = Path::new(without_location);
                if is_harmless_system_path(trimmed) {
                    return None;
                }
                trimmed.canonicalize().ok()?
            }
        };
        (!canonical.starts_with(&canonical_root)).then_some(canonical)
    })
}

/// Returns true for filesystem root (`/`) and top-level system directories that
/// appear in generated prompt text but are never genuine subagent delegation
/// targets (e.g. a bare `/` or `/Users` token in the project context block).
fn is_harmless_system_path(path: &Path) -> bool {
    // The filesystem root itself has no parent.
    if path.parent().is_none() {
        return true;
    }
    // Top-level directory directly under `/` (e.g. /Users, /tmp, /etc).
    if path.parent().is_some_and(|p| p.parent().is_none())
        && let Some(name) = path.file_name().and_then(|n| n.to_str())
    {
        return matches!(
            name,
            "Users"
                | "home"
                | "tmp"
                | "var"
                | "etc"
                | "dev"
                | "proc"
                | "sys"
                | "opt"
                | "usr"
                | "root"
                | "sbin"
                | "bin"
                | "lib"
        );
    }
    false
}

fn trim_source_location(path: &str) -> &str {
    let mut end = path.len();
    for _ in 0..2 {
        let Some(separator) = path[..end].rfind(':') else {
            break;
        };
        let suffix = &path[separator + 1..end];
        if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
            break;
        }
        end = separator;
    }
    &path[..end]
}

/// A resolved agent ready to run: its framing prompt, scoped tool registry, and
/// the frontmatter model override (if any; a live `/subagents` override still wins
/// over this when the provider is minted).
pub(super) struct ResolvedAgent {
    pub(super) name: String,
    pub(super) instructions: String,
    pub(super) registry: Arc<ToolRegistry>,
    unresolved_grant: Option<String>,
    pub(super) model_chain: SubagentModelChain,
    pub(super) limits: SubagentRunLimits,
}

impl ResolvedAgent {
    pub(super) fn is_read_only(&self) -> Option<bool> {
        self.unresolved_grant
            .is_none()
            .then(|| registry_is_read_only(&self.registry))
    }

    pub(super) fn into_run_spec(self, task: String) -> SubagentRunSpec {
        SubagentRunSpec {
            batch_task: None,
            label: self.name,
            instructions: self.instructions,
            task,
            registry: self.registry,
            unresolved_grant: self.unresolved_grant,
            model_chain: self.model_chain,
            lane_kind: ExecutionLaneKind::Subagent,
            limits: self.limits,
        }
    }
}
#[derive(Debug, Deserialize)]
struct AgentToolArgs {
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    run_in_background: bool,
    #[serde(default)]
    tasks: Option<Vec<TaskArgs>>,
}

#[async_trait]
impl Tool for AgentTool {
    fn snapshot_for_batch(&self) -> Option<Arc<dyn Tool>> {
        Some(Arc::new(Self {
            name: self.name,
            runner: self.runner.clone(),
            custom_agents: self.custom_agents.clone(),
            batch_agents: Some(crate::resource::agent::snapshot(&self.custom_agents)),
            builtin_settings: self.builtin_settings.clone(),
        }))
    }
    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::Delegated
    }

    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        if self.runner.has_background_wake() {
            "Delegate one scoped project task and return its conclusion. Names are in the \
Subagents index. Batch independent read-only calls in one turn; use background mode for broad \
read-only scans. Custom agents receive only their declared tools. All paths must stay in-project."
        } else {
            "Delegate one scoped project task and return its conclusion. Names are in the \
Subagents index. Batch independent read-only calls in one turn. Background mode is unavailable \
in this session; delegations run synchronously. Custom agents receive only their declared tools. \
All paths must stay in-project."
        }
    }

    fn parameters_schema(&self) -> serde_json::Value {
        let mut properties = vec![
            ("agent", string_property("The subagent's name.")),
            ("prompt", string_property("The focused task or question.")),
        ];
        // Offer background mode only where it exists. A call that asks for it
        // anyway still runs, in the foreground.
        if self.runner.has_background_wake() {
            properties.push((
                "run_in_background",
                boolean_property(
                    "If true, start a read-only subagent in the background and return immediately.",
                ),
            ));
        }
        properties.push(("tasks", tasks_schema()));
        closed_object(properties, &[])
    }

    fn parallel_policy(&self) -> ParallelPolicy {
        // Conservative whole-tool default; the batcher prefers the per-call
        // `delegation_is_read_only` classification below, which lets a fan-out
        // of read-only subagents run in parallel.
        ParallelPolicy::Serialized
    }

    fn delegation_is_read_only(&self, args: &serde_json::Value) -> Option<bool> {
        // An unresolvable target yields `None`, so the batcher serializes it.
        let read_only = |args: &serde_json::Value| {
            let name = args.get("agent").and_then(|value| value.as_str())?;
            self.resolve(name).ok()?.is_read_only()
        };
        if !declares_batch(args) {
            return read_only(args);
        }
        let tasks = args.get("tasks")?.as_array()?;
        tasks
            .iter()
            .map(read_only)
            .try_fold(true, |all, one| Some(one? && all))
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        // No execution context here, so no parent token is available — fall back
        // to a detached one. The run loop always calls `execute_with_context`,
        // which forwards the real token.
        self.run_delegation(
            args,
            CancellationToken::new(),
            Default::default(),
            None,
            StartedBy::Model,
        )
        .await
    }

    async fn execute_with_context(
        &self,
        args: serde_json::Value,
        context: ToolExecutionContext,
    ) -> Result<ToolOutput> {
        // Forward the parent's cancellation token so a user cancel reaches the
        // nested run's own cooperative checks, not only via future-drop.
        let cancellation = context.cancellation_token().unwrap_or_default();
        self.run_delegation(
            args,
            cancellation,
            context.child_budget(),
            Some(context.sink().clone()),
            context.started_by(),
        )
        .await
    }
}

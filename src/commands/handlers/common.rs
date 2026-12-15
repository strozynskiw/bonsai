use super::super::*;
use crate::agent::CompactionSummaryPolicy;
use crate::commands::CommandRuntimeContext;
use crate::commands::autonomy::{
    AutonomyCommandRequest, autonomy_set_message, autonomy_status_message, parse_autonomy_command,
};
use crate::commands::config_cmd::{
    ConfigCommandRequest, config_edit_message, format_config_diagnostics, format_config_view,
    parse_config_command,
};
use crate::commands::context_window_downgrade_warning;
use crate::commands::handlers::headless::unsupported_tui_feature;
use crate::commands::hooks_cmd::{apply_hooks_command, parse_hooks_command};
use crate::commands::mcp_cmd::parse_mcp_command;
use crate::commands::memory::{
    MemoryCommandRequest, format_memory_list, format_memory_view, parse_memory_command,
    parse_remember_command, unknown_memory_entry_message,
};
use crate::commands::metadata::{CommandSurface, command_surface};
use crate::commands::parse_command;
use crate::commands::providers::{
    ModelPickerOutcome, authorization_input_for_provider, authorize_provider_choices,
    open_model_picker, resolve_model_selection, resolve_provider, unauthorize_provider_choices,
    unknown_provider_error,
};
use crate::commands::sandbox::{sandbox_net_message, sandbox_set_message};
use crate::commands::self_review::{
    SelfReviewCommandRequest, parse_self_review_command, self_review_set_message,
    self_review_status_message,
};
use crate::commands::smol::{parse_smol_command, smol_set_message, smol_status_message};
use crate::commands::yolo::{YoloCommandRequest, parse_yolo_command};
use crate::memory::entry::{MemoryEntryType, MemoryTier};
use crate::model_catalog::ModelCatalog;
use crate::model_resolution::context_window_for_current_model_with_catalog;
use crate::model_role::{ModelShortcutKey, resolve_model_shortcut};
use crate::resource::agent::AgentRegistry;
use crate::resource::skill::{SkillRegistry, SkillScope};
use crate::tool::ApprovalLevel;

/// Resources borrowed for one shared slash-command invocation.
pub(in crate::commands) struct SharedCommandContext<'a> {
    input: &'a str,
    parsed: ParsedCommand<'a>,
    agent: &'a mut Agent,
    session_store: &'a mut SessionStore,
    project_root: &'a Path,
    registry: Arc<ProviderRegistry>,
    runtime: CommandRuntimeContext<'a>,
}

impl std::fmt::Debug for SharedCommandContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedCommandContext")
            .field("project_root", &self.project_root)
            .finish_non_exhaustive()
    }
}

pub(in crate::commands) type CommandFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<CommandOutcome>> + Send + 'a>>;
pub(in crate::commands) type SharedCommandHandler =
    for<'a> fn(SharedCommandContext<'a>) -> CommandFuture<'a>;

pub(in crate::commands) mod context;
pub(in crate::commands) mod memory;
pub(in crate::commands) mod posture;
pub(in crate::commands) mod providers;
pub(in crate::commands) mod resources;
pub(in crate::commands) mod session;
pub(in crate::commands) mod system;

/// Dispatch a shared slash command through its registered implementation.
///
/// # Errors
/// Returns command execution, provider/model and persistence errors unchanged.
pub(crate) async fn handle_command_with_catalog(
    input: &str,
    agent: &mut Agent,
    session_store: &mut SessionStore,
    project_root: &Path,
    _transcript: &[TranscriptItem],
    registry: Arc<ProviderRegistry>,
    runtime: CommandRuntimeContext<'_>,
) -> Result<CommandOutcome> {
    let context = SharedCommandContext {
        input,
        parsed: parse_command(input),
        agent,
        session_store,
        project_root,
        registry,
        runtime,
    };
    if let Some(handler) = crate::commands::registry::namespace_handler(input) {
        return handler(context).await;
    }
    let Some(command) = context.parsed.parts.first().copied() else {
        return Ok(CommandOutcome::default());
    };
    if let Some(spec) = crate::commands::registry::dispatch_spec(command)
        && let Some(handler) = spec.shared_handler()
    {
        return handler(context).await;
    }
    if context.parsed.parts.len() == 1
        && let Some(key) = ModelShortcutKey::from_command(command)
    {
        return shortcut(context, key).await;
    }
    fallback(context).await
}

pub(in crate::commands) fn fallback<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let mut outcome = CommandOutcome::default();
        let command = context
            .parsed
            .parts
            .first()
            .copied()
            .map(crate::commands::metadata::canonical_command_name)
            .unwrap_or_default();
        match command_surface(command) {
            Some(CommandSurface::TuiOnly {
                headless_message,
                strict_args,
            }) => {
                if *strict_args && context.parsed.parts.len() > 1 {
                    outcome.messages.push(error(format!("Usage: {command}")));
                } else {
                    outcome
                        .messages
                        .push(unsupported_tui_feature(headless_message));
                }
            }
            _ => outcome
                .messages
                .push(error(format!("Unknown command: {command}"))),
        }
        Ok(outcome)
    })
}

async fn shortcut(
    context: SharedCommandContext<'_>,
    key: ModelShortcutKey,
) -> Result<CommandOutcome> {
    let mut outcome = CommandOutcome::default();
    apply_shortcut_command(
        key,
        context.agent,
        context.session_store,
        &context.registry,
        context.runtime.catalog,
        context.runtime.active_mode,
        &mut outcome,
    )
    .await?;
    Ok(outcome)
}

async fn handle_authorize(
    arg: Option<&str>,
    agent: &mut Agent,
    session_store: &mut SessionStore,
    registry: &Arc<ProviderRegistry>,
    catalog: Option<&ModelCatalog>,
    outcome: &mut CommandOutcome,
) -> Result<()> {
    let Some(target_id) = arg.filter(|value| !value.is_empty()) else {
        outcome.modal = Some(CommandModalRequest::AuthorizeProviderPicker {
            providers: authorize_provider_choices(registry, session_store),
        });
        return Ok(());
    };
    let Some(factory) = resolve_provider(registry, target_id) else {
        outcome
            .messages
            .push(unknown_provider_error(target_id, registry));
        return Ok(());
    };

    let target_id = factory.metadata().id.to_string();
    if factory.metadata().auth_requirement.uses_codex_cache() {
        let result = crate::commands::authorize_provider_with_input_as_current(
            registry,
            &target_id,
            authorization_input_for_provider(factory.metadata()),
            session_store,
            catalog,
        )
        .await;
        match result {
            Ok(mutation) => {
                debug_assert_eq!(
                    mutation.committed_state,
                    crate::commands::ProviderAuthorizationState::Authorized
                );
                rebuild_agent_provider(agent, registry, session_store, catalog);
                outcome.messages.push(status(format!(
                    "Authorized {}",
                    factory.metadata().display_name
                )));
                outcome.messages.extend(
                    mutation
                        .warnings
                        .into_iter()
                        .map(|warning| status(warning.to_string())),
                );
            }
            Err(err) => {
                let detail = format!("{err:#}");
                let lower = detail.to_lowercase();
                if lower.contains("codex login") || lower.contains("auth.json") {
                    outcome.messages.push(error(format!(
                        "Codex login required. Run `codex login` in another terminal, then `/authorize codex` again.\n{detail}"
                    )));
                } else {
                    outcome
                        .messages
                        .push(error(format!("Authorization failed: {detail}")));
                }
            }
        }
    } else {
        outcome.modal = Some(CommandModalRequest::ApiKeyPrompt {
            provider_id: target_id,
        });
        let setup = if factory.metadata().auth_requirement.uses_endpoint_setup() {
            "endpoint setup"
        } else {
            "API key prompt"
        };
        let prompt = format!("Opening {setup} for {}...", factory.metadata().display_name);
        outcome.messages.push(status(prompt));
    }
    Ok(())
}

async fn handle_unauthorize(
    arg: Option<&str>,
    agent: &mut Agent,
    session_store: &mut SessionStore,
    registry: &Arc<ProviderRegistry>,
    catalog: Option<&ModelCatalog>,
    outcome: &mut CommandOutcome,
) -> Result<()> {
    if arg.is_none_or(|value| value.is_empty()) {
        outcome.modal = Some(CommandModalRequest::UnauthorizeProviderPicker {
            providers: unauthorize_provider_choices(registry, session_store),
        });
        return Ok(());
    }

    let target_id = arg
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| session_store.current_kind_id().to_string());

    let Some(factory) = resolve_provider(registry, &target_id) else {
        outcome
            .messages
            .push(unknown_provider_error(&target_id, registry));
        return Ok(());
    };
    let target_id = factory.metadata().id.to_string();

    let was_current = target_id == session_store.current_kind_id();
    let mutation = match unauthorize_provider(registry, &target_id, session_store, catalog).await {
        Ok(mutation) => mutation,
        Err(err) => {
            outcome
                .messages
                .push(error(format!("Unauthorize failed: {:#}", err)));
            return Ok(());
        }
    };
    debug_assert_eq!(
        mutation.committed_state,
        crate::commands::ProviderAuthorizationState::Unauthorized
    );

    if was_current {
        rebuild_agent_provider(agent, registry, session_store, catalog);
    }

    let display = registry
        .lookup(&target_id)
        .map(|factory| factory.metadata().display_name.as_ref())
        .unwrap_or(target_id.as_str());
    outcome
        .messages
        .push(status(format!("Cleared Bonsai auth for {}", display)));
    outcome.messages.extend(
        mutation
            .warnings
            .into_iter()
            .map(|warning| status(warning.to_string())),
    );
    if factory.metadata().auth_requirement.uses_codex_cache() {
        outcome.messages.push(status(
            "Codex auth cache was not removed from ~/.codex/auth.json".to_string(),
        ));
    }
    Ok(())
}

/// Switch the live model + reasoning to the model bound to `key`, persisting
/// the change and rebuilding the agent's provider.
async fn apply_shortcut_command(
    key: ModelShortcutKey,
    agent: &mut Agent,
    session_store: &mut SessionStore,
    registry: &Arc<ProviderRegistry>,
    catalog: Option<&ModelCatalog>,
    active_mode: Option<crate::agent::AgentMode>,
    outcome: &mut CommandOutcome,
) -> Result<()> {
    let Some(shortcut_selection) = resolve_model_shortcut(registry, session_store, catalog, key)
    else {
        let command = key.as_command();
        let mut suggestions = crate::commands::metadata::COMMANDS
            .iter()
            .map(|metadata| metadata.name)
            .collect::<Vec<_>>();
        suggestions.sort_by_key(|name| {
            (
                !name.starts_with(&command),
                strsim::levenshtein(name, &command),
                *name,
            )
        });
        suggestions.truncate(3);
        outcome.messages.push(error(format!(
            "No model shortcut assigned to {command}. Try {}. To assign it, open /model and press {} on a model in the Reasoning pane.",
            suggestions.join(", "),
            key.as_char()
        )));
        return Ok(());
    };
    let selection = ResolvedModelSelection::from(&shortcut_selection);
    let old_context_window =
        context_window_for_current_model_with_catalog(registry, session_store, catalog) as usize;
    let previous_selection = session_store.current_model_selection_input();
    apply_model_selection(
        registry,
        session_store,
        catalog,
        &selection,
        shortcut_selection.reasoning,
    );
    record_active_mode_model(session_store, active_mode, previous_selection);
    let new_context_window =
        context_window_for_current_model_with_catalog(registry, session_store, catalog) as usize;
    session_store.save_async().await?;
    rebuild_agent_provider(agent, registry, session_store, catalog);
    outcome.messages.push(status(format!(
        "Model set to {} ({}, reasoning: {})",
        selection.model,
        key.as_command(),
        shortcut_selection.reasoning
    )));
    if let Some(warning) = context_window_downgrade_warning(old_context_window, new_context_window)
    {
        outcome.messages.push(status(warning));
    }
    Ok(())
}

async fn handle_model(
    arg: Option<&str>,
    agent: &mut Agent,
    session_store: &mut SessionStore,
    registry: &Arc<ProviderRegistry>,
    catalog: Option<&ModelCatalog>,
    active_mode: Option<crate::agent::AgentMode>,
    outcome: &mut CommandOutcome,
) -> Result<()> {
    let Some(input) = arg.filter(|value| !value.is_empty()) else {
        if let Some(notice) = catalog.and_then(ModelCatalog::models_dev_refresh_notice) {
            outcome.messages.push(status(notice));
        }
        match open_model_picker(registry, session_store, agent, None, catalog).await? {
            ModelPickerOutcome::Open => outcome.modal = Some(CommandModalRequest::ModelPicker),
            ModelPickerOutcome::Rejected(message) => outcome.messages.push(message),
        }
        return Ok(());
    };

    if let Ok(key) = input.parse::<ModelShortcutKey>() {
        return apply_shortcut_command(
            key,
            agent,
            session_store,
            registry,
            catalog,
            active_mode,
            outcome,
        )
        .await;
    }

    let Some(selection) = resolve_model_selection(registry, session_store, catalog, input) else {
        outcome.messages.push(error(format!(
            "Unknown model '{input}' for provider '{}'. Run /model to browse, /refresh to update provider lists, or add local models through /providers. Trusted workspaces can also define `.bonsai/models`.",
            session_store.current_kind_id(),
        )));
        return Ok(());
    };

    // The `/model` text command carries no reasoning argument, so derive it from
    // prior session state; `apply_model_selection` then normalizes and stores it
    // against the new model.
    let requested_reasoning = crate::commands::model_switch::remembered_reasoning_for(
        registry,
        session_store,
        catalog,
        &selection,
    );
    let old_context_window =
        context_window_for_current_model_with_catalog(registry, session_store, catalog) as usize;
    let previous_selection = session_store.current_model_selection_input();
    apply_model_selection(
        registry,
        session_store,
        catalog,
        &selection,
        requested_reasoning,
    );
    record_active_mode_model(session_store, active_mode, previous_selection);
    let new_context_window =
        context_window_for_current_model_with_catalog(registry, session_store, catalog) as usize;
    session_store.save_async().await?;
    rebuild_agent_provider(agent, registry, session_store, catalog);
    outcome
        .messages
        .push(status(format!("Model set to {}", selection.model)));
    if let Some(warning) = context_window_downgrade_warning(old_context_window, new_context_window)
    {
        outcome.messages.push(status(warning));
    }
    Ok(())
}

fn parse_compaction_request(parts: &[&str]) -> std::result::Result<CompactionRequest, String> {
    let mut preview = false;
    let mut target_tokens = None;
    let mut summary_policy = CompactionSummaryPolicy::ProviderThenDeterministic;

    for arg in parts.iter().skip(1).copied() {
        match arg {
            "preview" => preview = true,
            "fallback" | "auto" => {
                summary_policy = CompactionSummaryPolicy::ProviderThenDeterministic;
            }
            "provider" | "strict" => {
                summary_policy = CompactionSummaryPolicy::ProviderOnly;
            }
            "deterministic" | "offline" => {
                summary_policy = CompactionSummaryPolicy::DeterministicOnly;
            }
            _ => {
                let Some(value) = arg.strip_prefix("target=") else {
                    return Err(compaction_usage());
                };
                let Some(tokens) = parse_token_count(value) else {
                    return Err("Usage: /compact [preview] [target=<tokens>] [fallback|provider|deterministic]".to_string());
                };
                target_tokens = Some(tokens);
            }
        }
    }

    let mut request = CompactionRequest::manual(preview, CancellationToken::new())
        .with_summary_policy(summary_policy);
    if let Some(target_tokens) = target_tokens {
        request = request.with_target_tokens(target_tokens);
    }
    Ok(request)
}

fn parse_token_count(value: &str) -> Option<usize> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(thousands) = value.strip_suffix('k').or_else(|| value.strip_suffix('K')) {
        return thousands
            .parse::<usize>()
            .ok()
            .and_then(|tokens| tokens.checked_mul(1_000));
    }
    value.parse::<usize>().ok()
}

fn compaction_usage() -> String {
    "Usage: /compact [preview] [target=<tokens>] [fallback|provider|deterministic]".to_string()
}

fn format_compaction_report(report: &CompactionReport) -> String {
    if !report.preview && !report.has_changes() {
        return format!(
            "Context already within target: {} tokens (target {}); nothing to compact.",
            crate::util::format::format_tokens_k(report.before_tokens),
            crate::util::format::format_tokens_k(report.target_tokens),
        );
    }
    let verb = if report.preview {
        "Context compaction preview"
    } else {
        "Context compacted"
    };
    let summary = match report.summary_source {
        CompactionSummarySource::Preview => "preview",
        CompactionSummarySource::Provider => "provider summary",
        CompactionSummarySource::Deterministic => "deterministic fallback",
        CompactionSummarySource::None => "none",
    };
    let restore = if report.summary_source_available {
        "available"
    } else {
        "not needed"
    };
    let target = if report.target_reached { "yes" } else { "no" };
    format!(
        "{verb}: {} -> {} tokens (target {}). messages omitted: {}; tool outputs stubbed: {}; summary: {}; restore: {}; target reached: {target}.",
        crate::util::format::format_tokens_k(report.before_tokens),
        crate::util::format::format_tokens_k(report.after_tokens),
        crate::util::format::format_tokens_k(report.target_tokens),
        report.messages_omitted,
        report.tool_outputs_stubbed,
        summary,
        restore
    )
}

fn format_skills_list(skills: &SkillRegistry) -> String {
    use crate::resource::skill::BuiltinSkillState;

    // Keep the state tag scannable: put it right after the name and trim the
    // (deliberately rich, for the model) description to its first clause.
    fn short_desc(description: &str) -> String {
        let head = description
            .split(" — ")
            .next()
            .unwrap_or(description)
            .trim();
        const MAX: usize = 72;
        if head.chars().count() <= MAX {
            return head.to_string();
        }
        let clipped: String = head.chars().take(MAX).collect();
        format!("{}…", clipped.trim_end())
    }

    let mut lines = Vec::new();

    let user_skills: Vec<_> = skills
        .user_skills()
        .map(|skill| (skill, false))
        .chain(skills.disabled_user_skills().map(|skill| (skill, true)))
        .collect();
    if user_skills.is_empty() {
        lines.push(
            "No project skills. Add .bonsai/skills/<name>/SKILL.md (or .claude/skills/) to define one."
                .to_string(),
        );
    } else {
        lines.push("Project skills:".to_string());
        for (skill, disabled) in user_skills {
            let origin = if skill.is_global() {
                "global"
            } else {
                "project"
            };
            let state = if disabled { ", disabled" } else { "" };
            lines.push(format!(
                "  {} ({origin}{state}) — {}",
                skill.name,
                short_desc(&skill.description)
            ));
        }
    }

    let builtins = skills.builtin_status();
    if !builtins.is_empty() {
        lines.push(String::new());
        lines.push("Built-in skills:".to_string());
        for status in builtins {
            let mut line = format!(
                "  {} ({}) — {}",
                status.name,
                status.state.label(),
                short_desc(&status.description)
            );
            // Inactive built-ins say how to turn them on.
            if status.state == BuiltinSkillState::Inactive && !status.activation_hint.is_empty() {
                line.push_str(&format!("  · activate with {}", status.activation_hint));
            }
            lines.push(line);
        }
    }

    lines.push(String::new());
    lines.push(
        "Load one with /skill <name>, or the agent can call the `skill` tool on demand."
            .to_string(),
    );
    lines.push(
        "Enable/disable any skill with /skills enable|disable <name> — applied live and written to a .disabled list, so it stays off after a restart."
            .to_string(),
    );
    lines.join("\n")
}

/// Add or remove a skill from the `.disabled` list of the scope that owns it —
/// `<project>/.bonsai/skills/.disabled` for a project skill or a built-in,
/// `<home>/skills/.disabled` for a global skill — then reload the agent's
/// registry so the change takes effect live: the `skill` tool stops/starts
/// offering it and the prompt's Skills index re-renders, no relaunch needed.
/// The same list is read on the next launch, so the disable is permanent until
/// `/skills enable <name>`. Validates `name` against the registry so a typo
/// can't silently write a dead entry.
fn toggle_skill_message(
    agent: &mut Agent,
    project_root: &Path,
    bonsai_home: &Path,
    name: Option<&str>,
    disable: bool,
) -> CommandMessage {
    let verb = if disable { "disable" } else { "enable" };
    let Some(name) = name else {
        return error(format!("Usage: /skills {verb} <name>"));
    };
    let Some(scope) = agent.skills().scope_for(name) else {
        return error(format!(
            "'{name}' is not a known skill. Run /skills to list them."
        ));
    };
    if scope == SkillScope::Global && bonsai_home.as_os_str().is_empty() {
        return error(
            "Cannot resolve $BONSAI_HOME, so a global skill cannot be toggled.".to_string(),
        );
    }

    match crate::resource::skill::set_skill_disabled(
        project_root,
        bonsai_home,
        name,
        disable,
        scope,
        agent.skills_handle().include_project_resources(),
    ) {
        Ok(true) => {
            agent.reload_skills();
            let verb = if disable { "Disabled" } else { "Re-enabled" };
            let scope_note = if scope == SkillScope::Global {
                " for every project"
            } else {
                ""
            };
            // A project list is inert while the workspace is untrusted, so the
            // live reload cannot show the effect — say that rather than claim a
            // change the user will not see.
            if scope == SkillScope::Project && !agent.skills_handle().include_project_resources() {
                return status(if disable {
                    format!(
                        "Saved '{name}' to the project's .disabled list; it stays loaded until the workspace is trusted and bonsai restarts."
                    )
                } else {
                    format!("Removed '{name}' from the project's .disabled list.")
                });
            }
            status(format!("{verb} skill '{name}'{scope_note}."))
        }
        Ok(false) if disable => status(format!("Skill '{name}' is already disabled.")),
        Ok(false) => status(format!("Skill '{name}' is already enabled.")),
        Err(err) => error(format!("Could not update the .disabled list: {err}")),
    }
}

fn format_agents_list(
    custom: &AgentRegistry,
    settings: &crate::subagent::BuiltinSubagentSettingsRegistry,
    resolves: &dyn Fn(&str) -> bool,
) -> String {
    let mut lines = vec!["Agents and subagents:".to_string()];
    for spec in crate::tool::builtin_agents() {
        let legacy = custom.get(spec.name);
        let persisted = settings.get(&spec.id);
        let mut line = format!(
            "  {} — {} (built-in · subagent)",
            spec.name, spec.description
        );
        let enabled = persisted
            .map(|settings| settings.enabled)
            .or_else(|| legacy.map(|def| def.enabled))
            .unwrap_or(true);
        if !enabled {
            line.push_str("  (disabled)");
        }
        if let Some(settings) = persisted {
            append_model_summary(
                &mut line,
                settings.primary_model.as_deref(),
                settings.primary_effort.as_deref(),
            );
        } else if let Some(def) = legacy {
            append_agent_model_summary(&mut line, def);
        }
        lines.push(line);
    }
    for def in custom
        .iter()
        .filter(|def| !crate::tool::is_builtin_agent(&def.name))
    {
        let origin = if def.is_global() { "global" } else { "project" };
        let kind = match (def.allows_mode(), def.allows_subagent()) {
            (true, true) => "both",
            (true, false) => "agent",
            (false, true) => "subagent",
            (false, false) => "no surface",
        };
        let mut line = format!("  {} — {} ({origin} · {kind})", def.name, def.description);
        if !def.enabled {
            line.push_str("  (disabled)");
        }
        if def.allows_subagent() {
            append_agent_model_summary(&mut line, def);
            if let Some(max_turns) = def.max_turns {
                line.push_str(&format!("  [max turns: {max_turns}]"));
            }
        }
        if let Some(invalid) = invalid_custom_agent_tools(def, resolves) {
            line.push_str(&format!("  [unknown tools ignored: {invalid}]"));
        }
        lines.push(line);
    }
    lines.push(
        "Shift+Tab cycles user-facing agents; the `agent` tool delegates to subagents. A custom \
         definition may support either surface or both. Mutating subagent tools still prompt \
         under the current approval policy."
            .to_string(),
    );
    lines.join("\n")
}

fn append_agent_model_summary(line: &mut String, def: &crate::resource::agent::AgentDef) {
    append_model_summary(line, def.model.as_deref(), def.effort.as_deref());
}

fn append_model_summary(line: &mut String, model: Option<&str>, effort: Option<&str>) {
    if let Some(model) = model {
        let effort = effort
            .map(|effort| format!(", effort {effort}"))
            .unwrap_or_default();
        line.push_str(&format!("  [model: {model}{effort}]"));
    }
}

/// Comma-joined declared tools that a run would not actually grant — an unknown
/// name, a recursion/session-internal tool like `agent`, or an MCP name this
/// session never discovered — or `None` when every declared name resolves.
/// `resolves` is the same lookup a run uses ([`crate::tool::grantable_agent_tool`],
/// via [`crate::agent::Agent::declared_agent_tool_resolves`]), so `/agents`
/// neither reports a tool the agent can get nor stays silent about a typo.
/// Mutating tools (`write`/`edit`/`bash`) are grantable now and prompt under the
/// current policy, so they are not flagged.
fn invalid_custom_agent_tools(
    def: &crate::resource::agent::AgentDef,
    resolves: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let invalid: Vec<&str> = def
        .tools
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|name| !resolves(name))
        .map(String::as_str)
        .collect();
    (!invalid.is_empty()).then(|| invalid.join(", "))
}

/// A disabled, worked-example custom agent written by `/agents init`.
fn example_agent_md() -> String {
    // Keep in sync with the read-only tool set + the agent format.
    "---\n\
name: api-explorer\n\
description: Maps HTTP routes and handlers; returns file:line\n\
# Disabled so this example never runs until you opt in.\n\
enabled: false\n\
# Invocation surface: [subagent] (default), [mode], or [mode, subagent].\n\
surface: [subagent]\n\
# Grant a subset of tools (omit for the read-only default). write/edit/bash are\n\
# grantable and prompt for approval under your current policy:\n\
# project_info, read, glob, grep, symbol_search, git, write, edit, bash\n\
tools: [read, grep, symbol_search]\n\
# Optional: run this agent on a model shortcut or full /model selector.\n\
# effort: minimal|low|medium|high|xhigh|max\n\
# model: f\n\
# model: codex:openai/gpt-5.5\n\
# effort: low\n\
# Optional: override the default 75-turn custom-subagent budget (maximum 500).\n\
# max_turns: 72\n\
---\n\
You are a read-only API exploration subagent. Locate route/handler definitions\n\
with grep and symbol_search and report them as `file:line` with the method and\n\
path. Do not modify anything; finish by stating what you found.\n"
        .to_string()
}

fn available_skills_hint(skills: &SkillRegistry) -> String {
    let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
    if names.is_empty() {
        " No skills are defined in this project.".to_string()
    } else {
        format!(" Available: {}.", names.join(", "))
    }
}

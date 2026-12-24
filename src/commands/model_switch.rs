//! Shared "switch provider/model + rebuild agent" plumbing, used by every
//! command surface that changes the active model: `/authorize`, `/unauthorize`,
//! `/model` (headless and TUI), the model picker, and the local-provider wizard.

use crate::agent::Agent;
use crate::model_catalog::ModelCatalog;
use crate::model_resolution::{
    ResolvedModelSelection, active_model_identity, build_provider,
    context_window_for_current_model_with_catalog, project_info_provider_state,
    prompt_estimator_for_current_model_with_catalog,
};
use crate::provider::{ProviderRegistry, ReasoningSelection};
use crate::session::SessionStore;

use super::{CommandOutcome, error, status};
use crate::model_role::{ModelShortcutKey, resolve_model_shortcut};

/// Point the agent at the current session's provider, context window, and prompt
/// estimator. Called after any change to the active provider or model so the
/// running agent reflects the new selection.
///
/// Deliberately preserves the conversation: `set_provider` swaps every
/// provider-linked field (provider, model identity, context budget, prompt
/// estimator, tool-schema cache, `previous_request_body`) and the message
/// history is provider-agnostic, so switching provider mid-session — via
/// `/model`, `/authorize`, `/unauthorize`, or the provider manager — must not
/// call `agent.clear()`. Clearing here silently emptied the model's context
/// while the on-screen transcript stayed, which read as amnesia to the user.
pub(crate) fn rebuild_agent_provider(
    agent: &mut Agent,
    registry: &ProviderRegistry,
    session_store: &SessionStore,
    catalog: Option<&ModelCatalog>,
) {
    PreparedProvider::new(registry, session_store, catalog).install(agent);
}

struct PreparedProvider {
    provider: Box<dyn crate::provider::Provider>,
    window: usize,
    estimator: crate::provider::PromptEstimator,
    identity: crate::agent::ActiveModelIdentity,
    project: crate::tool::ProjectInfoProviderState,
}

impl PreparedProvider {
    fn new(
        registry: &ProviderRegistry,
        store: &SessionStore,
        catalog: Option<&ModelCatalog>,
    ) -> Self {
        Self {
            provider: build_provider(registry, store, catalog),
            window: context_window_for_current_model_with_catalog(registry, store, catalog)
                as usize,
            estimator: prompt_estimator_for_current_model_with_catalog(registry, store, catalog),
            identity: active_model_identity(store),
            project: project_info_provider_state(registry, store),
        }
    }

    fn install(self, agent: &mut Agent) {
        agent.set_provider(self.provider, self.window, self.estimator, self.identity);
        agent.set_project_info_provider(self.project);
    }
}

/// A candidate and its runtime are always built from the same model binding.
/// Only explicit choices change the working mode's saved preference.
pub(crate) struct PreparedSelection {
    candidate: SessionStore,
    runtime: PreparedProvider,
    pub(crate) warnings: Vec<String>,
    /// Set when the new window is smaller. Only a conversation can outgrow it.
    pub(crate) context_warning: Option<String>,
}

impl std::fmt::Debug for PreparedSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedSelection")
            .field("model", &self.candidate.current_model_selection_input())
            .finish_non_exhaustive()
    }
}

impl PreparedSelection {
    pub(crate) fn new(
        registry: &ProviderRegistry,
        current: &SessionStore,
        catalog: Option<&ModelCatalog>,
        selection: &ResolvedModelSelection,
        requested: ReasoningSelection,
        active_mode: Option<crate::agent::AgentMode>,
    ) -> anyhow::Result<Self> {
        let factory = registry
            .lookup(&selection.provider_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown provider '{}'", selection.provider_id))?;
        let mut candidate = current.clone();
        let normalized = selection.bind(&mut candidate, catalog, factory.metadata(), requested);
        if let Some(key) = active_mode.and_then(crate::agent::AgentMode::model_key) {
            candidate.record_mode_model(key, Some(current.current_model_selection_input()));
        }
        let runtime = PreparedProvider::new(registry, &candidate, catalog);
        let mut warnings = Vec::new();
        if normalized != requested {
            warnings.push(format!(
                "Reasoning {} is not supported by {} / {}; using default.",
                requested,
                factory.metadata().display_name,
                selection.model
            ));
        }
        let old_window = context_window_for_current_model_with_catalog(registry, current, catalog);
        let context_warning = context_window_downgrade_warning(old_window as usize, runtime.window);
        Ok(Self {
            candidate,
            runtime,
            warnings,
            context_warning,
        })
    }

    pub(crate) fn candidate(&self) -> &SessionStore {
        &self.candidate
    }

    /// The caller holds exclusive session access through persistence and install.
    pub(crate) async fn save(
        &self,
        session_id: Option<crate::storage::SessionId>,
    ) -> anyhow::Result<()> {
        self.candidate.save_selection(session_id).await
    }

    pub(crate) fn install(self, session: &mut SessionStore, agent: &mut Agent) {
        self.runtime.install(agent);
        *session = self.candidate;
    }
}

/// Persona settings accept a bound shortcut or an interactive model selector.
pub(crate) fn resolve_model_input_with_reasoning(
    registry: &ProviderRegistry,
    session_store: &SessionStore,
    catalog: Option<&ModelCatalog>,
    input: &str,
) -> Option<(ResolvedModelSelection, ReasoningSelection)> {
    if let Ok(key) = input.parse::<crate::model_role::ModelShortcutKey>() {
        let shortcut =
            crate::model_role::resolve_model_shortcut(registry, session_store, catalog, key)?;
        let selection = ResolvedModelSelection::from(&shortcut);
        let reasoning = shortcut.reasoning;
        return Some((selection, reasoning));
    }
    let selection =
        crate::model_resolution::resolve_model_selection(registry, session_store, catalog, input)?;
    let reasoning = selection.remembered_reasoning(registry, session_store)?;
    Some((selection, reasoning))
}

/// The `/model` input the given persona wants applied before it runs:
/// a built-in working mode's recorded per-mode entry, or a custom persona's
/// `model:` from its definition. `None` means "keep the current model".
pub(crate) fn desired_persona_model_input(
    persona: &crate::agent::ActivePersona,
    session_store: &SessionStore,
    custom_agents: &crate::resource::agent::SharedAgentRegistry,
) -> Option<String> {
    match persona {
        crate::agent::ActivePersona::Builtin(mode) => mode
            .model_key()
            .and_then(|key| session_store.mode_model(key))
            .map(str::to_string),
        crate::agent::ActivePersona::Custom(name) => {
            let registry = crate::resource::agent::snapshot(custom_agents);
            registry.get(name).and_then(|def| def.model.clone())
        }
    }
}

pub(crate) fn context_window_downgrade_warning(
    old_tokens: usize,
    new_tokens: usize,
) -> Option<String> {
    (new_tokens < old_tokens).then(|| {
        format!(
            "Context window reduced from {} to {} tokens; compact if the current conversation no longer fits.",
            crate::util::format::format_tokens_k(old_tokens),
            crate::util::format::format_tokens_k(new_tokens)
        )
    })
}

/// The only command requests that save a model choice. A bare /model opens a picker.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ModelCommand<'a> {
    Shortcut(ModelShortcutKey),
    Named(&'a str),
}

impl<'a> ModelCommand<'a> {
    pub(crate) fn parse(input: &'a str) -> Option<Self> {
        let parsed = super::parse_command(input);
        let command = *parsed.parts.first()?;
        match super::registry::dispatch_spec(command) {
            Some(spec) if spec.name == "/model" => {
                let input = parsed.arg.filter(|arg| !arg.is_empty())?;
                Some(input.parse().map_or(Self::Named(input), Self::Shortcut))
            }
            None if parsed.parts.len() == 1 => {
                ModelShortcutKey::from_command(command).map(Self::Shortcut)
            }
            _ => None,
        }
    }

    pub(crate) fn prepare(
        self,
        registry: &ProviderRegistry,
        session_store: &SessionStore,
        catalog: Option<&ModelCatalog>,
        active_mode: Option<crate::agent::AgentMode>,
    ) -> anyhow::Result<(CommandOutcome, Option<PreparedSelection>)> {
        let mut outcome = CommandOutcome::default();
        let (selection, reasoning) = match self {
            Self::Shortcut(key) => {
                let Some(shortcut) = resolve_model_shortcut(registry, session_store, catalog, key)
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
                    return Ok((outcome, None));
                };
                (ResolvedModelSelection::from(&shortcut), shortcut.reasoning)
            }
            Self::Named(input) => {
                let Some(selection) = crate::model_resolution::resolve_model_selection(
                    registry,
                    session_store,
                    catalog,
                    input,
                ) else {
                    outcome.messages.push(error(format!(
                            "Unknown model '{input}' for provider '{}'. Run /model to browse, /refresh to update provider lists, or add local models through /providers. Trusted workspaces can also define `.bonsai/models`.",
                            session_store.current_kind_id(),
                        )));
                    return Ok((outcome, None));
                };
                let reasoning = selection
                    .remembered_reasoning(registry, session_store)
                    .ok_or_else(|| {
                        anyhow::anyhow!("Unknown provider '{}'", selection.provider_id)
                    })?;
                (selection, reasoning)
            }
        };
        let mut prepared = PreparedSelection::new(
            registry,
            session_store,
            catalog,
            &selection,
            reasoning,
            active_mode,
        )?;
        let message = match self {
            Self::Shortcut(key) => format!(
                "Model set to {} ({}, reasoning: {})",
                selection.model,
                key.as_command(),
                prepared.candidate.current_session().reasoning
            ),
            Self::Named(_) => format!("Model set to {}", selection.model),
        };
        outcome.messages.push(status(message));
        outcome
            .messages
            .extend(prepared.warnings.drain(..).map(status));
        outcome
            .messages
            .extend(prepared.context_warning.take().map(status));
        Ok((outcome, Some(prepared)))
    }
}

//! Built-in and custom agents: who they are, what they may use, which model
//! they run on.
use super::*;
use crate::resource::agent::{AgentDef, AgentRegistry};
use crate::resource::frontmatter::{set_body, set_field, yaml_quote};
use crate::resource::repository::{self, TextMutation};
use crate::subagent::{BuiltinSubagentSettings, BuiltinSubagentSettingsRegistry};

const PURPOSE_CHARS: usize = 400;
const NAME_CHARS: usize = 60;

/// A model and a backup, each with an optional effort. Absent means "same as
/// the chat".
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
struct Models {
    /// `connection:model`.
    model: Option<String>,
    effort: Option<String>,
    fallback_model: Option<String>,
    fallback_effort: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum AgentChange {
    Enable {
        name: String,
        on: bool,
    },
    /// Change only the models, for built-in and custom agents alike.
    Assign {
        name: String,
        models: Models,
    },
    /// Create a custom agent, or rewrite the one called `name`.
    Save {
        name: String,
        /// Set for a new agent.
        #[serde(default)]
        scope: Option<Scope>,
        description: String,
        instructions: String,
        /// Absent means every read-only tool.
        #[serde(default)]
        tools: Option<Vec<String>>,
        #[serde(default)]
        models: Models,
    },
    Delete {
        name: String,
    },
}

pub(in crate::server::http) async fn list(context: ApiRequest) -> Result<Response> {
    let library = Library::open(&context).await?;
    Ok(response(catalog(&context.api, &library).await?))
}

pub(in crate::server::http) async fn change(context: ApiRequest, req: Request) -> Result<Response> {
    let api = &context.api;
    let _lock = api.0.mutations.lock().await;
    let library = Library::open(&context).await?;
    match body::<AgentChange>(req).await? {
        AgentChange::Enable { name, on } => {
            if let Some(id) = builtin(&name) {
                let mut settings = builtin_settings(api, &library, id).await?;
                settings.enabled = on;
                save_builtin(api, id, &settings).await?;
            } else {
                let def = custom(&library, &name).await?;
                rewrite(&def, move |text| {
                    set_field(text, "enabled", Some(if on { "true" } else { "false" }))
                })
                .await?;
            }
        }
        AgentChange::Assign { name, models } => {
            if let Some(id) = builtin(&name) {
                let mut settings = builtin_settings(api, &library, id).await?;
                let models = checked(api, models, &Models::of_builtin(&settings)).await?;
                settings.primary_model = models.model;
                settings.primary_effort = models.effort;
                settings.fallback_model = models.fallback_model;
                settings.fallback_effort = models.fallback_effort;
                save_builtin(api, id, &settings).await?;
            } else {
                let def = custom(&library, &name).await?;
                let models = checked(api, models, &Models::of(&def)).await?;
                rewrite(&def, move |text| models.write(text)).await?;
            }
        }
        AgentChange::Save {
            name,
            scope,
            description,
            instructions,
            tools,
            models,
        } => {
            let invalid = || Failure(StatusCode::BAD_REQUEST, "invalid_agent");
            let name = line(&name, NAME_CHARS).ok_or_else(invalid)?;
            let description = line(&description, PURPOSE_CHARS).ok_or_else(invalid)?;
            let instructions = instructions.trim().to_owned();
            if instructions.is_empty()
                || instructions.len() > crate::resource::MAX_RESOURCE_BODY_BYTES
                || builtin(&name).is_some()
                || crate::tool::is_builtin_agent(&name)
            {
                return Err(invalid());
            }
            let tools = tools.map(granted).transpose()?;
            let existing = find(&library, &name).await?;
            let current = existing.as_ref().map(Models::of).unwrap_or_default();
            let models = checked(api, models, &current).await?;
            let edit = move |text: &str| {
                let text = set_field(text, "description", Some(&yaml_quote(&description)))?;
                let tools = tools.map(|tools| format!("[{}]", tools.join(", ")));
                let text = set_field(&text, "tools", tools.as_deref())?;
                set_body(&models.write(&text)?, &instructions)
            };
            match (existing, scope) {
                (Some(def), None) => rewrite(&def, edit).await?,
                (Some(_), Some(_)) => {
                    return Err(Failure(StatusCode::CONFLICT, "library_name_taken"));
                }
                (None, None) => return Err(Failure(StatusCode::NOT_FOUND, "agent_not_found")),
                (None, Some(scope)) => {
                    let slug = crate::util::slug::slugify(&name);
                    if slug.is_empty() {
                        return Err(invalid());
                    }
                    let path = library
                        .dir(scope)?
                        .join("agents")
                        .join(format!("{slug}.md"));
                    let blank = format!(
                        "---\nname: {}\nenabled: true\nsurface: [subagent]\n---\n",
                        yaml_quote(&name)
                    );
                    let content = edit(&blank).ok_or_else(Failure::internal)?;
                    blocking(move || repository::save_agent(None, &path, &content))
                        .await?
                        .map_err(not_saved)?;
                }
            }
        }
        AgentChange::Delete { name } => {
            let def = custom(&library, &name).await?;
            blocking(move || repository::remove_file(&def.source_path))
                .await?
                .map_err(not_saved)?;
        }
    }
    Ok(response(catalog(api, &library).await?))
}

async fn catalog(api: &Api, library: &Library) -> Result<Value> {
    let registry = registry(library).await?;
    let settings = stored_settings(api).await?;
    let mut agents: Vec<Value> = crate::tool::builtin_agents()
        .iter()
        .map(|spec| {
            let settings = resolved(&settings, &registry, spec.id, spec.name);
            json!({"name": spec.name, "description": spec.description, "origin": "builtin",
                "enabled": settings.enabled, "models": Models::of_builtin(&settings)})
        })
        .collect();
    agents.extend(
        registry
            .iter()
            .filter(|def| !crate::tool::is_builtin_agent(&def.name))
            .map(|def| {
                json!({"name": def.name, "description": def.description,
                    "origin": if def.is_global() { "global" } else { "project" },
                    "enabled": def.enabled, "models": Models::of(def), "tools": def.tools,
                    "instructions": def.instructions, "place": library.place(&def.source_path),
                    // The loaded text is cut, so saving it back would lose the rest.
                    "editable": !def.truncated,
                    "switchable": def.allows_mode()})
            }),
    );
    Ok(
        json!({"trusted": library.trusted, "tools": crate::tool::GRANTABLE_AGENT_TOOLS,
        "agents": agents}),
    )
}

async fn registry(library: &Library) -> Result<AgentRegistry> {
    let library = library.clone();
    blocking(move || {
        AgentRegistry::load_from_with_project_resources(
            &library.root,
            &library.home,
            library.trusted,
        )
    })
    .await
}

async fn find(library: &Library, name: &str) -> Result<Option<AgentDef>> {
    Ok(registry(library).await?.get(name).cloned())
}

async fn custom(library: &Library, name: &str) -> Result<AgentDef> {
    find(library, name)
        .await?
        .ok_or(Failure(StatusCode::NOT_FOUND, "agent_not_found"))
}

fn builtin(name: &str) -> Option<crate::subagent::BuiltinSubagentId> {
    crate::tool::builtin_agents()
        .iter()
        .find(|spec| spec.name == name)
        .map(|spec| spec.id)
}

async fn stored_settings(api: &Api) -> Result<BuiltinSubagentSettingsRegistry> {
    api.0
        .storage
        .load_builtin_subagent_settings()
        .await
        .map_err(|_| Failure::internal())
}

/// A built-in's saved settings, or what an older same-name file set for it.
fn resolved(
    settings: &BuiltinSubagentSettingsRegistry,
    registry: &AgentRegistry,
    id: crate::subagent::BuiltinSubagentId,
    name: &str,
) -> BuiltinSubagentSettings {
    settings.get(&id).cloned().unwrap_or_else(|| {
        registry
            .get(name)
            .map(|def| BuiltinSubagentSettings {
                enabled: def.enabled,
                primary_model: def.model.clone(),
                primary_effort: def.effort.clone(),
                fallback_model: def.fallback_model.clone(),
                fallback_effort: def.fallback_effort.clone(),
            })
            .unwrap_or_default()
    })
}

async fn builtin_settings(
    api: &Api,
    library: &Library,
    id: crate::subagent::BuiltinSubagentId,
) -> Result<BuiltinSubagentSettings> {
    let registry = registry(library).await?;
    Ok(resolved(
        &stored_settings(api).await?,
        &registry,
        id,
        id.as_str(),
    ))
}

async fn save_builtin(
    api: &Api,
    id: crate::subagent::BuiltinSubagentId,
    settings: &BuiltinSubagentSettings,
) -> Result<()> {
    api.0
        .storage
        .upsert_builtin_subagent_settings(id, settings)
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "agent settings not saved");
            Failure(StatusCode::CONFLICT, "library_not_saved")
        })
}

/// Edit an agent's file in place. The result must still load as that agent,
/// so a definition this cannot edit safely stays as it was.
async fn rewrite(
    def: &AgentDef,
    edit: impl FnOnce(&str) -> Option<String> + Send + 'static,
) -> Result<()> {
    let refused = Failure(StatusCode::CONFLICT, "agent_not_editable");
    if def.truncated {
        return Err(refused);
    }
    let def = def.clone();
    let edited = blocking(move || {
        repository::mutate_text(&def.source_path, |content| {
            let edited = content.and_then(edit).filter(|text| {
                crate::resource::agent::parse_agent_text(text, &def.source_path, &def.provenance)
                    .is_ok_and(|parsed| parsed.name == def.name)
            });
            Ok(match edited {
                Some(text) => (TextMutation::Replace(text), true),
                None => (TextMutation::Keep, false),
            })
        })
    })
    .await?
    .map_err(not_saved)?;
    if edited { Ok(()) } else { Err(refused) }
}

/// Canonical names of the tools an agent may be given.
fn granted(tools: Vec<String>) -> Result<Vec<String>> {
    let mut names: Vec<String> = tools
        .iter()
        .map(|tool| match crate::tool::canonical_agent_tool(tool) {
            Some(name) => Some(name.to_owned()),
            None => Some(tool.trim().to_owned()).filter(|name| {
                crate::extension::is_mcp_tool_grant_name(name)
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            }),
        })
        .collect::<Option<_>>()
        .filter(|names: &Vec<String>| !names.is_empty())
        .ok_or(Failure(StatusCode::BAD_REQUEST, "invalid_agent"))?;
    names.dedup();
    Ok(names)
}

impl Models {
    fn of(def: &AgentDef) -> Self {
        Self {
            model: def.model.clone(),
            effort: def.effort.clone(),
            fallback_model: def.fallback_model.clone(),
            fallback_effort: def.fallback_effort.clone(),
        }
    }

    fn of_builtin(settings: &BuiltinSubagentSettings) -> Self {
        Self {
            model: settings.primary_model.clone(),
            effort: settings.primary_effort.clone(),
            fallback_model: settings.fallback_model.clone(),
            fallback_effort: settings.fallback_effort.clone(),
        }
    }

    fn write(&self, text: &str) -> Option<String> {
        [
            ("model", &self.model),
            ("effort", &self.effort),
            ("fallback_model", &self.fallback_model),
            ("fallback_effort", &self.fallback_effort),
        ]
        .into_iter()
        .try_fold(text.to_owned(), |text, (key, value)| {
            set_field(&text, key, value.as_deref().map(yaml_quote).as_deref())
        })
    }
}

/// Models as they may be saved: offered by a connected provider, or already
/// what the agent uses (a shortcut, or a provider that is signed out).
async fn checked(api: &Api, wanted: Models, current: &Models) -> Result<Models> {
    let (model, effort) = checked_pair(
        api,
        wanted.model,
        wanted.effort,
        (&current.model, &current.effort),
    )
    .await?;
    let (fallback_model, fallback_effort) = checked_pair(
        api,
        wanted.fallback_model,
        wanted.fallback_effort,
        (&current.fallback_model, &current.fallback_effort),
    )
    .await?;
    Ok(Models {
        model,
        effort,
        fallback_model,
        fallback_effort,
    })
}

async fn checked_pair(
    api: &Api,
    model: Option<String>,
    effort: Option<String>,
    current: (&Option<String>, &Option<String>),
) -> Result<(Option<String>, Option<String>)> {
    let effort = effort.filter(|effort| effort != "default");
    if (&model, &effort) == current {
        return Ok((model, effort));
    }
    let unknown_effort = Failure(StatusCode::BAD_REQUEST, "unknown_effort");
    let Some(selector) = model else {
        return if effort.is_none() {
            Ok((None, None))
        } else {
            Err(unknown_effort)
        };
    };
    let (provider, name) = selector
        .split_once(':')
        .ok_or(Failure(StatusCode::BAD_REQUEST, "unknown_model"))?;
    let next = offered(api, provider, name).await?;
    with_effort(api, next, effort.as_deref())?;
    Ok((Some(selector), effort))
}

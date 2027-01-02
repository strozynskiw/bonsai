use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model_role::LegacyModelRole;
use crate::provider::{
    ModelPricing, ModelPricingSchedule, ParameterPreview, ProviderMetadata, ReasoningCodec,
    ReasoningEffort, ReasoningOption, ReasoningSelection, TokenCounterKind,
};

mod availability;
mod ids;
mod io;
mod local;
mod models_dev;
mod spec;
mod transaction;

pub(crate) use ids::*;
pub(crate) use io::*;
pub(crate) use local::*;
pub(crate) use models_dev::*;
pub(crate) use spec::*;

const MODELS_DEV_CACHE_FILE: &str = "models-dev.json";
const LIVE_MODELS_CACHE_DIR: &str = "live-models";
pub(crate) const MODELS_DEV_URL_ENV: &str = "BONSAI_MODELS_DEV_URL";
pub(crate) const MODELS_DEV_PATH_ENV: &str = "BONSAI_MODELS_DEV_PATH";
pub(crate) const DISABLE_MODELS_FETCH_ENV: &str = "BONSAI_DISABLE_MODELS_FETCH";
pub(crate) const MODELS_DEV_TTL_ENV: &str = "BONSAI_MODELS_DEV_TTL_SECS";
pub(crate) const DEFAULT_MODELS_DEV_URL: &str = "https://models.dev/api.json";

const BUILTIN_CONNECTIONS: TomlSource<'static> = TomlSource {
    name: "models/builtin/connections.toml",
    content: include_str!("../../models/builtin/connections.toml"),
};
const EXAMPLE_PROVIDER_FILE: &str = "example-local.toml";
const EXAMPLE_MODEL_FILE: &str = "example-local.toml";
const EXAMPLE_PROVIDER_TOML: &str = r#"# Example custom connector.
# Set enabled = true and edit ids, URLs, env vars, and display names.

[[connections]]
id = "local-example"
enabled = false
display_name = "Local Example"
auth = "optional-api-key"
transport = "openai-chat"
default_base_url = "http://localhost:11434/v1"
api_key_env = "LOCAL_EXAMPLE_API_KEY"
model_env = "LOCAL_EXAMPLE_MODEL"
base_url_env = "LOCAL_EXAMPLE_BASE_URL"
default_endpoint_path = "chat/completions"
default_token_counter = "heuristic"
# Compatibility does not guarantee support for cache extensions. Set this to
# true only after verifying the endpoint accepts `prompt_cache_key` on
# openai-chat or `cache_control` breakpoints on anthropic-messages.
prompt_cache = false
"#;
const EXAMPLE_MODEL_TOML: &str = r#"# Example local/private model.
# Set enabled = true after enabling the matching connector.

[[targets]]
connection = "local-example"
enabled = false
model = "example-small"
remote_model = "example-small"
default = true
# Match the serving context size (llama.cpp --ctx-size / Ollama num_ctx),
# not the model card maximum — this drives compaction budgets.
context_window = 32768
output_limit = 4096
token_counter = "heuristic"
features = ["tool-call"]
"#;
const BUILTIN_TARGETS: &[TomlSource<'static>] = &[
    TomlSource {
        name: "models/builtin/anthropic.toml",
        content: include_str!("../../models/builtin/anthropic.toml"),
    },
    TomlSource {
        name: "models/builtin/codex.toml",
        content: include_str!("../../models/builtin/codex.toml"),
    },
    TomlSource {
        name: "models/builtin/kimi-coding-plan.toml",
        content: include_str!("../../models/builtin/kimi-coding-plan.toml"),
    },
    TomlSource {
        name: "models/builtin/minimax.toml",
        content: include_str!("../../models/builtin/minimax.toml"),
    },
    TomlSource {
        name: "models/builtin/minimax-coding-plan.toml",
        content: include_str!("../../models/builtin/minimax-coding-plan.toml"),
    },
    TomlSource {
        name: "models/builtin/mimo.toml",
        content: include_str!("../../models/builtin/mimo.toml"),
    },
    TomlSource {
        name: "models/builtin/mimo-coding-plan.toml",
        content: include_str!("../../models/builtin/mimo-coding-plan.toml"),
    },
    TomlSource {
        name: "models/builtin/moonshotai.toml",
        content: include_str!("../../models/builtin/moonshotai.toml"),
    },
    TomlSource {
        name: "models/builtin/openrouter.toml",
        content: include_str!("../../models/builtin/openrouter.toml"),
    },
    TomlSource {
        name: "models/builtin/openai.toml",
        content: include_str!("../../models/builtin/openai.toml"),
    },
    TomlSource {
        name: "models/builtin/opencode.toml",
        content: include_str!("../../models/builtin/opencode.toml"),
    },
    TomlSource {
        name: "models/builtin/opencode-zen.toml",
        content: include_str!("../../models/builtin/opencode-zen.toml"),
    },
    TomlSource {
        name: "models/builtin/zai.toml",
        content: include_str!("../../models/builtin/zai.toml"),
    },
    TomlSource {
        name: "models/builtin/zai-coding-plan.toml",
        content: include_str!("../../models/builtin/zai-coding-plan.toml"),
    },
    TomlSource {
        name: "models/builtin/deepseek.toml",
        content: include_str!("../../models/builtin/deepseek.toml"),
    },
    TomlSource {
        name: "models/builtin/qwencloud.toml",
        content: include_str!("../../models/builtin/qwencloud.toml"),
    },
    TomlSource {
        name: "models/builtin/qwencloud-token-plan.toml",
        content: include_str!("../../models/builtin/qwencloud-token-plan.toml"),
    },
    TomlSource {
        name: "models/builtin/gemini.toml",
        content: include_str!("../../models/builtin/gemini.toml"),
    },
    TomlSource {
        name: "models/builtin/xai.toml",
        content: include_str!("../../models/builtin/xai.toml"),
    },
    TomlSource {
        name: "models/builtin/mistral.toml",
        content: include_str!("../../models/builtin/mistral.toml"),
    },
    TomlSource {
        name: "models/builtin/tencent.toml",
        content: include_str!("../../models/builtin/tencent.toml"),
    },
    TomlSource {
        name: "models/builtin/meta.toml",
        content: include_str!("../../models/builtin/meta.toml"),
    },
    TomlSource {
        name: "models/builtin/bedrock.toml",
        content: include_str!("../../models/builtin/bedrock.toml"),
    },
];

#[derive(Debug, Clone, Copy)]
pub(crate) struct TomlSource<'a> {
    name: &'a str,
    content: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SourceKind {
    BuiltIn,
    User,
    Project,
}

#[derive(Debug, Error)]
pub(crate) enum CatalogError {
    #[error("failed to parse {source_name}: {source}")]
    Toml {
        source_name: String,
        source: toml::de::Error,
    },
    #[error("failed to serialize catalog file `{source_name}`: {source}")]
    TomlSerialize {
        source_name: String,
        source: toml::ser::Error,
    },
    #[error("failed to parse Models.dev catalog `{source_name}`: {source}")]
    ModelsDevJson {
        source_name: String,
        source: serde_json::Error,
    },
    #[error("failed to serialize live model availability `{connection_id}`: {source}")]
    LiveAvailabilitySerialize {
        connection_id: ConnectionId,
        source: serde_json::Error,
    },
    #[error("failed to fetch Models.dev catalog `{url}`: {source}")]
    ModelsDevFetch { url: String, source: reqwest::Error },
    #[error("Models.dev catalog `{url}` exceeded the {limit_bytes} byte response limit")]
    ModelsDevResponseTooLarge { url: String, limit_bytes: usize },
    #[error("Models.dev returned no usable model rows")]
    EmptyModelsDevResponse,
    #[error("Models.dev catalog `{url}` returned HTTP {status}")]
    ModelsDevHttpStatus { url: String, status: u16 },
    #[error(
        "Models.dev catalog `{source_name}` provider `{provider_id}` has invalid model id `{model_id}`: {source}"
    )]
    InvalidModelsDevModelId {
        source_name: String,
        provider_id: String,
        model_id: String,
        source: IdError,
    },
    #[error("failed to read catalog directory `{path}`: {source}")]
    ReadDir {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to read catalog file `{path}`: {source}")]
    ReadFile {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to create catalog directory `{path}`: {source}")]
    CreateDir {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to write catalog file `{path}`: {source}")]
    WriteFile {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to replace catalog file `{path}` with `{temp_path}`: {source}")]
    RenameFile {
        path: PathBuf,
        temp_path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to lock local catalog `{path}`: {source}")]
    CatalogLock {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("local catalog recovery journal `{path}` is invalid: {message}")]
    InvalidLocalCatalogJournal { path: PathBuf, message: String },
    #[error("local catalog entry is invalid: {message}")]
    InvalidLocalCatalogInput { message: String },
    #[error("local catalog file already exists: `{path}`")]
    LocalCatalogFileExists { path: PathBuf },
    #[error("provider `{connection_id}` has no user catalog file to remove")]
    NotUserManagedConnection { connection_id: ConnectionId },
    #[error(
        "catalog file `{path}` defines entries beyond `{connection_id}`; edit the file manually"
    )]
    SharedCatalogFile {
        path: PathBuf,
        connection_id: ConnectionId,
    },
    #[error("catalog file `{source_name}` connection `{id}` is missing required field `{field}`")]
    MissingConnectionField {
        source_name: String,
        id: ConnectionId,
        field: &'static str,
    },
    #[error("duplicate connection id `{id}`")]
    DuplicateConnection { id: ConnectionId },
    #[error("connection `{id}` is invalid: {message}")]
    InvalidConnection { id: ConnectionId, message: String },
    #[error("duplicate target `{connection_id}:{model_id}`")]
    DuplicateTarget {
        connection_id: ConnectionId,
        model_id: ModelId,
    },
    #[error("target `{connection_id}:{model_id}` references unknown connection")]
    UnknownTargetConnection {
        connection_id: ConnectionId,
        model_id: ModelId,
    },
    #[error("connection `{connection_id}` has multiple default targets: `{first}` and `{second}`")]
    DuplicateDefaultTarget {
        connection_id: ConnectionId,
        first: ModelId,
        second: ModelId,
    },
    #[error("target `{connection_id}:{model_id}` has invalid pricing tiers: {message}")]
    InvalidPricingTiers {
        connection_id: ConnectionId,
        model_id: ModelId,
        message: String,
    },
    #[error("target `{connection_id}:{model_id}` has invalid peak pricing: {message}")]
    InvalidPeakPricing {
        connection_id: ConnectionId,
        model_id: ModelId,
        message: String,
    },
    #[error("unknown connection `{id}`")]
    UnknownConnection { id: ConnectionId },
    #[error("unknown target `{connection_id}:{model_id}`")]
    UnknownTarget {
        connection_id: ConnectionId,
        model_id: ModelId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ModelFeature {
    ToolCall,
    /// Explicit claim that the model streams tool arguments. A working
    /// decoder or a catalog entry for tool use alone cannot establish this.
    ToolStreaming,
    Reasoning,
    StructuredOutput,
    Temperature,
    Attachment,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogSpec {
    pub connections: Vec<ConnectionSpec>,
    pub targets: Vec<TargetSpec>,
    pub models_dev: ModelsDevCatalog,
    pub connection_sources: HashMap<ConnectionId, SourceKind>,
}

impl CatalogSpec {
    fn new(
        connections: Vec<ConnectionSpec>,
        targets: Vec<TargetSpec>,
    ) -> Result<Self, CatalogError> {
        validate_catalog(&connections, &targets)?;
        Ok(Self {
            connections,
            targets,
            models_dev: ModelsDevCatalog::default(),
            connection_sources: HashMap::new(),
        })
    }

    fn with_models_dev(mut self, models_dev: ModelsDevCatalog) -> Self {
        self.models_dev = models_dev;
        self
    }
}

#[derive(Debug, Default)]
struct CatalogBuilder {
    connections: HashMap<ConnectionId, (ConnectionSpec, SourceKind)>,
    connection_order: Vec<ConnectionId>,
    targets: HashMap<(ConnectionId, ModelId), (TargetSpec, SourceKind)>,
    target_order: Vec<(ConnectionId, ModelId)>,
}

impl CatalogBuilder {
    fn add_connection_patch(
        &mut self,
        source_name: &str,
        source: SourceKind,
        patch: ConnectionSpecPatch,
    ) -> Result<(), CatalogError> {
        let id = patch.id.clone();
        match self.connections.get_mut(&id) {
            Some((connection, existing_source)) if source > *existing_source => {
                connection.apply_patch(patch);
                *existing_source = source;
                Ok(())
            }
            Some((_connection, _existing_source)) => Err(CatalogError::DuplicateConnection { id }),
            None => {
                let connection = patch.into_complete(source_name)?;
                self.connection_order.push(id.clone());
                self.connections.insert(id, (connection, source));
                Ok(())
            }
        }
    }

    fn add_target_patch(
        &mut self,
        source: SourceKind,
        patch: TargetSpecPatch,
    ) -> Result<(), CatalogError> {
        let key = (patch.connection.clone(), patch.model.clone());
        match self.targets.get_mut(&key) {
            Some((target, existing_source)) if source > *existing_source => {
                target.apply_patch(patch);
                *existing_source = source;
                Ok(())
            }
            Some((_target, _existing_source)) => Err(CatalogError::DuplicateTarget {
                connection_id: key.0,
                model_id: key.1,
            }),
            None => {
                self.target_order.push(key.clone());
                self.targets.insert(key, (patch.into_complete(), source));
                Ok(())
            }
        }
    }

    fn finish(self) -> Result<CatalogSpec, CatalogError> {
        let connection_sources = self
            .connections
            .iter()
            .map(|(id, (_connection, source))| (id.clone(), *source))
            .collect();
        let connections = self
            .connection_order
            .iter()
            .filter_map(|id| {
                self.connections
                    .get(id)
                    .map(|(connection, _source)| connection.clone())
            })
            .collect::<Vec<_>>();
        let targets = self
            .target_order
            .iter()
            .filter_map(|key| {
                self.targets
                    .get(key)
                    .map(|(target, _source)| target.clone())
            })
            .collect::<Vec<_>>();
        let mut spec = CatalogSpec::new(connections, targets)?;
        spec.connection_sources = connection_sources;
        Ok(spec)
    }
}

#[derive(Debug)]
pub(crate) struct ModelCatalog {
    models_dev: RwLock<ModelsDevCatalog>,
    models_dev_revision: AtomicU64,
    models_dev_refresh_notice: RwLock<Option<String>>,
    connections: HashMap<ConnectionId, ConnectionSpec>,
    connection_sources: HashMap<ConnectionId, SourceKind>,
    connection_order: Vec<ConnectionId>,
    targets: HashMap<(ConnectionId, ModelId), TargetSpec>,
    target_order: Vec<(ConnectionId, ModelId)>,
    live_models_dir: Option<PathBuf>,
    catalog_home_dir: Option<PathBuf>,
    trusted_project_root: Option<PathBuf>,
    live_availability: RwLock<HashMap<ConnectionId, LiveModelAvailability>>,
}

impl ModelCatalog {
    pub(crate) fn from_spec(spec: CatalogSpec) -> Self {
        Self::from_spec_with_live_availability(spec, None, None, None, HashMap::new())
    }

    fn from_spec_with_live_availability(
        spec: CatalogSpec,
        live_models_dir: Option<PathBuf>,
        catalog_home_dir: Option<PathBuf>,
        trusted_project_root: Option<PathBuf>,
        live_availability: HashMap<ConnectionId, LiveModelAvailability>,
    ) -> Self {
        let CatalogSpec {
            connections,
            targets: catalog_targets,
            models_dev,
            connection_sources,
        } = spec;
        let connection_order = connections
            .iter()
            .filter(|connection| connection.enabled)
            .map(|connection| connection.id.clone())
            .collect::<Vec<_>>();
        let connections = connections
            .into_iter()
            .filter(|connection| connection.enabled)
            .map(|connection| (connection.id.clone(), connection))
            .collect::<HashMap<_, _>>();
        let mut targets = HashMap::new();
        let mut target_order = Vec::new();
        for target in catalog_targets
            .into_iter()
            .filter(|target| target.enabled && connections.contains_key(&target.connection))
        {
            let key = (target.connection.clone(), target.model.clone());
            target_order.push(key.clone());
            targets.insert(key, target);
        }
        log_models_dev_drift(&targets, &models_dev);

        Self {
            models_dev: RwLock::new(models_dev),
            models_dev_revision: AtomicU64::new(0),
            models_dev_refresh_notice: RwLock::new(None),
            connections,
            connection_sources,
            connection_order,
            targets,
            target_order,
            live_models_dir,
            catalog_home_dir,
            trusted_project_root,
            live_availability: RwLock::new(live_availability),
        }
    }

    pub(crate) fn load_builtin() -> Result<Self, CatalogError> {
        load_builtin_catalog().map(Self::from_spec)
    }

    pub(crate) fn connections(&self) -> Vec<&ConnectionSpec> {
        self.connection_order
            .iter()
            .filter_map(|id| self.connections.get(id))
            .collect()
    }

    /// Project root whose catalog files were admitted after workspace trust.
    pub(crate) fn trusted_project_root(&self) -> Option<&Path> {
        self.trusted_project_root.as_deref()
    }

    pub(crate) fn connection(&self, connection_id: &ConnectionId) -> Option<&ConnectionSpec> {
        self.connections.get(connection_id)
    }

    pub(crate) fn connection_source(&self, connection_id: &ConnectionId) -> SourceKind {
        self.connection_sources
            .get(connection_id)
            .copied()
            .unwrap_or(SourceKind::BuiltIn)
    }

    /// The connection's enabled targets in catalog order. Used to prefill the
    /// local-model wizard when editing an existing provider.
    pub(crate) fn targets_for_connection(&self, connection_id: &ConnectionId) -> Vec<&TargetSpec> {
        self.target_order
            .iter()
            .filter(|(target_connection_id, _model_id)| target_connection_id == connection_id)
            .filter_map(|key| self.targets.get(key))
            .collect()
    }

    pub(crate) fn resolve(
        &self,
        connection_id: &ConnectionId,
        model_id: &ModelId,
    ) -> Result<ResolvedModel, CatalogError> {
        let connection =
            self.connections
                .get(connection_id)
                .ok_or_else(|| CatalogError::UnknownConnection {
                    id: connection_id.clone(),
                })?;
        let target = self
            .targets
            .get(&(connection_id.clone(), model_id.clone()))
            .ok_or_else(|| CatalogError::UnknownTarget {
                connection_id: connection_id.clone(),
                model_id: model_id.clone(),
            })?;
        let models_dev_id = target.metadata_model.as_ref().unwrap_or(model_id);
        let models_dev = self.models_dev_read().model(models_dev_id).cloned();
        let remote_model_id = target
            .remote_model
            .clone()
            .unwrap_or_else(|| target.model.model().into());
        let live = self.live_model_for_connection_model(connection_id, &remote_model_id);

        Ok(resolve_target(
            connection,
            target,
            models_dev.as_ref(),
            live.as_ref(),
            ModelSource::BuiltIn,
            false,
        ))
    }

    pub(crate) fn resolve_connection_model(
        &self,
        connection_id: &ConnectionId,
        model: &str,
    ) -> Option<ResolvedModel> {
        if let Ok(model_id) = model.parse::<ModelId>()
            && let Ok(resolved) = self.resolve(connection_id, &model_id)
        {
            return Some(resolved);
        }

        self.target_order
            .iter()
            .filter(|(target_connection_id, _model_id)| target_connection_id == connection_id)
            .filter_map(|(target_connection_id, model_id)| {
                self.targets
                    .get(&(target_connection_id.clone(), model_id.clone()))
                    .map(|target| (target_connection_id, model_id, target))
            })
            .find_map(|(target_connection_id, model_id, target)| {
                let target_model = target.model.model();
                let remote_model = target.remote_model.as_deref().unwrap_or(target_model);
                (target_model == model
                    || remote_model == model
                    || target.aliases.iter().any(|alias| alias.as_ref() == model))
                .then(|| self.resolve(target_connection_id, model_id).ok())
                .flatten()
            })
            .or_else(|| self.resolve_connection_display_name(connection_id, model))
            .or_else(|| self.resolve_shadow_target(connection_id, model))
    }

    fn discovered_models_dev_match(
        &self,
        connection_id: &ConnectionId,
        remote_model_id: &str,
    ) -> Option<models_dev::DiscoveredModelMatch> {
        let connection = self.connections.get(connection_id)?;
        let provider = connection
            .models_dev_provider
            .as_ref()
            .unwrap_or(connection_id);
        self.models_dev_read()
            .discovered_model(provider, remote_model_id)
    }

    /// Resolve a model that has no static catalog target by synthesizing a
    /// minimal "shadow" target from live discovery and/or models.dev metadata.
    ///
    /// This closes the class of bug where a provider begins offering a new
    /// model (e.g. `kimi-k3`) that no `[[targets]]` block lists: without a
    /// target, [`resolve`] returns `None`, the estimator falls back to
    /// `from_metadata` (pricing always `None`, no features), so the model runs
    /// unpriced and stripped of capabilities like vision. Grounding the shadow
    /// in live availability (the provider genuinely lists it) or a models.dev
    /// row (the catalog genuinely knows it) means we only synthesize for models
    /// that really exist — a typo'd name matches neither and stays `None`.
    fn resolve_shadow_target(
        &self,
        connection_id: &ConnectionId,
        model: &str,
    ) -> Option<ResolvedModel> {
        let connection = self.connections.get(connection_id)?;
        let canonical: ModelId = model
            .parse()
            .or_else(|_err| format!("{connection_id}/{model}").parse())
            .ok()?;
        // Sessions store the canonical name, which the server does not list.
        let live = self
            .live_model_for_connection_model(connection_id, model)
            .or_else(|| {
                (canonical.catalog_provider() == connection_id.as_str())
                    .then(|| self.live_model_for_connection_model(connection_id, canonical.model()))
                    .flatten()
            });
        // A model served from this machine or the LAN is whatever that server
        // loaded. A public catalog row that happens to share its name says
        // nothing about the window or capabilities this box actually serves, so
        // ground a local shadow in the live listing alone.
        let models_dev_match =
            (!crate::provider::is_local_endpoint_url(&connection.default_base_url))
                .then(|| self.discovered_models_dev_match(connection_id, canonical.model()))
                .flatten();
        let exact_route_metadata = models_dev_match.as_ref().is_some_and(|matched| {
            matched.kind == models_dev::DiscoveredModelMatchKind::RouteExact
        });
        let metadata_model_override = models_dev_match
            .as_ref()
            .map(|matched| matched.model.id.clone())
            .filter(|metadata_model| metadata_model != &canonical);
        let models_dev = models_dev_match.map(|matched| matched.model);
        // Only synthesize when something real backs the model. Neither signal
        // present → keep the historical `None` so we never fabricate a target.
        if models_dev.is_none() && live.is_none() {
            return None;
        }
        let remote_model = live
            .as_ref()
            .map(|available| available.remote_model_id.clone())
            .unwrap_or_else(|| canonical.model().into());
        let prompt_cache_policy = (connection_id.as_str() == "openrouter"
            && remote_model.starts_with("anthropic/"))
        .then_some(PromptCachePolicy::OpenRouterAnthropic);
        // Leave features empty when models.dev has the row so `resolve_target`
        // pulls its (more complete) capability set — live `/models` listings
        // routinely under-report vision. Use live features only as a fallback
        // when models.dev is silent about this model.
        let features = if models_dev.is_some() {
            Vec::new()
        } else {
            live.as_ref()
                .map(|available| available.features.clone())
                .unwrap_or_default()
        };
        let shadow = TargetSpec {
            display_name: live
                .as_ref()
                .and_then(|available| available.display_name.clone()),
            metadata_model: metadata_model_override,
            prompt_cache_policy,
            features,
            ..TargetSpec::discovered(connection_id.clone(), canonical, remote_model)
        };
        Some(resolve_target(
            connection,
            &shadow,
            models_dev.as_ref(),
            live.as_ref(),
            ModelSource::Discovered,
            !exact_route_metadata,
        ))
    }

    pub(crate) fn resolve_connection_display_name(
        &self,
        connection_id: &ConnectionId,
        display_name: &str,
    ) -> Option<ResolvedModel> {
        self.target_order
            .iter()
            .filter(|(target_connection_id, _model_id)| target_connection_id == connection_id)
            .filter_map(|(target_connection_id, model_id)| {
                self.resolve(target_connection_id, model_id).ok()
            })
            .find(|resolved| resolved.display_name.eq_ignore_ascii_case(display_name))
    }

    #[cfg(test)]
    pub(crate) fn list_resolved_models(&self) -> Result<Vec<ResolvedModel>, CatalogError> {
        self.target_order
            .iter()
            .map(|(connection_id, model_id)| self.resolve(connection_id, model_id))
            .collect()
    }

    pub(crate) fn available_models_for_connection(
        &self,
        connection_id: &ConnectionId,
        fallback_models: Vec<String>,
    ) -> Vec<String> {
        if !self.connections.contains_key(connection_id) {
            return Vec::new();
        }

        let live_models = self
            .live_availability_read()
            .get(connection_id)
            .map(LiveModelAvailability::remote_model_ids)
            .unwrap_or_default();
        let has_live_models = !live_models.is_empty();
        let target_models = self
            .target_order
            .iter()
            .filter(|(target_connection_id, _model_id)| target_connection_id == connection_id)
            .filter_map(|(target_connection_id, model_id)| {
                self.targets
                    .get(&(target_connection_id.clone(), model_id.clone()))
                    .map(|target| target.wire_model().to_string())
            })
            .collect::<Vec<_>>();
        if target_models.is_empty() {
            return if has_live_models {
                live_models
            } else {
                fallback_models
            };
        }

        // Provider listings contain wire ids, while one wire id can back
        // multiple catalog targets (OpenAI's short- and long-context price
        // bands). Keep the provider's live order, collapse aliases that resolve
        // to the same canonical target, then append canonical selectors for
        // any additional target sharing an available wire model. Without this,
        // `/refresh` made synthetic price-band targets disappear from `/model`.
        let source_selectors = if has_live_models {
            live_models
        } else {
            target_models
        };
        let mut selectors = Vec::new();
        let mut seen_model_ids = HashSet::new();
        let mut seen_unresolved = HashSet::new();
        for selector in source_selectors {
            let resolved = self.resolve_connection_model(connection_id, &selector);
            let available_remote = resolved
                .as_ref()
                .map(|model| model.remote_model_id.as_ref())
                .unwrap_or(selector.as_str());
            let keep = resolved.as_ref().map_or_else(
                || seen_unresolved.insert(selector.clone()),
                |model| seen_model_ids.insert(model.model_id.clone()),
            );
            if !keep {
                continue;
            }

            // Place price-band variants immediately after their base model so
            // a provider with several tiered models stays readable.
            let variants =
                self.price_band_variants(connection_id, available_remote, &mut seen_model_ids);
            selectors.push(selector);
            selectors.extend(variants);
        }
        selectors
    }

    /// Catalog targets on `connection_id` not yet listed that share the wire
    /// model `available_remote`, in catalog order; each is marked seen.
    fn price_band_variants(
        &self,
        connection_id: &ConnectionId,
        available_remote: &str,
        seen_model_ids: &mut HashSet<ModelId>,
    ) -> Vec<String> {
        let mut variants = Vec::new();
        for (target_connection_id, model_id) in &self.target_order {
            if target_connection_id != connection_id || seen_model_ids.contains(model_id) {
                continue;
            }
            let Some(target) = self
                .targets
                .get(&(target_connection_id.clone(), model_id.clone()))
            else {
                continue;
            };
            if target.wire_model() == available_remote {
                seen_model_ids.insert(model_id.clone());
                variants.push(model_id.to_string());
            }
        }
        variants
    }

    pub(crate) fn target_remote_models_for_connection(
        &self,
        connection_id: &ConnectionId,
    ) -> Vec<String> {
        if !self.connections.contains_key(connection_id) {
            return Vec::new();
        }

        self.target_order
            .iter()
            .filter(|(target_connection_id, _model_id)| target_connection_id == connection_id)
            .filter_map(|(target_connection_id, model_id)| {
                self.targets
                    .get(&(target_connection_id.clone(), model_id.clone()))
                    .map(|target| target.wire_model().to_string())
            })
            .collect()
    }

    fn live_availability_read(
        &self,
    ) -> RwLockReadGuard<'_, HashMap<ConnectionId, LiveModelAvailability>> {
        match self.live_availability.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn models_dev_read(&self) -> RwLockReadGuard<'_, ModelsDevCatalog> {
        match self.models_dev.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub(crate) fn replace_models_dev_metadata(&self, models_dev: ModelsDevCatalog) {
        log_models_dev_drift(&self.targets, &models_dev);
        match self.models_dev.write() {
            Ok(mut guard) => *guard = models_dev,
            Err(poisoned) => *poisoned.into_inner() = models_dev,
        }
        self.models_dev_revision.fetch_add(1, Ordering::Relaxed);
        self.set_models_dev_refresh_notice(None);
    }

    /// Monotonic signal used by read-only picker caches to notice a metadata
    /// refresh even when the provider's live model-id list did not change.
    pub(crate) fn models_dev_revision(&self) -> u64 {
        self.models_dev_revision.load(Ordering::Relaxed)
    }

    /// Refresh shared Models.dev metadata when this catalog came from a Bonsai
    /// home directory. In-memory and built-in-only catalogs have no cache path
    /// and return `Ok(None)` without touching the network.
    pub(crate) async fn refresh_models_dev_metadata(&self) -> Result<Option<usize>, CatalogError> {
        let Some(home_dir) = self.catalog_home_dir.as_deref() else {
            return Ok(None);
        };
        match force_refresh_models_dev_cache_from_home(home_dir).await {
            Ok(models_dev) => {
                let model_count = models_dev.len();
                self.replace_models_dev_metadata(models_dev);
                Ok(Some(model_count))
            }
            Err(error) => {
                self.record_models_dev_refresh_failure(&error);
                Err(error)
            }
        }
    }

    /// Record a bounded, secret-free explanation for the cached-metadata
    /// fallback. The detailed error remains in tracing logs.
    pub(crate) fn record_models_dev_refresh_failure(&self, error: &CatalogError) {
        let reason = match error {
            CatalogError::EmptyModelsDevResponse => "no usable models returned".to_string(),
            CatalogError::ModelsDevFetch { .. } => "network request failed".to_string(),
            CatalogError::ModelsDevResponseTooLarge { .. } => {
                "downloaded metadata exceeded the response limit".to_string()
            }
            CatalogError::ModelsDevHttpStatus { status, .. } => {
                format!("server returned HTTP {status}")
            }
            CatalogError::ModelsDevJson { .. } | CatalogError::InvalidModelsDevModelId { .. } => {
                "downloaded metadata was invalid".to_string()
            }
            CatalogError::ReadFile { .. } => "cached metadata could not be read".to_string(),
            _ => "metadata cache could not be updated".to_string(),
        };
        self.set_models_dev_refresh_notice(Some(format!(
            "Models.dev refresh failed ({reason}); using cached model metadata. Check network access and BONSAI_MODELS_DEV_* settings, then run /refresh."
        )));
    }

    pub(crate) fn models_dev_refresh_notice(&self) -> Option<String> {
        match self.models_dev_refresh_notice.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Whether this catalog has a Bonsai home directory (and thus a
    /// models.dev cache that can be refreshed). In-memory/built-in-only
    /// catalogs return `false`; their `refresh_models_dev_metadata` is a
    /// no-op `Ok(None)`.
    pub(crate) fn has_catalog_home_dir(&self) -> bool {
        self.catalog_home_dir.is_some()
    }

    fn set_models_dev_refresh_notice(&self, notice: Option<String>) {
        match self.models_dev_refresh_notice.write() {
            Ok(mut guard) => *guard = notice,
            Err(poisoned) => *poisoned.into_inner() = notice,
        }
    }

    fn live_availability_write(
        &self,
    ) -> RwLockWriteGuard<'_, HashMap<ConnectionId, LiveModelAvailability>> {
        match self.live_availability.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

const LIVE_MODEL_CACHE_SCHEMA_VERSION: u8 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct LiveModelAvailability {
    #[serde(default)]
    pub(crate) schema_version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_unix_secs: Option<u64>,
    #[serde(default)]
    pub models: Vec<AvailableModel>,
}

impl Default for LiveModelAvailability {
    fn default() -> Self {
        Self {
            schema_version: LIVE_MODEL_CACHE_SCHEMA_VERSION,
            fetched_at_unix_secs: None,
            models: Vec::new(),
        }
    }
}

impl LiveModelAvailability {
    pub(crate) fn from_remote_ids(models: impl IntoIterator<Item = String>) -> Self {
        Self {
            schema_version: LIVE_MODEL_CACHE_SCHEMA_VERSION,
            fetched_at_unix_secs: None,
            models: dedup_preserving_order(models.into_iter().collect())
                .into_iter()
                .map(AvailableModel::remote)
                .collect(),
        }
    }

    pub(crate) fn with_fallback_context_window(mut self, context_window: Option<u32>) -> Self {
        let Some(context_window) = context_window.filter(|value| *value > 0) else {
            return self;
        };
        for model in &mut self.models {
            if model.context_window.is_none() {
                model.context_window = Some(context_window);
            }
        }
        self
    }

    pub(crate) fn remote_model_ids(&self) -> Vec<String> {
        dedup_preserving_order(
            self.models
                .iter()
                .map(|model| model.remote_model_id.to_string())
                .collect(),
        )
    }

    fn mark_refreshed(&mut self) {
        self.fetched_at_unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_secs());
    }

    fn is_fresh(&self, ttl: Duration) -> bool {
        if self.schema_version != LIVE_MODEL_CACHE_SCHEMA_VERSION
            || ttl.is_zero()
            || self.models.is_empty()
        {
            return false;
        }
        let Some(fetched_at) = self.fetched_at_unix_secs else {
            return false;
        };
        let Some(now) = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_secs())
        else {
            return false;
        };
        now.saturating_sub(fetched_at) <= ttl.as_secs()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct AvailableModel {
    pub remote_model_id: Box<str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<ModelId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// Maximum output tokens reported by the provider's model listing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_limit: Option<u32>,
    /// Human-readable name reported by the server (LM Studio native API);
    /// `None` when the listing only carries ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Box<str>>,
    /// Capabilities reported by the server (tool use, vision, reasoning).
    /// Empty means "unreported", not "unsupported" — merge accordingly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<ModelFeature>,
    /// Exact reasoning choices advertised by the provider. Empty means the
    /// endpoint did not report them, so static catalog metadata remains active.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_reasoning: Vec<ReasoningSelection>,
    /// Provider-recommended effort when the user has no saved model override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_reasoning: Option<ReasoningSelection>,
    /// Provider-reported wire codec for reasoning. This is essential for
    /// newly discovered Anthropic models whose adaptive-thinking request shape
    /// differs from the classic budget-tokens shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_codec: Option<ReasoningCodec>,
    /// Best local prompt counter inferred from provider-published tokenizer
    /// metadata. Remote gateway counting endpoints are deliberately excluded:
    /// an Anthropic model routed through OpenRouter does not expose Anthropic's
    /// native `count_tokens` endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_counter: Option<TokenCounterKind>,
    /// Codex backend routing contract for models that use Responses Lite.
    #[serde(default, skip_serializing_if = "is_false")]
    pub use_responses_lite: bool,
    /// Live per-token pricing the provider publishes in its own model listing.
    /// Only aggregator gateways (OpenRouter) expose this; direct providers omit
    /// it, leaving `None`. When present it is the authoritative *billed* price
    /// for that route, so resolution ranks it above the models.dev estimate but
    /// below a hand-pinned catalog `pricing`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    /// Prompt-length price bands published alongside the live base price.
    /// OpenRouter uses these for long-context routes, so dropping them would
    /// understate real spend after `/refresh`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pricing_tiers: Vec<crate::provider::ModelPricingTier>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl AvailableModel {
    pub(crate) fn remote(remote_model_id: impl Into<String>) -> Self {
        Self::with_metadata(remote_model_id, None, None, Vec::new())
    }

    #[cfg(test)]
    pub(crate) fn remote_with_context_window(
        remote_model_id: impl Into<String>,
        context_window: Option<u32>,
    ) -> Self {
        Self::with_metadata(remote_model_id, context_window, None, Vec::new())
    }

    pub(crate) fn with_metadata(
        remote_model_id: impl Into<String>,
        context_window: Option<u32>,
        display_name: Option<String>,
        features: Vec<ModelFeature>,
    ) -> Self {
        Self {
            remote_model_id: remote_model_id.into().into_boxed_str(),
            model_id: None,
            context_window,
            output_limit: None,
            display_name: display_name.map(String::into_boxed_str),
            features,
            supported_reasoning: Vec::new(),
            recommended_reasoning: None,
            reasoning_codec: None,
            token_counter: None,
            use_responses_lite: false,
            pricing: None,
            pricing_tiers: Vec::new(),
        }
    }

    pub(crate) fn with_output_limit(mut self, output_limit: Option<u32>) -> Self {
        self.output_limit = output_limit.filter(|value| *value > 0);
        self
    }

    pub(crate) fn with_reasoning_codec(mut self, reasoning_codec: ReasoningCodec) -> Self {
        self.reasoning_codec = Some(reasoning_codec);
        self
    }

    pub(crate) fn with_token_counter(mut self, token_counter: Option<TokenCounterKind>) -> Self {
        self.token_counter = token_counter;
        self
    }

    pub(crate) fn with_pricing_schedule(
        mut self,
        pricing: Option<ModelPricing>,
        pricing_tiers: Vec<crate::provider::ModelPricingTier>,
    ) -> Self {
        self.pricing = pricing;
        self.pricing_tiers = pricing_tiers;
        self
    }

    pub(crate) fn with_reasoning(
        mut self,
        supported: Vec<ReasoningSelection>,
        recommended: Option<ReasoningSelection>,
    ) -> Self {
        self.supported_reasoning = dedup_reasoning(supported);
        self.recommended_reasoning = recommended.filter(|selection| {
            *selection == ReasoningSelection::Default
                || self.supported_reasoning.contains(selection)
        });
        self
    }

    pub(crate) fn normalize_reasoning(
        &self,
        selection: ReasoningSelection,
    ) -> Option<ReasoningSelection> {
        (!self.supported_reasoning.is_empty()).then(|| {
            if selection == ReasoningSelection::Default
                || self.supported_reasoning.contains(&selection)
            {
                selection
            } else {
                ReasoningSelection::Default
            }
        })
    }
}

pub(crate) fn available_model_ids_for_provider(
    catalog: Option<&ModelCatalog>,
    provider_id: &str,
    metadata: &ProviderMetadata,
    configured_model: &str,
) -> Vec<String> {
    let fallback_models = fallback_model_ids(metadata, configured_model);
    match catalog {
        Some(catalog) => match provider_id.parse::<ConnectionId>() {
            Ok(connection_id) => {
                catalog.available_models_for_connection(&connection_id, fallback_models)
            }
            Err(_err) => fallback_models,
        },
        None => fallback_models,
    }
}

pub(crate) fn connection_id_for_provider_id(provider_id: &str) -> Option<ConnectionId> {
    provider_id.parse().ok()
}

fn fallback_model_ids(metadata: &ProviderMetadata, configured_model: &str) -> Vec<String> {
    if metadata.seed_models.is_empty() && !configured_model.trim().is_empty() {
        vec![configured_model.to_string()]
    } else {
        metadata.seed_model_list()
    }
}

fn dedup_preserving_order(models: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    models
        .into_iter()
        .filter(|model| seen.insert(model.clone()))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedModel {
    pub connection_id: ConnectionId,
    pub model_id: ModelId,
    pub remote_model_id: Box<str>,
    pub default_base_url: Box<str>,
    pub display_name: Box<str>,
    pub transport: TransportProtocol,
    pub prompt_cache_header: Option<Box<str>>,
    pub prompt_cache_policy: PromptCachePolicy,
    pub reasoning_codec: ReasoningCodec,
    pub endpoint_path: Option<Box<str>>,
    pub context_window: Option<u32>,
    pub output_limit: Option<u32>,
    pub token_counter: Option<TokenCounterKind>,
    pub pricing: Option<ModelPricing>,
    pub pricing_schedule: Option<ModelPricingSchedule>,
    pub reasoning_options: Vec<ReasoningOption>,
    pub parameter_preview: Vec<ParameterPreview>,
    pub features: Vec<ModelFeature>,
    pub recommended: bool,
    pub recommended_effort: Option<ReasoningSelection>,
    pub discouraged_efforts: Vec<ReasoningSelection>,
    pub roles: Vec<LegacyModelRole>,
    pub source: ModelSource,
    /// Discovered live model with no bundled target or models.dev row.
    pub unverified: bool,
    /// Per-field provenance for metadata shown by `/models` and used at
    /// runtime after the current merge.
    pub metadata_sources: ResolvedModelMetadataSources,
    /// Explicit unpinned catalog values that disagree with current models.dev.
    /// The refreshed value is used, while the mismatch remains visible so the
    /// bundled offline fallback can be maintained.
    pub catalog_drift: Vec<String>,
}

impl ResolvedModel {
    pub(crate) fn run_target(
        &self,
        base_url: Box<str>,
        reasoning: ReasoningSelection,
    ) -> RunTarget {
        let reasoning = self.normalize_reasoning(reasoning);
        let reasoning_escalation = reasoning.next_higher_supported(&self.reasoning_selections());
        RunTarget {
            connection_id: self.connection_id.clone(),
            model_id: self.model_id.clone(),
            remote_model_id: self.remote_model_id.clone(),
            base_url,
            transport: self.transport,
            prompt_cache_header: self.prompt_cache_header.clone(),
            prompt_cache_policy: self.prompt_cache_policy,
            reasoning_codec: self.reasoning_codec,
            endpoint_path: self.endpoint_path.clone(),
            context_window: self.context_window,
            output_limit: self.output_limit,
            reasoning,
            reasoning_escalation,
            supports_vision: self.features.contains(&ModelFeature::Attachment),
            use_responses_lite: false,
        }
    }

    pub(crate) fn reasoning_selections(&self) -> Vec<ReasoningSelection> {
        reasoning_selections_from_options(&self.reasoning_options)
    }

    pub(crate) fn supports_reasoning(&self, reasoning: ReasoningSelection) -> bool {
        reasoning == ReasoningSelection::Default || self.reasoning_selections().contains(&reasoning)
    }

    pub(crate) fn normalize_reasoning(
        &self,
        reasoning: crate::provider::ReasoningSelection,
    ) -> crate::provider::ReasoningSelection {
        if self.supports_reasoning(reasoning) {
            reasoning
        } else {
            crate::provider::ReasoningSelection::default()
        }
    }

    pub(crate) fn parameter_preview_label(&self) -> String {
        if self.parameter_preview.is_empty() {
            "default parameters".to_string()
        } else {
            self.parameter_preview
                .iter()
                .map(|preview| preview.label())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

/// Warn once per catalog load about every explicit TOML value that disagrees
/// with the models.dev row it shadows. Refreshed values outrank unpinned
/// fallbacks, but the warning keeps the offline catalog from drifting silently.
/// Targets marked `pinned = true` remain authoritative and are skipped.
/// `pinned_fields` suppresses only the corresponding field warning.
fn log_models_dev_drift(
    targets: &HashMap<(ConnectionId, ModelId), TargetSpec>,
    models_dev: &ModelsDevCatalog,
) {
    for target in targets.values() {
        let metadata_id = target.metadata_model.as_ref().unwrap_or(&target.model);
        let Some(models_dev_model) = models_dev.model(metadata_id) else {
            continue;
        };
        let mismatches = models_dev_drift_lines(target, models_dev_model);
        if !mismatches.is_empty() {
            tracing::warn!(
                target = %target.model,
                models_dev = %metadata_id,
                drift = %mismatches.join("; "),
                "catalog target drifts from models.dev; update it or pin the deliberate field"
            );
        }
    }
}

/// The per-field drift descriptions for one target; empty when the target is
/// pinned, silent on a field, or in agreement.
fn models_dev_drift_lines(target: &TargetSpec, models_dev_model: &ModelsDevModel) -> Vec<String> {
    if target.pinned {
        return Vec::new();
    }
    let mut mismatches = Vec::new();
    if !target.pins(ModelMetadataField::ContextWindow)
        && let (Some(toml), Some(live)) = (target.context_window, models_dev_model.context_window)
        && toml != live
    {
        mismatches.push(format!("context_window {toml} vs models.dev {live}"));
    }
    if !target.pins(ModelMetadataField::OutputLimit)
        && let (Some(toml), Some(live)) = (target.output_limit, models_dev_model.output_limit)
        && toml != live
    {
        mismatches.push(format!("output_limit {toml} vs models.dev {live}"));
    }
    if !target.pins(ModelMetadataField::Pricing) {
        let toml_schedule = target
            .pricing
            .map(|base| ModelPricingSchedule::new(base, target.pricing_tiers.clone()));
        let live_schedule = models_dev_model.pricing_schedule();
        let differs = match (toml_schedule, live_schedule) {
            (Some(toml), Some(live)) if target.pricing_tiers.is_empty() => {
                toml.pricing_for_context_window(target.context_window)
                    != live.pricing_for_context_window(target.context_window)
            }
            (Some(toml), Some(live)) => toml != live,
            _ => false,
        };
        if differs {
            mismatches.push("pricing differs from models.dev".to_string());
        }
    }
    mismatches
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ModelSource {
    BuiltIn,
    /// Resolved from a synthesized "shadow" target — a model the provider
    /// offers (or models.dev knows) that has no hand-written `[[targets]]`
    /// block. Its metadata comes entirely from live discovery + models.dev.
    Discovered,
}

/// Source selected for one resolved model-metadata field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ModelMetadataSource {
    /// Bundled or user/project TOML.
    Catalog,
    /// Current models.dev metadata.
    ModelsDev,
    /// Metadata published by the provider's live model endpoint.
    Provider,
}

impl ModelMetadataSource {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Catalog => "catalog",
            Self::ModelsDev => "models.dev",
            Self::Provider => "provider",
        }
    }
}

/// Provenance of the independently merged fields on a resolved model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResolvedModelMetadataSources {
    pub display_name: Option<ModelMetadataSource>,
    pub context_window: Option<ModelMetadataSource>,
    pub output_limit: Option<ModelMetadataSource>,
    pub pricing: Option<ModelMetadataSource>,
    pub features: Option<ModelMetadataSource>,
    pub reasoning: Option<ModelMetadataSource>,
}

impl ResolvedModelMetadataSources {
    /// Compact source attribution for the model-picker detail row.
    pub(crate) fn compact_label(&self) -> String {
        let fields = [
            ("ctx", self.context_window),
            ("out", self.output_limit),
            ("price", self.pricing),
            ("caps", self.features),
            ("reason", self.reasoning),
        ];
        fields
            .into_iter()
            .filter_map(|(field, source)| {
                source.map(|source| format!("{field}:{}", source.label()))
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn choose_refreshed_metadata<T>(
    pinned: bool,
    catalog: Option<T>,
    provider: Option<T>,
    models_dev: Option<T>,
) -> (Option<T>, Option<ModelMetadataSource>) {
    let candidates = if pinned {
        [
            (catalog, ModelMetadataSource::Catalog),
            (provider, ModelMetadataSource::Provider),
            (models_dev, ModelMetadataSource::ModelsDev),
        ]
    } else {
        [
            (provider, ModelMetadataSource::Provider),
            (models_dev, ModelMetadataSource::ModelsDev),
            (catalog, ModelMetadataSource::Catalog),
        ]
    };
    candidates
        .into_iter()
        .find_map(|(value, source)| value.map(|value| (Some(value), Some(source))))
        .unwrap_or((None, None))
}

fn live_reasoning_options(
    model: &AvailableModel,
    transport: TransportProtocol,
) -> Option<Vec<ReasoningOption>> {
    if model.supported_reasoning.is_empty() {
        return None;
    }

    let mut options = Vec::new();
    if model
        .supported_reasoning
        .iter()
        .any(|selection| matches!(selection, ReasoningSelection::Off | ReasoningSelection::On))
    {
        options.push(ReasoningOption::Toggle);
    }
    let efforts = model
        .supported_reasoning
        .iter()
        .filter_map(|selection| match selection {
            ReasoningSelection::Minimal => Some(ReasoningEffort::Minimal),
            ReasoningSelection::Low => Some(ReasoningEffort::Low),
            ReasoningSelection::Medium => Some(ReasoningEffort::Medium),
            ReasoningSelection::High => Some(ReasoningEffort::High),
            ReasoningSelection::XHigh => Some(ReasoningEffort::XHigh),
            ReasoningSelection::Max => Some(ReasoningEffort::Max),
            ReasoningSelection::Ultra => Some(ReasoningEffort::Ultra),
            _ => None,
        })
        .collect::<Vec<_>>();
    if !efforts.is_empty() {
        options.push(ReasoningOption::Effort(efforts));
    }
    options.extend(model.supported_reasoning.iter().filter_map(|selection| {
        let ReasoningSelection::BudgetTokens(default) = selection else {
            return None;
        };
        Some(ReasoningOption::BudgetTokens {
            min: None,
            max: None,
            default: *default,
        })
    }));
    Some(reasoning_options_for_transport(&options, transport))
}

/// Features: a non-empty catalog list, then a non-empty provider list, then
/// models.dev, per the target's pin.
fn resolve_features(
    target: &TargetSpec,
    models_dev: Option<&ModelsDevModel>,
    live: Option<&AvailableModel>,
) -> (Option<Vec<ModelFeature>>, Option<ModelMetadataSource>) {
    let live_features = live
        .filter(|model| !model.features.is_empty())
        .map(|model| model.features.clone());
    let models_dev_features = models_dev.map(ModelsDevModel::features);
    let catalog_features = (!target.features.is_empty()).then(|| target.features.clone());
    choose_refreshed_metadata(
        target.pins(ModelMetadataField::Features),
        catalog_features,
        live_features,
        models_dev_features,
    )
}

/// Reasoning options from each source, shaped for the resolved transport.
fn resolve_reasoning_options(
    target: &TargetSpec,
    models_dev: Option<&ModelsDevModel>,
    live: Option<&AvailableModel>,
    transport: TransportProtocol,
) -> (Option<Vec<ReasoningOption>>, Option<ModelMetadataSource>) {
    let catalog_reasoning = target
        .reasoning_options
        .as_deref()
        .map(|options| reasoning_options_for_transport(options, transport));
    let live_reasoning = live.and_then(|model| live_reasoning_options(model, transport));
    let models_dev_reasoning =
        models_dev.map(|model| model.reasoning_options_for_transport(transport));
    choose_refreshed_metadata(
        target.pins(ModelMetadataField::Reasoning),
        catalog_reasoning,
        live_reasoning,
        models_dev_reasoning,
    )
}

/// A hand-pinned catalog price is a deliberate override. Otherwise a fresh
/// provider-published billed price wins, then current models.dev metadata,
/// with the bundled value retained only as the offline fallback. Catalog peak
/// rates then wrap whichever schedule won, and make the catalog its source.
fn resolve_pricing_schedule(
    connection: &ConnectionSpec,
    target: &TargetSpec,
    models_dev: Option<&ModelsDevModel>,
    live: Option<&AvailableModel>,
) -> (Option<ModelPricingSchedule>, Option<ModelMetadataSource>) {
    let catalog_pricing = target
        .pricing
        .map(|base| ModelPricingSchedule::new(base, target.pricing_tiers.clone()));
    let live_pricing = live.and_then(|model| {
        model
            .pricing
            .map(|base| ModelPricingSchedule::new(base, model.pricing_tiers.clone()))
    });
    let models_dev_pricing = models_dev.and_then(ModelsDevModel::pricing_schedule);
    let (pricing_schedule, pricing_source) = choose_refreshed_metadata(
        target.pins(ModelMetadataField::Pricing),
        catalog_pricing,
        live_pricing,
        models_dev_pricing,
    );
    match (target.peak_pricing, pricing_schedule) {
        (Some(peak_pricing), Some(schedule)) => (
            Some(schedule.with_peak_pricing(
                peak_pricing,
                target.peak_pricing_tiers.clone(),
                connection.peak_pricing_windows_utc.clone(),
            )),
            Some(ModelMetadataSource::Catalog),
        ),
        (_, schedule) => (schedule, pricing_source),
    }
}

fn resolve_target(
    connection: &ConnectionSpec,
    target: &TargetSpec,
    models_dev: Option<&ModelsDevModel>,
    live: Option<&AvailableModel>,
    source: ModelSource,
    unverified: bool,
) -> ResolvedModel {
    let remote_model_id = target
        .remote_model
        .clone()
        .unwrap_or_else(|| target.model.model().into());
    let metadata = target_metadata(connection, target, models_dev, live);
    let output_limit = metadata.output_limit;
    let transport = target.transport.unwrap_or(connection.transport);
    let prompt_cache_policy = target
        .prompt_cache_policy
        .unwrap_or(connection.prompt_cache_policy);
    let reasoning_codec = target
        .reasoning_codec
        .or_else(|| live.and_then(|model| model.reasoning_codec))
        .or(connection.reasoning_codec)
        .unwrap_or_else(|| ReasoningCodec::default_for_model(transport, &remote_model_id));
    let parameter_preview = target
        .max_tokens
        .or(output_limit)
        .map(ParameterPreview::MaxTokens)
        .into_iter()
        .collect::<Vec<_>>();
    let catalog_drift = models_dev
        .map(|model| models_dev_drift_lines(target, model))
        .unwrap_or_default();

    ResolvedModel {
        connection_id: connection.id.clone(),
        model_id: target.model.clone(),
        remote_model_id,
        default_base_url: connection.default_base_url.clone(),
        display_name: metadata
            .display_name
            .unwrap_or_else(|| target.model.model().into()),
        transport,
        prompt_cache_header: connection.prompt_cache_header.clone(),
        prompt_cache_policy,
        reasoning_codec,
        endpoint_path: target
            .endpoint_path
            .clone()
            .or_else(|| connection.default_endpoint_path.clone()),
        context_window: metadata.context_window,
        output_limit,
        token_counter: target
            .token_counter
            .or_else(|| live.and_then(|model| model.token_counter))
            .or(connection.default_token_counter),
        // A hand-pinned catalog price is a deliberate override. Otherwise a
        // fresh provider-published billed price wins, then current models.dev
        // metadata, with the bundled value retained only as the offline
        // fallback. This makes `/refresh` update prices without sacrificing a
        // usable catalog when every remote source is unavailable.
        pricing: metadata.pricing,
        pricing_schedule: metadata.pricing_schedule,
        reasoning_options: metadata.reasoning_options,
        parameter_preview,
        features: metadata.features,
        recommended: target.recommended,
        recommended_effort: recommended_effort(target, live),
        discouraged_efforts: target.discouraged_efforts.clone(),
        roles: target.roles.clone(),
        source,
        unverified,
        metadata_sources: metadata.sources,
        catalog_drift,
    }
}
fn recommended_effort(
    target: &TargetSpec,
    live: Option<&AvailableModel>,
) -> Option<ReasoningSelection> {
    if target.pins(ModelMetadataField::Reasoning) {
        target
            .recommended_effort
            .or_else(|| live.and_then(|model| model.recommended_reasoning))
    } else {
        live.and_then(|model| model.recommended_reasoning)
            .or(target.recommended_effort)
    }
}
struct TargetMetadata {
    display_name: Option<Box<str>>,
    context_window: Option<u32>,
    output_limit: Option<u32>,
    pricing: Option<ModelPricing>,
    pricing_schedule: Option<ModelPricingSchedule>,
    reasoning_options: Vec<ReasoningOption>,
    features: Vec<ModelFeature>,
    sources: ResolvedModelMetadataSources,
}
fn target_metadata(
    connection: &ConnectionSpec,
    target: &TargetSpec,
    models_dev: Option<&ModelsDevModel>,
    live: Option<&AvailableModel>,
) -> TargetMetadata {
    let transport = target.transport.unwrap_or(connection.transport);
    let (mut output_limit, mut output_limit_source) = choose_refreshed_metadata(
        target.pins(ModelMetadataField::OutputLimit),
        target.output_limit,
        live.and_then(|model| model.output_limit),
        models_dev.and_then(|model| model.output_limit),
    );
    if output_limit.is_none() {
        output_limit = target.max_tokens;
        output_limit_source = target.max_tokens.map(|_| ModelMetadataSource::Catalog);
    }
    let (features, features_source) = resolve_features(target, models_dev, live);
    let features = features.unwrap_or_default();
    let (reasoning_options, reasoning_source) =
        resolve_reasoning_options(target, models_dev, live, transport);
    let reasoning_options = reasoning_options.unwrap_or_default();

    let (context_window, context_window_source) = choose_refreshed_metadata(
        target.pins(ModelMetadataField::ContextWindow),
        target.context_window,
        live.and_then(|model| model.context_window),
        models_dev.and_then(|model| model.context_window),
    );
    let (pricing_schedule, pricing_source) =
        resolve_pricing_schedule(connection, target, models_dev, live);
    let pricing = pricing_schedule
        .as_ref()
        .map(|schedule| schedule.pricing_for_context_window(context_window));
    let (display_name, display_name_source) = choose_refreshed_metadata(
        target.pins(ModelMetadataField::DisplayName),
        target.display_name.clone(),
        live.and_then(|model| model.display_name.clone()),
        models_dev.map(|model| model.display_name.clone()),
    );
    TargetMetadata {
        display_name,
        context_window,
        output_limit,
        pricing,
        pricing_schedule,
        reasoning_options,
        features,
        sources: ResolvedModelMetadataSources {
            display_name: display_name_source,
            context_window: context_window_source,
            output_limit: output_limit_source,
            pricing: pricing_source,
            features: features_source,
            reasoning: reasoning_source,
        },
    }
}

fn validate_catalog(
    connections: &[ConnectionSpec],
    targets: &[TargetSpec],
) -> Result<(), CatalogError> {
    let mut connection_ids = HashSet::new();
    for connection in connections {
        if !connection_ids.insert(connection.id.clone()) {
            return Err(CatalogError::DuplicateConnection {
                id: connection.id.clone(),
            });
        }
        validate_connection(connection).map_err(|message| CatalogError::InvalidConnection {
            id: connection.id.clone(),
            message,
        })?;
    }

    let mut target_keys = HashSet::new();
    let mut defaults_by_connection: HashMap<ConnectionId, ModelId> = HashMap::new();
    for target in targets {
        if !connection_ids.contains(&target.connection) {
            return Err(CatalogError::UnknownTargetConnection {
                connection_id: target.connection.clone(),
                model_id: target.model.clone(),
            });
        }

        let key = (target.connection.clone(), target.model.clone());
        if !target_keys.insert(key) {
            return Err(CatalogError::DuplicateTarget {
                connection_id: target.connection.clone(),
                model_id: target.model.clone(),
            });
        }

        validate_pricing_tiers(target).map_err(|message| CatalogError::InvalidPricingTiers {
            connection_id: target.connection.clone(),
            model_id: target.model.clone(),
            message,
        })?;
        let has_peak_windows = connections.iter().any(|connection| {
            connection.id == target.connection && !connection.peak_pricing_windows_utc.is_empty()
        });
        validate_peak_pricing(target, has_peak_windows).map_err(|message| {
            CatalogError::InvalidPeakPricing {
                connection_id: target.connection.clone(),
                model_id: target.model.clone(),
                message,
            }
        })?;

        if target.enabled
            && target.is_default
            && let Some(first) =
                defaults_by_connection.insert(target.connection.clone(), target.model.clone())
        {
            return Err(CatalogError::DuplicateDefaultTarget {
                connection_id: target.connection.clone(),
                first,
                second: target.model.clone(),
            });
        }
    }

    Ok(())
}

/// Check one connection on its own; the error is the message for
/// [`CatalogError::InvalidConnection`].
fn validate_connection(connection: &ConnectionSpec) -> Result<(), String> {
    if connection
        .model_exclude_prefixes
        .iter()
        .any(|prefix| prefix.trim().is_empty())
    {
        return Err("model exclusion prefixes must not be empty".to_string());
    }
    validate_origins(connection)?;
    if let Some(header) = &connection.prompt_cache_header {
        if !connection.prompt_cache {
            return Err("prompt_cache_header requires prompt_cache = true".to_string());
        }
        if connection.transport != TransportProtocol::OpenAiChat {
            return Err("prompt_cache_header is only valid on openai-chat".to_string());
        }
        if reqwest::header::HeaderName::from_bytes(header.as_bytes()).is_err() {
            return Err(format!("invalid prompt_cache_header `{header}`"));
        }
    }
    let mut peak_windows = HashSet::new();
    for window in &connection.peak_pricing_windows_utc {
        if !peak_windows.insert((window.start_minute(), window.end_minute())) {
            return Err(format!(
                "duplicate peak pricing window {:02}:{:02}-{:02}:{:02} UTC",
                window.start_minute() / 60,
                window.start_minute() % 60,
                window.end_minute() / 60,
                window.end_minute() % 60,
            ));
        }
    }
    Ok(())
}

/// Origins need non-empty, unique ids and HTTP(S) base URLs, and when any
/// are configured the default base URL must be one of them.
fn validate_origins(connection: &ConnectionSpec) -> Result<(), String> {
    let mut origin_ids = HashSet::new();
    let mut origin_urls = HashSet::new();
    for origin in &connection.origins {
        if origin.id.trim().is_empty()
            || origin.display_name.trim().is_empty()
            || origin.base_url.trim().is_empty()
        {
            return Err("origin id, display name, and base URL must not be empty".to_string());
        }
        if !origin_ids.insert(origin.id.as_ref()) {
            return Err(format!("duplicate origin id `{}`", origin.id));
        }
        if !origin_urls.insert(origin.base_url.trim_end_matches('/')) {
            return Err(format!("duplicate origin base URL `{}`", origin.base_url));
        }
        let valid_url = reqwest::Url::parse(&origin.base_url)
            .ok()
            .is_some_and(|url| matches!(url.scheme(), "http" | "https"));
        if !valid_url {
            return Err(format!(
                "origin `{}` has invalid HTTP base URL `{}`",
                origin.id, origin.base_url
            ));
        }
    }
    if !connection.origins.is_empty()
        && !connection.origins.iter().any(|origin| {
            origin.base_url.trim_end_matches('/')
                == connection.default_base_url.trim_end_matches('/')
        })
    {
        return Err("default_base_url must match one of the configured origins".to_string());
    }
    Ok(())
}

/// Tiered rates sit on base pricing with unique, positive thresholds.
fn validate_pricing_tiers(target: &TargetSpec) -> Result<(), String> {
    if target.pricing_tiers.is_empty() {
        return Ok(());
    }
    if target.pricing.is_none() {
        return Err("tiered rates require base pricing".to_string());
    }
    let mut thresholds = HashSet::new();
    for tier in &target.pricing_tiers {
        if tier.minimum_input_tokens == 0 {
            return Err("thresholds must be greater than zero".to_string());
        }
        if !thresholds.insert(tier.minimum_input_tokens) {
            return Err(format!("duplicate threshold {}", tier.minimum_input_tokens));
        }
    }
    Ok(())
}

/// Peak rates sit on standard pricing and need the connection's peak
/// windows; peak tiers need base peak rates and unique, positive thresholds.
fn validate_peak_pricing(target: &TargetSpec, has_peak_windows: bool) -> Result<(), String> {
    if target.peak_pricing.is_some() {
        if target.pricing.is_none() {
            return Err("peak rates require standard pricing".to_string());
        }
        if !has_peak_windows {
            return Err("peak rates require connection peak_pricing_windows_utc".to_string());
        }
    } else if !target.peak_pricing_tiers.is_empty() {
        return Err("peak pricing tiers require base peak pricing".to_string());
    }
    let mut peak_thresholds = HashSet::new();
    for tier in &target.peak_pricing_tiers {
        if tier.minimum_input_tokens == 0 {
            return Err("peak tier thresholds must be greater than zero".to_string());
        }
        if !peak_thresholds.insert(tier.minimum_input_tokens) {
            return Err(format!(
                "duplicate peak tier threshold {}",
                tier.minimum_input_tokens
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

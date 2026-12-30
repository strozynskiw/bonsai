//! Layered `.bonsai/config.toml` loading — the substrate the extension
//! runtime, MCP client, and hooks engine build on. A
//! user extends bonsai by editing config, never by touching source.
//!
//! Precedence, highest first: `CLI > env > .env > project > global >
//! defaults`. A trusted folder's `.env` is loaded by dotenvy before this module ever
//! runs (`src/main.rs`) and dotenvy never overwrites a pre-set process env
//! var, so "env > .env" falls out for free — nothing to build here. The CLI
//! layer (a `--config <path>` flag) is not wired up yet; only the env
//! override (`BONSAI_CONFIG`) and the file layers are implemented.
//!
//! [`load`] is infallible: a missing file is not a diagnostic, and a
//! malformed *entry* (one bad `[mcp.servers.x]`, one bad `[[hooks]]`) yields a
//! [`ConfigDiagnostic`] naming the entry and field while the rest of the file
//! still loads. Only a file that fails to parse as TOML at all, or the legacy
//! global-config collision, drops that whole layer.

pub(crate) mod edit;
mod merge;
pub(crate) mod schema;
mod validate;
pub(crate) mod worktree;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[cfg(test)]
pub(crate) use schema::HookMatcher;
pub(crate) use schema::{
    BatchingPolicy, Capability, DeclaredCapabilities, FailureBehavior, HookAction, HookDef,
    HookEvent, McpServerConfig, McpTransportConfig, UpdateMode,
};

use schema::ConfigFile;
pub(crate) use worktree::WorktreeConfig;

/// Schema version this build understands. A file declaring a higher version
/// still loads (best-effort) with a diagnostic — future migrations match on
/// the file's own `schema_version`.
const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Where a value or extension definition came from — powers provenance in
/// `/config`, `/mcp`, `/hooks`. File-layer analog of
/// [`crate::resource::discovery::Provenance`]. `Cli` (a `--config` flag) is a
/// reserved future variant per the module doc's precedence table; add it once
/// that flag exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigSource {
    Global,
    Project,
    /// The project layer was redirected by `BONSAI_CONFIG`.
    Env,
}

impl ConfigSource {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Env => "env (BONSAI_CONFIG)",
        }
    }
}

/// A non-fatal load problem. Never produced for a merely-missing file.
#[derive(Debug, Clone)]
pub(crate) struct ConfigDiagnostic {
    pub source: ConfigSource,
    pub path: PathBuf,
    /// Names the extension/entry, e.g. `"mcp.servers.context7"`,
    /// `"hooks[2] (cargo-fmt)"`, `"sandbox"`, `"[skills]"`.
    pub scope: String,
    /// Names the field where possible, e.g. `` `url` is required when
    /// transport = "http" ``.
    pub message: String,
}

impl std::fmt::Display for ConfigDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} ({}, {}): {}",
            self.scope,
            self.source.label(),
            self.path.display(),
            self.message
        )
    }
}

/// Where each layer was resolved from, for `/config`'s per-key file paths and
/// `/config edit`.
#[derive(Debug, Clone)]
pub(crate) struct ConfigLayers {
    pub include_project: bool,
    pub project_root: PathBuf,
    pub bonsai_home: PathBuf,
    pub global_path: PathBuf,
    /// The path actually read for the project layer — the project
    /// `.bonsai/config.toml` unless redirected.
    pub project_path: PathBuf,
    pub project_path_source: ConfigSource,
}

impl Default for ConfigLayers {
    fn default() -> Self {
        Self {
            include_project: false,
            project_root: PathBuf::new(),
            bonsai_home: PathBuf::new(),
            global_path: PathBuf::new(),
            project_path: PathBuf::new(),
            project_path_source: ConfigSource::Project,
        }
    }
}

/// Configured MCP servers keyed by name, each tagged with the layer that won.
pub(crate) type McpServerMap = BTreeMap<String, (McpServerConfig, ConfigSource)>;
/// Configured hooks in fire order, each tagged with the layer that won.
pub(crate) type HookList = Vec<(HookDef, ConfigSource)>;

/// Merged verification overrides. `None` means manifest detection remains active;
/// an explicitly empty command list disables that lane.
#[derive(Debug, Clone, Default)]
pub(crate) struct VerificationConfig {
    pub test: Option<Vec<String>>,
    pub build: Option<Vec<String>>,
    pub after_edit: crate::verification::VerifyAfterEdit,
}

impl VerificationConfig {
    /// An exact project command defines its own check, even for a shell sequence.
    pub(crate) fn contains_command(&self, command: &str) -> bool {
        self.test
            .iter()
            .chain(&self.build)
            .flatten()
            .any(|entry| entry == command)
    }
}

/// The merged, validated runtime view of config.
#[derive(Debug, Clone, Default)]
pub(crate) struct Config {
    pub mcp_servers: McpServerMap,
    pub hooks: HookList,
    pub sandbox: SandboxConfig,
    pub verification: VerificationConfig,
    pub worktree: WorktreeConfig,
    pub update: UpdateConfig,
    /// Shortcuts of the terminal app, from the global file only.
    pub keys: crate::tui::keymap::bindings::KeyBindings,
    /// Vim editing in the composer, from the global file only.
    pub vim_mode: Option<bool>,
    /// The approval reviewer's model, from the global file only.
    pub approval_reviewer: Option<String>,
    /// When an open question assumes its recommendation, from the global file
    /// only.
    pub question_timeout: Option<u64>,
    pub diagnostics: Vec<ConfigDiagnostic>,
    pub layers: ConfigLayers,
}

impl Config {
    /// No config loaded — the default for tests and any path that never calls
    /// [`load`] (evals, unit tests constructing an `Agent` directly).
    pub(crate) fn empty() -> Self {
        Self::default()
    }
}

/// The merged `[sandbox]` view: `writable_roots` is a union across layers
/// (additive, like the env var it absorbs); `deny_network` is a genuine
/// scalar where the higher-precedence layer's `Some` wins.
#[derive(Debug, Clone, Default)]
pub(crate) struct SandboxConfig {
    pub writable_roots: Vec<PathBuf>,
    pub deny_network: Option<bool>,
    /// Only the operator's global file can select automatic destinations.
    pub auto_https_hosts: Option<Vec<String>>,
}

/// The merged `[update]` view consumed by the self-updater (`src/update.rs`).
/// `pin` caps how far auto-install may go: a signed release newer than the pin
/// is surfaced but never installed (the deliberate-downgrade escape hatch).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UpdateConfig {
    pub mode: UpdateMode,
    pub pin: Option<semver::Version>,
}

/// Load and merge every layer. `project_root`/`bonsai_home` are resolved by
/// the caller (project cwd; `SessionStore::bonsai_home_dir`-style resolution)
/// so this stays pure and testable.
pub(crate) fn load(project_root: &Path, bonsai_home: &Path) -> Config {
    let env_override = std::env::var_os("BONSAI_CONFIG")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    load_with_env_override(project_root, bonsai_home, env_override)
}

/// Load the global layer while keeping an untrusted repository's project
/// `.bonsai/config.toml` inert. An explicit `BONSAI_CONFIG` path remains
/// active: it is supplied through the user's process environment rather than
/// discovered from the repository.
pub(crate) fn load_without_project_config(project_root: &Path, bonsai_home: &Path) -> Config {
    let env_override = std::env::var_os("BONSAI_CONFIG")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    load_with_env_override_and_project_trust(project_root, bonsai_home, env_override, false)
}

/// [`load`], with the `BONSAI_CONFIG` lookup passed in explicitly instead of
/// read from the real process environment — the test seam. `BONSAI_CONFIG` is
/// process-global, so mutating it from a test races every other test's
/// `load()` on other threads; this keeps `load()`'s public entry point simple
/// while letting tests exercise the override deterministically.
fn load_with_env_override(
    project_root: &Path,
    bonsai_home: &Path,
    env_override: Option<PathBuf>,
) -> Config {
    load_with_env_override_and_project_trust(project_root, bonsai_home, env_override, true)
}

fn load_with_env_override_and_project_trust(
    project_root: &Path,
    bonsai_home: &Path,
    env_override: Option<PathBuf>,
    trust_project_config: bool,
) -> Config {
    let mut diagnostics = Vec::new();

    let global_path = bonsai_home.join("config.toml");
    let global_file = read_layer(&global_path, ConfigSource::Global, &mut diagnostics);

    let (project_path, project_source) = match env_override {
        Some(path) => (path, ConfigSource::Env),
        None => (
            project_root.join(".bonsai").join("config.toml"),
            ConfigSource::Project,
        ),
    };
    let project_file = if trust_project_config || matches!(project_source, ConfigSource::Env) {
        read_layer(&project_path, project_source, &mut diagnostics)
    } else {
        ConfigFile::default()
    };

    let (mcp_servers, hooks, mut sandbox, verification, update) =
        merge::merge(&global_file, &project_file, project_source);
    let unreadable = [&global_file, &project_file]
        .into_iter()
        .find_map(|file| file.worktree_problem.clone());
    let worktree = WorktreeConfig::merge(&global_file.worktree, &project_file.worktree, unreadable);
    if let Some(problem) = &worktree.problem
        && !diagnostics.iter().any(|known| known.scope == "worktree")
    {
        diagnostics.push(ConfigDiagnostic {
            source: project_source,
            path: project_path.clone(),
            scope: "worktree".to_owned(),
            message: problem.clone(),
        });
    }
    // A broken policy file must not turn a strict network block or a custom
    // list into the default automatic destinations. Keep manual approval.
    if !trust_project_config
        || diagnostics
            .iter()
            .any(|d| matches!(d.scope.as_str(), "<file>" | "sandbox"))
    {
        sandbox.auto_https_hosts = Some(Vec::new());
    }

    Config {
        mcp_servers,
        hooks,
        sandbox,
        verification,
        worktree,
        update,
        keys: global_file.keys,
        vim_mode: global_file.composer.vim_mode,
        approval_reviewer: global_file
            .permissions
            .reviewer
            .map(|model| model.trim().to_owned())
            .filter(|model| !model.is_empty()),
        question_timeout: global_file.questions.timeout_seconds,
        diagnostics,
        layers: ConfigLayers {
            include_project: trust_project_config,
            project_root: project_root.to_path_buf(),
            bonsai_home: bonsai_home.to_path_buf(),
            global_path,
            project_path,
            project_path_source: project_source,
        },
    }
}

fn read_layer(
    path: &Path,
    source: ConfigSource,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> ConfigFile {
    match std::fs::read_to_string(path) {
        Ok(contents) => {
            let (file, mut file_diagnostics) = parse_config_file(&contents, source, path);
            diagnostics.append(&mut file_diagnostics);
            file
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => ConfigFile::default(),
        Err(err) => {
            diagnostics.push(ConfigDiagnostic {
                source,
                path: path.to_path_buf(),
                scope: "<file>".to_string(),
                message: format!("failed to read: {err}"),
            });
            ConfigFile::default()
        }
    }
}

const KNOWN_TOP_LEVEL_KEYS: &[&str] = &[
    "schema_version",
    // Accepted for backward compatibility; reads are now always optimistic.
    "agent_read_isolation",
    "sandbox",
    "mcp",
    "hooks",
    "verification",
    "worktree",
    "update",
    "keys",
    "composer",
    "permissions",
    "questions",
];
const RESERVED_TOP_LEVEL_KEYS: &[&str] = &["skills", "commands", "providers"];

/// The legacy importer and the layered loader must agree on who owns a file.
pub(crate) fn is_legacy_provider_config(root: &toml::Table) -> bool {
    !root.contains_key("schema_version")
        && root.contains_key("api_key")
        && root.contains_key("model")
}

/// Parse one file's contents into a [`ConfigFile`], walking the raw TOML table
/// so a single malformed entry degrades to a diagnostic instead of failing the
/// whole file. See the module doc for the exact resilience contract.
fn parse_config_file(
    contents: &str,
    source: ConfigSource,
    path: &Path,
) -> (ConfigFile, Vec<ConfigDiagnostic>) {
    let mut diagnostics = Vec::new();

    let root: toml::Table = match toml::from_str(contents) {
        Ok(table) => table,
        Err(err) => {
            diagnostics.push(ConfigDiagnostic {
                source,
                path: path.to_path_buf(),
                scope: "<file>".to_string(),
                message: format!("failed to parse TOML: {err}"),
            });
            return (ConfigFile::default(), diagnostics);
        }
    };

    let schema_version = root
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        .map(|value| value.max(0) as u32)
        .unwrap_or(1);
    if schema_version > CURRENT_SCHEMA_VERSION {
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope: "schema_version".to_string(),
            message: format!(
                "schema_version {schema_version} was written by a newer bonsai (this build understands {CURRENT_SCHEMA_VERSION}); loading best-effort"
            ),
        });
    }

    // Legacy collision: `~/.bonsai/config.toml` was historically
    // api_key/model/base_url (`src/session/provider_store.rs`). A file with
    // those keys and no `schema_version` predates this schema entirely —
    // treat the layer as empty rather than mis-parsing it; session auth
    // import is a separate path and keeps working unchanged.
    if source == ConfigSource::Global && is_legacy_provider_config(&root) {
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope: "<file>".to_string(),
            message: "this looks like a legacy bonsai config (api_key/model, no schema_version); \
                      treating it as empty for the new config schema — provider auth import is unaffected"
                .to_string(),
        });
        return (ConfigFile::default(), diagnostics);
    }

    for key in root.keys() {
        if KNOWN_TOP_LEVEL_KEYS.contains(&key.as_str()) {
            continue;
        }
        let message = if RESERVED_TOP_LEVEL_KEYS.contains(&key.as_str()) {
            format!(
                "`{key}` is reserved for a future bonsai release and is not yet supported; ignoring"
            )
        } else {
            format!("unknown top-level key `{key}`; ignoring (forward compatibility)")
        };
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope: format!("[{key}]"),
            message,
        });
    }

    let mut sandbox: schema::SandboxSection =
        parse_section_lenient(&root, "sandbox", source, path, &mut diagnostics);
    // Parse the optional allowlist independently. A malformed entry must
    // neither erase deny_network nor restore the built-in destinations.
    if let Some(value) = root
        .get("sandbox")
        .and_then(|section| section.get("auto_https_hosts"))
    {
        let hosts = value.as_array().and_then(|array| {
            array
                .iter()
                .map(automatic_https_host)
                .collect::<Option<Vec<_>>>()
        });
        if source != ConfigSource::Global || hosts.is_none() {
            diagnostics.push(ConfigDiagnostic {
                source,
                path: path.to_path_buf(),
                scope: "[sandbox].auto_https_hosts".into(),
                message: if source != ConfigSource::Global {
                    "automatic HTTPS destinations are global only, ignoring this setting".into()
                } else {
                    "expected an array of exact hostnames, automatic HTTPS reads disabled".into()
                },
            });
        }
        if source == ConfigSource::Global {
            sandbox.auto_https_hosts = Some(hosts.unwrap_or_default());
        }
    }
    let mcp_servers = parse_mcp_servers(&root, source, path, &mut diagnostics);
    let hooks = parse_hooks(&root, source, path, &mut diagnostics);
    let verification = parse_section_lenient(&root, "verification", source, path, &mut diagnostics);
    let read = diagnostics.len();
    let worktree = parse_section_lenient(&root, "worktree", source, path, &mut diagnostics);
    let worktree_problem = diagnostics.get(read).map(|problem| problem.message.clone());
    let update = parse_update(&root, source, path, &mut diagnostics);
    let keys = parse_keys(&root, source, path, &mut diagnostics);
    let mut composer = parse_section_lenient(&root, "composer", source, path, &mut diagnostics);
    if source != ConfigSource::Global && root.contains_key("composer") {
        composer = schema::ComposerSection::default();
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope: "[composer]".into(),
            message: "composer settings are global only, ignoring this section".into(),
        });
    }

    let mut permissions =
        parse_section_lenient(&root, "permissions", source, path, &mut diagnostics);
    if source != ConfigSource::Global && root.contains_key("permissions") {
        permissions = schema::PermissionsSection::default();
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope: "[permissions]".into(),
            message: "permission settings are global only, ignoring this section".into(),
        });
    }
    let questions = parse_questions(&root, source, path, &mut diagnostics);

    (
        ConfigFile {
            sandbox,
            mcp: schema::McpSection {
                servers: mcp_servers,
            },
            hooks,
            verification,
            worktree,
            worktree_problem,
            update,
            composer,
            permissions,
            questions,
            keys,
        },
        diagnostics,
    )
}

/// `[questions]`: without a usable limit, questions wait for the user.
fn parse_questions(
    root: &toml::Table,
    source: ConfigSource,
    path: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> schema::QuestionsSection {
    let section: schema::QuestionsSection =
        parse_section_lenient(root, "questions", source, path, diagnostics);
    let problem = if source != ConfigSource::Global && root.contains_key("questions") {
        "question settings are global only, ignoring this section"
    } else if section
        .timeout_seconds
        .is_some_and(|seconds| !(10..=3600).contains(&seconds))
    {
        "timeout_seconds must be between 10 and 3600, ignoring it"
    } else {
        return section;
    };
    diagnostics.push(ConfigDiagnostic {
        source,
        path: path.to_path_buf(),
        scope: "[questions]".into(),
        message: problem.into(),
    });
    schema::QuestionsSection::default()
}

/// `[keys]`: a bad entry keeps its default shortcut.
fn parse_keys(
    root: &toml::Table,
    source: ConfigSource,
    path: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> crate::tui::keymap::bindings::KeyBindings {
    let Some(section) = root.get("keys") else {
        return Default::default();
    };
    let mut report = |scope: String, message: String| {
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope,
            message,
        });
    };
    if source != ConfigSource::Global {
        report(
            "[keys]".into(),
            "shortcuts are global only, ignoring this section".into(),
        );
        return Default::default();
    }
    let Some(table) = section.as_table() else {
        report("[keys]".into(), "expected a table, ignoring it".into());
        return Default::default();
    };
    let (keys, problems) = crate::tui::keymap::bindings::KeyBindings::from_config(table);
    for (name, message) in problems {
        report(format!("keys.{name}"), message);
    }
    keys
}

/// `[update]` with semver validation of `pin` at parse time, so the merge can
/// treat a surviving pin as always parseable.
fn parse_update(
    root: &toml::Table,
    source: ConfigSource,
    path: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> schema::UpdateSection {
    let mut update: schema::UpdateSection =
        parse_section_lenient(root, "update", source, path, diagnostics);
    if let Some(pin) = &update.pin
        && semver::Version::parse(pin).is_err()
    {
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope: "update".to_string(),
            message: format!("`pin` is not a valid semver version: `{pin}`; ignoring"),
        });
        update.pin = None;
    }
    update
}

fn automatic_https_host(value: &toml::Value) -> Option<String> {
    let host = value.as_str()?;
    let valid = host.len() <= 253
        && host.contains('.')
        && host.parse::<std::net::IpAddr>().is_err()
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        });
    valid.then(|| host.to_ascii_lowercase())
}

/// Deserialize `root[key]` into `T`, defaulting (with a diagnostic) on
/// failure rather than aborting the whole file.
fn parse_section_lenient<T: serde::de::DeserializeOwned + Default>(
    root: &toml::Table,
    key: &str,
    source: ConfigSource,
    path: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> T {
    let Some(value) = root.get(key) else {
        return T::default();
    };
    match value.clone().try_into() {
        Ok(section) => section,
        Err(err) => {
            diagnostics.push(ConfigDiagnostic {
                source,
                path: path.to_path_buf(),
                scope: key.to_string(),
                message: err.to_string(),
            });
            T::default()
        }
    }
}

fn parse_mcp_servers(
    root: &toml::Table,
    source: ConfigSource,
    path: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> BTreeMap<String, McpServerConfig> {
    let mut servers = BTreeMap::new();
    let Some(mcp_value) = root.get("mcp") else {
        return servers;
    };
    let Some(mcp_table) = mcp_value.as_table() else {
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope: "mcp".to_string(),
            message: "`[mcp]` must be a table".to_string(),
        });
        return servers;
    };
    let Some(servers_value) = mcp_table.get("servers") else {
        return servers;
    };
    let Some(servers_table) = servers_value.as_table() else {
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope: "mcp.servers".to_string(),
            message: "`[mcp.servers]` must be a table of named servers".to_string(),
        });
        return servers;
    };

    for (name, value) in servers_table {
        let scope = format!("mcp.servers.{name}");
        if let Err(err) = validate::validate_extension_name(name) {
            diagnostics.push(ConfigDiagnostic {
                source,
                path: path.to_path_buf(),
                scope,
                message: err,
            });
            continue;
        }
        match value.clone().try_into::<McpServerConfig>() {
            Ok(config) => match validate::validate_mcp_server(&config) {
                Ok(()) => {
                    servers.insert(name.clone(), config);
                }
                Err(message) => diagnostics.push(ConfigDiagnostic {
                    source,
                    path: path.to_path_buf(),
                    scope,
                    message,
                }),
            },
            Err(err) => diagnostics.push(ConfigDiagnostic {
                source,
                path: path.to_path_buf(),
                scope,
                message: err.to_string(),
            }),
        }
    }
    servers
}

fn parse_hooks(
    root: &toml::Table,
    source: ConfigSource,
    path: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> Vec<HookDef> {
    let mut hooks = Vec::new();
    let Some(hooks_value) = root.get("hooks") else {
        return hooks;
    };
    let Some(hooks_array) = hooks_value.as_array() else {
        diagnostics.push(ConfigDiagnostic {
            source,
            path: path.to_path_buf(),
            scope: "hooks".to_string(),
            message: "`hooks` must be an array of tables (`[[hooks]]`)".to_string(),
        });
        return hooks;
    };

    for (index, value) in hooks_array.iter().enumerate() {
        let name_hint = value
            .get("name")
            .and_then(toml::Value::as_str)
            .unwrap_or("?");
        let scope = format!("hooks[{index}] ({name_hint})");
        match value.clone().try_into::<HookDef>() {
            Ok(hook) => match validate::validate_hook(&hook) {
                Ok(()) => hooks.push(hook),
                Err(message) => diagnostics.push(ConfigDiagnostic {
                    source,
                    path: path.to_path_buf(),
                    scope,
                    message,
                }),
            },
            Err(err) => diagnostics.push(ConfigDiagnostic {
                source,
                path: path.to_path_buf(),
                scope,
                message: err.to_string(),
            }),
        }
    }
    hooks
}

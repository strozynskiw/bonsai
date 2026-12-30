//! Provider data shared by text commands and interactive selection.

use crate::model_catalog::{DiscoveryKind, ModelCatalog, SourceKind};
use crate::provider::ProviderRegistry;
use crate::session::{CredentialSource, SessionStore};

const NO_CREDENTIAL_SOURCE: CredentialSource = CredentialSource::None;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderOrigin {
    BuiltIn,
    /// Defined by a user catalog file (`~/.bonsai/providers/<id>.toml`) —
    /// editable and removable through the manager.
    Custom,
    /// Defined by a trusted workspace under `.bonsai/providers`.
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderEntry {
    pub connection_id: String,
    pub display_name: String,
    pub origin: ProviderOrigin,
    pub enabled: bool,
    pub authorized: bool,
    pub current: bool,
    pub model_count: usize,
    pub discovery: DiscoveryKind,
    pub base_url: String,
    pub credential_label: Option<String>,
    pub auth_hint: Option<String>,
}

impl ProviderEntry {
    pub(crate) fn status_label(&self) -> String {
        let mut parts = Vec::new();
        if !self.enabled {
            parts.push("disabled".to_string());
        } else if self.authorized {
            parts.push("authorized".to_string());
        } else {
            parts.push("not authorized".to_string());
        }
        if self.authorized
            && let Some(credential_label) = self.credential_label.as_deref()
        {
            parts.push(format!("via {credential_label}"));
        }
        if self.enabled {
            parts.push(format!("{} models", self.model_count));
        }
        match self.discovery {
            DiscoveryKind::Auto => parts.push("auto discovery".to_string()),
            DiscoveryKind::LmStudio => parts.push("LM Studio".to_string()),
            DiscoveryKind::Ollama => parts.push("Ollama".to_string()),
            DiscoveryKind::Gemini => parts.push("Gemini API".to_string()),
            DiscoveryKind::Mistral => parts.push("Mistral API".to_string()),
            DiscoveryKind::OpenRouter => parts.push("OpenRouter API".to_string()),
            DiscoveryKind::Tencent => parts.push("TokenHub API".to_string()),
            DiscoveryKind::QwenCloud => parts.push("Qwen Cloud API".to_string()),
            DiscoveryKind::Zai => parts.push("Z.AI OpenAPI".to_string()),
            DiscoveryKind::Static => parts.push("curated models".to_string()),
            DiscoveryKind::Generic => {}
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderOption {
    pub provider_id: String,
    pub provider_label: String,
    pub authorized: bool,
    pub current: bool,
    pub uses_endpoint_auth_form: bool,
}

/// Build the manager rows: connected providers first, the current one leading
/// them, then the other enabled connections in catalog order, then
/// built-ins hidden by a disable patch (the live catalog filters those out,
/// so they are recovered from the built-in catalog).
pub(crate) fn provider_inventory(
    registry: &ProviderRegistry,
    session: &SessionStore,
    catalog: &ModelCatalog,
) -> Vec<ProviderEntry> {
    let current_id = session.current_kind_id().to_string();
    let builtin = ModelCatalog::load_builtin().ok();
    let builtin_ids = builtin
        .as_ref()
        .map(|catalog| {
            catalog
                .connections()
                .into_iter()
                .map(|connection| connection.id.clone())
                .collect::<std::collections::HashSet<_>>()
        })
        .unwrap_or_default();
    let mut rows: Vec<ProviderEntry> = catalog
        .connections()
        .into_iter()
        .map(|connection| {
            let id = connection.id.as_str();
            let provider_session = session.providers.get(id);
            let authorized = registry
                .lookup(id)
                .zip(provider_session)
                .is_some_and(|(factory, provider_session)| factory.is_authorized(provider_session));
            let credential_source = provider_session
                .map(|session| &session.credential_source)
                .unwrap_or(&NO_CREDENTIAL_SOURCE);
            let model_count = catalog
                .available_models_for_connection(&connection.id, Vec::new())
                .len();
            ProviderEntry {
                connection_id: id.to_string(),
                display_name: connection.display_name.to_string(),
                origin: match (
                    builtin_ids.contains(&connection.id),
                    catalog.connection_source(&connection.id),
                ) {
                    (_, SourceKind::Project) => ProviderOrigin::Project,
                    (true, _) | (false, SourceKind::BuiltIn) => ProviderOrigin::BuiltIn,
                    (false, SourceKind::User) => ProviderOrigin::Custom,
                },
                enabled: true,
                authorized,
                current: current_id.eq_ignore_ascii_case(id),
                model_count,
                discovery: connection.discovery,
                base_url: provider_session
                    .map(|session| session.base_url.trim())
                    .filter(|base_url| !base_url.is_empty())
                    .unwrap_or(&connection.default_base_url)
                    .to_string(),
                credential_label: credential_label(credential_source),
                auth_hint: authorization_hint(id, credential_source, authorized),
            }
        })
        .collect();

    if let Some(builtin) = builtin {
        append_disabled_providers(&mut rows, catalog, &builtin);
    }
    rows.sort_by_key(|row| (!row.authorized, !row.current));
    rows
}

fn append_disabled_providers(
    rows: &mut Vec<ProviderEntry>,
    catalog: &ModelCatalog,
    builtin: &ModelCatalog,
) {
    // Disabled built-ins: present in the built-in catalog but filtered from
    // the live one by a user disable patch.

    for connection in builtin.connections() {
        if catalog.connection(&connection.id).is_some() {
            continue;
        }
        rows.push(ProviderEntry {
            connection_id: connection.id.to_string(),
            display_name: connection.display_name.to_string(),
            origin: ProviderOrigin::BuiltIn,
            enabled: false,
            authorized: false,
            current: false,
            model_count: 0,
            discovery: connection.discovery,
            base_url: connection.default_base_url.to_string(),
            credential_label: None,
            auth_hint: None,
        });
    }
}

fn credential_label(source: &CredentialSource) -> Option<String> {
    match source {
        CredentialSource::None => None,
        CredentialSource::Environment(variable) => Some(format!("environment {variable}")),
        CredentialSource::Keyring
        | CredentialSource::File
        | CredentialSource::CodexCache
        | CredentialSource::Session => Some(source.label().to_string()),
    }
}

fn authorization_hint(
    provider_id: &str,
    source: &CredentialSource,
    authorized: bool,
) -> Option<String> {
    match (authorized, source) {
        (true, CredentialSource::CodexCache) => Some(
            "Uses the Codex auth cache; after `codex login` changes, run /authorize codex again."
                .to_string(),
        ),
        (true, _) => None,
        (false, CredentialSource::CodexCache) => Some(
            "Codex login is missing or changed; run `codex login`, then /authorize codex."
                .to_string(),
        ),
        (false, CredentialSource::Environment(variable)) => Some(format!(
            "{variable} is unavailable or rejected; set it and restart, or run /authorize {provider_id}."
        )),
        (false, CredentialSource::File | CredentialSource::Keyring) => Some(format!(
            "The stored credential is unavailable or rejected; run /authorize {provider_id}."
        )),
        (false, CredentialSource::Session) => Some(format!(
            "The session-only credential is unavailable; run /authorize {provider_id}."
        )),
        (false, CredentialSource::None) => Some(format!("Run /authorize {provider_id}.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_text_preserves_inventory_order_origin_and_authorization() {
        let catalog = ModelCatalog::load_builtin().unwrap();
        let registry = ProviderRegistry::from_catalog(&catalog);
        let session = SessionStore::default();
        let rows = provider_inventory(&registry, &session, &catalog);
        let text =
            crate::commands::providers_manage::format_provider_list(&registry, &session, &catalog);
        assert!(!rows.is_empty());
        for (index, row) in rows.iter().enumerate() {
            let line = text.lines().nth(index + 1).unwrap();
            assert!(line.starts_with(&format!(
                "{}. {} ({})",
                index + 1,
                row.display_name,
                row.connection_id
            )));
            assert!(line.contains("built-in"));
            let expected = if row.authorized {
                "· authorized"
            } else {
                "· not authorized"
            };
            assert!(line.contains(expected), "{line}");
        }
    }

    #[test]
    fn connected_providers_lead_the_list_with_the_current_one_first() {
        let catalog = ModelCatalog::load_builtin().unwrap();
        let registry = ProviderRegistry::from_catalog(&catalog);
        let mut session = SessionStore::default();
        for id in ["anthropic", "openrouter"] {
            session.ensure_provider(id);
            session.session_mut(id).api_key = "synthetic-key".into();
        }
        session.set_current_kind_id("openrouter");
        let connected = provider_inventory(&registry, &session, &catalog)
            .iter()
            .map(|row| row.authorized)
            .collect::<Vec<_>>();
        assert!(connected.is_sorted_by(|a, b| a >= b), "{connected:?}");
        let choices = crate::commands::authorize_provider_choices(&registry, &session);
        assert_eq!(choices[0].provider_id, "openrouter");
        assert!(choices.is_sorted_by(|a, b| a.authorized >= b.authorized));
    }

    #[test]
    fn rows_mark_custom_providers_and_disabled_builtins() {
        let home = tempfile::TempDir::new().unwrap();
        crate::model_catalog::write_local_catalog_entry(
            home.path(),
            crate::model_catalog::LocalCatalogEntryInput {
                connection: crate::model_catalog::LocalCatalogConnectionInput {
                    id: "lm-local".parse().unwrap(),
                    display_name: "LM Local".to_string(),
                    transport: crate::model_catalog::TransportProtocol::OpenAiChat,
                    base_url: "http://localhost:1234/v1".to_string(),
                    discovery: DiscoveryKind::LmStudio,
                },
                targets: vec![crate::model_catalog::LocalCatalogTargetInput {
                    remote_model: "qwen3-coder".to_string(),
                    display_name: None,
                    context_window: Some(131_072),
                    output_limit: None,
                    tool_call: true,
                }],
            },
        )
        .unwrap();
        crate::model_catalog::set_builtin_connection_enabled(
            home.path(),
            &"codex".parse().unwrap(),
            false,
        )
        .unwrap();
        let catalog = crate::model_catalog::load_catalog_from_home(home.path()).unwrap();
        let registry = ProviderRegistry::from_catalog(&catalog);
        let session = SessionStore::default();

        let rows = provider_inventory(&registry, &session, &catalog);

        let custom = rows
            .iter()
            .find(|row| row.connection_id == "lm-local")
            .expect("custom row");
        assert_eq!(custom.origin, ProviderOrigin::Custom);
        assert!(custom.enabled);
        assert_eq!(custom.discovery, DiscoveryKind::LmStudio);
        assert_eq!(custom.model_count, 1);

        let disabled = rows
            .iter()
            .find(|row| row.connection_id == "codex")
            .expect("disabled builtin row");
        assert_eq!(disabled.origin, ProviderOrigin::BuiltIn);
        assert!(!disabled.enabled);

        let builtin = rows
            .iter()
            .find(|row| row.connection_id == "opencode")
            .expect("builtin row");
        assert_eq!(builtin.origin, ProviderOrigin::BuiltIn);
        assert!(builtin.enabled);
    }

    #[test]
    fn rows_show_the_persisted_service_origin_instead_of_the_default() {
        let catalog = ModelCatalog::load_builtin().unwrap();
        let registry = ProviderRegistry::from_catalog(&catalog);
        let mut session = SessionStore::default();
        session.ensure_provider("tencent");
        session.session_mut("tencent").base_url = "https://tokenhub.tencentmaas.com/v1".to_string();

        let rows = provider_inventory(&registry, &session, &catalog);
        let tencent = rows
            .iter()
            .find(|row| row.connection_id == "tencent")
            .expect("Tencent provider row");

        assert_eq!(tencent.base_url, "https://tokenhub.tencentmaas.com/v1");
    }

    #[test]
    fn rows_mark_trusted_project_providers_as_project_managed() {
        let home = tempfile::TempDir::new().unwrap();
        let project = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(project.path().join(".bonsai/providers")).unwrap();
        std::fs::write(
            project.path().join(".bonsai/providers/team.toml"),
            r#"[[connections]]
id = "team-endpoint"
display_name = "Team Endpoint"
auth = "optional-api-key"
transport = "openai-chat"
default_base_url = "https://team.example/v1"
"#,
        )
        .unwrap();
        let catalog = crate::model_catalog::load_catalog_from_home_and_project(
            home.path(),
            Some(project.path()),
        )
        .unwrap();
        let registry = ProviderRegistry::from_catalog(&catalog);

        let rows = provider_inventory(&registry, &SessionStore::default(), &catalog);
        let project = rows
            .iter()
            .find(|row| row.connection_id == "team-endpoint")
            .expect("project provider row");

        assert_eq!(project.origin, ProviderOrigin::Project);
    }

    #[test]
    fn user_patch_of_builtin_remains_builtin_managed() {
        let home = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(home.path().join("providers")).unwrap();
        std::fs::write(
            home.path().join("providers/openai-override.toml"),
            r#"[[connections]]
id = "openai"
default_base_url = "https://proxy.example/v1"
"#,
        )
        .unwrap();
        let catalog = crate::model_catalog::load_catalog_from_home(home.path()).unwrap();
        let registry = ProviderRegistry::from_catalog(&catalog);

        let rows = provider_inventory(&registry, &SessionStore::default(), &catalog);
        let openai = rows
            .iter()
            .find(|row| row.connection_id == "openai")
            .expect("OpenAI provider row");

        assert_eq!(openai.origin, ProviderOrigin::BuiltIn);
    }

    #[test]
    fn credential_diagnostics_explain_codex_cache_and_environment_recovery() {
        let codex = authorization_hint("codex", &CredentialSource::CodexCache, false)
            .expect("Codex cache failure should have a hint");
        let environment = authorization_hint(
            "anthropic",
            &CredentialSource::Environment("ANTHROPIC_API_KEY".to_string()),
            false,
        )
        .expect("missing environment credential should have a hint");

        assert!(codex.contains("codex login"));
        assert!(codex.contains("/authorize codex"));
        assert!(environment.contains("ANTHROPIC_API_KEY"));
        assert!(environment.contains("/authorize anthropic"));
        assert_eq!(
            credential_label(&CredentialSource::File).as_deref(),
            Some("protected file")
        );
    }
}

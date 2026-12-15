//! Surface-neutral authorization settings derived from the connection catalog.
//! Schemas contain display metadata and nonsecret defaults only.
use crate::model_catalog::{ModelCatalog, ServiceOrigin};
use crate::session::{CredentialPersistence, CredentialSource, ProviderSession};
use serde::Serialize;

use super::{AuthRequirement, ProviderMetadata};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AuthMethod {
    Ready,
    Key,
    Codex,
    Endpoint,
    EndpointKey,
}

impl From<AuthRequirement> for AuthMethod {
    fn from(requirement: AuthRequirement) -> Self {
        match requirement {
            AuthRequirement::ApiKeyRequired => Self::Key,
            AuthRequirement::CodexCache => Self::Codex,
            AuthRequirement::ApiKeyOptional => Self::Endpoint,
            AuthRequirement::EndpointApiKey => Self::EndpointKey,
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct SettingOption {
    id: String,
    label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SettingKind {
    Password,
    Url,
    Text,
    Number,
    Select,
}

#[derive(Debug, Serialize)]
pub(crate) struct SettingField {
    id: &'static str,
    label: &'static str,
    kind: SettingKind,
    min: Option<u32>,
    max: Option<u32>,
    required: bool,
    value: String,
    options: Vec<SettingOption>,
}

impl SettingField {
    fn new(
        id: &'static str,
        label: &'static str,
        kind: SettingKind,
        required: bool,
        value: &str,
    ) -> Self {
        Self {
            id,
            label,
            kind,
            min: (kind == SettingKind::Number).then_some(1),
            max: (kind == SettingKind::Number).then_some(u32::MAX),
            required,
            value: value.into(),
            options: Vec::new(),
        }
    }
}

/// One authorization form; graphical surfaces render these fields verbatim.
#[derive(Debug, Serialize)]
pub(crate) struct ProviderSettings {
    pub(crate) method: AuthMethod,
    pub(crate) action: &'static str,
    pub(crate) instruction: &'static str,
    pub(crate) fields: Vec<SettingField>,
}

/// The selected credential policy, shared with the terminal form.
pub(crate) fn persistence_for(
    session: &ProviderSession,
    fallback: CredentialPersistence,
) -> CredentialPersistence {
    match session.credential_source {
        CredentialSource::File => CredentialPersistence::File,
        CredentialSource::Keyring => CredentialPersistence::Keyring,
        CredentialSource::Session => CredentialPersistence::Session,
        _ => fallback,
    }
}

/// Named endpoints plus the currently configured endpoint, as in the TUI.
pub(crate) fn service_origins(
    session: &ProviderSession,
    mut origins: Vec<ServiceOrigin>,
) -> Vec<ServiceOrigin> {
    if !origins.is_empty()
        && !session.base_url.trim().is_empty()
        && !origins.iter().any(|origin| {
            origin.base_url.trim_end_matches('/') == session.base_url.trim().trim_end_matches('/')
        })
    {
        let mut id = "configured".to_owned();
        let mut suffix = 1;
        while origins.iter().any(|origin| origin.id.as_ref() == id) {
            suffix += 1;
            id = format!("configured-{suffix}");
        }
        origins.push(ServiceOrigin {
            id: id.into(),
            display_name: "Configured endpoint".into(),
            base_url: session.base_url.clone().into(),
        });
    }
    origins
}

pub(crate) fn origins_for(
    catalog: &ModelCatalog,
    metadata: &ProviderMetadata,
    session: &ProviderSession,
) -> Vec<ServiceOrigin> {
    let origins = metadata
        .id
        .parse()
        .ok()
        .and_then(|id| catalog.connection(&id))
        .map(|connection| connection.origins.clone())
        .unwrap_or_default();
    service_origins(session, origins)
}

// Keep complete usable endpoint paths, but never expose URL credentials or query secrets.
fn display_endpoint(value: &str) -> String {
    reqwest::Url::parse(value)
        .ok()
        .filter(|url| {
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .map_or_else(String::new, |_| value.to_owned())
}

/// Build settings from the same metadata, origins and saved options as the TUI.
pub(crate) fn provider_settings(
    catalog: &ModelCatalog,
    metadata: &ProviderMetadata,
    session: &ProviderSession,
    fallback: CredentialPersistence,
) -> ProviderSettings {
    let method = AuthMethod::from(metadata.auth_requirement);
    let mut fields = Vec::new();
    if metadata.auth_requirement.uses_codex_cache() {
        return ProviderSettings {
            method,
            action: "Import Codex login",
            instruction: "Import the Codex CLI login on the machine running Bonsai. Run codex login there first.",
            fields,
        };
    }
    if metadata.auth_requirement.uses_endpoint_setup() {
        fields.push(SettingField::new(
            "endpoint",
            "Endpoint URL",
            SettingKind::Url,
            true,
            &display_endpoint(&session.base_url),
        ));
    } else {
        let origins = origins_for(catalog, metadata, session);
        if !origins.is_empty() {
            let selected = origins
                .iter()
                .find(|origin| {
                    origin.base_url.trim_end_matches('/') == session.base_url.trim_end_matches('/')
                })
                .or_else(|| origins.first());
            let mut field = SettingField::new(
                "origin",
                "Service endpoint",
                SettingKind::Select,
                true,
                selected.map_or("", |origin| &origin.id),
            );
            field.options = origins
                .iter()
                .map(|origin| SettingOption {
                    id: origin.id.to_string(),
                    label: origin.display_name.to_string(),
                })
                .collect();
            fields.push(field);
        }
    }
    let required = matches!(
        metadata.auth_requirement,
        AuthRequirement::ApiKeyRequired | AuthRequirement::EndpointApiKey
    );
    fields.push(SettingField::new(
        "key",
        if required {
            "API key"
        } else {
            "API key (optional)"
        },
        SettingKind::Password,
        required,
        "",
    ));
    if metadata.auth_requirement.uses_endpoint_setup() {
        fields.push(SettingField::new(
            "model",
            "Model ID (optional)",
            SettingKind::Text,
            false,
            &session.model,
        ));
        fields.push(SettingField::new(
            "context_window",
            "Context window (tokens, optional)",
            SettingKind::Number,
            false,
            &session
                .context_window
                .map(|value| value.to_string())
                .unwrap_or_default(),
        ));
    }
    let mut persistence = SettingField::new(
        "persistence",
        "Credential storage",
        SettingKind::Select,
        true,
        persistence_for(session, fallback).as_str(),
    );
    persistence.options = CredentialPersistence::ALL
        .into_iter()
        .map(|value| SettingOption {
            id: value.as_str().into(),
            label: value.label().into(),
        })
        .collect();
    fields.push(persistence);
    ProviderSettings {
        method,
        action: "Connect",
        instruction: if metadata.auth_requirement.uses_endpoint_setup() {
            "Leave Model ID blank to discover a model from the endpoint. Credentials stay out of browser storage."
        } else {
            "Connect using your saved provider settings. Credentials stay out of browser storage."
        },
        fields,
    }
}

/// Parse a context override with the same validation on every surface.
pub(crate) fn parse_context_window(value: &str) -> Result<Option<u32>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let parsed = value
        .parse::<u32>()
        .map_err(|error| format!("Invalid context window: {error}"))?;
    if parsed == 0 {
        return Err("Context window must be greater than zero.".into());
    }
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_follow_metadata_and_never_serialize_credentials() {
        let catalog = ModelCatalog::load_builtin().unwrap();
        let registry = crate::provider::ProviderRegistry::from_catalog(&catalog);
        for factory in registry.all() {
            let metadata = factory.metadata();
            let session = ProviderSession::new(
                "private-schema-key".into(),
                "https://user:private-url-key@example.com/v1?key=private-query-key".into(),
                metadata.default_model.to_string(),
            );
            let settings =
                provider_settings(&catalog, metadata, &session, CredentialPersistence::File);
            let json = serde_json::to_string(&settings).unwrap();
            for secret in ["private-schema-key", "private-url-key", "private-query-key"] {
                assert!(!json.contains(secret));
            }
            assert_eq!(
                settings.fields.iter().any(|field| field.id == "endpoint"),
                metadata.auth_requirement.uses_endpoint_setup()
            );
            assert_eq!(
                settings
                    .fields
                    .iter()
                    .any(|field| field.id == "context_window"),
                metadata.auth_requirement.uses_endpoint_setup()
            );
            assert_eq!(
                settings
                    .fields
                    .iter()
                    .any(|field| field.id == "persistence"),
                !metadata.auth_requirement.uses_codex_cache()
            );
            if let Some(key) = settings.fields.iter().find(|field| field.id == "key") {
                assert_eq!(
                    key.required,
                    matches!(
                        metadata.auth_requirement,
                        AuthRequirement::ApiKeyRequired | AuthRequirement::EndpointApiKey
                    )
                );
                assert!(key.value.is_empty());
            }
        }
    }
}

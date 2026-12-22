//! Provider filtering, selection and detail views.

use crate::commands::inventory::{ProviderEntry, ProviderOrigin};
#[cfg(test)]
use crate::model_catalog::DiscoveryKind;
use crate::provider::ProviderMetadata;

impl ProviderEntry {
    /// Case-insensitive substring match on the display name and connection id.
    pub(crate) fn matches_filter(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || self.display_name.to_lowercase().contains(&query)
            || self.connection_id.to_lowercase().contains(&query)
    }
}

/// One environment variable that drives a provider, plus whether it is
/// currently present in the process environment. Only the name and presence are
/// captured — never the value, so a secret is never copied into UI state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderEnvVar {
    pub name: String,
    /// What the variable configures: "API key", "model", or "base URL".
    pub role: &'static str,
    pub is_set: bool,
}

/// The fully-resolved detail view of a single provider, opened from the manager
/// with Enter. Owned + render-ready so the widget stays a pure function of this
/// struct. `return_rows`/`return_cursor` carry the manager's list back so Esc
/// restores it losslessly at the same selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderDetail {
    pub display_name: String,
    pub connection_id: String,
    pub origin: ProviderOrigin,
    pub current: bool,
    pub status_label: String,
    pub auth_hint: Option<String>,
    pub base_url: String,
    pub endpoint_path: String,
    pub transport: String,
    pub default_model: String,
    pub env_vars: Vec<ProviderEnvVar>,
    pub models: Vec<String>,
    pub return_rows: Vec<ProviderEntry>,
    pub return_cursor: usize,
    /// The manager's active filter when this detail opened, restored on Esc so
    /// the narrowed list (and `return_cursor` within it) survives the round-trip.
    pub return_filter: String,
}

/// Assemble a [`ProviderDetail`] from a selected row, its provider metadata, and
/// its resolved model list. Env-var presence is read here via `std::env`, but
/// only the boolean is retained — the value is never touched.
pub(crate) fn build_provider_detail(
    row: &ProviderEntry,
    metadata: Option<&ProviderMetadata>,
    models: Vec<String>,
    return_rows: Vec<ProviderEntry>,
    return_cursor: usize,
    return_filter: String,
) -> ProviderDetail {
    let env_vars = metadata
        .map(|metadata| {
            [
                (metadata.env_var_api_key.as_deref(), "API key"),
                (metadata.env_var_model.as_deref(), "model"),
                (metadata.env_var_base_url.as_deref(), "base URL"),
            ]
            .into_iter()
            .filter_map(|(name, role)| {
                name.map(|name| ProviderEnvVar {
                    name: name.to_string(),
                    role,
                    is_set: std::env::var_os(name).is_some(),
                })
            })
            .collect()
        })
        .unwrap_or_default();
    ProviderDetail {
        display_name: row.display_name.clone(),
        connection_id: row.connection_id.clone(),
        origin: row.origin,
        current: row.current,
        status_label: row.status_label(),
        auth_hint: row.auth_hint.clone(),
        base_url: row.base_url.clone(),
        endpoint_path: metadata
            .map(|metadata| metadata.endpoint_path.to_string())
            .unwrap_or_default(),
        transport: metadata
            .map(|metadata| metadata.protocol.to_string())
            .unwrap_or_default(),
        default_model: metadata
            .map(|metadata| metadata.default_model.to_string())
            .unwrap_or_default(),
        env_vars,
        models,
        return_rows,
        return_cursor,
        return_filter,
    }
}

/// The manager rows narrowed to `filter` (matched on display name + id),
/// original order preserved. Shared by the keymap/reducer/render and the
/// runtime resolvers so `cursor` — which indexes the *filtered* view — always
/// maps back to the same underlying row.
pub(crate) fn provider_manager_filtered<'a>(
    rows: &'a [ProviderEntry],
    filter: &str,
) -> Vec<&'a ProviderEntry> {
    rows.iter()
        .filter(|row| row.matches_filter(filter))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(connection_id: &str, display_name: &str) -> ProviderEntry {
        ProviderEntry {
            connection_id: connection_id.to_string(),
            display_name: display_name.to_string(),
            origin: ProviderOrigin::BuiltIn,
            enabled: true,
            authorized: false,
            current: false,
            model_count: 0,
            discovery: DiscoveryKind::Generic,
            base_url: String::new(),
            credential_label: None,
            auth_hint: None,
        }
    }

    #[test]
    fn provider_manager_filtered_matches_name_and_id_case_insensitively() {
        let rows = vec![
            row("opencode", "OpenCode Go"),
            row("qwencloud", "Qwen Cloud API"),
            row("deepseek", "DeepSeek API"),
        ];

        assert_eq!(provider_manager_filtered(&rows, "").len(), 3);
        assert_eq!(provider_manager_filtered(&rows, "QWEN").len(), 1);
        // Id fragment absent from the display name still matches.
        let deep = provider_manager_filtered(&rows, "deepseek");
        assert_eq!(deep.len(), 1);
        assert_eq!(deep[0].display_name, "DeepSeek API");
        assert!(provider_manager_filtered(&rows, "mistral").is_empty());
    }

    #[test]
    fn provider_detail_captures_env_presence_and_models_without_values() {
        use crate::provider::{ProviderCapabilities, ProviderMetadata};

        let metadata = ProviderMetadata::new(
            "acme",
            "Acme",
            "acme-large",
            "https://acme.example/v1",
            crate::provider::Protocol::OpenAiChat,
            ProviderCapabilities::new(&[], &[]),
        )
        .with_env_vars(
            Some("BONSAI_TEST_DEFINITELY_UNSET_ENV_9271"),
            None,
            Some("PATH"),
        )
        .with_seed_models(&["acme-large", "acme-small"])
        .with_endpoint_path("/chat/completions");
        let row = ProviderEntry {
            connection_id: "acme".to_string(),
            display_name: "Acme".to_string(),
            origin: ProviderOrigin::BuiltIn,
            enabled: true,
            authorized: false,
            current: false,
            model_count: 2,
            discovery: DiscoveryKind::Generic,
            base_url: "https://acme.example/v1".to_string(),
            credential_label: None,
            auth_hint: None,
        };
        let models = vec!["acme-large".to_string(), "acme-small".to_string()];

        let detail = build_provider_detail(
            &row,
            Some(&metadata),
            models.clone(),
            vec![row.clone()],
            3,
            "acme".to_string(),
        );

        assert_eq!(detail.return_cursor, 3);
        assert_eq!(detail.return_filter, "acme");
        assert_eq!(detail.models, models);
        assert_eq!(detail.endpoint_path, "/chat/completions");
        assert_eq!(detail.transport, "openai-chat");
        assert_eq!(detail.default_model, "acme-large");

        // Only the two `Some` env vars appear, in api-key/base-url order, and the
        // value is never captured — presence only (`PATH` is set in the test env,
        // the synthetic key is not).
        assert_eq!(detail.env_vars.len(), 2);
        assert_eq!(
            detail.env_vars[0].name,
            "BONSAI_TEST_DEFINITELY_UNSET_ENV_9271"
        );
        assert_eq!(detail.env_vars[0].role, "API key");
        assert!(!detail.env_vars[0].is_set);
        assert_eq!(detail.env_vars[1].name, "PATH");
        assert_eq!(detail.env_vars[1].role, "base URL");
        assert!(detail.env_vars[1].is_set);
    }
}

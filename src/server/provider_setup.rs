//! Shared provider setup validation and the desktop startup handshake.
//! Metadata never contains credentials; secret inputs are never diagnostics.
use crate::{
    model_catalog::ModelCatalog,
    provider::{AuthInput, ProviderRegistry},
    session::{CredentialPersistence, SessionStore},
    storage::Storage,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::provider::settings::{AuthMethod as Method, ProviderSettings, provider_settings};

#[derive(Debug, Serialize)]
pub(super) struct Choice<'a> {
    id: &'a str,
    label: &'a str,
    method: Method,
    setup_method: Method,
    origin: Option<String>,
    settings: ProviderSettings,
}

pub(super) fn choices<'a>(
    registry: &'a ProviderRegistry,
    session: &SessionStore,
    catalog: &ModelCatalog,
    persistence: CredentialPersistence,
) -> Vec<Choice<'a>> {
    registry
        .all()
        .iter()
        .filter_map(|factory| {
            let meta = factory.metadata();
            let id = meta.id.as_ref();
            let provider = session.session_if_present(id)?;
            let settings = provider_settings(catalog, meta, provider, persistence);
            let setup_method = settings.method;
            let method = if factory.is_authorized(provider) {
                Method::Ready
            } else {
                setup_method
            };
            // URLs may contain credentials, paths or query strings.
            let origin = reqwest::Url::parse(&provider.base_url)
                .ok()
                .map(|url| url.origin().ascii_serialization());
            Some(Choice {
                id,
                label: &meta.display_name,
                method,
                setup_method,
                origin,
                settings,
            })
        })
        .collect()
}

// Deliberately neither Debug nor Serialize.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reply {
    id: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    context_window: Option<u32>,
    #[serde(default)]
    persistence: Option<CredentialPersistence>,
}

pub(super) async fn apply(
    registry: &ProviderRegistry,
    catalog: &ModelCatalog,
    session: &mut SessionStore,
    persistence: CredentialPersistence,
    reply: Reply,
) -> Result<(), &'static str> {
    let persistence = reply.persistence.unwrap_or(persistence);
    let mut choice = choices(registry, session, catalog, persistence)
        .into_iter()
        .find(|c| c.id == reply.id)
        .ok_or("Choose a provider from the list.")?;
    if reply.replace {
        choice.method = choice.setup_method;
    }
    let id = choice.id;
    let key = reply.key.trim();
    let base_url = if let Some(origin) = reply.origin.as_deref() {
        let metadata = registry.get(id).ok_or("Choose a provider from the list.")?;
        let provider = session
            .session_if_present(id)
            .ok_or("Choose a provider from the list.")?;
        Some(
            crate::provider::settings::origins_for(catalog, metadata.metadata(), provider)
                .into_iter()
                .find(|candidate| candidate.id.as_ref() == origin)
                .ok_or("Choose a service endpoint from the list.")?
                .base_url
                .to_string(),
        )
    } else {
        None
    };

    if reply.context_window == Some(0) {
        return Err("Context window must be greater than zero.");
    }
    let input = match choice.method {
        Method::Ready => {
            // An alternate connection is specific to this launch.
            crate::headless::select_provider(registry, session, Some(id))
                .map_err(|_| "This provider is no longer available.")?;
            return Ok(());
        }
        Method::Key | Method::EndpointKey if key.is_empty() => return Err("Enter an API key."),
        Method::Key => AuthInput::ApiKey {
            api_key: key.to_owned(),
            persistence,
            base_url,
        },
        Method::Codex => AuthInput::FromCodexCache,
        Method::Endpoint | Method::EndpointKey => {
            if reply.endpoint.trim().is_empty() {
                return Err("Enter the endpoint URL.");
            }
            AuthInput::OpenAiCompatible {
                base_url: reply.endpoint,
                api_key: (!key.is_empty()).then(|| key.to_owned()),
                model: (!reply.model.trim().is_empty()).then_some(reply.model),
                context_window: reply.context_window,
                credential_persistence: persistence,
            }
        }
    };
    // Use the TUI's transactional save and endpoint discovery when no model
    // was supplied. No project context is part of authorization.
    crate::commands::authorize_provider_with_input_as_current(registry, id, input, session, None)
        .await
        .map_err(|_| match choice.method {
            Method::Codex => "Could not import Codex. Sign in with codex login and try again.",
            Method::Endpoint | Method::EndpointKey => {
                "Check the endpoint URL and model ID, then try again."
            }
            _ => "Could not save this provider. Check your Bonsai settings and try again.",
        })?;
    crate::headless::select_provider(registry, session, Some(id))
        .map_err(|_| "This connection needs more information. Choose another provider.")?;
    Ok(())
}

pub(super) async fn connect(
    storage: &Storage,
    catalog: &ModelCatalog,
    registry: &ProviderRegistry,
    session: &mut SessionStore,
) -> Result<()> {
    let mut replies = BufReader::new(tokio::io::stdin()).lines();
    let mut error = None;
    let mut current = session.current_kind_id().to_owned();
    loop {
        let persistence = storage.credential_persistence().await?.unwrap_or_default();
        let prompt = serde_json::json!({
            "current": current,
            "providers": choices(registry, session, catalog, persistence),
            "persistence": persistence,
            "error": error,
        });
        eprintln!("Desktop provider setup {prompt}");
        let line = replies
            .next_line()
            .await?
            .context("Desktop closed during provider setup")?;
        ensure!(line.len() <= 32768, "Provider response too large");
        let reply: Reply = serde_json::from_str(&line)
            .map_err(|_| anyhow::anyhow!("Invalid provider response"))?;
        current.clone_from(&reply.id);
        // Another window may have authorized a provider while this one
        // waited. Never save the pre-prompt snapshot over those settings.
        *session = SessionStore::load_with_storage_and_catalog(storage, Some(catalog)).await?;
        match apply(registry, catalog, session, persistence, reply).await {
            Ok(()) => return Ok(()),
            Err(message) => error = Some(message),
        }
    }
}

/// Operator-owned connection state. Existing agents keep their runtime snapshot.
pub(super) struct Connections {
    pub(super) session: tokio::sync::Mutex<SessionStore>,
    pub(super) registry: std::sync::Arc<ProviderRegistry>,
    pub(super) catalog: std::sync::Arc<ModelCatalog>,
}

impl Connections {
    pub(super) async fn models(&self) -> Vec<super::models::ModelGroup> {
        let session = self.session.lock().await;
        super::models::groups(&self.registry, &self.catalog, &session)
    }

    pub(super) async fn selection(&self) -> crate::storage::SessionRunSelection {
        let session = self.session.lock().await;
        let selected = session.current_session();
        crate::storage::SessionRunSelection {
            provider_id: session.current_kind_id().into(),
            model: selected.model.clone(),
            reasoning: selected.reasoning,
        }
    }
}

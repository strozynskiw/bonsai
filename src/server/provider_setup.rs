//! Desktop-only startup handshake, before opening a listener. The local
//! loading window gets display metadata only. Credentials travel back on
//! stdin, never through an HTTP client, command line or diagnostic.
use crate::{
    model_catalog::ModelCatalog,
    provider::{AuthInput, AuthRequirement, ProviderRegistry},
    session::{CredentialPersistence, SessionStore},
    storage::Storage,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Method {
    Ready,
    Key,
    Codex,
    Endpoint,
    EndpointKey,
}

#[derive(Debug, Serialize)]
struct Choice<'a> {
    id: &'a str,
    label: &'a str,
    method: Method,
    origin: Option<String>,
}

fn choices<'a>(registry: &'a ProviderRegistry, session: &SessionStore) -> Vec<Choice<'a>> {
    registry
        .all()
        .iter()
        .filter_map(|factory| {
            let meta = factory.metadata();
            let id = meta.id.as_ref();
            let provider = session.session_if_present(id)?;
            let method = if factory.is_authorized(provider) {
                Method::Ready
            } else {
                match meta.auth_requirement {
                    AuthRequirement::ApiKeyRequired => Method::Key,
                    AuthRequirement::CodexCache => Method::Codex,
                    AuthRequirement::ApiKeyOptional => Method::Endpoint,
                    AuthRequirement::EndpointApiKey => Method::EndpointKey,
                }
            };
            // URLs may contain credentials, paths or query strings.
            let origin = reqwest::Url::parse(&provider.base_url)
                .ok()
                .map(|url| url.origin().ascii_serialization());
            Some(Choice {
                id,
                label: &meta.display_name,
                method,
                origin,
            })
        })
        .collect()
}

// Deliberately neither Debug nor Serialize.
#[derive(Deserialize)]
struct Reply {
    id: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    model: String,
}

async fn apply(
    registry: &ProviderRegistry,
    session: &mut SessionStore,
    persistence: CredentialPersistence,
    reply: Reply,
) -> Result<(), &'static str> {
    let choice = choices(registry, session)
        .into_iter()
        .find(|c| c.id == reply.id)
        .ok_or("Choose a provider from the list.")?;
    let id = choice.id;
    let key = reply.key.trim();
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
            base_url: None,
        },
        Method::Codex => AuthInput::FromCodexCache,
        Method::Endpoint | Method::EndpointKey => {
            if reply.endpoint.trim().is_empty() || reply.model.trim().is_empty() {
                return Err("Enter the endpoint URL and model ID.");
            }
            AuthInput::OpenAiCompatible {
                base_url: reply.endpoint,
                api_key: (!key.is_empty()).then(|| key.to_owned()),
                model: Some(reply.model),
                context_window: None,
                credential_persistence: persistence,
            }
        }
    };
    // Use the TUI's transactional save. Skip live discovery here so opening
    // a folder never sends a credential or project information to a provider.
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
            "providers": choices(registry, session),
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
        match apply(registry, session, persistence, reply).await {
            Ok(()) => return Ok(()),
            Err(message) => error = Some(message),
        }
    }
}

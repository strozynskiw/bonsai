//! Connection settings that environment variables replace for one process.
//!
//! A shell or a project's `.env` may point a connection at another server.
//! The runtime uses those values, but a later save, such as a mode switch,
//! must keep what the user configured.

use super::{CredentialSource, ProviderSession, SessionStore};

/// A saved value and the environment value used in its place.
#[derive(Debug, Clone)]
struct Replaced {
    saved: String,
    used: String,
}

impl Replaced {
    fn apply(slot: &mut Option<Self>, field: &mut String, value: &str) {
        let saved = match slot.take() {
            Some(earlier) if earlier.used == *field => earlier.saved,
            _ => field.clone(),
        };
        *field = value.to_owned();
        *slot = Some(Self {
            saved,
            used: value.to_owned(),
        });
    }
}

/// What the environment replaced in one connection.
#[derive(Debug, Clone, Default)]
pub(crate) struct EnvironmentValues {
    credential_source: Option<CredentialSource>,
    base_url: Option<Replaced>,
    model: Option<Replaced>,
}

impl EnvironmentValues {
    /// The model to save instead of `current`, if that one came from the
    /// environment. Selecting it again may add the catalog's vendor prefix.
    fn saved_model(&self, current: &str) -> Option<&str> {
        let model = self.model.as_ref()?;
        current
            .strip_suffix(model.used.as_str())
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
            .then_some(model.saved.as_str())
    }
}

impl ProviderSession {
    pub(crate) fn stored_source(&self) -> &CredentialSource {
        self.environment
            .credential_source
            .as_ref()
            .unwrap_or(&self.credential_source)
    }

    pub(crate) fn set_credential_source(&mut self, source: CredentialSource) {
        self.environment.credential_source = None;
        self.credential_source = source;
    }

    /// Set the address the user entered, even if a variable names the same one.
    pub(crate) fn set_base_url(&mut self, base_url: String) {
        self.environment.base_url = None;
        self.base_url = base_url;
    }

    /// Set the model the user entered while configuring this connection.
    pub(crate) fn set_configured_model(&mut self, model: String) {
        self.environment.model = None;
        self.model = model;
    }

    pub(super) fn use_environment_key(&mut self, variable: &str, value: String) {
        if value.trim().is_empty() {
            return;
        }
        let source = CredentialSource::Environment(variable.to_owned());
        if self.credential_source != source {
            let saved = std::mem::replace(&mut self.credential_source, source);
            self.environment.credential_source.get_or_insert(saved);
        }
        self.api_key = value;
    }

    pub(super) fn use_environment_base_url(&mut self, value: &str) {
        let value = value.trim().trim_end_matches('/');
        if !value.is_empty() {
            Replaced::apply(&mut self.environment.base_url, &mut self.base_url, value);
        }
    }

    pub(super) fn use_environment_model(&mut self, value: &str) {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        // The current effort belongs to the saved model. Keep it there before
        // normalization moves on to the temporary one.
        if !self.model.trim().is_empty() {
            self.model_reasoning
                .entry(self.model.clone())
                .or_insert(self.reasoning);
        }
        Replaced::apply(&mut self.environment.model, &mut self.model, value);
    }
}

impl SessionStore {
    /// Put back what the user saved, except where they changed it since.
    pub(super) fn restore_saved_connections(&mut self) {
        for (id, selection) in self.mode_models.values_mut().filter_map(|selection| {
            let (id, _) = selection.split_once(':')?;
            Some((id.to_owned(), selection))
        }) {
            let model = &selection[id.len() + 1..];
            if let Some(saved) = self
                .providers
                .get(id.as_str())
                .and_then(|session| session.environment.saved_model(model))
            {
                *selection = format!("{id}:{saved}");
            }
        }
        let current = self.current_kind_id().to_owned();
        for (id, session) in &mut self.providers {
            let environment = std::mem::take(&mut session.environment);
            if let Some(model) = environment.saved_model(&session.model) {
                session.model = model.to_owned();
                if let Some(reasoning) = session.model_reasoning.get(model) {
                    session.reasoning = *reasoning;
                }
                if id.as_str() == current {
                    self.active_model_id = model.parse().ok();
                }
            }
            if let Some(base_url) = environment.base_url
                && base_url.used == session.base_url
            {
                session.base_url = base_url.saved;
            }
            if let Some(source) = environment.credential_source {
                session.credential_source = source;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "openai-compatible";

    /// A saved keyless server, then a start with other values in the shell.
    fn started_with_variables() -> SessionStore {
        let mut store = SessionStore::default();
        let session = store.ensure_provider(ID);
        session.base_url = "http://localhost:11434/v1".into();
        session.model = "saved-model".into();
        store.set_current_kind_id(ID);
        let session = store.session_mut(ID);
        session.use_environment_key("OPENAI_COMPATIBLE_API_KEY", "temporary".into());
        session.use_environment_base_url("http://127.0.0.1:9/v1/");
        session.use_environment_model("shell-model");
        store
    }

    #[test]
    fn a_save_keeps_the_connection_the_variables_replaced() {
        let store = started_with_variables();
        assert_eq!(store.session(ID).base_url, "http://127.0.0.1:9/v1");
        assert_eq!(store.session(ID).model, "shell-model");

        let saved = store.clone_for_persistence();
        let session = saved.session(ID);
        assert_eq!(session.base_url, "http://localhost:11434/v1");
        assert_eq!(session.model, "saved-model");
        assert_eq!(session.credential_source, CredentialSource::None);
        assert!(session.api_key.is_empty());
    }

    #[test]
    fn applying_the_variables_again_keeps_the_first_saved_values() {
        let mut store = started_with_variables();
        let session = store.session_mut(ID);
        session.use_environment_base_url("http://127.0.0.1:10/v1");
        session.use_environment_model("another-model");
        let saved = store.clone_for_persistence();
        assert_eq!(saved.session(ID).base_url, "http://localhost:11434/v1");
        assert_eq!(saved.session(ID).model, "saved-model");
    }

    #[test]
    fn a_choice_made_since_is_saved() {
        let mut store = started_with_variables();
        store.set_active_model_target(ID, None, None, "picked-model");
        store
            .session_mut(ID)
            .set_base_url("http://127.0.0.1:9/v1".into());
        let saved = store.clone_for_persistence();
        assert_eq!(saved.session(ID).model, "picked-model");
        assert_eq!(
            saved.session(ID).base_url,
            "http://127.0.0.1:9/v1",
            "an address the user entered is theirs, even if a variable has it too"
        );
    }

    #[test]
    fn a_mode_never_remembers_the_temporary_model() {
        let mut store = started_with_variables();
        let previous = store.current_model_selection_input();
        store.set_active_model_target(ID, None, None, "picked-model");
        store.record_mode_model("coding", Some(previous));
        // This process still switches back to the model it was using.
        assert_eq!(
            store.mode_model("planning"),
            Some("openai-compatible:shell-model")
        );
        let saved = store.clone_for_persistence();
        assert_eq!(
            saved.mode_model("planning"),
            Some("openai-compatible:saved-model")
        );
        assert_eq!(
            saved.mode_model("coding"),
            Some("openai-compatible:picked-model")
        );
    }

    #[test]
    fn a_catalog_prefix_does_not_make_the_temporary_model_a_choice() {
        let mut store = started_with_variables();
        store.set_active_model_target(
            ID,
            None,
            Some("local/shell-model".parse().unwrap()),
            "shell-model",
        );
        let saved = store.clone_for_persistence();
        assert_eq!(saved.session(ID).model, "saved-model");
        assert_eq!(saved.active_model_id(), None);
    }

    /// Regression for a mode switch that replaced a connection it did not use.
    #[tokio::test]
    async fn switching_modes_leaves_an_unrelated_saved_connection_alone() {
        let root = tempfile::tempdir().unwrap();
        let storage = crate::storage::Storage::open_at(root.path().join("bonsai.db"))
            .await
            .unwrap();
        let session_id = storage
            .start_session(root.path(), "anthropic", "coding-model", Default::default())
            .await
            .unwrap();
        let mut store = SessionStore::default();
        let saved = store.ensure_provider(ID);
        saved.base_url = "http://localhost:11434/v1".into();
        saved.model = "saved-model".into();
        for id in ["anthropic", "opencode"] {
            store.ensure_provider(id);
        }
        store.set_active_model_target("anthropic", None, None, "coding-model");
        storage
            .save_session_store_with_auth_policy(&store, crate::session::SaveAuthPolicy::AllowClear)
            .await
            .unwrap();

        let mut running = SessionStore::load_with_storage(&storage).await.unwrap();
        let session = running.session_mut(ID);
        session.use_environment_key("OPENAI_COMPATIBLE_API_KEY", "temporary".into());
        session.use_environment_base_url("http://127.0.0.1:9/v1");
        session.use_environment_model("shell-model");
        // What Shift+Tab does: select the other mode's model and save.
        running.set_active_model_target("opencode", None, None, "planning-model");
        running.save_selection(Some(session_id)).await.unwrap();

        let raw = storage.load_session_store_raw().await.unwrap().unwrap();
        assert_eq!(raw.current_kind_id(), "opencode");
        assert_eq!(raw.session("opencode").model, "planning-model");
        let kept = raw.session(ID);
        assert_eq!(kept.base_url, "http://localhost:11434/v1");
        assert_eq!(kept.model, "saved-model");
        assert_eq!(kept.credential_source, CredentialSource::None);

        // A chat on the temporary model still records what it runs.
        running.set_active_model_target(ID, None, None, "shell-model");
        running.save_selection(Some(session_id)).await.unwrap();
        let chat = storage.session_summary(session_id).await.unwrap().unwrap();
        assert_eq!(chat.model, "shell-model");
        let raw = storage.load_session_store_raw().await.unwrap().unwrap();
        assert_eq!(raw.session(ID).model, "saved-model");
    }
}

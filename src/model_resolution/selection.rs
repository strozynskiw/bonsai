//! Resolve model names separately from binding a target to the caller’s working copy.
use crate::model_catalog::{
    ConnectionId, ModelCatalog, ModelId, available_model_ids_for_provider,
    connection_id_for_provider_id,
};
use crate::model_role::ModelShortcutSelection;
use crate::provider::{ProviderMetadata, ProviderRegistry, ReasoningSelection};
use crate::session::SessionStore;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedModelSelection {
    pub provider_id: String,
    pub connection_id: Option<ConnectionId>,
    pub model_id: Option<ModelId>,
    pub model: String,
}

impl From<&ModelShortcutSelection> for ResolvedModelSelection {
    fn from(selection: &ModelShortcutSelection) -> Self {
        Self {
            provider_id: selection.provider_id.as_str().to_string(),
            connection_id: selection.connection_id.clone(),
            model_id: selection.model_id.clone(),
            model: selection.model.clone(),
        }
    }
}

fn resolved_selection_for_provider_model(
    catalog: Option<&ModelCatalog>,
    provider_id: &str,
    model: String,
) -> ResolvedModelSelection {
    let resolved =
        crate::model_resolution::resolved_model_for_provider_model(catalog, provider_id, &model);
    ResolvedModelSelection {
        provider_id: provider_id.to_string(),
        connection_id: resolved
            .as_ref()
            .map(|model| model.connection_id.clone())
            .or_else(|| connection_id_for_provider_id(provider_id)),
        model_id: resolved.as_ref().map(|model| model.model_id.clone()),
        model,
    }
}

/// Interactive selectors allow connection-qualified names, canonical IDs,
/// then a one-based ordinal, exact name or display alias on the current provider.
/// The same grammar is supported by subagent overrides.
pub(crate) fn resolve_model_selection(
    registry: &ProviderRegistry,
    session: &SessionStore,
    catalog: Option<&ModelCatalog>,
    input: &str,
) -> Option<ResolvedModelSelection> {
    if let Some(selection) = resolve_connection_model(registry, catalog, input) {
        return Some(selection);
    }
    if let Some(selection) = resolve_listed_connection_model(registry, session, catalog, input) {
        return Some(selection);
    }
    if let Some(selection) = resolve_canonical_model(registry, session, catalog, input) {
        return Some(selection);
    }

    let provider_id = session.current_kind_id();
    let factory = registry.lookup(provider_id)?;
    let provider_session = session.session(provider_id);
    let models = available_model_ids_for_provider(
        catalog,
        provider_id,
        factory.metadata(),
        &provider_session.model,
    );
    if let Ok(index) = input.parse::<usize>()
        && index >= 1
        && index <= models.len()
    {
        return Some(resolved_selection_for_provider_model(
            catalog,
            provider_id,
            models[index - 1].clone(),
        ));
    }
    if models.iter().any(|model| model == input) {
        return Some(resolved_selection_for_provider_model(
            catalog,
            provider_id,
            input.to_string(),
        ));
    }

    resolve_display_model(catalog, provider_id, input)
}

fn resolve_display_model(
    catalog: Option<&ModelCatalog>,
    provider_id: &str,
    input: &str,
) -> Option<ResolvedModelSelection> {
    let connection_id = connection_id_for_provider_id(provider_id)?;
    let resolved = catalog?.resolve_connection_display_name(&connection_id, input)?;
    Some(ResolvedModelSelection {
        provider_id: provider_id.to_string(),
        connection_id: Some(resolved.connection_id),
        model_id: Some(resolved.model_id),
        model: input.to_string(),
    })
}

fn resolve_connection_model(
    registry: &ProviderRegistry,
    catalog: Option<&ModelCatalog>,
    input: &str,
) -> Option<ResolvedModelSelection> {
    let catalog = catalog?;
    let (connection, model) = input.split_once(':')?;
    let connection_id = connection.parse::<ConnectionId>().ok()?;
    let resolved = catalog.resolve_connection_model(&connection_id, model)?;
    let provider_id = connection_id.as_str();
    registry.lookup(provider_id)?;
    Some(ResolvedModelSelection {
        provider_id: provider_id.to_string(),
        connection_id: Some(connection_id),
        model_id: Some(resolved.model_id),
        model: model.to_string(),
    })
}

/// `connection:model` for a model the catalog does not know but the
/// connection itself lists — a compatible endpoint's discovered models, or the
/// session's configured model. This is the form `current_model_selection_input`
/// records per working mode, so without it a mode switch back to such a model
/// silently fails to resolve and the other mode's model sticks.
fn resolve_listed_connection_model(
    registry: &ProviderRegistry,
    session: &SessionStore,
    catalog: Option<&ModelCatalog>,
    input: &str,
) -> Option<ResolvedModelSelection> {
    let (connection, model) = input.split_once(':')?;
    let factory = registry.lookup(connection)?;
    let provider_id = factory.metadata().id.to_string();
    let configured = session
        .session_if_present(&provider_id)
        .map(|provider_session| provider_session.model.as_str())
        .unwrap_or_default();
    // The recorded form is usually the canonical id, `<connection>/<model>`,
    // while the connection lists the bare model name.
    let bare = model
        .strip_prefix(provider_id.as_str())
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(model);
    let models =
        available_model_ids_for_provider(catalog, &provider_id, factory.metadata(), configured);
    let listed = models
        .into_iter()
        .find(|listed| listed == model || listed == bare)?;
    Some(resolved_selection_for_provider_model(
        catalog,
        &provider_id,
        listed,
    ))
}

fn resolve_canonical_model(
    registry: &ProviderRegistry,
    session: &SessionStore,
    catalog: Option<&ModelCatalog>,
    input: &str,
) -> Option<ResolvedModelSelection> {
    let catalog = catalog?;
    let model_id = input.parse::<ModelId>().ok()?;
    let current_provider = session.current_kind_id();
    if provider_can_run_model(registry, catalog, current_provider, &model_id) {
        let connection_id = connection_id_for_provider_id(current_provider)?;
        return Some(ResolvedModelSelection {
            provider_id: current_provider.to_string(),
            connection_id: Some(connection_id),
            model_id: Some(model_id.clone()),
            model: model_id.to_string(),
        });
    }

    registry
        .all()
        .iter()
        .map(|factory| factory.metadata().id.as_ref())
        .find_map(|provider_id| {
            if !provider_can_run_model(registry, catalog, provider_id, &model_id) {
                return None;
            }
            let connection_id = connection_id_for_provider_id(provider_id)?;
            Some(ResolvedModelSelection {
                provider_id: provider_id.to_string(),
                connection_id: Some(connection_id),
                model_id: Some(model_id.clone()),
                model: model_id.to_string(),
            })
        })
}

fn provider_can_run_model(
    registry: &ProviderRegistry,
    catalog: &ModelCatalog,
    provider_id: &str,
    model_id: &ModelId,
) -> bool {
    let Some(factory) = registry.lookup(provider_id) else {
        return false;
    };
    let Some(connection_id) = connection_id_for_provider_id(&factory.metadata().id) else {
        return false;
    };
    catalog.resolve(&connection_id, model_id).is_ok()
}

impl ResolvedModelSelection {
    /// Compare a resolved target with the working session before constructing
    /// another provider. Persisted targets prefer a catalog ID over a wire name.
    pub(crate) fn matches_active(
        &self,
        store: &SessionStore,
        registry: &ProviderRegistry,
        catalog: Option<&ModelCatalog>,
        requested: ReasoningSelection,
    ) -> bool {
        let active = store.current_session();
        let model = self
            .model_id
            .as_ref()
            .map_or(self.model.as_str(), ModelId::as_str);
        store.current_kind_id() == self.provider_id
            && active.model == model
            && registry.lookup(&self.provider_id).is_some_and(|factory| {
                active.reasoning
                    == super::normalize_reasoning_for_provider_model(
                        catalog,
                        &self.provider_id,
                        model,
                        factory.metadata(),
                        requested,
                    )
            })
    }

    /// Apply this exact target and normalize effort against its canonical name.
    pub(crate) fn bind(
        &self,
        store: &mut SessionStore,
        catalog: Option<&ModelCatalog>,
        metadata: &ProviderMetadata,
        requested: ReasoningSelection,
    ) -> ReasoningSelection {
        self.install_target(store);
        let model = store.current_session().model.clone();
        let normalized = super::normalize_reasoning_for_provider_model(
            catalog,
            &self.provider_id,
            &model,
            metadata,
            requested,
        );
        store
            .session_mut(&self.provider_id)
            .store_model_reasoning(&model, normalized);
        normalized
    }

    fn install_target(&self, store: &mut SessionStore) {
        store.set_active_model_target(
            &self.provider_id,
            self.connection_id.clone(),
            self.model_id.clone(),
            &self.model,
        );
    }

    /// The canonical preference wins over an alias and the provider default.
    pub(crate) fn remembered_reasoning(
        &self,
        registry: &ProviderRegistry,
        store: &SessionStore,
    ) -> Option<ReasoningSelection> {
        let metadata = registry.lookup(&self.provider_id)?.metadata();
        let session = store.session(&self.provider_id);
        Some(if let Some(id) = &self.model_id {
            session
                .model_reasoning
                .get(&id.to_string())
                .or_else(|| session.model_reasoning.get(&self.model))
                .copied()
                .unwrap_or(session.reasoning)
        } else {
            session.reasoning_for_model(metadata, &self.model)
        })
    }
}

/// A saved session owns its model, even when the global working modes have
/// different defaults. Literal names never fall through to a picker ordinal.
pub(crate) fn restore_model(
    store: &mut SessionStore,
    catalog: &ModelCatalog,
    metadata: &ProviderMetadata,
    model: &str,
    reasoning: ReasoningSelection,
) -> ProviderSelection {
    let provider = metadata.id.as_ref();
    store.ensure_provider(provider);
    store.set_current_kind_id(provider);
    resolved_selection_for_provider_model(Some(catalog), provider, model.to_owned()).bind(
        store,
        Some(catalog),
        metadata,
        reasoning,
    );
    ProviderSelection::current(store)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderSelection {
    pub provider: String,
    pub model: String,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProviderSelectionError {
    #[error("Unknown provider '{0}'")]
    Unknown(String),
    #[error("Default provider '{0}' is not registered")]
    NoDefault(&'static str),
}

/// Start on the one connected provider while the built-in default has no login.
/// Someone who only exported a key for another provider never chose that
/// default. With several connected the choice stays theirs.
pub(crate) fn leave_unconnected_default(registry: &ProviderRegistry, store: &mut SessionStore) {
    use crate::session::DEFAULT_PROVIDER_ID;
    if store.current_kind_id() != DEFAULT_PROVIDER_ID
        || store.current_session().unavailable_keyring_credential()
    {
        return;
    }
    let mut connected = registry
        .all()
        .iter()
        .filter(|factory| {
            store
                .session_if_present(factory.metadata().id.as_ref())
                .is_some_and(|session| factory.is_authorized(session))
        })
        .map(|factory| factory.metadata().id.to_string());
    if let (Some(only), None) = (connected.next(), connected.next())
        && only != DEFAULT_PROVIDER_ID
    {
        store.ensure_provider(&only);
        store.set_current_kind_id(only);
    }
}

impl ProviderSelection {
    fn current(store: &SessionStore) -> Self {
        Self {
            provider: store.current_kind_id().to_owned(),
            model: store.current_session().model.clone(),
        }
    }

    /// Select a registered provider. The caller owns authorization and how
    /// command-line, environment and persisted settings are prioritized.
    pub(crate) fn select<'a>(
        registry: &'a ProviderRegistry,
        store: &mut SessionStore,
        requested: Option<&str>,
    ) -> Result<(Self, &'a dyn crate::provider::ProviderFactory), ProviderSelectionError> {
        use crate::session::DEFAULT_PROVIDER_ID;
        let requested = requested.map(str::trim).filter(|id| !id.is_empty());
        if requested.is_none() {
            leave_unconnected_default(registry, store);
        }
        let factory = match requested {
            Some(id) => registry
                .lookup(id)
                .ok_or_else(|| ProviderSelectionError::Unknown(id.into()))?,
            None => registry
                .lookup(store.current_kind_id())
                .or_else(|| registry.lookup(DEFAULT_PROVIDER_ID))
                .ok_or(ProviderSelectionError::NoDefault(DEFAULT_PROVIDER_ID))?,
        };
        let provider = factory.metadata().id.as_ref();
        store.ensure_provider(provider);
        store.set_current_kind_id(provider);
        Ok((Self::current(store), factory))
    }

    /// An explicit CLI or eval model is a literal on the chosen connection.
    pub(crate) fn override_model(
        &mut self,
        store: &mut SessionStore,
        catalog: &ModelCatalog,
        model: &str,
    ) {
        resolved_selection_for_provider_model(Some(catalog), &self.provider, model.to_owned())
            .install_target(store);
        self.model = store.current_session().model.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_resolution::run_target_for_current_model_with_catalog;

    #[test]
    fn the_only_connected_provider_replaces_an_unconnected_default() {
        use crate::session::DEFAULT_PROVIDER_ID;
        let registry = ProviderRegistry::from_catalog(&ModelCatalog::load_builtin().unwrap());
        let start = |keys: &[&str], current: &str| {
            let mut store = SessionStore::default();
            for id in keys.iter().chain([&current]) {
                store.ensure_provider(id);
            }
            for id in keys {
                store.session_mut(id).api_key = "test".into();
            }
            store.set_current_kind_id(current);
            let (selection, _) = ProviderSelection::select(&registry, &mut store, None).unwrap();
            selection.provider
        };
        assert_eq!(start(&["anthropic"], DEFAULT_PROVIDER_ID), "anthropic");
        for (keys, current) in [
            (&[][..], DEFAULT_PROVIDER_ID),
            (&["anthropic", "deepseek"], DEFAULT_PROVIDER_ID),
            (&["anthropic", DEFAULT_PROVIDER_ID], DEFAULT_PROVIDER_ID),
            (&["anthropic"], "deepseek"),
        ] {
            assert_eq!(start(keys, current), current, "{keys:?}");
        }
    }

    #[test]
    fn restored_reasoning_is_canonical_and_isolated_between_sessions() {
        let catalog = ModelCatalog::load_builtin().unwrap();
        let registry = ProviderRegistry::from_catalog(&catalog);
        let metadata = registry.lookup("codex").unwrap().metadata();
        let mut defaults = SessionStore::default();
        defaults.ensure_provider("codex");
        defaults.set_current_kind_id("codex");
        defaults
            .session_mut("codex")
            .store_model_reasoning("openai/gpt-5.5", ReasoningSelection::Low);
        defaults.record_mode_model("coding", None);
        for (alias, effort) in [
            ("gpt-5.5", ReasoningSelection::High),
            ("openai/gpt-5.5", ReasoningSelection::Low),
        ] {
            let mut session = defaults.clone();
            let selection = restore_model(&mut session, &catalog, metadata, alias, effort);
            assert_eq!(selection.model, "openai/gpt-5.5");
            assert!(session.mode_model("coding").is_none());
            let target =
                run_target_for_current_model_with_catalog(&registry, &session, Some(&catalog));
            assert_eq!(target.reasoning, effort);
            assert_eq!(
                session.current_session().model_reasoning[&selection.model],
                effort
            );
        }
        assert_eq!(
            defaults.current_session().model_reasoning["openai/gpt-5.5"],
            ReasoningSelection::Low
        );
        assert!(defaults.mode_model("coding").is_some());
        let mut session = defaults.clone();
        let selected = restore_model(
            &mut session,
            &catalog,
            metadata,
            "local-unlisted",
            ReasoningSelection::BudgetTokens(1),
        );
        assert_eq!(selected.model, "local-unlisted");
        assert_ne!(
            session.current_session().reasoning,
            ReasoningSelection::BudgetTokens(1)
        );
    }

    #[test]
    fn ordinal_selectors_and_literal_overrides_have_distinct_grammars() {
        let catalog = ModelCatalog::load_builtin().unwrap();
        let registry = ProviderRegistry::from_catalog(&catalog);
        let mut store = SessionStore::default();
        let (mut current, factory) =
            ProviderSelection::select(&registry, &mut store, Some("codex")).unwrap();
        let models = available_model_ids_for_provider(
            Some(&catalog),
            "codex",
            factory.metadata(),
            &current.model,
        );
        for (ordinal, model) in [("1", &models[0]), ("2", &models[1])] {
            let indexed =
                resolve_model_selection(&registry, &store, Some(&catalog), ordinal).unwrap();
            assert_eq!(&indexed.model, model);
            let named = resolve_model_selection(&registry, &store, Some(&catalog), model).unwrap();
            let qualified = resolve_model_selection(
                &registry,
                &store,
                Some(&catalog),
                &format!("codex:{model}"),
            )
            .unwrap();
            assert_eq!(named.provider_id, indexed.provider_id);
            assert_eq!(named.model_id, qualified.model_id);
        }
        current.override_model(&mut store, &catalog, "2");
        assert_eq!(current.model, "2");
        assert!(
            resolve_model_selection(&registry, &store, Some(&catalog), "no-such-model").is_none()
        );
    }
}

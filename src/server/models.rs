//! The models a server surface may offer: every model of every authorized
//! connection, as the TUI shows and saves them. Shared by `bonsai serve` and
//! `bonsai acp` so neither can offer what the other would refuse.

use crate::server::controller::SessionRuntime;

/// One authorized connection and the models it offers.
#[derive(Debug, Clone)]
pub(crate) struct ModelGroup {
    pub(crate) provider_id: String,
    pub(crate) label: String,
    pub(crate) models: Vec<String>,
    pub(crate) reasoning: crate::provider::ReasoningSelection,
}

impl ModelGroup {
    /// The group offering `model` under `provider_id`, if any.
    pub(crate) fn find<'a>(groups: &'a [Self], provider_id: &str, model: &str) -> Option<&'a Self> {
        groups
            .iter()
            .find(|g| g.provider_id == provider_id && g.models.iter().any(|m| m == model))
    }
}

/// Every authorized connection's models, in registry order.
pub(crate) fn model_groups(runtime: &SessionRuntime) -> Vec<ModelGroup> {
    let mut seen = std::collections::HashSet::new();
    runtime
        .registry
        .all()
        .iter()
        // A connection id registered twice (built-in + override) is one choice.
        .filter(|factory| seen.insert(factory.metadata().id.to_string()))
        .filter_map(|factory| {
            let metadata = factory.metadata();
            let provider_id = metadata.id.as_ref();
            let provider = runtime.session.providers.get(provider_id)?;
            if !factory.is_authorized(provider) {
                return None;
            }
            // Canonical catalog ids, as the TUI shows and saves them (sessions
            // store `deepseek/deepseek-flash`, not the wire name).
            let mut seen_models = std::collections::HashSet::new();
            let models: Vec<String> = crate::model_catalog::available_model_ids_for_provider(
                Some(&runtime.catalog),
                provider_id,
                metadata,
                &provider.model,
            )
            .into_iter()
            .map(|model| {
                crate::model_resolution::resolved_model_for_provider_model(
                    Some(&runtime.catalog),
                    provider_id,
                    &model,
                )
                .map_or(model, |resolved| resolved.model_id.to_string())
            })
            .filter(|model| seen_models.insert(model.clone()))
            .collect();
            (!models.is_empty()).then(|| ModelGroup {
                provider_id: provider_id.to_string(),
                label: metadata.display_name.to_string(),
                models,
                reasoning: provider.reasoning,
            })
        })
        .collect()
}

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

/// Resolve a saved selector only to a model this authorized connection offers.
/// Unoffered and unknown selections remain absent, rather than borrowing a
/// similarly named model from another connection.
pub(crate) fn selection_model<'a>(
    groups: &'a [ModelGroup],
    catalog: &crate::model_catalog::ModelCatalog,
    provider_id: &str,
    saved: &str,
) -> Option<&'a str> {
    let group = groups
        .iter()
        .find(|group| group.provider_id == provider_id)?;
    if let Some(model) = group.models.iter().find(|model| model.as_str() == saved) {
        return Some(model);
    }
    let resolved = crate::model_resolution::resolved_model_for_provider_model(
        Some(catalog),
        provider_id,
        saved,
    )?;
    group
        .models
        .iter()
        .find(|model| model.as_str() == resolved.model_id.as_str())
        .map(String::as_str)
}

/// The reasoning efforts a client may pick for a model, weakest first; empty
/// when the model has no such choice or the catalog does not know it.
pub(crate) fn efforts(
    catalog: &crate::model_catalog::ModelCatalog,
    provider_id: &str,
    model: &str,
) -> Vec<crate::provider::ReasoningSelection> {
    let live =
        crate::model_resolution::live_model_for_provider_model(Some(catalog), provider_id, model)
            .map(|live| live.supported_reasoning)
            .unwrap_or_default();
    let mut levels = if live.is_empty() {
        crate::model_resolution::resolved_model_for_provider_model(
            Some(catalog),
            provider_id,
            model,
        )
        .map(|resolved| resolved.reasoning_selections())
        .unwrap_or_default()
    } else {
        live
    };
    levels.retain(|level| level.explicit_effort_rank().is_some());
    levels.sort_by_key(|level| level.explicit_effort_rank());
    levels.dedup();
    levels
}

/// Every authorized connection's models, in registry order.
pub(crate) fn model_groups(runtime: &SessionRuntime) -> Vec<ModelGroup> {
    groups(&runtime.registry, &runtime.catalog, &runtime.session)
}

pub(super) fn groups(
    registry: &crate::provider::ProviderRegistry,
    catalog: &crate::model_catalog::ModelCatalog,
    session: &crate::session::SessionStore,
) -> Vec<ModelGroup> {
    let mut seen = std::collections::HashSet::new();
    registry
        .all()
        .iter()
        // A connection id registered twice (built-in + override) is one choice.
        .filter(|factory| seen.insert(factory.metadata().id.to_string()))
        .filter_map(|factory| {
            let metadata = factory.metadata();
            let provider_id = metadata.id.as_ref();
            let provider = session.providers.get(provider_id)?;
            if !factory.is_authorized(provider) {
                return None;
            }
            // Canonical catalog ids, as the TUI shows and saves them (sessions
            // store `deepseek/deepseek-flash`, not the wire name).
            let mut seen_models = std::collections::HashSet::new();
            let models: Vec<String> = crate::model_catalog::available_model_ids_for_provider(
                Some(catalog),
                provider_id,
                metadata,
                &provider.model,
            )
            .into_iter()
            .map(|model| {
                crate::model_resolution::resolved_model_for_provider_model(
                    Some(catalog),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (crate::model_catalog::ModelCatalog, Vec<ModelGroup>) {
        let root = tempfile::tempdir().unwrap();
        let providers = root.path().join("providers");
        let models = root.path().join("models");
        std::fs::create_dir(&providers).unwrap();
        std::fs::create_dir(&models).unwrap();
        std::fs::write(
            providers.join("fixture.toml"),
            r#"
            [[connections]]
            id = "alias-fixture"
            display_name = "Alias Fixture"
            auth = "optional-api-key"
            transport = "openai-chat"
            default_base_url = "http://127.0.0.1:9/v1"
        "#,
        )
        .unwrap();
        std::fs::write(
            models.join("fixture.toml"),
            r#"
            [[targets]]
            connection = "alias-fixture"
            model = "Friendly"
            remote_model = "vendor/wire:2026"
            aliases = ["old-selector", "legacy/model"]
            features = ["attachment"]

            [[targets]]
            connection = "alias-fixture"
            model = "Retired"
            remote_model = "old-wire"
        "#,
        )
        .unwrap();
        let catalog = crate::model_catalog::ModelCatalog::from_spec(
            crate::model_catalog::load_catalog_with_user_dirs(&providers, &models).unwrap(),
        );
        let groups = vec![ModelGroup {
            provider_id: "alias-fixture".into(),
            label: "Alias Fixture".into(),
            models: vec!["alias-fixture/Friendly".into()],
            reasoning: Default::default(),
        }];
        (catalog, groups)
    }

    #[test]
    fn saved_aliases_select_the_offered_target_without_losing_metadata() {
        let (catalog, groups) = fixture();
        for saved in [
            "alias-fixture/Friendly",
            "Friendly",
            "vendor/wire:2026",
            "old-selector",
            "legacy/model",
        ] {
            let selected = selection_model(&groups, &catalog, "alias-fixture", saved).unwrap();
            assert_eq!(selected, "alias-fixture/Friendly");
            let original = crate::model_resolution::resolved_model_for_provider_model(
                Some(&catalog),
                "alias-fixture",
                saved,
            )
            .unwrap();
            let choice = crate::model_resolution::resolved_model_for_provider_model(
                Some(&catalog),
                "alias-fixture",
                selected,
            )
            .unwrap();
            assert_eq!(original, choice);
            assert!(
                choice
                    .features
                    .contains(&crate::model_catalog::ModelFeature::Attachment)
            );
        }
    }

    #[test]
    fn alias_resolution_cannot_offer_retired_unknown_or_other_connections() {
        let (catalog, groups) = fixture();
        for saved in [
            "old-wire",
            "alias-fixture/Retired",
            "unknown",
            "other/Friendly",
        ] {
            assert_eq!(
                selection_model(&groups, &catalog, "alias-fixture", saved),
                None
            );
        }
        assert_eq!(
            selection_model(&groups, &catalog, "other", "Friendly"),
            None
        );
    }
}

//! Shared command and catalog completion projections.
use super::*;
use crate::tui::event::CommandEvent;

#[derive(Debug)]
pub(super) struct AppliedAction {
    pub(super) provider: ProviderRunSelection,
    pub(super) context_report: crate::agent::ContextReport,
    pub(super) messages: Vec<CommandOutputEvent>,
    pub(super) open_modal: Option<ModalKind>,
}

impl AppliedAction {
    fn outcome(self, generation: u64) -> CommandOutcomeEvent {
        CommandOutcomeEvent::Applied {
            generation: Some(generation),
            clear_transcript: false,
            messages: self.messages,
            provider: Some(Box::new(self.provider)),
            context_report: Some(Box::new(self.context_report)),
            quit: false,
            open_modal: self.open_modal,
        }
    }

    pub(super) fn event(self, generation: u64) -> RuntimeEvent {
        RuntimeEvent::Command(CommandEvent::Finished(Box::new(self.outcome(generation))))
    }
}

#[derive(Debug)]
pub(super) struct CatalogResources {
    pub(super) model_catalog: Arc<ModelCatalog>,
    pub(super) registry: Arc<ProviderRegistry>,
}

impl CatalogResources {
    pub(super) fn load(
        home_dir: &Path,
        trusted_project_root: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let model_catalog = Arc::new(crate::model_catalog::load_catalog_from_home_and_project(
            home_dir,
            trusted_project_root,
        )?);
        let registry = Arc::new(ProviderRegistry::from_catalog(&model_catalog));
        Ok(Self {
            model_catalog,
            registry,
        })
    }
}

#[derive(Debug)]
pub(super) struct CatalogAction {
    pub(super) resources: CatalogResources,
    pub(super) applied: AppliedAction,
}

impl CatalogAction {
    pub(super) fn event(self, generation: u64) -> RuntimeEvent {
        RuntimeEvent::Command(CommandEvent::CatalogReloaded {
            model_catalog: self.resources.model_catalog,
            registry: self.resources.registry,
            outcome: Box::new(self.applied.outcome(generation)),
        })
    }
}

pub(super) fn selection_for_session(session: &SessionStore) -> ProviderRunSelection {
    ProviderRunSelection {
        provider: session.provider_label().to_string(),
        model: session.current_session().model.clone(),
        reasoning: session.current_session().reasoning,
    }
}

pub(super) fn failed_action(generation: u64, label: &str, error: &anyhow::Error) -> RuntimeEvent {
    RuntimeEvent::Command(CommandEvent::Finished(Box::new(
        CommandOutcomeEvent::Applied {
            generation: Some(generation),
            clear_transcript: false,
            messages: vec![CommandOutputEvent {
                kind: CommandOutputKind::Error,
                text: format!("{label}: {error:#}"),
            }],
            provider: None,
            context_report: None,
            quit: false,
            open_modal: None,
        },
    )))
}

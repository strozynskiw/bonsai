//! Ordered provider catalog and credential mutations.
use super::*;

#[derive(Debug)]
pub(super) struct ProviderMutationJob {
    mutation: ProviderMutation,
    home_dir: std::path::PathBuf,
    trusted_project_root: Option<std::path::PathBuf>,
}

impl ProviderMutationJob {
    pub(super) fn new(deps: &RuntimeActionDeps, mutation: ProviderMutation) -> Self {
        Self {
            mutation,
            home_dir: deps.storage.home_dir().to_path_buf(),
            trusted_project_root: deps
                .model_catalog
                .trusted_project_root()
                .map(Path::to_path_buf),
        }
    }

    pub(super) async fn execute(self, deps: &RuntimeActionDeps) -> anyhow::Result<CatalogAction> {
        let status = self.mutate_catalog(deps).await?;
        let resources =
            CatalogResources::load(&self.home_dir, self.trusted_project_root.as_deref())?;
        let mut messages = vec![CommandOutputEvent {
            kind: CommandOutputKind::Status,
            text: status,
        }];
        // Canonical lock order: session_store before agent.
        let mut session = deps.session_store.lock().await;
        self.reconcile_selection(&mut session, &resources, &mut messages);
        // Credential removal must be durable even when it clears the final key.
        session.save_allowing_auth_clear_async().await?;
        let provider = selection_for_session(&session);
        let mut agent = deps.agent.lock().await;
        crate::commands::rebuild_agent_provider(
            &mut agent,
            &resources.registry,
            &session,
            Some(&resources.model_catalog),
        );
        let context_report = agent.context_report();
        let rows = crate::tui::provider_manager::provider_manager_rows(
            &resources.registry,
            &session,
            &resources.model_catalog,
        );
        Ok(CatalogAction {
            resources,
            applied: AppliedAction {
                provider,
                context_report,
                messages,
                open_modal: Some(ModalKind::Manager(
                    crate::tui::event::ManagerModal::ProviderManager {
                        offset: Default::default(),
                        rows,
                        filter: String::new(),
                        searching: false,
                        cursor: 0,
                    },
                )),
            },
        })
    }

    async fn mutate_catalog(&self, deps: &RuntimeActionDeps) -> anyhow::Result<String> {
        Ok(match &self.mutation {
            ProviderMutation::Remove(id) => {
                {
                    let mut session = deps.session_store.lock().await;
                    session.clear_provider_credential(id.as_str()).await?;
                    // Commit unauthorized state before catalog files disappear;
                    // a later file error cannot resurrect stored credentials.
                    session.save_allowing_auth_clear_async().await?;
                }
                crate::model_catalog::remove_local_catalog_entry(&self.home_dir, id)?;
                format!("Removed provider `{id}`.")
            }
            ProviderMutation::Disable(id) => {
                crate::model_catalog::set_builtin_connection_enabled(&self.home_dir, id, false)?;
                format!("Disabled provider `{id}`.")
            }
            ProviderMutation::Enable(id) => {
                crate::model_catalog::set_builtin_connection_enabled(&self.home_dir, id, true)?;
                format!("Enabled provider `{id}`.")
            }
        })
    }

    fn reconcile_selection(
        &self,
        session: &mut SessionStore,
        resources: &CatalogResources,
        messages: &mut Vec<CommandOutputEvent>,
    ) {
        // Capture before removing the row: current_kind_id otherwise silently
        // returns the default and loses whether this mutation was active.
        let previous_id = session.current_kind_id().to_string();
        if let ProviderMutation::Remove(id) = &self.mutation {
            let _ = resources.model_catalog.clear_live_availability(id);
            session.providers.remove(id.as_str());
        }
        let was_current = previous_id.eq_ignore_ascii_case(self.mutation.connection_id().as_str())
            && !matches!(self.mutation, ProviderMutation::Enable(_));
        if was_current
            || resources
                .registry
                .lookup(session.current_kind_id())
                .is_none()
        {
            let fallback = resources
                .registry
                .all()
                .iter()
                .find(|factory| {
                    session
                        .providers
                        .get(factory.metadata().id.as_ref())
                        .is_some_and(|provider| factory.is_authorized(provider))
                })
                .map(|factory| factory.metadata().id.to_string())
                .or_else(|| resources.registry.ids().first().map(|id| (*id).to_string()));
            if let Some(fallback) = fallback {
                session.ensure_provider(&fallback);
                session.set_current_kind_id(&fallback);
                messages.push(CommandOutputEvent {
                    kind: CommandOutputKind::Status,
                    text: format!("Active provider changed; switched to `{fallback}`."),
                });
            }
        }
    }
}

use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;

use crate::model_catalog::ModelCatalog;
use crate::provider::ProviderRegistry;
use crate::session::SessionStore;
use crate::storage::Storage;
use crate::tool::SharedActiveSessionId;
use tokio::sync::Mutex;

pub(crate) use crate::tui::run::TuiRunContext;

pub(crate) async fn run_tui(
    resume: Option<crate::cli::ResumeTarget>,
    run_context: TuiRunContext,
    storage: Storage,
    approval_level: crate::tool::ApprovalLevel,
    accessibility: crate::tui::accessibility::TuiAccessibility,
) -> anyhow::Result<Option<crate::storage::SessionId>> {
    let mut startup = crate::startup::StartupTimer::new("tui");
    let run_budget = storage.run_budget().await?;
    let project_root = run_context.workspace_root().to_path_buf();
    let session_project_root = run_context.session_project_root().to_path_buf();
    let project_id = storage.ensure_project(&session_project_root).await?;
    // Workspace trust is resolved before every project-owned configuration
    // surface, including provider and model catalog files.
    let workspace_trust =
        crate::workspace_trust::WorkspaceTrustGate::load(storage.clone(), project_id).await?;
    let model_catalog = start_tui_catalog(&storage, &project_root, &workspace_trust)?;
    let registry = Arc::new(ProviderRegistry::from_catalog(&model_catalog));
    startup.record("catalog");
    let mut session_store =
        SessionStore::load_with_storage_and_catalog(&storage, Some(&model_catalog)).await?;
    crate::model_resolution::leave_unconnected_default(&registry, &mut session_store);
    refresh_live_model_caches_at_startup(
        registry.clone(),
        session_store.clone(),
        model_catalog.clone(),
    );
    log_loaded_session(&registry, &session_store, storage.db_path());
    let session_store = Arc::new(Mutex::new(session_store));
    startup.record("provider_session");

    // Custom themes load synchronously here — before the event loop
    // restores the persisted theme — so a persisted custom theme resolves before
    // the first frame. Malformed files are skipped with a warning; the same
    // errors surface in-TUI the next time `/theme` triggers a rescan.
    for theme_error in crate::tui::theme::init_theme_files(
        &project_root,
        storage.home_dir(),
        workspace_trust.state(),
    ) {
        tracing::warn!(%theme_error, "skipping invalid theme file");
    }
    let (interaction, interaction_rx) = crate::interaction::InteractionService::new();
    let interaction = Arc::new(interaction);
    let active_session_id: SharedActiveSessionId = Arc::new(tokio::sync::Mutex::new(None));
    let yolo_mode = crate::yolo::YoloMode::with_level(approval_level);
    let runtime = crate::runtime::RuntimeBuilder::new(crate::runtime::RuntimeBuildRequest {
        surface: crate::runtime::SurfaceKind::Tui,
        storage,
        project_root: project_root.clone(),
        session_project_root: session_project_root.clone(),
        model_catalog,
        registry,
        session_store,
        run_budget,
        interaction,
        active_session_id,
        yolo_mode,
        current_session_id: None,
        system_prompt_suffix: None,
        add_dirs: run_context.add_dirs().to_vec(),
        work_mode: None,
        workspace_trust: workspace_trust.clone(),
    })
    .build()
    .await?;
    startup.record("runtime");
    let tui_runtime = crate::tui::run::TuiRuntime::new(
        runtime,
        interaction_rx,
        resume,
        run_context,
        workspace_trust,
        accessibility,
    );

    crate::tui::run::run_tui(tui_runtime).await
}
pub(crate) fn start_tui_catalog(
    storage: &Storage,
    project_root: &std::path::Path,
    workspace_trust: &crate::workspace_trust::WorkspaceTrustGate,
) -> anyhow::Result<Arc<crate::model_catalog::ModelCatalog>> {
    let model_catalog = Arc::new(crate::model_catalog::load_catalog_with_builtin_fallback(
        storage.home_dir(),
        workspace_trust.admitted_project_root(project_root),
    )?);
    crate::model_catalog::spawn_models_dev_refresh(
        storage.home_dir().to_path_buf(),
        model_catalog.clone(),
    );
    Ok(model_catalog)
}

fn refresh_live_model_caches_at_startup(
    registry: Arc<ProviderRegistry>,
    session_store: SessionStore,
    catalog: Arc<ModelCatalog>,
) {
    tokio::spawn(async move {
        if let Err(panic) = std::panic::AssertUnwindSafe(async {
            crate::commands::providers::refresh_stale_authorized_provider_models(
                &registry,
                &session_store,
                &catalog,
            )
            .await;
        })
        .catch_unwind()
        .await
        {
            tracing::error!(?panic, "model cache refresh panicked");
        }
    });
}

fn log_loaded_session(
    registry: &ProviderRegistry,
    session_store: &SessionStore,
    storage_path: &Path,
) {
    if !tracing::enabled!(tracing::Level::INFO) {
        return;
    }
    let current_provider = session_store.current_kind_id();
    let current_model = &session_store.current_session().model;
    let authorized_provider_ids = registry
        .all()
        .iter()
        .filter_map(|factory| {
            let id = factory.metadata().id.as_ref();
            factory
                .is_authorized(session_store.session(id))
                .then_some(id)
        })
        .collect::<Vec<_>>()
        .join(",");

    tracing::info!(
        database = %storage_path.display(),
        current_provider = %current_provider,
        current_model = %current_model,
        authorized_provider_ids = %authorized_provider_ids,
        provider_state = %session_store.provider_state_summary(),
        "loaded provider session state"
    );
}

#[cfg(test)]
mod tests {
    use crate::provider::ProviderRegistry;

    #[test]
    fn registry_has_all_builtin_providers() {
        let registry = ProviderRegistry::default_registry();
        let ids = registry.ids();
        assert!(ids.contains(&"opencode"));
        assert!(ids.contains(&"codex"));
        assert!(ids.contains(&"anthropic"));
        assert!(ids.contains(&"minimax-coding-plan"));
    }
}

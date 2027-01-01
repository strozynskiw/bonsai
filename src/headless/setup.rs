//! Headless workspace trust, model selection and durable session preparation.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::Mutex;

use super::{
    HeadlessConfig, HeadlessError, HeadlessProviderRuntime, HeadlessRunEnvironment, ProjectTrust,
    ProviderSelection, apply_reasoning_override, resolve_prompt, resolve_resume_snapshot,
    select_provider, select_resumed_provider,
};
use crate::interaction::InteractionService;
use crate::provider::ProviderRegistry;
use crate::runtime::RuntimeCore;
use crate::runtime::run_session::{BudgetOverrides, LimitOverride};
use crate::session::SessionStore;
use crate::storage::{SessionId, SessionSnapshot, Storage};
use crate::tool::{SharedActiveSessionId, write_scope::WriteScope};
use crate::workspace_trust::WorkspaceTrustGate;

/// The selected session and configured engine, before task admission.
pub(super) struct PreparedRun {
    pub(super) runtime: RuntimeCore,
    pub(super) project_root: PathBuf,
    pub(super) prompt: String,
    pub(super) selection: ProviderSelection,
    pub(super) current_session_id: SessionId,
    pub(super) transcript_prefix: Arc<[crate::protocol::TranscriptItem]>,
    pub(super) write_scope: Option<WriteScope>,
}

impl std::fmt::Debug for PreparedRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedRun")
            .field("current_session_id", &self.current_session_id)
            .field("selection", &self.selection)
            .field("project_root", &self.project_root)
            .finish_non_exhaustive()
    }
}

/// Prepare the trusted configuration, durable session and shared runtime.
///
/// # Errors
/// Returns input, trust, model selection, session ownership and runtime errors.
pub(super) async fn prepare(
    config: &HeadlessConfig,
    environment: HeadlessRunEnvironment,
    provider_runtime: Option<HeadlessProviderRuntime>,
) -> Result<PreparedRun, HeadlessError> {
    let policy = HeadlessPolicy::load(config, &environment).await?;
    let HeadlessRunEnvironment {
        storage,
        autonomy,
        project_root,
        session_project_root,
        recovery_id,
        trust: _,
    } = environment;
    let HeadlessPolicy {
        prompt,
        write_scope,
        system_prompt_suffix,
        run_budget,
        workspace_trust,
    } = policy;
    let workspace_trusted = matches!(
        workspace_trust.state(),
        crate::workspace_trust::WorkspaceTrust::Trusted
    );
    let provider_runtime = match provider_runtime {
        Some(runtime) => runtime,
        None => {
            load_provider_runtime(
                &storage,
                workspace_trusted.then_some(project_root.as_path()),
            )
            .await?
        }
    };
    let HeadlessProviderRuntime {
        model_catalog,
        registry,
        mut session_store,
        retry_backoff,
    } = provider_runtime;
    let selected = SessionPreparation {
        storage: &storage,
        project_root: &session_project_root,
        catalog: &model_catalog,
        registry: &registry,
        config,
        session_store: &mut session_store,
    }
    .prepare(&prompt)
    .await?;
    let SelectedSession {
        selection,
        id: current_session_id,
        snapshot: resume_snapshot,
        transcript_prefix,
    } = selected;
    let active_session_id = activate_session(
        &storage,
        &project_root,
        current_session_id,
        recovery_id.as_ref(),
    )
    .await?;
    let interaction = Arc::new(InteractionService::noninteractive());
    let yolo_mode = crate::yolo::YoloMode::with_level(autonomy);
    let session_store = Arc::new(Mutex::new(session_store));
    let runtime = crate::runtime::RuntimeBuilder::new(crate::runtime::RuntimeBuildRequest {
        surface: crate::runtime::SurfaceKind::Headless,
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
        current_session_id: Some(current_session_id),
        system_prompt_suffix: system_prompt_suffix.clone(),
        add_dirs: config.add_dirs.clone(),
        work_mode: config.work_mode,
        workspace_trust,
    })
    .build()
    .await?;
    let mut prepared = PreparedRun {
        runtime,
        project_root,
        prompt,
        selection,
        current_session_id,
        transcript_prefix: transcript_prefix.into(),
        write_scope,
    };
    prepared
        .restore(
            config,
            resume_snapshot.as_ref(),
            retry_backoff,
            system_prompt_suffix.as_deref(),
        )
        .await?;
    Ok(prepared)
}

impl PreparedRun {
    async fn restore(
        &mut self,
        config: &HeadlessConfig,
        resume_snapshot: Option<&SessionSnapshot>,
        retry_backoff: crate::agent::RetryBackoff,
        system_prompt_suffix: Option<&str>,
    ) -> Result<(), HeadlessError> {
        if !config.prompt_budget {
            self.runtime.agent.set_retry_backoff(retry_backoff);
            if let Some(limit) = config.wait_for_limit {
                self.runtime
                    .agent
                    .set_usage_limit_wait(crate::agent::UsageLimitWait::UpTo(limit));
            }
            if config.unlimited_turns {
                self.runtime.agent.disable_run_turn_limit();
            }
            crate::runtime::session::restore(
                &mut self.runtime.agent,
                &self.runtime.storage,
                self.current_session_id,
                &self.runtime.todo_store,
                &self.runtime.plan_store,
                resume_snapshot,
            )
            .await?;
            if resume_snapshot.is_some() && system_prompt_suffix.is_some() {
                self.runtime.agent.refresh_system_context_message();
            }
        }
        Ok(())
    }
}

struct HeadlessPolicy {
    prompt: String,
    write_scope: Option<WriteScope>,
    system_prompt_suffix: Option<String>,
    run_budget: crate::run_budget::RunBudget,
    workspace_trust: crate::workspace_trust::WorkspaceTrustGate,
}

impl HeadlessPolicy {
    async fn load(
        config: &HeadlessConfig,
        environment: &HeadlessRunEnvironment,
    ) -> Result<Self, HeadlessError> {
        let prompt = if config.prompt_budget {
            String::new()
        } else {
            resolve_prompt(&config.prompt).await?
        };
        let write_scope = install_write_scope(config, &environment.project_root)?;
        let suffixes: Vec<String> = [
            config.append_system_prompt.clone(),
            config.managed.system_prompt_contract(),
            config
                .output_schema
                .as_ref()
                .map(super::output_schema::OutputSchema::system_prompt_contract),
        ]
        .into_iter()
        .flatten()
        .collect();
        let system_prompt_suffix = (!suffixes.is_empty()).then(|| suffixes.join("\n\n"));
        let run_budget = budget_overrides(config).load(&environment.storage).await?;
        let project_id = environment
            .storage
            .ensure_project(&environment.session_project_root)
            .await?;
        // Headless cannot answer a trust prompt, so project catalog/config files
        // stay inert until an interactive session has trusted this workspace.
        let workspace_trust = match environment.trust {
            ProjectTrust::Saved => {
                WorkspaceTrustGate::load(environment.storage.clone(), project_id).await?
            }
            ProjectTrust::Restricted => WorkspaceTrustGate::restricted(),
        };
        let workspace_trusted = matches!(
            workspace_trust.state(),
            crate::workspace_trust::WorkspaceTrust::Trusted
        );
        // `bonsai -p "/<name> args"` runs a custom command: the prompt becomes the
        // command's expanded body. Project commands load only in a trusted
        // workspace, like every other project-authored instruction.
        let prompt = match crate::resource::command::CommandRegistry::load(
            &environment.project_root,
            workspace_trusted,
        )
        .resolve(&prompt)
        {
            Ok(Some(expansion)) => {
                tracing::debug!(command = %expansion.name, "expanded custom command");
                expansion.prompt
            }
            Ok(None) => prompt,
            Err(err) => return Err(HeadlessError::Runtime(anyhow::anyhow!("{err}"))),
        };
        Ok(Self {
            prompt,
            write_scope,
            system_prompt_suffix,
            run_budget,
            workspace_trust,
        })
    }
}

async fn activate_session(
    storage: &Storage,
    project_root: &Path,
    current_session_id: SessionId,
    recovery_id: Option<&crate::storage::RecoveryId>,
) -> Result<SharedActiveSessionId, HeadlessError> {
    if let Some(recovery_id) = recovery_id {
        storage
            .attach_recovery_session(recovery_id, current_session_id)
            .await?;
        storage
            .record_session_heartbeat(current_session_id, false)
            .await?;
    }
    let active_session_id: SharedActiveSessionId = Arc::new(Mutex::new(None));
    storage
        .register_peer_execution_root(current_session_id, project_root)
        .await?;
    crate::storage::activate_session_heartbeat(storage, &active_session_id, current_session_id)
        .await?;
    // Liveness heartbeat: a headless run can work for minutes; peers in the
    // same project root should see it as live rather than a crash leftover.
    // A headless run is working for its whole life (one prompt, then exit), so
    // the busy flag is pinned on.
    let busy_flag: crate::storage::SharedBusyFlag =
        Arc::new(std::sync::atomic::AtomicBool::new(true));
    crate::storage::spawn_heartbeat_writer(storage.clone(), active_session_id.clone(), busy_flag);
    Ok(active_session_id)
}

pub(super) fn budget_overrides(config: &HeadlessConfig) -> BudgetOverrides {
    BudgetOverrides {
        turns: if config.unlimited_turns {
            LimitOverride::Unlimited
        } else {
            config
                .max_turns
                .map_or(LimitOverride::Saved, LimitOverride::Limited)
        },
        run_seconds: if config.unlimited_time {
            LimitOverride::Unlimited
        } else {
            LimitOverride::Saved
        },
        generation_duration: config.max_generation_duration,
        output_chars: config.max_streamed_chars,
        tool_duration: config.max_tool_duration,
    }
}

fn install_write_scope(
    config: &HeadlessConfig,
    project_root: &Path,
) -> Result<Option<WriteScope>, HeadlessError> {
    if config.managed.scope.is_empty() {
        Ok(None)
    } else {
        let scope = crate::tool::write_scope::WriteScope::new(project_root, &config.managed.scope)
            .map_err(anyhow::Error::from)?;
        if !crate::tool::write_scope::install(scope.clone()) {
            tracing::warn!("write scope already installed for this process; keeping the first");
        }
        Ok(Some(scope))
    }
}

pub(super) async fn load_provider_runtime(
    storage: &Storage,
    trusted_root: Option<&Path>,
) -> Result<HeadlessProviderRuntime, HeadlessError> {
    let model_catalog = Arc::new(
        match crate::model_catalog::load_catalog_from_home_and_project_with_refresh(
            storage.home_dir(),
            trusted_root,
        )
        .await
        {
            Ok(catalog) => catalog,
            Err(err) => {
                tracing::warn!(
                    home = %storage.home_dir().display(),
                    error = %err,
                    "failed to load user model catalog for headless run; falling back to built-in catalog"
                );
                crate::model_catalog::ModelCatalog::load_builtin().map_err(anyhow::Error::from)?
            }
        },
    );
    let registry = Arc::new(ProviderRegistry::from_catalog(&model_catalog));
    let session_store =
        SessionStore::load_with_storage_and_catalog(storage, Some(&model_catalog)).await?;
    Ok(HeadlessProviderRuntime {
        model_catalog,
        registry,
        session_store,
        retry_backoff: crate::agent::RetryBackoff::Exponential,
    })
}

struct SessionPreparation<'a> {
    storage: &'a Storage,
    project_root: &'a Path,
    catalog: &'a crate::model_catalog::ModelCatalog,
    registry: &'a ProviderRegistry,
    config: &'a HeadlessConfig,
    session_store: &'a mut SessionStore,
}

struct SelectedSession {
    selection: ProviderSelection,
    id: SessionId,
    snapshot: Option<SessionSnapshot>,
    transcript_prefix: Vec<crate::protocol::TranscriptItem>,
}

impl SessionPreparation<'_> {
    async fn prepare(mut self, prompt: &str) -> Result<SelectedSession, HeadlessError> {
        let mut snapshot = match self.config.resume {
            Some(target) => {
                Some(resolve_resume_snapshot(self.storage, self.project_root, target).await?)
            }
            None => None,
        };
        let mut selection = match snapshot.as_ref() {
            Some(snapshot) => {
                select_resumed_provider(self.registry, self.session_store, self.catalog, snapshot)?
            }
            None => select_provider(
                self.registry,
                self.session_store,
                std::env::var("BONSAI_PROVIDER").ok().as_deref(),
            )?,
        };
        self.apply_overrides(&mut selection)?;
        let id = match snapshot.as_ref() {
            Some(snapshot) => self.claim_resumed(&selection, snapshot).await?,
            None => self.create_session(&selection, prompt).await?,
        };
        let transcript_prefix = snapshot
            .as_mut()
            .map(|snapshot| std::mem::take(&mut snapshot.transcript))
            .unwrap_or_default();
        Ok(SelectedSession {
            selection,
            id,
            snapshot,
            transcript_prefix,
        })
    }

    fn apply_overrides(&mut self, selection: &mut ProviderSelection) -> Result<(), HeadlessError> {
        if let Some(model) = self.config.model.as_deref() {
            selection.override_model(self.session_store, self.catalog, model);
        }
        if let Some(reasoning) = self.config.reasoning {
            apply_reasoning_override(
                self.registry,
                self.session_store,
                self.catalog,
                selection,
                reasoning,
            )?;
        }
        Ok(())
    }

    async fn claim_resumed(
        &self,
        selection: &ProviderSelection,
        snapshot: &SessionSnapshot,
    ) -> Result<SessionId, HeadlessError> {
        let installed_reasoning = self.session_store.session(&selection.provider).reasoning;
        let durable_selection = crate::storage::SessionRunSelection::new(
            &selection.provider,
            &selection.model,
            installed_reasoning,
        );
        crate::runtime::session::claim(
            self.storage,
            self.project_root,
            snapshot.summary.id,
            &durable_selection,
        )
        .await?;
        tracing::info!(
            target: "bonsai::session",
            session_id = %snapshot.summary.id,
            stored_provider = %snapshot.summary.provider_id,
            stored_model = %snapshot.summary.model,
            stored_reasoning = %snapshot.summary.reasoning.label(),
            installed_provider = %selection.provider,
            installed_model = %selection.model,
            installed_reasoning = %installed_reasoning.label(),
            "installed persisted session model for headless resume"
        );
        Ok(snapshot.summary.id)
    }

    async fn create_session(
        &self,
        selection: &ProviderSelection,
        prompt: &str,
    ) -> Result<SessionId, HeadlessError> {
        let selected_reasoning = self.session_store.session(&selection.provider).reasoning;
        let session_id = self
            .storage
            .start_session(
                self.project_root,
                &selection.provider,
                &selection.model,
                selected_reasoning,
            )
            .await?;
        if let Some(title) = crate::persistence::derive_chat_title(prompt)
            && let Err(err) = self.storage.seed_session_summary(session_id, &title).await
        {
            tracing::warn!(
                session_id = %session_id,
                error = %err,
                "failed to seed headless session title"
            );
        }
        // Correlates this process's log file (keyed by pid + start-millis) with
        // the DB session id, so `bonsai.db` forensics and log tailing meet.
        tracing::info!(
            target: "bonsai::session",
            session_id = %session_id,
            "session attached to this process log"
        );
        Ok(session_id)
    }
}

//! Prepare and install TUI session restores around the shared durable switch.

use super::*;
use crate::tui::event::ScrollAction;

/// What to do about a session that works in another checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum OtherCheckout {
    /// Startup already chose the checkout, so only say how to open the session.
    Refuse,
    /// Close, and open the session where it works.
    Reopen,
}

pub(in crate::tui::run) async fn resume_latest_prior_session(
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
    empty_message: &str,
    other_checkout: OtherCheckout,
) -> Result<()> {
    let Some(summary) = deps
        .storage
        .latest_prior_session_for_project(deps.project_root, *state.current_session_id)
        .await?
    else {
        app.latest_context_report = Some(deps.agent.lock().await.context_report());
        push_transient_notice(app, empty_message);
        return Ok(());
    };
    resume_session_or_reopen(summary.id, app, deps, state, other_checkout).await
}

struct PreparedProvider {
    session: SessionStore,
    provider: Box<dyn crate::provider::Provider>,
    context_sizes: crate::context_size::ContextSizes,
    prompt_estimator: crate::provider::PromptEstimator,
}

struct PreparedResume {
    snapshot: crate::storage::SessionSnapshot,
    session_store: SessionStore,
    selection: ProviderRunSelection,
    agent: PreparedAgent,
    transcript: TranscriptModel,
}

struct PreparedAgent {
    conversation_cache_key: String,
    provider: Box<dyn crate::provider::Provider>,
    context_sizes: crate::context_size::ContextSizes,
    prompt_estimator: crate::provider::PromptEstimator,
    model_identity: crate::agent::ActiveModelIdentity,
    project_info_provider: crate::tool::ProjectInfoProviderState,
    lost_terminal_ids: Vec<String>,
}

pub(in crate::tui) async fn resume_session(
    session_id: SessionId,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
) -> Result<()> {
    resume_session_or_reopen(session_id, app, deps, state, OtherCheckout::Refuse).await
}

pub(in crate::tui) async fn resume_session_or_reopen(
    session_id: SessionId,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
    other_checkout: OtherCheckout,
) -> Result<()> {
    resume_session_inner(session_id, app, deps, state, other_checkout, None).await
}

pub(in crate::tui::run) async fn resume_session_inner(
    session_id: SessionId,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
    other_checkout: OtherCheckout,
    source_plan: Option<SavedPlanId>,
) -> Result<()> {
    if session_id == *state.current_session_id {
        if let Some(plan_id) = source_plan {
            anyhow::ensure!(
                app.session.id == Some(session_id),
                "The active session changed. Reopen /plans to refresh the list."
            );
            return deps
                .storage
                .resume_current_plan_source(session_id, plan_id)
                .await;
        }
        push_command_message(
            app,
            CommandOutputKind::Status,
            &format!("Session #{session_id} is already active."),
        );
        return Ok(());
    }
    let outgoing_status = terminal_session_status(&app.session.status);
    let Some(snapshot) = load_resumable_snapshot(session_id, app, &deps).await? else {
        return Ok(());
    };
    let elsewhere = uses_other_checkout(session_id, app, &deps, *state.current_session_id).await?;
    if elsewhere && (other_checkout == OtherCheckout::Refuse || !cfg!(unix)) {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!(
                "Session #{session_id} uses a different checkout. Run bonsai --continue {session_id} from the project directory."
            ),
        );
        return Ok(());
    }
    let Some(provider) = prepare_resume_provider(&snapshot.summary, app, &deps).await? else {
        return Ok(());
    };
    if elsewhere {
        if deps.agent.lock().await.is_idle_in_background().await {
            app.reopen_in(session_id);
        } else {
            push_command_message(
                app,
                CommandOutputKind::Error,
                &format!(
                    "Session #{session_id} uses a different checkout. Finish or stop background work before switching to it."
                ),
            );
        }
        return Ok(());
    }
    let prepared = PreparedResume::prepare(snapshot, provider, &deps).await?;
    // Invalid, unauthorized or live requests must not flush the outgoing session.
    let mut outgoing = deps.agent.lock().await;
    anyhow::ensure!(
        !outgoing.has_active_subagent_runs(),
        "Wait for running subagents to finish or cancel them before switching sessions."
    );
    snapshot::persist_required_snapshot(
        deps.storage,
        *state.current_session_id,
        app,
        &mut outgoing,
        state.signatures,
    )
    .await
    .map_err(|_| anyhow::anyhow!(UiError::session_save_reason()))?;
    if !switch_resume_session(
        &prepared,
        app,
        &deps,
        *state.current_session_id,
        outgoing_status,
        source_plan,
    )
    .await?
    {
        return Ok(());
    }
    drop(outgoing);
    prepared.install(app, &deps, state).await;
    // The switch has committed. An optional notice must not turn it into a
    // failed resume or prevent the caller from installing the plan persona.
    match crate::recovery::open_results_notice(deps.storage, session_id).await {
        Ok(Some(notice)) => push_command_message(app, CommandOutputKind::Status, &notice),
        Ok(None) => {}
        Err(_) => push_command_message(
            app,
            CommandOutputKind::Error,
            "Session resumed. Could not check unapplied subagent results. Run /doctor and bonsai recovery list.",
        ),
    }
    Ok(())
}

async fn load_resumable_snapshot(
    session_id: SessionId,
    app: &mut AppState,
    deps: &PersistenceCommandDeps<'_>,
) -> Result<Option<crate::storage::SessionSnapshot>> {
    let Some(snapshot) = deps
        .storage
        .load_runtime_session_snapshot(session_id)
        .await?
    else {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("No session #{session_id}."),
        );
        return Ok(None);
    };
    // Resume is scoped to the current project. A session id from another project
    // must not be loaded into this working tree: it would run the wrong
    // conversation against the wrong files and the wrong permission rules, and
    // would flip that project's session to active. (The `-c` latest path is
    // already project-scoped in SQL; this guards the explicit `-c <id>` path.)
    let current_project = crate::storage::canonical_project_path(deps.project_root);
    if snapshot.summary.project_path != current_project {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!(
                "Session #{session_id} belongs to a different project ({}); resume it from there.",
                snapshot.summary.project_path
            ),
        );
        return Ok(None);
    }
    if deps.storage.is_session_live(session_id).await? {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Session #{session_id} is live in another bonsai process."),
        );
        return Ok(None);
    }

    Ok(Some(snapshot))
}

/// Whether the target session works in another folder than this launch.
async fn uses_other_checkout(
    session_id: SessionId,
    app: &AppState,
    deps: &PersistenceCommandDeps<'_>,
    current_session_id: SessionId,
) -> Result<bool> {
    let expected_worktree = crate::recovery::RecoveryWorkspace::session_point(
        deps.storage,
        deps.project_root,
        session_id,
    )
    .await?
    .and_then(|point| {
        let relative = point
            .project_path
            .strip_prefix(&point.repository_path)
            .ok()?;
        point.worktree_path.as_ref().map(|path| path.join(relative))
    });
    let execution_root = expected_worktree.as_deref().unwrap_or(deps.project_root);
    let isolated = expected_worktree.is_some()
        || crate::recovery::RecoveryWorkspace::session_point(
            deps.storage,
            deps.project_root,
            current_session_id,
        )
        .await?
        .is_some();
    Ok(isolated
        && crate::storage::canonical_project_path(execution_root)
            != crate::storage::canonical_project_path(&app.workspace.project_root))
}

async fn prepare_resume_provider(
    summary: &crate::storage::SessionSummary,
    app: &mut AppState,
    deps: &PersistenceCommandDeps<'_>,
) -> Result<Option<PreparedProvider>> {
    let mut session = deps.session_store.lock().await.clone();
    let factory = deps
        .registry
        .lookup(&summary.provider_id)
        .ok_or_else(|| anyhow::anyhow!("Unknown provider '{}'", summary.provider_id))?;
    let metadata = factory.metadata();
    session.ensure_provider(&summary.provider_id);
    if !factory.is_authorized(session.session(&summary.provider_id)) {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!(
                "Authorize {} before resuming session #{}. Try `/authorize {}`.",
                metadata.display_name, summary.id, summary.provider_id
            ),
        );
        return Ok(None);
    }
    crate::model_resolution::restore_model(
        &mut session,
        &deps.model_catalog,
        metadata,
        &summary.model,
        summary.reasoning,
    );
    let provider = build_provider(&deps.registry, &session, Some(&deps.model_catalog));
    let context_sizes = crate::model_resolution::context_sizes_for_current_model(
        &deps.registry,
        &session,
        Some(&deps.model_catalog),
    );
    let prompt_estimator = prompt_estimator_for_current_model_with_catalog(
        &deps.registry,
        &session,
        Some(&deps.model_catalog),
    );
    Ok(Some(PreparedProvider {
        session,
        provider,
        context_sizes,
        prompt_estimator,
    }))
}

impl PreparedResume {
    async fn prepare(
        snapshot: crate::storage::SessionSnapshot,
        provider: PreparedProvider,
        deps: &PersistenceCommandDeps<'_>,
    ) -> Result<Self> {
        let session_id = snapshot.summary.id;
        let (transcript, lost_terminal_ids) = prepare_resume_transcript(&snapshot);
        // Validate the durable objective and cache key before switching ownership.
        deps.storage.current_goal(session_id).await?;
        let conversation_cache_key = deps.storage.conversation_cache_key(session_id).await?;
        let agent = PreparedAgent {
            conversation_cache_key,
            model_identity: crate::model_resolution::active_model_identity(&provider.session),
            project_info_provider: crate::model_resolution::project_info_provider_state(
                &deps.registry,
                &provider.session,
            ),
            lost_terminal_ids,
            provider: provider.provider,
            context_sizes: provider.context_sizes,
            prompt_estimator: provider.prompt_estimator,
        };
        Ok(Self {
            selection: ProviderRunSelection {
                provider: provider.session.current_kind_id().to_string(),
                model: provider.session.current_session().model.clone(),
                reasoning: provider.session.current_session().reasoning,
            },
            snapshot,
            session_store: provider.session,
            agent,
            transcript,
        })
    }

    async fn install(
        self,
        app: &mut AppState,
        deps: &PersistenceCommandDeps<'_>,
        state: &mut PersistenceCommandState<'_>,
    ) {
        let Self {
            snapshot,
            session_store,
            selection,
            agent,
            transcript,
        } = self;
        let summary = &snapshot.summary;
        let session_id = summary.id;
        let context_window = agent.context_sizes.effective() as usize;
        let plan = snapshot.plan.clone();
        let todos = snapshot.todos.clone();
        // The durable switch is complete. Publish the fully prepared state in memory.
        *deps.session_store.lock().await = session_store;
        app.set_session_identity(summary.id, summary.name.clone(), summary.summary.clone());
        // The heartbeat tracks a live viewer. Opening a transcript alone
        // does not start a run or supersede the last terminal outcome.
        app.session.status = summary.status.clone();
        app.session.terminal_reason = summary.terminal_reason;
        // A blocked task can also mean unverified work or an exhausted
        // budget. Only the failed lifecycle conflates a blocker with a failure.
        if summary.status == SessionStatus::Failed
            && summary.latest_task.as_ref().and_then(|task| task.outcome)
                == Some(crate::storage::TaskOutcome::Blocked)
        {
            app.activity.incomplete = Some(crate::agent::CompletionFailureOutcome::Blocked);
        }
        agent.install(app, deps, &snapshot).await;
        *deps.plan_store.lock().await = plan.clone();
        deps.todo_store.lock().await.set_todos(todos.clone());
        project_resumed_canvas(
            app,
            transcript,
            plan,
            todos,
            &selection,
            summary.source_plan_id,
        );
        #[cfg(unix)]
        if summary.forked_from.is_some() {
            match deps.storage.fork_prompt(session_id).await {
                Ok(prompt) => app.composer.offer_text(prompt),
                Err(error) => tracing::warn!(%error, "failed to read the forked message"),
            }
        }
        app.notices.session_hint = None;
        app.set_session_toast(resume_notice(summary));
        *state.current_session_id = session_id;
        // The switch stamped the heartbeat and attached recovery in its transaction.
        *deps.active_session_id.lock().await = Some(session_id);
        log_resume(summary, &selection, context_window);
        refresh_session_completion_choices(app, deps.storage, deps.project_root, session_id).await;
        state.signatures.reset();
    }
}

fn resume_notice(summary: &crate::storage::SessionSummary) -> String {
    if summary.has_unsaved_result() {
        return "Last result unsaved. Check files.".to_owned();
    }
    match summary.forked_from {
        Some(parent) => format!("Fork of session #{parent}. /resume {parent} goes back."),
        None => format!("Resumed session #{}.", summary.id),
    }
}

fn prepare_resume_transcript(
    snapshot: &crate::storage::SessionSnapshot,
) -> (TranscriptModel, Vec<String>) {
    let mut items = snapshot
        .transcript
        .iter()
        .cloned()
        .map(TranscriptItem::from)
        .filter(|item| !item.is_suppressed())
        .collect::<Vec<_>>();
    reconcile_self_review_tool_calls(&mut items, &snapshot.self_review_runs);
    let lost_terminal_ids = normalize_lost_interactive_terminals(&mut items);
    (TranscriptModel::from(items), lost_terminal_ids)
}

async fn switch_resume_session(
    prepared: &PreparedResume,
    app: &mut AppState,
    deps: &PersistenceCommandDeps<'_>,
    current_session_id: SessionId,
    outgoing_status: SessionStatus,
    source_plan: Option<SavedPlanId>,
) -> Result<bool> {
    let session_id = prepared.snapshot.summary.id;
    let selection = crate::storage::SessionRunSelection::new(
        &prepared.selection.provider,
        &prepared.selection.model,
        prepared.selection.reasoning,
    );
    let outcome = deps
        .storage
        .switch_active_session_with_selection(
            current_session_id,
            session_id,
            deps.project_root,
            outgoing_status,
            &selection,
            source_plan,
        )
        .await?;
    let error = match outcome {
        ResumeSessionOutcome::Resumed => None,
        ResumeSessionOutcome::NotFound => Some(format!("No session #{session_id}.")),
        ResumeSessionOutcome::DifferentProject => Some(format!(
            "Session #{session_id} belongs to a different project; resume it from there."
        )),
        ResumeSessionOutcome::Live => Some(format!(
            "Session #{session_id} is live in another bonsai process."
        )),
    };
    if let Some(error) = error {
        push_command_message(app, CommandOutputKind::Error, &error);
        return Ok(false);
    }
    if let Err(error) = deps
        .storage
        .retire_clean_lifecycle_session(current_session_id)
        .await
    {
        tracing::warn!(%error, "Failed to retire outgoing lifecycle session");
    }
    Ok(true)
}

impl PreparedAgent {
    async fn install(
        self,
        app: &mut AppState,
        deps: &PersistenceCommandDeps<'_>,
        snapshot: &crate::storage::SessionSnapshot,
    ) {
        let session_id = snapshot.summary.id;
        let mut agent = deps.agent.lock().await;
        agent.set_provider(
            self.provider,
            self.context_sizes.effective() as usize,
            self.prompt_estimator,
            self.model_identity,
        );
        agent.set_context_sizes(self.context_sizes);
        agent.set_conversation_cache_key(&self.conversation_cache_key);
        agent.set_project_info_provider(self.project_info_provider);
        if let Some(service) = agent.interaction() {
            service.clear_session_rules();
        }
        agent.set_execution_lane(crate::agent::ExecutionLane::parent(session_id.to_string()));
        crate::persistence::restore_agent_state(&mut agent, snapshot).await;
        if let Err(error) = agent.goal.bind(deps.storage.clone(), session_id).await {
            tracing::error!(%error, "failed to restore session goal");
        }
        if !self.lost_terminal_ids.is_empty() {
            agent.push_user_context_note(&lost_terminals_note(&self.lost_terminal_ids));
        }
        app.latest_context_report = Some(agent.context_report());
        app.refresh_agent_mirrors(&agent);
    }
}

fn lost_terminals_note(ids: &[String]) -> String {
    crate::tool::wrap_untrusted_content(
        "terminal:resume",
        &format!(
            "Interactive terminal{} {} {} lost because PTY processes are process-local and cannot survive a Bonsai restart. Start the command again if it is still needed.",
            if ids.len() == 1 { "" } else { "s" },
            ids.join(", "),
            if ids.len() == 1 { "was" } else { "were" },
        ),
    )
}

fn project_resumed_canvas(
    app: &mut AppState,
    transcript: TranscriptModel,
    plan: crate::plan::PlanDoc,
    todos: Vec<crate::todo::TodoItem>,
    selection: &ProviderRunSelection,
    saved_plan_id: Option<SavedPlanId>,
) {
    app.transcript = transcript;
    app.reset_next_execution_group_id();
    app.plan = plan;
    app.plan_run.split_goal = false;
    app.todo = todos;
    app.provider = selection.provider.clone();
    app.model = selection.model.clone();
    app.reasoning = selection.reasoning;
    app.session.saved_plan_id = saved_plan_id;
    app.task_state = TaskState::Idle;
    app.focus = Focus::Input;
    app.modal = None;
    app.modal_ui.modal_return_focus = None;
    app.selection.transcript = None;
    app.selection.transcript_focus = None;
    app.selection.group_tool = None;
    app.stream.expanded_execution_groups.clear();
    app.stream.active_execution_group_id = None;
    app.activity.active_tools.clear();
    app.activity.phase = None;
    app.clear_run_timer();
    app.scroll.transcript_autoscroll = true;
    app.scroll.scroll_transcript_focus_into_view = false;
    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
}

fn log_resume(
    summary: &crate::storage::SessionSummary,
    selection: &ProviderRunSelection,
    context_window: usize,
) {
    // Correlate this process log with the durable session and installed model.
    tracing::info!(target: "bonsai::session", session_id = %summary.id,
        stored_provider = %summary.provider_id, stored_model = %summary.model,
        stored_reasoning = %summary.reasoning.label(), installed_provider = %selection.provider,
        installed_model = %selection.model, installed_reasoning = %selection.reasoning.label(),
        context_window, "session attached to this process log");
}

fn reconcile_self_review_tool_calls(
    items: &mut [TranscriptItem],
    runs: &[crate::self_review::SelfReviewRunRecord],
) {
    let runs = runs
        .iter()
        .filter_map(|run| Some((run.tool_call_id.as_deref()?, run)))
        .collect::<std::collections::HashMap<_, _>>();
    if runs.is_empty() {
        return;
    }
    for item in items {
        let tools = match &mut *item {
            TranscriptItem::ToolActivity(activity) => std::slice::from_mut(activity),
            TranscriptItem::ExecutionGroup(group) => group.tools.as_mut_slice(),
            _ => continue,
        };
        for activity in tools.iter_mut() {
            let Some(run) = runs.get(activity.id.as_str()) else {
                continue;
            };
            activity.status = match run.status {
                crate::self_review::SelfReviewRunStatus::Running => ToolStatus::Running,
                crate::self_review::SelfReviewRunStatus::Succeeded => ToolStatus::Succeeded,
                crate::self_review::SelfReviewRunStatus::Failed
                | crate::self_review::SelfReviewRunStatus::TimedOut => ToolStatus::Failed,
                crate::self_review::SelfReviewRunStatus::Cancelled
                | crate::self_review::SelfReviewRunStatus::ParentInterrupted => {
                    ToolStatus::Interrupted
                }
            };
            if let Some(result) = &run.result {
                activity.result = Some(result.clone());
            }
            if run.status.is_terminal() {
                activity.finished_at.get_or_insert_with(Instant::now);
                let reviewer_duration_ms =
                    i64::try_from(run.reviewer_duration_ms).unwrap_or(i64::MAX);
                activity
                    .timing
                    .finish(run.started_at_ms.saturating_add(reviewer_duration_ms));
            }
        }
        if let TranscriptItem::ExecutionGroup(group) = &mut *item
            && group
                .tools
                .iter()
                .all(|activity| !matches!(activity.status, ToolStatus::Running))
        {
            group.finished_at.get_or_insert_with(Instant::now);
        }
    }
}

pub(in crate::tui::run) fn normalize_lost_interactive_terminals(
    items: &mut [TranscriptItem],
) -> Vec<String> {
    let mut lost = Vec::new();
    for item in items {
        match item {
            TranscriptItem::ToolActivity(activity) => {
                if let Some(id) = normalize_lost_terminal(activity) {
                    lost.push(id);
                }
            }
            TranscriptItem::ExecutionGroup(group) => {
                for activity in &mut group.tools {
                    if let Some(id) = normalize_lost_terminal(activity) {
                        lost.push(id);
                    }
                }
                if group
                    .tools
                    .iter()
                    .all(|activity| !matches!(activity.status, ToolStatus::Running))
                {
                    group.finished_at.get_or_insert_with(Instant::now);
                }
            }
            _ => {}
        }
    }
    lost
}

fn normalize_lost_terminal(activity: &mut ToolActivity) -> Option<String> {
    if !matches!(activity.status, ToolStatus::Running)
        || activity.name != "bash"
        || !serde_json::from_str::<serde_json::Value>(&activity.arguments)
            .ok()
            .and_then(|args| args.get("interactive").and_then(serde_json::Value::as_bool))
            .unwrap_or(false)
    {
        return None;
    }
    let terminal_id = activity
        .result
        .as_deref()
        .and_then(|result| {
            result
                .split_whitespace()
                .find(|word| word.starts_with("pty-"))
        })
        .map(|word| word.trim_end_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-'))
        .unwrap_or("interactive terminal")
        .to_string();
    activity.status = ToolStatus::Failed;
    activity.finished_at = Some(Instant::now());
    activity.timing.finish(crate::util::time::now_ms());
    activity.result = Some(
        "Interactive terminal lost: PTY processes are process-local and cannot be reattached after Bonsai restarts. Start the command again if it is still needed."
            .to_string(),
    );
    Some(terminal_id)
}

pub(in crate::tui::run) async fn rotate_persisted_session(
    storage: &Storage,
    current_session_id: SessionId,
    project_root: &std::path::Path,
    app: &AppState,
    boundary: Option<&crate::episode::Episode>,
    initial_plan: Option<&crate::storage::SavedPlanSnapshot>,
) -> Result<(SessionId, String)> {
    let selection =
        crate::storage::SessionRunSelection::new(&app.provider, &app.model, app.reasoning);
    storage
        .rotate_lifecycle_session(
            current_session_id,
            project_root,
            &app.workspace.project_root,
            &selection,
            crate::storage::SessionExit {
                status: terminal_session_status(&app.session.status),
                reason: app.session.terminal_reason,
                boundary,
            },
            initial_plan,
        )
        .await
}

/// Reset live ownership only after the replacement has committed.
pub(in crate::tui::run) async fn install_rotated_agent(
    agent: &mut Agent,
    storage: &Storage,
    next_id: SessionId,
    cache_key: &str,
) {
    agent.clear().await;
    agent.clear_episodes_for_session_rotation();
    if let Some(service) = agent.interaction() {
        service.clear_session_rules();
    }
    agent.set_conversation_cache_key(cache_key);
    agent.set_execution_lane(crate::agent::ExecutionLane::parent(next_id.to_string()));
    if let Err(error) = agent.goal.bind(storage.clone(), next_id).await {
        tracing::error!(%error, "failed to attach new session goal");
    }
}

pub(in crate::tui::run) fn terminal_session_status(status: &SessionStatus) -> SessionStatus {
    match status {
        SessionStatus::Active => SessionStatus::Completed,
        status => status.clone(),
    }
}

pub(in crate::tui) async fn refresh_session_completion_choices(
    app: &mut AppState,
    storage: &Storage,
    project_root: &Path,
    current_session_id: SessionId,
) {
    match storage.recent_sessions_for_project(project_root, 20).await {
        Ok(sessions) => {
            app.choices.session_choices = sessions
                .into_iter()
                .filter(|session| session.id != current_session_id)
                .collect();
            app.recompute_completion();
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to refresh session completions");
        }
    }
}

pub(in crate::tui::run) async fn set_session_identity_or_default(
    app: &mut AppState,
    storage: &Storage,
    session_id: SessionId,
    project_root: &Path,
) {
    match storage.session_summary(session_id).await {
        Ok(Some(summary)) => {
            app.set_session_identity(session_id, summary.name, summary.summary);
        }
        Ok(None) => {
            app.set_session_identity(
                session_id,
                project_session_name(project_root),
                String::new(),
            );
        }
        Err(err) => {
            tracing::warn!(
                session_id = %session_id,
                error = %err,
                "failed to load session summary for identity"
            );
            app.set_session_identity(
                session_id,
                project_session_name(project_root),
                String::new(),
            );
        }
    }
}

fn project_session_name(project_root: &Path) -> String {
    project_root
        .file_name()
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|| project_root.to_string_lossy().to_string())
}

pub(in crate::tui::run) fn format_interrupted_sessions(
    sessions: &[crate::storage::SessionSummary],
) -> String {
    // Single line: this renders in the composer meta row / header pill, where a
    // newline would split the banner.
    if sessions.len() == 1 {
        "Interrupted session found. Use /resume to bring it back.".to_string()
    } else {
        "Interrupted sessions found. Use /resume to bring back the latest one.".to_string()
    }
}

pub(in crate::tui::run) fn cached_model_signature(
    session: &SessionStore,
    catalog: &crate::model_catalog::ModelCatalog,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    catalog.live_availability_snapshot().hash(&mut hasher);
    catalog.models_dev_revision().hash(&mut hasher);
    session.current_kind_id().hash(&mut hasher);
    session.providers.len().hash(&mut hasher);
    let mut provider_ids = session.providers.keys().collect::<Vec<_>>();
    provider_ids.sort();
    for provider_id in provider_ids {
        provider_id.hash(&mut hasher);
        if let Some(provider) = session.providers.get(provider_id) {
            provider.api_key.trim().is_empty().hash(&mut hasher);
            provider.account_id.trim().is_empty().hash(&mut hasher);
            provider.base_url.trim().is_empty().hash(&mut hasher);
            provider.model.hash(&mut hasher);
            provider.reasoning.hash(&mut hasher);
            let mut model_reasoning = provider.model_reasoning.iter().collect::<Vec<_>>();
            model_reasoning.sort_by_key(|(model, _)| *model);
            for (model, reasoning) in model_reasoning {
                model.hash(&mut hasher);
                reasoning.hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_cache_signature_changes_after_models_dev_refresh() {
        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let session = SessionStore::default();
        let before = cached_model_signature(&session, &catalog);

        catalog.replace_models_dev_metadata(Default::default());

        assert_ne!(cached_model_signature(&session, &catalog), before);
    }

    #[tokio::test]
    async fn unsaved_result_notice_on_terminal_resume_tracks_only_the_latest_attempt() {
        use crate::storage::{TaskOutcome, TaskTerminalReason, TaskTerminalReasonCode};
        let db = crate::storage::test_utils::TestStorage::new().await;
        let id = db.start_session().await;
        let summary = async || db.storage.session_summary(id).await.unwrap().unwrap();
        let normal = resume_notice(&summary().await);
        let task = db
            .storage
            .start_task_run(id, None, "Private prompt")
            .await
            .unwrap();
        let reason = TaskTerminalReason::new(
            TaskTerminalReasonCode::ExecutionFailure,
            TaskTerminalReason::RESULT_NOT_SAVED,
        );
        db.storage
            .finish_task_run(task.id, TaskOutcome::Failed, Some(&reason))
            .await
            .unwrap();
        let restored = summary().await;
        assert_eq!(
            resume_notice(&restored),
            "Last result unsaved. Check files."
        );
        let task = db
            .storage
            .start_task_run(id, None, "Next request")
            .await
            .unwrap();
        db.storage
            .finish_task_run(task.id, TaskOutcome::Succeeded, None)
            .await
            .unwrap();
        assert_eq!(resume_notice(&summary().await), normal);
    }

    #[test]
    fn resumed_self_review_card_uses_durable_terminal_outcome() {
        let now = Instant::now();
        let mut group = crate::tui::app::ExecutionGroup::new(1, now);
        group.tools.push(ToolActivity::new(
            "self-review-42".to_string(),
            "agent".to_string(),
            r#"{"agent":"self-review"}"#.to_string(),
            now,
        ));
        let mut items = vec![TranscriptItem::ExecutionGroup(group)];
        let runs = vec![crate::self_review::SelfReviewRunRecord {
            tool_call_id: Some("self-review-42".to_string()),
            started_at_ms: 42,
            mode: crate::self_review::SelfReviewMode::On,
            scope: crate::self_review::SelfReviewScope::Scoped,
            diff_line_count: 12,
            reviewer_duration_ms: 7,
            reviewer_prompt_tokens: 100,
            reviewer_completion_tokens: 20,
            reviewer_cost_micros: Some(3),
            status: crate::self_review::SelfReviewRunStatus::Succeeded,
            result: Some("Major: persisted finding".to_string()),
            findings: crate::self_review::SelfReviewFindingCounts {
                major: 1,
                ..Default::default()
            },
            disposition: Some(crate::self_review::SelfReviewDisposition::Fixed),
        }];

        reconcile_self_review_tool_calls(&mut items, &runs);

        let TranscriptItem::ExecutionGroup(group) = &items[0] else {
            panic!("execution group should remain grouped");
        };
        assert!(group.finished_at.is_some());
        assert_eq!(group.tools[0].status, ToolStatus::Succeeded);
        assert_eq!(
            group.tools[0].result.as_deref(),
            Some("Major: persisted finding")
        );
        assert!(group.tools[0].finished_at.is_some());
        assert_eq!(group.tools[0].timing.finished_at_ms, Some(49));
    }

    #[test]
    fn resumed_abandoned_self_review_card_is_interrupted_not_failed_null() {
        let now = Instant::now();
        let mut items = vec![TranscriptItem::ToolActivity(ToolActivity::new(
            "self-review-43".to_string(),
            "agent".to_string(),
            r#"{"agent":"self-review"}"#.to_string(),
            now,
        ))];
        let mut runs = vec![crate::self_review::SelfReviewRunRecord {
            tool_call_id: Some("self-review-43".to_string()),
            started_at_ms: 43,
            mode: crate::self_review::SelfReviewMode::Auto,
            scope: crate::self_review::SelfReviewScope::Scoped,
            diff_line_count: 4,
            reviewer_duration_ms: 0,
            reviewer_prompt_tokens: 0,
            reviewer_completion_tokens: 0,
            reviewer_cost_micros: Some(0),
            status: crate::self_review::SelfReviewRunStatus::Running,
            result: None,
            findings: Default::default(),
            disposition: None,
        }];
        crate::self_review::reconcile_abandoned_runs(&mut runs);

        reconcile_self_review_tool_calls(&mut items, &runs);

        let TranscriptItem::ToolActivity(activity) = &items[0] else {
            panic!("self-review card should remain a tool activity");
        };
        assert_eq!(activity.status, ToolStatus::Interrupted);
        assert_eq!(
            activity.result.as_deref(),
            Some("Reviewer subagent interrupted before its terminal outcome was persisted.")
        );
        assert!(activity.finished_at.is_some());
        assert_eq!(activity.timing.finished_at_ms, Some(43));
        assert_eq!(
            runs[0].status,
            crate::self_review::SelfReviewRunStatus::ParentInterrupted
        );
    }
}

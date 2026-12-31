//! Saved-plan library operations and canvas transitions.

use super::*;
use crate::tui::event::{CoreAction, ModalAction, PickerAction};

#[derive(Debug, Clone, Copy)]
pub(in crate::tui) struct ReviewCanvasPreflightDeps<'a> {
    storage: &'a Storage,
    current_session_id: SessionId,
    plan_store: &'a SharedPlanStore,
}

impl<'a> ReviewCanvasPreflightDeps<'a> {
    pub(in crate::tui) const fn new(
        storage: &'a Storage,
        current_session_id: SessionId,
        plan_store: &'a SharedPlanStore,
    ) -> Self {
        Self {
            storage,
            current_session_id,
            plan_store,
        }
    }
}

pub(super) async fn export_current_plan(
    app: &mut AppState,
    project_root: &Path,
    raw_path: &str,
) -> Result<()> {
    if !matches!(app.view, View::Plan) {
        anyhow::bail!(
            "Use /export session to save this chat. To export a plan, switch to Plan view first."
        );
    }
    if app.plan.is_empty() {
        anyhow::bail!("Cannot export an empty plan. Add a title, section, or task first.");
    }

    let relative_path = validate_export_path(raw_path)?;
    let display_path = crate::util::paths::shown(&relative_path)
        .display()
        .to_string();
    let canonical_root = project_root
        .canonicalize()
        .with_context(|| format!("Failed to canonicalize workdir: {}", project_root.display()))?;
    let path = project_root.join(&relative_path);
    if path.exists() {
        anyhow::bail!("Export target already exists: {display_path}");
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("Failed to create export directory: {}", parent.display()))?;
        let canonical_parent = parent.canonicalize().with_context(|| {
            format!(
                "Failed to canonicalize export directory: {}",
                parent.display()
            )
        })?;
        if !canonical_parent.starts_with(&canonical_root) {
            anyhow::bail!("Export path must stay inside the workdir.");
        }
    }

    let mut markdown = app.plan.to_markdown();
    markdown.push('\n');
    tokio::fs::write(&path, markdown)
        .await
        .with_context(|| format!("Failed to export plan to {display_path}"))?;
    push_transient_notice(app, &format!("Exported plan to {display_path}."));
    Ok(())
}

fn validate_export_path(raw_path: &str) -> Result<std::path::PathBuf> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Usage: /export <path>");
    }

    let path = std::path::Path::new(trimmed);
    if path.is_absolute() {
        anyhow::bail!("Export path must be relative to the workdir.");
    }

    let mut clean = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => clean.push(part),
            std::path::Component::CurDir => {}
            _ => anyhow::bail!("Export path must stay inside the workdir."),
        }
    }

    if clean.as_os_str().is_empty() {
        anyhow::bail!("Usage: /export <path>");
    }
    if trimmed.ends_with(std::path::MAIN_SEPARATOR) || trimmed.ends_with('/') {
        anyhow::bail!("Export path must name a file.");
    }
    Ok(clean)
}

pub(super) async fn save_current_plan(
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
) -> Result<()> {
    validate_plan_for_save(&app.plan)?;
    let saved = save_plan_to_library(
        &app.plan,
        deps.storage,
        *state.current_session_id,
        app.session.saved_plan_id,
        app.workspace.branch.as_deref(),
    )
    .await?;
    app.reduce(AppAction::Picker(PickerAction::SetActiveSavedPlan(Some(
        saved.id,
    ))));
    push_transient_notice(app, &format!("Saved plan #{}: {}.", saved.id, saved.title));
    Ok(())
}

/// Freeze a canvas snapshot in the saved-plan library after the caller applies
/// the validation policy appropriate to its surface.
async fn save_plan_to_library(
    plan: &crate::plan::PlanDoc,
    storage: &Storage,
    current_session_id: SessionId,
    saved_plan_id: Option<crate::storage::SavedPlanId>,
    branch: Option<&str>,
) -> Result<crate::storage::SavedPlanSummary> {
    storage
        .save_plan_to_library(current_session_id, saved_plan_id, plan, branch)
        .await
        .map_err(|error| {
            // Callers display the entire error chain. Keep validation guidance
            // while excluding database details from the saved transcript.
            if error.is::<sqlx::Error>() {
                anyhow::anyhow!(
                    "Plan save unconfirmed. Your edits remain on the canvas. Check /plans and run /doctor."
                )
            } else {
                error
            }
        })
}

fn validate_plan_for_save(plan: &crate::plan::PlanDoc) -> Result<()> {
    if plan.title.trim().is_empty() {
        anyhow::bail!("Cannot save an untitled plan. Add a plan title first.");
    }
    if plan.sections.is_empty()
        && plan.questions.is_empty()
        && plan.tasks.is_empty()
        && plan.phases.is_empty()
        && plan.findings.is_empty()
    {
        anyhow::bail!("Cannot save an empty plan. Add plan content first.");
    }
    Ok(())
}

fn transition_plan_snapshot(plan: &crate::plan::PlanDoc) -> Result<crate::plan::PlanDoc> {
    let mut snapshot = plan.clone();
    if snapshot.title.trim().is_empty() {
        let title = transition_plan_title(&snapshot);
        snapshot.edit().set_title_checked(&title)?;
    }
    Ok(snapshot)
}

fn transition_plan_title(plan: &crate::plan::PlanDoc) -> String {
    plan.sections
        .iter()
        .find_map(|section| {
            derive_session_title(&section.heading).or_else(|| derive_session_title(&section.body))
        })
        .or_else(|| {
            plan.questions
                .iter()
                .find_map(|question| derive_session_title(question))
        })
        .or_else(|| {
            plan.tasks
                .iter()
                .find_map(|task| derive_session_title(&task.text))
        })
        .or_else(|| {
            plan.phases.iter().find_map(|phase| {
                derive_session_title(&phase.name).or_else(|| {
                    phase
                        .tasks
                        .iter()
                        .find_map(|task| derive_session_title(&task.text))
                })
            })
        })
        .or_else(|| {
            plan.findings.iter().find_map(|finding| {
                derive_session_title(&finding.issue)
                    .or_else(|| derive_session_title(&finding.required_fix))
            })
        })
        .unwrap_or_else(|| "Untitled plan".to_string())
}

/// `/discard` — throw away the canvas plan. An unsaved canvas is cleared
/// immediately (nothing was persisted); when the plan is linked to a saved
/// library record, a confirm modal is opened first because deleting that record
/// is irreversible. Refused mid-run so it can't delete the saved record a
/// running implementation is linked to (`mark_started_saved_plan`).
pub(super) async fn discard_current_plan(
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
) -> Result<()> {
    if app.task_state.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Status,
            "Finish or cancel the current run before discarding the plan.",
        );
        return Ok(());
    }
    if app.plan.is_empty() {
        push_command_message(
            app,
            CommandOutputKind::Status,
            "No plan on the canvas to discard.",
        );
        return Ok(());
    }
    if let Some(saved_plan_id) = app.session.saved_plan_id {
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            ModalKind::Confirm(crate::tui::event::ConfirmModal::PlanDiscard {
                saved_plan_id,
                title: app.plan.title.clone(),
            }),
        )));
        return Ok(());
    }
    clear_canvas_plan(app, &deps.plan_store).await;
    push_transient_notice(app, "Plan discarded.");
    Ok(())
}

/// `/new-plan` — reset the plan canvas to a fresh, empty `PlanDoc` while
/// keeping the conversation transcript and context window intact (unlike
/// `/new`, which rotates the whole session). Always clears the canvas and
/// unbinds any saved-plan association; never deletes the saved library record,
/// so a linked plan can be re-opened from `/plans` later. Refused mid-run so a
/// live implementation can't lose its canvas out from under it.
pub(super) async fn new_plan(app: &mut AppState, plan_store: &SharedPlanStore) {
    if app.task_state.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Status,
            "Finish or cancel the current run before starting a new plan.",
        );
        return;
    }
    clear_canvas_plan(app, plan_store).await;
    push_transient_notice(app, "Plan canvas cleared. Chat kept.");
}

/// Clear the working plan from the canvas: empty the shared plan store, mirror it
/// into `app.plan`, and drop any saved-plan association. Mirrors the `/new` flow's
/// clear; the periodic snapshot flush re-persists the emptied
/// plan via its signature diff, so no manual signature reset is needed here.
pub(in crate::tui) async fn clear_canvas_plan(app: &mut AppState, plan_store: &SharedPlanStore) {
    {
        let mut plan = plan_store.lock().await;
        plan.edit().clear();
        app.plan = plan.clone();
        app.plan_run.split_goal = false;
    }
    app.reduce(AppAction::Picker(PickerAction::SetActiveSavedPlan(None)));
}

/// Protect the current canvas before replacing it for a planning continuation.
/// A non-empty canvas is saved with the same validation and upsert policy as
/// `/save`; only a successful save may clear the shared canvas and its binding.
pub(in crate::tui) async fn protect_canvas_before_new_plan(
    app: &mut AppState,
    storage: &Storage,
    current_session_id: SessionId,
    plan_store: &SharedPlanStore,
) -> Result<()> {
    protect_canvas_before_transition(
        app,
        storage,
        current_session_id,
        plan_store,
        "before starting a new plan",
    )
    .await
}

/// Archive and clear the working canvas after review seeding confirms a real
/// diff. Validation or persistence failures leave the canvas and saved-plan
/// binding intact so the reviewer is never started against partial state.
pub(in crate::tui) async fn protect_canvas_before_review(
    app: &mut AppState,
    deps: ReviewCanvasPreflightDeps<'_>,
) -> Result<()> {
    protect_canvas_before_transition(
        app,
        deps.storage,
        deps.current_session_id,
        deps.plan_store,
        "before starting review",
    )
    .await
}

async fn protect_canvas_before_transition(
    app: &mut AppState,
    storage: &Storage,
    current_session_id: SessionId,
    plan_store: &SharedPlanStore,
    notice_context: &str,
) -> Result<()> {
    let plan = plan_store.lock().await.clone();
    app.plan = plan.clone();
    if !plan.is_empty() {
        let snapshot = transition_plan_snapshot(&plan)?;
        let saved = save_plan_to_library(
            &snapshot,
            storage,
            current_session_id,
            app.session.saved_plan_id,
            app.workspace.branch.as_deref(),
        )
        .await?;
        app.reduce(AppAction::Picker(PickerAction::SetActiveSavedPlan(Some(
            saved.id,
        ))));
        push_transient_notice(app, &format!("Saved plan #{} {notice_context}.", saved.id));
    }
    clear_canvas_plan(app, plan_store).await;
    Ok(())
}

fn ensure_plan_open_is_idle(app: &AppState) -> Result<()> {
    anyhow::ensure!(
        !app.task_state.is_busy(),
        "Wait for the current task to finish before opening a saved plan."
    );
    anyhow::ensure!(
        app.queue.queued_inputs.is_empty() && app.queue.deferred_commands.is_empty(),
        "Finish or cancel queued work before opening a saved plan."
    );
    Ok(())
}

pub(in crate::tui) async fn open_saved_plan(
    plan: crate::storage::SavedPlanSummary,
    mode: PlanOpenMode,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
) -> Result<()> {
    match mode {
        PlanOpenMode::CleanContext => open_saved_plan_clean(plan.id, app, deps, state).await,
        PlanOpenMode::ResumeSourceSession => {
            let plan_id = plan.id;
            // The saved snapshot outlives its source session; without one the
            // clean-context open is the only meaningful way in.
            let Some(source_session_id) = plan.source_session_id else {
                push_command_message(
                    app,
                    CommandOutputKind::Status,
                    "The plan's source session no longer exists; opening with a clean context.",
                );
                return open_saved_plan_clean(plan_id, app, deps, state).await;
            };
            ensure_plan_open_is_idle(app)?;
            let agent = deps.agent.clone();
            resume_session_inner(
                source_session_id,
                app,
                deps,
                state,
                OtherCheckout::Refuse,
                Some(plan_id),
            )
            .await?;
            // Resume reports normal refusals in chat and returns Ok. Keep
            // the outgoing persona unless the selected session took over.
            if *state.current_session_id != source_session_id
                || app.session.id != Some(source_session_id)
            {
                return Ok(());
            }
            app.reduce(AppAction::Picker(PickerAction::SetActiveSavedPlan(Some(
                plan_id,
            ))));
            app.reduce(AppAction::Core(CoreAction::SetView(View::Plan)));
            {
                let mut agent = agent.lock().await;
                agent.set_mode(AgentMode::Planning);
                app.latest_context_report = Some(agent.context_report());
            }
            Ok(())
        }
    }
}

pub(in crate::tui::run) async fn open_saved_plan_clean(
    plan_id: SavedPlanId,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
) -> Result<()> {
    ensure_plan_open_is_idle(app)?;
    let open_failed = || {
        anyhow::anyhow!(
            "Could not open this plan. Keep this session open, check /plans and run /doctor."
        )
    };
    let Some(snapshot) = deps
        .storage
        .saved_plan_for_project(deps.project_root, plan_id)
        .await
        .map_err(|_| open_failed())?
    else {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("No saved plan #{plan_id}."),
        );
        return Ok(());
    };
    let mut agent = deps.agent.lock().await;
    anyhow::ensure!(
        !agent.has_active_subagent_runs(),
        "Wait for running subagents to finish or cancel them before opening a saved plan."
    );
    let boundary = persist_before_session_rotation(
        deps.storage,
        *state.current_session_id,
        app,
        &mut agent,
        state.signatures,
    )
    .await
    .map_err(|_| anyhow::anyhow!(UiError::session_save_reason()))?;
    let (next_id, cache_key) = rotate_persisted_session(
        deps.storage,
        *state.current_session_id,
        deps.project_root,
        app,
        boundary.as_ref(),
        Some(&snapshot),
    )
    .await
    .map_err(|_| open_failed())?;

    // The rotation committed the plan, heartbeat and recovery link together.
    *state.current_session_id = next_id;
    *deps.active_session_id.lock().await = Some(next_id);
    install_rotated_agent(&mut agent, deps.storage, next_id, &cache_key).await;
    agent.set_mode(AgentMode::Planning);
    set_session_identity_or_default(app, deps.storage, next_id, deps.project_root).await;
    app.latest_context_report = Some(agent.context_report());
    app.refresh_agent_mirrors(&agent);
    drop(agent);
    deps.todo_store.lock().await.clear();
    *deps.plan_store.lock().await = snapshot.plan.clone();
    app.transcript.clear();
    app.todo.clear();
    app.plan = snapshot.plan;
    app.plan_run.split_goal = false;
    reset_saved_plan_view(app, snapshot.summary.id);
    // The plan is already durable. A periodic flush should only write edits.
    state.signatures.reset();
    state.signatures.plan = plan_signature(&app.plan);
    refresh_session_completion_choices(app, deps.storage, deps.project_root, next_id).await;
    Ok(())
}

fn reset_saved_plan_view(app: &mut AppState, plan_id: SavedPlanId) {
    app.task_state = TaskState::Idle;
    app.reduce(AppAction::Core(CoreAction::SetView(View::Plan)));
    app.focus = Focus::Input;
    app.modal = None;
    app.modal_ui.modal_return_focus = None;
    app.selection.transcript = None;
    app.selection.transcript_focus = None;
    app.selection.group_tool = None;
    app.stream.expanded_execution_groups.clear();
    app.stream.active_execution_group_id = None;
    app.reset_next_execution_group_id();
    app.activity.active_tools.clear();
    app.activity.phase = None;
    app.clear_run_timer();
    app.scroll.transcript_autoscroll = true;
    app.scroll.scroll_transcript_focus_into_view = false;
    app.scroll.plan_scroll = 0;
    app.reduce(AppAction::Picker(PickerAction::SetActiveSavedPlan(Some(
        plan_id,
    ))));
}

pub(in crate::tui) async fn delete_saved_plan_from_picker(
    app: &mut AppState,
    storage: &Storage,
    project_root: &Path,
    plan: crate::storage::SavedPlanSummary,
) -> Result<()> {
    let deleted = storage.delete_saved_plan(plan.id).await?;
    if app.session.saved_plan_id == Some(plan.id) {
        app.reduce(AppAction::Picker(PickerAction::SetActiveSavedPlan(None)));
    }
    let plans = storage.saved_plans_for_project(project_root, 100).await?;
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::PlanPicker {
            plans,
            query: String::new(),
            cursor: 0,
        },
    ))));
    if deleted {
        push_command_message(
            app,
            CommandOutputKind::Status,
            &format!("Deleted saved plan #{}.", plan.id),
        );
    } else {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("No saved plan #{}.", plan.id),
        );
    }
    Ok(())
}

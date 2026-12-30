//! Settings runtime actions.

use super::*;
use crate::tui::event::{CoreAction, EffectAction, ModalAction, ModalControlAction};

/// Advances the highlighted mode-picker row by `delta` and applies the new
/// value. The runtime handler runs before the reducer, so the row is cycled
/// here rather than waiting for the reducer's own `cycled()`.
pub(super) async fn cycle_mode_picker(
    app: &mut AppState,
    tasks: &TaskController,
    deps: &RuntimeActionDeps,
    delta: i16,
) {
    // The runtime handler runs before the reducer, so the reducer's
    // `cycled()` mutation would be wasted — the handler would read the
    // *old* `current` and re-apply the same label. Advance `current`
    // in place here, then dispatch the resolved label through the
    // shared holder. Mirrors the `CycleApprovalLevel` pattern.
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModePicker { rows, cursor })) =
        &mut app.modal
    else {
        return;
    };
    let Some(row) = rows.get_mut(*cursor) else {
        return;
    };
    *row = row.clone().cycled(delta);
    let (axis, label) = match &rows[*cursor] {
        crate::tui::event::ModeRow::Value {
            axis,
            values,
            current,
            ..
        } => (*axis, values.get(*current).copied().unwrap_or("")),
        crate::tui::event::ModeRow::Header(_) => return,
    };
    apply_mode_picker_axis(app, axis, label, &deps.yolo_mode, &deps.storage).await;
    app.refresh_mode_picker_rows();
    if axis == crate::tui::event::ModeAxisId::SelfReview
        && let Some(mode) = crate::self_review::SelfReviewMode::parse(label)
        && !tasks.is_busy()
    {
        deps.agent.lock().await.set_self_review_mode(mode);
    }
}

/// Toggles the sandbox setting under the cursor in the sandbox status modal.
pub(super) async fn toggle_sandbox_row(app: &mut AppState, storage: &Storage) {
    let Some(ModalKind::Manager(crate::tui::event::ManagerModal::SandboxStatus { cursor })) =
        &app.modal
    else {
        return;
    };
    let cursor = *cursor;
    let Some(sandbox) = &app.sandbox else {
        return;
    };
    let sandbox = sandbox.clone();
    match cursor {
        0 => {
            let enable = !sandbox.is_enabled();
            if enable && !sandbox.backend().is_available() {
                push_command_message(
                    app,
                    CommandOutputKind::Error,
                    &crate::commands::sandbox_unavailable_message(),
                );
            } else {
                sandbox.set_enabled(enable);
                persist_sandbox_enabled(app, storage, enable).await;
            }
        }
        1 => {
            let mode = sandbox.network_mode().next();
            sandbox.set_network_mode(mode);
            persist_sandbox_network(app, storage, mode).await;
        }
        _ => {}
    }
}

/// Apply a `/mode` cycle on a posture axis. The reducer has already mutated
/// the picker's local `current` index; this dispatches the resolved label
/// through the shared holder so the next shell spawn / next prompt sees the
/// change. Successful picker-only switches stay out of the transcript; invalid
/// backend states still surface as errors.
pub(super) async fn apply_mode_picker_axis(
    app: &mut AppState,
    axis: crate::tui::event::ModeAxisId,
    label: &str,
    yolo_mode: &crate::yolo::YoloMode,
    storage: &crate::storage::Storage,
) {
    match axis {
        crate::tui::event::ModeAxisId::Autonomy => {
            let Some(level) = crate::tool::ApprovalLevel::parse(label) else {
                return;
            };
            yolo_mode.set_level(level);
            app.reduce(crate::tui::event::AppAction::Core(
                CoreAction::SetApprovalLevel(level),
            ));
            persist_approval_level(app, storage, level).await;
        }
        crate::tui::event::ModeAxisId::SelfReview => {
            let Some(mode) = crate::self_review::SelfReviewMode::parse(label) else {
                return;
            };
            app.modes.self_review_mode = mode;
        }
        crate::tui::event::ModeAxisId::SandboxConfinement => {
            let Some(sandbox) = app.sandbox.clone() else {
                return;
            };
            let enable = match label {
                "on" => true,
                "off" => false,
                _ => return,
            };
            if enable && !sandbox.backend().is_available() {
                push_command_message(
                    app,
                    crate::tui::event::CommandOutputKind::Error,
                    &crate::commands::sandbox_unavailable_message(),
                );
                return;
            }
            sandbox.set_enabled(enable);
            persist_sandbox_enabled(app, storage, enable).await;
        }
        crate::tui::event::ModeAxisId::SandboxNetwork => {
            let Some(sandbox) = app.sandbox.clone() else {
                return;
            };
            let Some(mode) = crate::sandbox::NetworkMode::parse(label) else {
                return;
            };
            // Mirror the confinement guard: a network deny on a backend that
            // can't enforce it would store a flag the spawn path ignores, so
            // refuse instead.
            if mode != crate::sandbox::NetworkMode::Allow && !sandbox.backend().is_available() {
                push_command_message(
                    app,
                    crate::tui::event::CommandOutputKind::Error,
                    &crate::commands::sandbox_unavailable_message(),
                );
                return;
            }
            sandbox.set_network_mode(mode);
            persist_sandbox_network(app, storage, mode).await;
        }
    }
}

pub(super) async fn persist_approval_level(
    app: &mut AppState,
    storage: &crate::storage::Storage,
    level: crate::tool::ApprovalLevel,
) {
    if let Err(error) = storage.set_approval_level(level).await {
        push_command_message(
            app,
            crate::tui::event::CommandOutputKind::Error,
            &format!("Failed to save autonomy setting: {error:#}"),
        );
    }
}

pub(super) async fn persist_sandbox_enabled(
    app: &mut AppState,
    storage: &crate::storage::Storage,
    enabled: bool,
) {
    if let Err(error) = storage.set_sandbox_enabled(enabled).await {
        push_command_message(
            app,
            crate::tui::event::CommandOutputKind::Error,
            &format!("Failed to save sandbox setting: {error:#}"),
        );
    }
}

pub(super) async fn persist_sandbox_network(
    app: &mut AppState,
    storage: &crate::storage::Storage,
    mode: crate::sandbox::NetworkMode,
) {
    if let Err(error) = storage.set_sandbox_network_mode(mode).await {
        push_command_message(
            app,
            crate::tui::event::CommandOutputKind::Error,
            &format!("Failed to save sandbox network setting: {error:#}"),
        );
    }
}

/// Cycle the selected `/settings` `Choice` by `delta`, apply it live, then
/// reseed the screen so dependent notes/values refresh. A non-`Choice` row is
/// left alone (its activate opens a picker instead).
pub(super) async fn cycle_setting(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    tasks: &mut TaskController,
    delta: i16,
) {
    let Some((id, label, cursor)) = advance_selected_choice(app, delta) else {
        return;
    };
    apply_setting(app, deps, tasks, id, &label).await;
    reseed_settings(app, deps, cursor).await;
}

/// Advance the selected `Choice` row in place, returning its id + new label +
/// cursor; `None` for a header/action row (nothing to cycle).
pub(super) fn advance_selected_choice(
    app: &mut AppState,
    delta: i16,
) -> Option<(crate::tui::event::SettingId, String, usize)> {
    let Some(ModalKind::Manager(crate::tui::event::ManagerModal::Settings { rows, cursor })) =
        &mut app.modal
    else {
        return None;
    };
    let cursor = *cursor;
    let row = rows.get_mut(cursor)?;
    if !matches!(row, crate::tui::event::SettingsRow::Choice { .. }) {
        return None;
    }
    *row = row.clone().cycled(delta);
    let label = rows[cursor].choice_label()?.to_string();
    let id = rows[cursor].id()?;
    Some((id, label, cursor))
}

/// Apply a resolved setting label through its live holder (posture axes via the
/// shared mode-axis path, SMOL via the agent, serenity via TUI state).
pub(super) async fn apply_setting(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    tasks: &mut TaskController,
    id: crate::tui::event::SettingId,
    label: &str,
) {
    use crate::tui::event::{ModeAxisId, SettingId};
    if let Some(axis) = setting_axis(id) {
        apply_mode_picker_axis(app, axis, label, &deps.yolo_mode, &deps.storage).await;
        // Mirror the /mode picker: sync self-review into the agent while idle.
        if axis == ModeAxisId::SelfReview
            && let Some(mode) = crate::self_review::SelfReviewMode::parse(label)
            && !tasks.is_busy()
        {
            deps.agent.lock().await.set_self_review_mode(mode);
        }
        return;
    }
    match id {
        SettingId::Smol => apply_smol(app, deps, label).await,
        SettingId::Serenity => apply_serenity(app, deps, label).await,
        SettingId::VimMode => apply_vim_mode(app, deps, label).await,
        SettingId::SupportLog => apply_support_log(app, deps, label).await,
        SettingId::HistoryCleanup => apply_history_cleanup(app, deps, label).await,
        SettingId::CredentialStorage => apply_credential_storage(app, deps, label).await,
        _ => {
            if let Some(budget) = crate::tui::settings::update_run_budget(app.run_budget, id, label)
            {
                apply_budget(app, deps, tasks, budget).await;
            }
        }
    }
}

fn setting_axis(id: crate::tui::event::SettingId) -> Option<crate::tui::event::ModeAxisId> {
    use crate::tui::event::{ModeAxisId, SettingId};
    match id {
        SettingId::Autonomy => Some(ModeAxisId::Autonomy),
        SettingId::SelfReview => Some(ModeAxisId::SelfReview),
        SettingId::SandboxConfinement => Some(ModeAxisId::SandboxConfinement),
        SettingId::SandboxNetwork => Some(ModeAxisId::SandboxNetwork),
        SettingId::Smol
        | SettingId::Serenity
        | SettingId::VimMode
        | SettingId::SupportLog
        | SettingId::HistoryCleanup
        | SettingId::BudgetTurns
        | SettingId::BudgetRunTime
        | SettingId::BudgetGenerationTime
        | SettingId::BudgetOutput
        | SettingId::BudgetToolTime
        | SettingId::BudgetParallelSubagents
        | SettingId::BudgetSessionBilledTokens
        | SettingId::BudgetSessionTurns
        | SettingId::BudgetSessionOutput
        | SettingId::BudgetSessionTime
        | SettingId::BudgetSessionCost
        | SettingId::AlertSessionBilledTokens
        | SettingId::AlertSessionTurns
        | SettingId::AlertSessionTime
        | SettingId::AlertSessionCost
        | SettingId::CredentialStorage
        | SettingId::Model
        | SettingId::Theme => None,
    }
}

async fn apply_smol(app: &mut AppState, deps: &RuntimeActionDeps, label: &str) {
    let Some(preference) = crate::smol::SmolPreference::parse(label) else {
        return;
    };
    if let Err(error) = deps.storage.set_smol_preference(preference).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save SMOL preference: {error:#}"),
        );
        return;
    }
    let profile = {
        let mut agent = deps.agent.lock().await;
        agent.set_smol_preference(preference);
        agent.smol_profile()
    };
    app.reduce(AppAction::Core(CoreAction::SetSmolMode(profile.enabled)));
}

async fn apply_serenity(app: &mut AppState, deps: &RuntimeActionDeps, label: &str) {
    let on = label == "on";
    app.reduce(AppAction::Core(CoreAction::SetSerenityMode(on)));
    if let Err(error) = deps.storage.set_serenity_mode(on).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save serenity preference: {error:#}"),
        );
    }
}

async fn apply_vim_mode(app: &mut AppState, deps: &RuntimeActionDeps, label: &str) {
    let on = label == "on";
    app.composer.set_vim(on);
    if let Err(error) = deps.storage.set_vim_mode(on).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save Vim mode: {error:#}"),
        );
    }
}

async fn apply_history_cleanup(app: &mut AppState, deps: &RuntimeActionDeps, label: &str) {
    let Some(choice) = crate::storage::HistoryCleanup::parse(label) else {
        return;
    };
    app.modes.history_cleanup = choice;
    if let Err(error) = deps.storage.set_history_cleanup(choice).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save session cleanup: {error:#}"),
        );
    }
}

async fn apply_support_log(app: &mut AppState, deps: &RuntimeActionDeps, label: &str) {
    let on = label == "on";
    // Flip the live gate first so the change takes effect this session;
    // persistence failing leaves the toggle active but unremembered.
    crate::logging::set_support_log_enabled(on);
    app.modes.support_log_enabled = on;
    if let Err(error) = deps.storage.set_support_log_enabled(on).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save support log preference: {error:#}"),
        );
    }
}

async fn apply_budget(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    tasks: &mut TaskController,
    budget: crate::run_budget::RunBudget,
) {
    if tasks.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Run budgets can only be changed while the agent is idle.",
        );
        return;
    }
    match deps.storage.set_run_budget(budget).await {
        Ok(()) => {
            app.run_budget = budget;
            deps.agent.lock().await.set_run_budget(budget);
            tasks.set_max_run_duration(budget.max_run_duration());
            tasks.set_max_session_active_duration(budget.max_session_active_duration());
        }
        Err(error) => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save run budget setting: {error:#}"),
        ),
    }
}

async fn apply_credential_storage(app: &mut AppState, deps: &RuntimeActionDeps, label: &str) {
    if let Some(persistence) = crate::session::CredentialPersistence::parse(label) {
        match deps.storage.set_credential_persistence(persistence).await {
            Ok(()) => {
                app.credential_persistence = persistence;
                if let Some(form) = app.auth_form_mut() {
                    form.credential_persistence = persistence;
                }
            }
            Err(error) => push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("Failed to save credential storage setting: {error:#}"),
            ),
        }
    }
}

/// Rebuild the settings rows from the now-current holders (+ SMOL from the
/// agent) and reopen at the same cursor.
pub(super) async fn reseed_settings(app: &mut AppState, deps: &RuntimeActionDeps, cursor: usize) {
    let smol_profile = deps.agent.lock().await.smol_profile();
    let mut rows = crate::tui::settings::seed_settings_rows(app, smol_profile);
    if let Some(ModalKind::Manager(crate::tui::event::ManagerModal::Settings {
        rows: previous,
        ..
    })) = &app.modal
    {
        use crate::tui::event::SettingsRow::Section;
        for (row, old_row) in rows.iter_mut().zip(previous) {
            if let (
                Section { label, expanded },
                Section {
                    label: old_label,
                    expanded: old,
                },
            ) = (row, old_row)
                && label == old_label
            {
                *expanded = *old;
            }
        }
    }
    let cursor = cursor.min(rows.len().saturating_sub(1));
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::Settings { rows, cursor }),
    )));
}

/// Enter on a settings row: fold a section, open a picker, or cycle a choice.
pub(super) async fn activate_setting(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    tasks: &mut TaskController,
) {
    use crate::tui::event::{SettingId, SettingsRow};
    let parent = app.modal.clone().map(Box::new);
    let selected = match app.modal.as_mut() {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::Settings { rows, cursor })) => {
            match rows.get_mut(*cursor) {
                Some(SettingsRow::Section { expanded, .. }) => {
                    *expanded = !*expanded;
                    return;
                }
                row => row,
            }
        }
        _ => None,
    };
    match selected {
        Some(SettingsRow::Action {
            id: SettingId::Model,
            ..
        }) => {
            crate::tui::run::open_cached_model_picker(
                app,
                deps.session_store.clone(),
                deps.registry.clone(),
                deps.model_catalog.clone(),
            )
            .await;
        }
        Some(SettingsRow::Action {
            id: SettingId::Theme,
            ..
        }) => {
            crate::tui::run::open_theme_picker(app);
        }
        Some(SettingsRow::Choice { .. }) => {
            cycle_setting(app, deps, tasks, 1).await;
        }
        _ => {}
    }
    if matches!(app.modal, Some(ModalKind::Picker(_))) {
        app.modal_ui.picker_parent = parent;
    }
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let tasks = &mut *context.tasks;
    let deps = &context.deps;
    match action {
        AppAction::Core(CoreAction::CycleApprovalLevel) => {
            let next = app.modes.approval_level.cycled();
            deps.yolo_mode.set_level(next);
            app.reduce(AppAction::Core(CoreAction::SetApprovalLevel(next)));
            persist_approval_level(app, &deps.storage, next).await;
        }
        AppAction::Modal(ModalAction::Controls(ModalControlAction::ModePicker(
            crate::tui::event::ModePickerAction::Cycle(delta),
        ))) => {
            cycle_mode_picker(app, tasks, deps.as_ref(), delta).await;
        }
        AppAction::Effect(EffectAction::SettingsCycle(delta)) => {
            cycle_setting(app, deps.as_ref(), tasks, delta).await;
        }
        AppAction::Effect(EffectAction::SettingsActivate) => {
            activate_setting(app, deps.as_ref(), tasks).await;
        }
        AppAction::Modal(ModalAction::Controls(ModalControlAction::Sandbox(
            crate::tui::event::SandboxAction::Toggle,
        ))) => {
            toggle_sandbox_row(app, &deps.storage).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}

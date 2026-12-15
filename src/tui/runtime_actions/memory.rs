//! Memory-manager runtime actions.

use crate::tui::event::ModalAction;

use super::*;
use crate::memory::MemoryWrite;

fn selected_memory_identity(app: &AppState) -> Option<(MemoryTier, String)> {
    let Some(ModalKind::Manager(crate::tui::event::ManagerModal::MemoryManager { rows, cursor })) =
        app.modal.as_ref()
    else {
        return None;
    };
    rows.get(*cursor).map(|row| (row.tier, row.name.clone()))
}

fn selected_memory_cursor(app: &AppState) -> usize {
    match app.modal.as_ref() {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::MemoryManager {
            cursor, ..
        })) => *cursor,
        _ => 0,
    }
}

fn open_memory_manager(
    app: &mut AppState,
    rows: Vec<crate::memory::entry::MemoryEntry>,
    selection: Option<(MemoryTier, String)>,
) {
    let cursor = selection
        .and_then(|(tier, name)| {
            rows.iter()
                .position(|entry| entry.tier == tier && entry.name == name)
        })
        .unwrap_or(0)
        .min(rows.len().saturating_sub(1));
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::MemoryManager { rows, cursor }),
    )));
}

pub(super) async fn open_memory_add_wizard(app: &mut AppState) {
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
        crate::tui::event::WizardModal::MemoryAddWizard {
            state: Box::new(crate::tui::memory_manager::MemoryAddWizardState::default()),
        },
    ))));
}

/// Reopen the wizard in edit mode, prefilled from the selected manager row
/// (rows carry the full entry, so no store lookup is needed).
pub(super) fn open_memory_edit_wizard(app: &mut AppState) {
    let Some(ModalKind::Manager(crate::tui::event::ManagerModal::MemoryManager { rows, cursor })) =
        app.modal.as_ref()
    else {
        return;
    };
    let Some(entry) = rows.get(*cursor) else {
        return;
    };
    let state = crate::tui::memory_manager::MemoryAddWizardState::for_edit(entry);
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
        crate::tui::event::WizardModal::MemoryAddWizard {
            state: Box::new(state),
        },
    ))));
}

pub(super) async fn submit_memory_add_wizard(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(request) = prepare_memory_write(app) else {
        return;
    };
    // A run holds the agent lock, so use the independent service handle.
    let Some(memory) = deps.memory.as_ref() else {
        wizard_error(app, "Memory is unavailable in this session.".into());
        return;
    };
    match memory.save_entry(request).await {
        Ok(written) => open_memory_manager(
            app,
            memory.store().entries(),
            Some((written.entry.tier, written.entry.name)),
        ),
        Err(err) => wizard_error(app, format!("Could not save memory: {err:#}")),
    }
}

fn wizard_error(app: &mut AppState, message: String) {
    if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::MemoryAddWizard { state })) =
        app.modal.as_mut()
    {
        state.error = Some(message);
    }
}

fn prepare_memory_write(app: &mut AppState) -> Option<MemoryWrite> {
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::MemoryAddWizard { state })) =
        app.modal.as_ref()
    else {
        return None;
    };
    if !matches!(
        state.step,
        crate::tui::memory_manager::MemoryWizardStep::Review
    ) {
        // Pre-review, Submit advances the wizard step — reducer-owned. This
        // handler consumes the action (Handled), so the step change must be
        // re-dispatched to the reducer or Tab/Enter is dead on Details/Body.
        app.reduce(AppAction::Modal(ModalAction::MemoryAddWizard(
            crate::tui::event::MemoryAddWizardAction::Submit,
        )));
        return None;
    }
    let tier = state.tier;
    let entry_type = state.entry_type;
    let enabled = state.enabled;
    let description = state.description.trim().to_string();
    let body = state.body.text.trim().to_string();
    let editing = state.editing.clone();

    if description.is_empty() || body.is_empty() {
        wizard_error(app, "Description and body are required.".into());
        return None;
    }
    Some(MemoryWrite {
        tier,
        entry_type,
        enabled,
        description,
        body,
        editing,
    })
}

pub(super) async fn toggle_selected_memory(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some((tier, name)) = selected_memory_identity(app) else {
        return;
    };
    let Some(memory) = deps.memory.clone() else {
        return;
    };
    let enabled = match app.modal.as_ref() {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::MemoryManager {
            rows,
            cursor,
        })) => rows.get(*cursor).map(|row| !row.enabled).unwrap_or(true),
        _ => true,
    };
    if let Err(err) = memory.set_enabled(tier, &name, enabled).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Could not update memory entry {name}: {err:#}"),
        );
        return;
    }
    let rows = memory.store().entries();
    open_memory_manager(app, rows, Some((tier, name)));
}

pub(super) async fn delete_selected_memory(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some((tier, name)) = selected_memory_identity(app) else {
        return;
    };
    let Some(memory) = deps.memory.clone() else {
        return;
    };
    if let Err(err) = memory.forget_exact(tier, &name).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Could not forget memory entry {name}: {err:#}"),
        );
        return;
    }
    let rows = memory.store().entries();
    let cursor = selected_memory_cursor(app);
    let selection = rows
        .get(cursor.min(rows.len().saturating_sub(1)))
        .map(|row| (row.tier, row.name.clone()));
    open_memory_manager(app, rows, selection);
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Modal(ModalAction::MemoryManagerToggleEnabled) => {
            toggle_selected_memory(app, deps.clone()).await;
        }
        AppAction::Modal(ModalAction::MemoryManagerDelete) => {
            delete_selected_memory(app, deps.clone()).await;
        }
        AppAction::Modal(ModalAction::MemoryManagerAdd) => {
            open_memory_add_wizard(app).await;
        }
        AppAction::Modal(ModalAction::MemoryManagerEdit) => {
            open_memory_edit_wizard(app);
        }
        AppAction::Modal(ModalAction::MemoryAddWizard(
            crate::tui::event::MemoryAddWizardAction::Submit,
        )) => {
            submit_memory_add_wizard(app, deps.clone()).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}

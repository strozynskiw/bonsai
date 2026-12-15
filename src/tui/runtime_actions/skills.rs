//! Skills runtime actions.

use super::*;
use crate::tui::event::{EffectAction, ModalAction};

/// Enable/disable the selected skill **for good** by editing the `.disabled`
/// list of the scope that owns it — `<project>/.bonsai/skills/.disabled` for a
/// project skill or built-in, `<home>/skills/.disabled` for a global skill —
/// then reload the agent's registry so the change also takes effect live: the
/// `skill` tool stops/starts offering it and the prompt's Skills index
/// re-renders, no relaunch. The next launch honours the same list, so a disabled
/// skill is never loaded again until it is re-enabled. The manager rows are
/// rebuilt from the now-updated registry so the row's state label flips in
/// place. No chat message on success — the modal is the feedback; only a genuine
/// filesystem failure surfaces.
pub(super) async fn toggle_skill_disabled(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(change) = SkillChange::selected(app) else {
        return;
    };
    let project_root = deps.project_root.to_path_buf();
    let bonsai_home = crate::storage::BonsaiPaths::discover()
        .map(|paths| paths.home_dir().to_path_buf())
        .unwrap_or_default();
    if change.scope == SkillScope::Global && bonsai_home.as_os_str().is_empty() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Cannot resolve $BONSAI_HOME, so a global skill cannot be toggled.",
        );
        return;
    }
    let include_project = app.resources.skills.include_project_resources();

    if let Err(err) = change
        .persist(project_root, bonsai_home, include_project)
        .await
    {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to update '{}': {err:#}", change.name),
        );
        return;
    }
    if let Err(error) = reload_skills(app, &deps).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to reload skills: {error}"),
        );
        return;
    }
    let SkillChange {
        name,
        scope,
        disable,
        cursor,
    } = change;
    let rows = skill_rows_from_app(app);
    let cursor = cursor.min(rows.len().saturating_sub(1));
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::SkillManager { rows, cursor }),
    )));
    // The modal is the feedback for a toggle that took effect. A project list is
    // inert while the workspace is untrusted, so there the row cannot flip and
    // the saved state needs saying out loud.
    if scope == SkillScope::Project && disable && !app.resources.skills.include_project_resources()
    {
        push_command_message(
            app,
            CommandOutputKind::Status,
            &format!(
                "Saved '{name}' to the project's .disabled list; it stays loaded until the workspace is trusted and bonsai restarts."
            ),
        );
    }
}

#[derive(Debug)]
struct SkillChange {
    name: String,
    scope: SkillScope,
    disable: bool,
    cursor: usize,
}

impl SkillChange {
    fn selected(app: &AppState) -> Option<Self> {
        let ModalKind::Manager(crate::tui::event::ManagerModal::SkillManager { rows, cursor }) =
            app.modal.as_ref()?
        else {
            return None;
        };
        let row = rows.get(*cursor)?;
        if !row.disablable {
            return None;
        }
        let scope = if matches!(row.kind, crate::tui::skill_manager::SkillRowKind::Global) {
            SkillScope::Global
        } else {
            SkillScope::Project
        };
        Some(Self {
            name: row.name.clone(),
            disable: !row.disabled,
            scope,
            cursor: *cursor,
        })
    }

    async fn persist(
        &self,
        project_root: std::path::PathBuf,
        bonsai_home: std::path::PathBuf,
        include_project: bool,
    ) -> anyhow::Result<()> {
        let Self {
            name,
            scope,
            disable,
            ..
        } = self;
        let (disable, scope) = (*disable, *scope);
        let disabled_name = name.clone();
        tokio::task::spawn_blocking(move || {
            crate::resource::skill::set_skill_disabled(
                &project_root,
                &bonsai_home,
                &disabled_name,
                disable,
                scope,
                include_project,
            )
        })
        .await
        .map_err(|error| anyhow::anyhow!("skill update task failed: {error}"))??;
        Ok(())
    }
}
async fn reload_skills(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
) -> Result<(), tokio::task::JoinError> {
    // Apply live: swap the shared registry off-loop (the `skill` tool reads
    // the same handle, so it stops/starts offering the skill immediately),
    // then refresh the prompt's Skills index. A running turn holds the agent
    // lock for its entire duration — locking here would freeze the TUI until
    // the turn ended — so mid-run the index refresh defers to the next lock
    // boundary (`sync_agent_state_at_lock_boundary`).
    let handle = app.resources.skills.clone();
    let reload_root = deps.project_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        crate::resource::skill::reload_into(&handle, &reload_root);
    })
    .await?;
    match deps.agent.try_lock() {
        Ok(mut agent) => agent.refresh_skills_index(),
        Err(_) => app.resources.skills_index_refresh_pending = true,
    }
    Ok(())
}

/// Load the selected skill's body into the conversation, or unload it if it is
/// already loaded — then reload the rows so the loaded marker flips. Only
/// advertised skills (user skills + active built-ins) can be loaded; loading an
/// inactive/disabled one is a silent no-op (the row shows why). No chat
/// message — the modal's loaded marker is the feedback.
pub(super) async fn toggle_skill_loaded(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let (name, loaded, cursor) = match app.modal.as_ref() {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::SkillManager {
            rows,
            cursor,
        })) => match rows.get(*cursor) {
            Some(row) => (row.name.clone(), row.loaded, *cursor),
            None => return,
        },
        _ => return,
    };
    // Loading mutates the conversation itself, so this genuinely needs the
    // agent — but a running turn holds the lock for its whole duration, and
    // awaiting it here would freeze the TUI until the turn ends. try_lock
    // succeeds whenever the agent is idle.
    let changed = match deps.agent.try_lock() {
        Ok(mut agent) => {
            let changed = if loaded {
                agent.unload_skill(&name)
            } else {
                // Render to an owned String to end the immutable borrow before the
                // mutable push. `get` only returns advertised skills.
                match agent
                    .skills()
                    .get(&name)
                    .map(|def| def.render_for_context())
                {
                    Some(body) => {
                        agent.push_user_context_note(&body);
                        agent.mark_skill_loaded(&name);
                        true
                    }
                    None => false, // not loadable this session; no-op
                }
            };
            app.refresh_agent_mirrors(&agent);
            changed
        }
        Err(_) => {
            push_command_message(
                app,
                CommandOutputKind::Status,
                "Skills can't be loaded or unloaded while the agent is running — try again when it finishes.",
            );
            return;
        }
    };
    if !changed {
        return;
    }
    let rows = skill_rows_from_app(app);
    let cursor = cursor.min(rows.len().saturating_sub(1));
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::SkillManager { rows, cursor }),
    )));
}

/// Rebuild the skills manager rows lock-free: the shared registry handle plus
/// the app's loaded-skills mirror (refreshed by every guard-holding site via
/// `refresh_agent_mirrors`).
pub(super) fn skill_rows_from_app(app: &AppState) -> Vec<crate::tui::skill_manager::SkillRow> {
    crate::tui::skill_manager::skill_rows(
        &crate::resource::skill::snapshot(&app.resources.skills),
        &app.resources.loaded_skills,
    )
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Effect(EffectAction::SkillManagerToggleDisabled) => {
            toggle_skill_disabled(app, deps.clone()).await;
        }
        AppAction::Effect(EffectAction::SkillManagerToggleLoaded) => {
            toggle_skill_loaded(app, deps.clone()).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}

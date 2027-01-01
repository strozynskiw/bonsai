//! Registry-dispatched TUI commands for saved plans and sessions.

use super::*;
use crate::tui::event::ModalAction;

mod plans;
#[cfg(test)]
pub(in crate::tui::run) use plans::open_saved_plan_clean;
pub(in crate::tui) use plans::{
    ReviewCanvasPreflightDeps, clear_canvas_plan, delete_saved_plan_from_picker, open_saved_plan,
    protect_canvas_before_new_plan, protect_canvas_before_review,
};
use plans::{discard_current_plan, export_current_plan, new_plan, save_current_plan};

pub(in crate::tui) struct PersistenceCommandDeps<'a> {
    pub(in crate::tui) storage: &'a Storage,
    pub(in crate::tui) agent: Arc<Mutex<Agent>>,
    /// Direct memory-service handle for surfaces that must not lock the agent:
    /// the agent mutex is held for a run's entire duration, so mid-run memory
    /// UI (busy-path `/memory`, manager toggles) would freeze the event loop
    /// behind it. The service is created once at startup and never replaced,
    /// so a startup clone stays valid for the whole session.
    pub(in crate::tui) memory: Option<Arc<crate::memory::MemoryService>>,
    pub(in crate::tui) session_store: Arc<Mutex<SessionStore>>,
    pub(in crate::tui) registry: Arc<ProviderRegistry>,
    pub(in crate::tui) model_catalog: Arc<crate::model_catalog::ModelCatalog>,
    pub(in crate::tui) todo_store: SharedTodoStore,
    pub(in crate::tui) plan_store: SharedPlanStore,
    pub(in crate::tui) project_root: &'a Path,
    pub(in crate::tui) active_session_id: SharedActiveSessionId,
}

pub(in crate::tui) struct PersistenceCommandState<'a> {
    pub(in crate::tui) current_session_id: &'a mut SessionId,
    pub(in crate::tui) signatures: &'a mut PersistedSnapshotSignatures,
}

pub(in crate::tui::run) fn persistence_command(input: &str) -> Option<PersistenceCommand<'_>> {
    crate::commands::registry::persistence_command(input)
}

pub(in crate::tui::run) async fn apply_persistence_command(
    command: PersistenceCommand<'_>,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
) -> Result<()> {
    match command {
        // A narrow plan canvas can hide the error in chat. Replace any
        // earlier success notice immediately, including on validation errors.
        PersistenceCommand::SavePlan => save_current_plan(app, deps, state)
            .await
            .inspect_err(|_| app.set_session_toast("Plan save unconfirmed. See chat."))?,
        PersistenceCommand::DiscardPlan => discard_current_plan(app, deps).await?,
        PersistenceCommand::NewPlan => new_plan(app, &deps.plan_store).await,
        PersistenceCommand::ExportPlan(path) if path.trim().is_empty() => ask_what_to_export(app),
        PersistenceCommand::ExportPlan(path) => {
            let root = command_workspace_root(app, deps.project_root);
            export_current_plan(app, &root, path).await?;
        }
        PersistenceCommand::ExportSession(args) => {
            export_current_session(args, app, deps, state).await?
        }
        PersistenceCommand::Plans => open_plan_picker(app, &deps).await?,
        PersistenceCommand::Sessions => {
            open_session_picker(app, &deps, *state.current_session_id).await?
        }
        PersistenceCommand::DiagnosticSessions => show_session_diagnostics(app, &deps).await?,
        PersistenceCommand::Search(query) => {
            search_session_messages(query, app, deps.storage).await?
        }
        PersistenceCommand::Forget(value) => {
            forget_session(value, app, &deps, *state.current_session_id).await?
        }
        PersistenceCommand::Rename(title) => rename_session(title, app, &deps, state).await?,
        PersistenceCommand::Resume(value) => resume_command(value, app, deps, state).await?,
    }
    Ok(())
}

/// `/export` needs a target, so leave the likely command ready to complete.
fn ask_what_to_export(app: &mut AppState) {
    let (command, hint) = if app.view == View::Plan {
        (
            "/export ",
            "Add a file name for the plan, then press Enter.",
        )
    } else {
        (
            "/export session",
            "Press Enter to export this chat, or add a file name.",
        )
    };
    app.composer.offer_text(Some(command.to_owned()));
    push_transient_notice(app, hint);
}

fn command_workspace_root(app: &AppState, project_root: &Path) -> PathBuf {
    if app.workspace.project_root.as_os_str().is_empty() {
        project_root.to_path_buf()
    } else {
        app.workspace.project_root.clone()
    }
}

async fn export_current_session(
    args: &str,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
) -> Result<()> {
    let request = crate::session_export::TuiExportRequest::parse(args)?;
    let workspace_root = command_workspace_root(app, deps.project_root);
    let session_id = *state.current_session_id;
    // Export reads storage; flush first so both export surfaces render current rows.
    persist_changed_snapshots(
        deps.storage,
        session_id,
        app,
        deps.agent.clone(),
        state.signatures,
    )
    .await;
    let format = request.resolved_format();
    let raw_path = request
        .path
        .clone()
        .unwrap_or_else(|| crate::session_export::default_file_name(session_id, format));
    let target = crate::session_export::prepare_workdir_target(&workspace_root, &raw_path).await?;
    let text = crate::session_export::export_session(
        deps.storage,
        session_id,
        crate::session_export::ExportOptions::local(format, request.reasoning),
    )
    .await?;
    crate::session_export::write_new_file(&target, &text).await?;
    push_transient_notice(app, &format!("Exported session to {raw_path}."));
    Ok(())
}

async fn open_plan_picker(app: &mut AppState, deps: &PersistenceCommandDeps<'_>) -> Result<()> {
    let plans = deps
        .storage
        .saved_plans_for_project(deps.project_root, 100)
        .await?;
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::PlanPicker {
            plans,
            query: String::new(),
            cursor: 0,
        },
    ))));
    Ok(())
}

async fn open_session_picker(
    app: &mut AppState,
    deps: &PersistenceCommandDeps<'_>,
    current_session_id: SessionId,
) -> Result<()> {
    use crate::tui::session_picker::SessionPicker;
    let sessions = SessionPicker::load(deps.storage, deps.project_root, current_session_id).await?;
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::SessionPicker(SessionPicker::new(sessions)),
    ))));
    Ok(())
}

async fn show_session_diagnostics(
    app: &mut AppState,
    deps: &PersistenceCommandDeps<'_>,
) -> Result<()> {
    let sessions = deps
        .storage
        .sessions_for_project(
            deps.project_root,
            100,
            crate::storage::SessionListScope::All,
        )
        .await?;
    let mut lines = vec!["Session diagnostics (all classifications):".to_string()];
    lines.extend(sessions.iter().map(|session| {
        format!(
            "#{}  {}  {}  {}{}",
            session.id,
            session.kind.as_db_str(),
            session.status.label(),
            session.name,
            session
                .lifecycle_diagnostic
                .as_ref()
                .map(|detail| format!("\n  {detail}"))
                .unwrap_or_default(),
        )
    }));
    push_command_message(app, CommandOutputKind::Status, &lines.join("\n"));
    Ok(())
}

pub(in crate::tui) async fn search_session_messages(
    query: &str,
    app: &mut AppState,
    storage: &Storage,
) -> Result<()> {
    if query.trim().is_empty() {
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Detail(
            crate::tui::event::DetailModal::SavedSearch(Default::default()),
        ))));
        return Ok(());
    }
    let hits = storage.search_messages(query, 20).await?;
    if hits.is_empty() {
        push_transient_notice(app, "No matching messages.");
    } else {
        push_command_message(app, CommandOutputKind::Status, &format_search_hits(&hits));
    }
    Ok(())
}

async fn forget_session(
    value: &str,
    app: &mut AppState,
    deps: &PersistenceCommandDeps<'_>,
    current_session_id: SessionId,
) -> Result<()> {
    let session_id = parse_session_id(value, "/forget <id>")?;
    if session_id == current_session_id {
        anyhow::bail!("Cannot forget the active session. Run /new, then /forget {session_id}.");
    }
    match deps
        .storage
        .forget_session(deps.project_root, session_id)
        .await?
    {
        ForgetSessionOutcome::Forgotten => {
            push_transient_notice(app, &format!("Forgot session #{session_id}."));
            refresh_session_completion_choices(
                app,
                deps.storage,
                deps.project_root,
                current_session_id,
            )
            .await;
        }
        ForgetSessionOutcome::NotFound => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("No session #{session_id}."),
        ),
        ForgetSessionOutcome::DifferentProject => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Session #{session_id} belongs to a different project; forget it from there."),
        ),
        ForgetSessionOutcome::Live => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!(
                "Session #{session_id} is live in another bonsai process and cannot be forgotten."
            ),
        ),
    }
    Ok(())
}

/// `/rename` without a title leaves the current one ready to edit.
async fn rename_session(
    title: &str,
    app: &mut AppState,
    deps: &PersistenceCommandDeps<'_>,
    state: &PersistenceCommandState<'_>,
) -> Result<()> {
    if title.trim().is_empty() {
        let current = app.current_session_title().unwrap_or_default();
        app.composer.offer_text(Some(
            format!("/rename {current}").trim_end().to_owned() + " ",
        ));
        push_transient_notice(app, "Type the new title, then press Enter.");
        return Ok(());
    }
    let title = crate::tool::set_session_title::user_session_title(title)?;
    deps.storage
        .rename_session(*state.current_session_id, &title)
        .await?;
    push_transient_notice(app, &format!("Renamed to {title}."));
    app.session.summary = title;
    Ok(())
}

async fn resume_command(
    value: &str,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
) -> Result<()> {
    if value.trim().is_empty() {
        resume_latest_prior_session(
            app,
            deps,
            state,
            "No prior sessions for this project.",
            OtherCheckout::Reopen,
        )
        .await
    } else {
        let session_id = parse_session_id(value, "/resume <id>")?;
        resume_session_or_reopen(session_id, app, deps, state, OtherCheckout::Reopen).await
    }
}

fn parse_session_id(value: &str, usage: &str) -> Result<SessionId> {
    // The lists show ids as `#12`.
    let id = value.trim().trim_start_matches('#').parse::<i64>();
    let Some(id) = id.ok().filter(|id| *id > 0) else {
        anyhow::bail!("Usage: {usage}. /sessions lists the ids.");
    };
    Ok(SessionId::from_raw(id))
}

fn format_search_hits(hits: &[crate::storage::SearchHit]) -> String {
    let mut text = String::from("Search results:\n");
    for hit in hits {
        text.push_str(&format!(
            "  #{:<4} {:<9} {}  {}\n",
            hit.session_id, hit.role, hit.project_path, hit.content
        ));
    }
    text.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn command_notices_search_opens_a_prompt_and_empty_results_leave_no_history() {
        let temp = tempfile::tempdir().unwrap();
        let storage = Storage::open_at(temp.path().join("bonsai.db"))
            .await
            .unwrap();
        let mut app = AppState::new("codex", "test".into(), ".".into(), None);
        search_session_messages("  ", &mut app, &storage)
            .await
            .unwrap();
        assert!(app.modal.is_some());
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        search_session_messages("absent", &mut app, &storage)
            .await
            .unwrap();
        assert!(app.transcript.is_empty());
        assert_eq!(
            app.notices.session_toast.as_ref().unwrap().text,
            "No matching messages."
        );

        let id = storage
            .start_session(temp.path(), "codex", "test", Default::default())
            .await
            .unwrap();
        storage
            .replace_transcript_snapshot(
                id,
                &[crate::protocol::TranscriptItem::UserMessage {
                    text: "Check parser behavior".into(),
                }],
            )
            .await
            .unwrap();
        search_session_messages("parser", &mut app, &storage)
            .await
            .unwrap();
        assert!(
            matches!(app.transcript.last(), Some(TranscriptItem::CommandOutput {kind: CommandOutputKind::Status, text}) if text.contains("Search results:") && text.contains("parser"))
        );
    }

    #[test]
    fn session_ids_are_read_as_listed_and_explained_when_wrong() {
        for value in ["12", " #12 "] {
            let id = parse_session_id(value, "/resume <id>").unwrap();
            assert_eq!(id.as_i64(), 12);
        }
        for value in ["", "zz", "0", "-4"] {
            let error = parse_session_id(value, "/resume <id>").unwrap_err();
            assert_eq!(
                error.to_string(),
                "Usage: /resume <id>. /sessions lists the ids."
            );
        }
    }
}

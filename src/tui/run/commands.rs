use super::*;
use crate::tui::event::{CommandEvent, UpdateEvent};
use crate::tui::event::{ContextAction, CoreAction, InputAction, ModalAction, ScrollAction};

pub(in crate::tui::run) use crate::commands::registry::{
    IdleCommand as IdleSlashCommand, idle_command as idle_slash_command,
};
pub(crate) mod busy;
mod persistence;
#[cfg(test)]
pub(in crate::tui::run) use persistence::open_saved_plan_clean;
pub(in crate::tui) use persistence::{
    PersistenceCommandDeps, PersistenceCommandState, ReviewCanvasPreflightDeps, clear_canvas_plan,
    delete_saved_plan_from_picker, open_saved_plan, protect_canvas_before_new_plan,
    protect_canvas_before_review,
};
pub(in crate::tui::run) use persistence::{apply_persistence_command, persistence_command};
pub(crate) mod persistence_input;
pub(crate) use persistence_input::PersistenceCommand;

/// `/update`: force a signed-release check + install in a detached background
/// task and report the outcome to the transcript when it finishes. Works in
/// any task state — the updater never touches the agent or the conversation,
/// and concurrent bonsai processes serialize on the update file lock.
pub(in crate::tui::run) fn spawn_update_command(
    app: &mut AppState,
    sender: tokio::sync::mpsc::UnboundedSender<RuntimeEvent>,
    bonsai_home: std::path::PathBuf,
    config: crate::config::UpdateConfig,
) {
    push_transient_notice(app, "Checking for the newest release…");
    tokio::spawn(async move {
        let outcome = crate::update::run_forced_update(&bonsai_home, &config, false).await;
        tracing::debug!(?outcome, "/update finished");
        let (message, is_error) = crate::update::forced_outcome_message(&outcome);
        let _ = sender.send(RuntimeEvent::Update(UpdateEvent::CommandFinished {
            message,
            kind: if is_error {
                CommandOutputKind::Error
            } else {
                CommandOutputKind::Status
            },
            // Reuse the startup hint mapping so a staged (or install-blocked)
            // update also arms the persistent "restart to apply" meta line.
            staged_notice: crate::update::startup_notice(&outcome),
        }));
    });
}

pub(in crate::tui) fn open_theme_picker(app: &mut AppState) {
    rescan_themes_and_report(app);
    let original_theme = crate::tui::theme::current_theme_name().to_string();
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::ThemePicker {
            cursor: crate::tui::theme::current_theme_index(),
            original_theme,
        },
    ))));
}

/// Rescans custom theme files (picking up newly added or edited ones) and
/// reports any load errors as a single transcript row. Run before opening the
/// picker or applying `/theme <name>` — this is the user-visible moment a
/// malformed theme file's errors surface (startup only logs them).
fn rescan_themes_and_report(app: &mut AppState) {
    let errors = crate::tui::theme::rescan_themes();
    if !errors.is_empty() {
        app.reduce(AppAction::Core(CoreAction::CommandOutput {
            kind: CommandOutputKind::Error,
            text: errors.join("\n"),
        }));
    }
}

pub(in crate::tui) async fn persist_current_theme(
    session_store: Arc<Mutex<SessionStore>>,
) -> anyhow::Result<()> {
    let session_snapshot = {
        let mut guard = session_store.lock().await;
        guard.theme = crate::tui::theme::current_theme_name().to_string();
        guard.clone()
    };
    session_snapshot.save_async().await
}

/// Switches the UI theme directly and persists the choice in the session store.
/// Rescans custom theme files first so `/theme <name>` can select a file the user
/// just dropped in; empty/unknown names are routed to the picker by the caller.
/// `/theme export <name>` writes the active palette to a starter TOML file.
pub(in crate::tui::run) async fn apply_theme_command(
    arg: &str,
    app: &mut AppState,
    project_root: &std::path::Path,
    session_store: Arc<Mutex<SessionStore>>,
) {
    // `export` is a reserved subcommand (whitespace-delimited so a theme named
    // e.g. `exported` still resolves as a normal `/theme <name>` switch).
    if let Some(rest) = arg.strip_prefix("export")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        export_theme(rest.trim(), app, project_root).await;
        return;
    }

    rescan_themes_and_report(app);
    let result = if crate::tui::theme::set_theme(arg) {
        Ok(())
    } else {
        let names = crate::tui::theme::theme_names();
        Err(format!(
            "Unknown theme '{arg}'. Available: {}.",
            names.join(", ")
        ))
    };

    if result.is_ok()
        && let Err(err) = persist_current_theme(session_store).await
    {
        app.reduce(AppAction::Core(CoreAction::CommandOutput {
            kind: CommandOutputKind::Error,
            text: format!("Theme applied but could not be saved: {err:#}"),
        }));
    }
    if let Err(text) = result {
        app.reduce(AppAction::Core(CoreAction::CommandOutput {
            kind: CommandOutputKind::Error,
            text,
        }));
    }
}

/// Writes the active theme's (pre-adaptation) palette to
/// `.bonsai/themes/<name>.toml` as a fully-commented starter file. Refuses to
/// overwrite an existing file; the validated name can't traverse out of the dir.
async fn export_theme(name: &str, app: &mut AppState, project_root: &std::path::Path) {
    if name.is_empty() {
        push_command_message(
            app,
            CommandOutputKind::Status,
            "Usage: /theme export <name>",
        );
        return;
    }
    let Some(name) = crate::tui::theme::spec::normalize_theme_name(name) else {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Invalid theme name '{name}' (allowed: a-z, 0-9, '_', '-')."),
        );
        return;
    };
    let dir = project_root.join(".bonsai").join("themes");
    let path = dir.join(format!("{name}.toml"));
    if path.exists() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!(
                "Theme file already exists: {} (refusing to overwrite).",
                path.display()
            ),
        );
        return;
    }
    let contents =
        crate::tui::theme::spec::render_theme_toml(crate::tui::theme::current_original());
    if let Err(err) = tokio::fs::create_dir_all(&dir).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Could not create {}: {err}", dir.display()),
        );
        return;
    }
    if let Err(err) = tokio::fs::write(&path, contents).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Could not write {}: {err}", path.display()),
        );
        return;
    }
    push_transient_notice(
        app,
        &format!(
            "Exported current theme to {}. Edit it, then run /theme {name}.",
            path.display()
        ),
    );
}

/// Set the session's approval level: update the shared holder and mirror it
/// into view state.
async fn set_level(
    app: &mut AppState,
    yolo_mode: &YoloMode,
    storage: &crate::storage::Storage,
    level: crate::tool::ApprovalLevel,
) {
    yolo_mode.set_level(level);
    app.reduce(AppAction::Core(CoreAction::SetApprovalLevel(level)));
    if let Err(error) = storage.set_approval_level(level).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save autonomy setting: {error:#}"),
        );
    }
}

/// Apply an `/autonomy` or `/yolo` invocation. `/yolo` is a shortcut onto the
/// same axis (`on` → `yolo`, `off` → `ask`). Shared by the running and idle
/// dispatch paths; caller echoes the command into the transcript first.
pub(in crate::tui::run) async fn apply_autonomy_command(
    input: &str,
    app: &mut AppState,
    yolo_mode: &YoloMode,
    storage: &crate::storage::Storage,
) {
    use crate::commands::{AutonomyCommandRequest, YoloCommandRequest};
    use crate::tool::ApprovalLevel;

    let status_now = |app: &mut AppState| {
        let level = app.modes.approval_level;
        let status = crate::commands::autonomy_status_message(level, app.sandbox.as_ref());
        push_transient_notice(app, &status);
    };

    match input.split_whitespace().next() {
        Some("/autonomy") => match crate::commands::parse_autonomy_command(input) {
            Ok(AutonomyCommandRequest::Set(level)) => {
                set_level(app, yolo_mode, storage, level).await
            }
            Ok(AutonomyCommandRequest::Status) => status_now(app),
            Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
        },
        Some("/yolo") => match crate::commands::parse_yolo_command(input) {
            Ok(YoloCommandRequest::Set(true)) => {
                set_level(app, yolo_mode, storage, ApprovalLevel::Yolo).await
            }
            Ok(YoloCommandRequest::Set(false)) => {
                set_level(app, yolo_mode, storage, ApprovalLevel::Ask).await
            }
            Ok(YoloCommandRequest::Toggle) => {
                let target = if app.modes.approval_level == ApprovalLevel::Yolo {
                    ApprovalLevel::Ask
                } else {
                    ApprovalLevel::Yolo
                };
                set_level(app, yolo_mode, storage, target).await;
            }
            Ok(YoloCommandRequest::Status) => status_now(app),
            Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
        },
        _ => {}
    }
}

/// Apply `/sandbox` against the shared sandbox handle mirrored into `AppState`.
/// Shared by running and idle dispatch; caller echoes the command first.
pub(in crate::tui::run) async fn apply_sandbox_command(
    input: &str,
    app: &mut AppState,
    storage: &crate::storage::Storage,
) {
    use crate::commands::SandboxCommandRequest;

    let Some(sandbox) = app.sandbox.clone() else {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Sandbox state is not available in this TUI session.",
        );
        return;
    };

    let temporary = input.split_whitespace().next_back() == Some("--temporary");
    let save = match crate::commands::parse_sandbox_command(input) {
        Ok(SandboxCommandRequest::Set(on)) => {
            if on && !sandbox.backend().is_available() {
                push_command_message(
                    app,
                    CommandOutputKind::Error,
                    &crate::commands::sandbox_unavailable_message(),
                );
                return;
            }
            sandbox.set_enabled(on);
            if temporary {
                Ok(())
            } else {
                storage.set_sandbox_enabled(on).await
            }
        }
        Ok(SandboxCommandRequest::SetNet(mode)) => {
            sandbox.set_network_mode(mode);
            if temporary {
                Ok(())
            } else {
                storage.set_sandbox_network_mode(mode).await
            }
        }
        Ok(SandboxCommandRequest::Status) => {
            app.reduce(AppAction::Modal(ModalAction::OpenModal(
                ModalKind::Manager(crate::tui::event::ManagerModal::SandboxStatus { cursor: 0 }),
            )));
            return;
        }
        Err(message) => {
            push_command_message(app, CommandOutputKind::Error, &message);
            return;
        }
    };
    let state = if sandbox.is_active() { "on" } else { "off" };
    let status = format!("Sandbox {state} · {}", sandbox.network_summary());
    match save {
        Err(err) => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("{status} · failed to save preference: {err:#}"),
        ),
        Ok(()) => {
            let duration = if temporary {
                "until exit"
            } else {
                "preference saved"
            };
            push_transient_notice(app, &format!("{status} · {duration}"));
        }
    }
}

/// Busy commands omit the agent so a running turn never blocks the UI.
pub(in crate::tui::run) struct SelfReviewContext<'a> {
    pub(in crate::tui::run) idle_agent: Option<&'a Mutex<Agent>>,
    pub(in crate::tui::run) session_store: &'a Mutex<SessionStore>,
    pub(in crate::tui::run) registry: &'a crate::provider::ProviderRegistry,
    pub(in crate::tui::run) model_catalog: &'a crate::model_catalog::ModelCatalog,
    pub(in crate::tui::run) storage: &'a Storage,
}

impl std::fmt::Debug for SelfReviewContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelfReviewContext")
            .field("idle", &self.idle_agent.is_some())
            .finish_non_exhaustive()
    }
}

/// Apply a `/self-review` invocation against the live agent and mirror it into
/// view state so reopening `/mode` shows the latest policy.
pub(in crate::tui::run) async fn apply_self_review_command(
    input: &str,
    app: &mut AppState,
    context: SelfReviewContext<'_>,
) {
    let SelfReviewContext {
        idle_agent,
        session_store,
        registry,
        model_catalog,
        storage,
    } = context;
    use crate::commands::SelfReviewCommandRequest;

    match crate::commands::parse_self_review_command(input) {
        Ok(SelfReviewCommandRequest::Set(mode)) => {
            if let Some(agent) = idle_agent {
                agent.lock().await.set_self_review_mode(mode);
            }
            app.modes.self_review_mode = mode;
            push_transient_notice(
                app,
                &crate::commands::self_review_set_message(mode, app.modes.approval_level),
            );
        }
        Ok(SelfReviewCommandRequest::Status) => {
            let mode = app.modes.self_review_mode;
            push_transient_notice(
                app,
                &crate::commands::self_review_status_message(mode, app.modes.approval_level),
            );
        }
        Ok(SelfReviewCommandRequest::OpenModelPicker) => {
            let entries = {
                let session = session_store.lock().await;
                app.sync_cached_model_choices(&session, registry, Some(model_catalog));
                app.choices.cached_model_choices.clone()
            };
            if entries.is_empty() {
                push_command_message(
                    app,
                    CommandOutputKind::Error,
                    "Authorize a provider before setting the self-review model. Try `/authorize <provider>`.",
                );
                return;
            }
            app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
                crate::tui::event::PickerModal::ModelPicker {
                    entries,
                    state: crate::tui::app::ModelPickerState {
                        target: crate::tui::app::ModelPickerTarget::SelfReview,
                        ..Default::default()
                    },
                },
            ))));
        }
        Ok(SelfReviewCommandRequest::ClearModel) => {
            clear_review_model(app, storage).await;
        }
        Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
    }
}
async fn clear_review_model(app: &mut AppState, storage: &crate::storage::Storage) {
    let settings = crate::subagent::BuiltinSubagentSettings::default();
    if let Err(err) = storage
        .upsert_builtin_subagent_settings(crate::subagent::BuiltinSubagentId::SelfReview, &settings)
        .await
    {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to clear self-review model: {err:#}"),
        );
        return;
    }
    app.resources
        .builtin_subagents
        .upsert(crate::subagent::BuiltinSubagentId::SelfReview, settings);
    push_transient_notice(
        app,
        "Self-review model cleared — the reviewer uses the parent model.",
    );
}

pub(in crate::tui::run) async fn sync_agent_self_review_mode(
    mode: crate::self_review::SelfReviewMode,
    agent: &Arc<Mutex<Agent>>,
) {
    agent.lock().await.set_self_review_mode(mode);
}

pub(in crate::tui::run) async fn apply_smol_command(
    input: &str,
    app: &mut AppState,
    agent: Arc<Mutex<Agent>>,
    storage: &crate::storage::Storage,
    sync_agent: bool,
) {
    let request = match crate::commands::parse_smol_command(input) {
        Ok(request) => request,
        Err(message) => {
            push_command_message(app, CommandOutputKind::Error, &message);
            return;
        }
    };
    if !sync_agent {
        return apply_busy_smol(request, app, agent, storage).await;
    }
    let current = agent.lock().await.smol_profile();
    match request.target_preference(current) {
        Some(preference) => {
            if let Err(error) = storage.set_smol_preference(preference).await {
                push_command_message(
                    app,
                    CommandOutputKind::Error,
                    &format!("Failed to save SMOL preference: {error:#}"),
                );
                return;
            }
            let (profile, context_report) = {
                let mut agent = agent.lock().await;
                agent.set_smol_preference(preference);
                (agent.smol_profile(), agent.context_report())
            };
            app.latest_context_report = Some(context_report);
            app.reduce(AppAction::Core(CoreAction::SetSmolMode(profile.enabled)));
            if profile.enabled {
                app.reduce(AppAction::Core(CoreAction::SetPureMode(false)));
            }
            push_transient_notice(app, &crate::commands::smol_set_message(profile));
        }
        None => {
            let profile = agent.lock().await.smol_profile();
            push_transient_notice(app, &crate::commands::smol_status_message(profile));
        }
    }
}
// `sync_agent: false` — the caller is mid-run and the running turn holds
// the agent lock, so nothing here may `agent.lock().await` inline. The
// set still applies for real: the preference is persisted and mirrored
// into app state now, and a background task pushes it onto the agent the
// moment the run releases the lock (the tokio mutex is FIFO, so a later
// idle `/smol` can't be overtaken by this deferred sync).
async fn apply_busy_smol(
    request: crate::commands::SmolCommandRequest,
    app: &mut AppState,
    agent: Arc<Mutex<Agent>>,
    storage: &crate::storage::Storage,
) {
    let mirrored_preference = if app.modes.smol_mode {
        crate::smol::SmolPreference::On
    } else {
        crate::smol::SmolPreference::Off
    };
    // Toggle resolution only needs the effective on/off state, which app
    // state mirrors; the context-window tokens are irrelevant here.
    let mirror = crate::smol::SmolProfile::resolve(mirrored_preference, 0);
    match request.target_preference(mirror) {
        Some(preference) => {
            if let Err(error) = storage.set_smol_preference(preference).await {
                push_command_message(
                    app,
                    CommandOutputKind::Error,
                    &format!("Failed to save SMOL preference: {error:#}"),
                );
                return;
            }
            app.reduce(AppAction::Core(CoreAction::SetSmolMode(
                preference.is_effective(),
            )));
            if preference.is_effective() {
                app.reduce(AppAction::Core(CoreAction::SetPureMode(false)));
            }

            tokio::spawn(async move {
                agent.lock().await.set_smol_preference(preference);
            });
            push_transient_notice(
                app,
                &format!(
                    "SMOL preference set to {}; the running agent picks it up when the current run finishes.",
                    preference.as_str()
                ),
            );
        }
        None => push_transient_notice(
            app,
            if app.modes.smol_mode {
                "SMOL effective profile: on. Preference details are available while idle."
            } else {
                "SMOL effective profile: off. Preference details are available while idle."
            },
        ),
    }
}

pub(in crate::tui::run) async fn apply_pure_command(
    input: &str,
    app: &mut AppState,
    agent: std::sync::Arc<tokio::sync::Mutex<crate::agent::Agent>>,
    sync_agent: bool,
) {
    let request = match crate::commands::parse_pure_command(input) {
        Ok(request) => request,
        Err(message) => {
            push_command_message(app, CommandOutputKind::Error, &message);
            return;
        }
    };
    let is_pure = app.modes.pure_mode;
    let target = match request {
        crate::commands::PureCommandRequest::Toggle => {
            if is_pure {
                crate::commands::PureTarget::Off
            } else {
                crate::commands::PureTarget::On
            }
        }
        crate::commands::PureCommandRequest::Set(target) => target,
        crate::commands::PureCommandRequest::Status => {
            push_transient_notice(app, &crate::commands::pure_status_message(is_pure));
            return;
        }
    };
    let enabled = matches!(target, crate::commands::PureTarget::On);
    // Pure mode is intentionally ephemeral — scoped to this session, not
    // persisted across restarts (unlike smol which is a global preference).
    app.reduce(AppAction::Core(CoreAction::SetPureMode(enabled)));
    if enabled {
        app.reduce(AppAction::Core(CoreAction::SetSmolMode(false)));
    }
    if !sync_agent {
        let agent = agent.clone();
        tokio::spawn(async move {
            agent.lock().await.set_pure_mode(enabled);
        });
    } else {
        let context_report = {
            let mut agent = agent.lock().await;
            agent.set_pure_mode(enabled);
            agent.context_report()
        };
        app.latest_context_report = Some(context_report);
    }
    push_transient_notice(app, &crate::commands::pure_set_message(target));
}

pub(in crate::tui::run) async fn apply_serenity_command(
    input: &str,
    app: &mut AppState,
    storage: &crate::storage::Storage,
) {
    match crate::commands::serenity::parse_serenity_command(input) {
        Ok(request) => match request.target_state(app.modes.serenity_mode) {
            Some(on) => {
                app.reduce(AppAction::Core(CoreAction::SetSerenityMode(on)));
                // Global preference like the theme: the toggle survives
                // restarts. `status` requests never reach this branch.
                if let Err(error) = storage.set_serenity_mode(on).await {
                    push_command_message(
                        app,
                        CommandOutputKind::Error,
                        &format!("Failed to save serenity preference: {error:#}"),
                    );
                }
                push_transient_notice(app, crate::commands::serenity::serenity_set_message(on));
            }
            None => {
                push_transient_notice(
                    app,
                    crate::commands::serenity::serenity_status_message(app.modes.serenity_mode),
                );
            }
        },
        Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
    }
}

/// Handle `/permissions [list|remove <id>]` against the live permission
/// manager. Works in any task state; the caller echoes the command first.
pub(in crate::tui::run) async fn apply_permissions_command(
    input: &str,
    app: &mut AppState,
    permissions: &crate::permissions::PermissionManager,
    domain_permissions: &crate::permissions::PermissionManager,
    storage: &crate::storage::Storage,
    session_id: Option<crate::storage::SessionId>,
) {
    use crate::commands::permissions::PermissionsCommandRequest;
    match crate::commands::permissions::parse_permissions_command(input) {
        Ok(PermissionsCommandRequest::Manage) => {
            // Bare `/permissions` opens the interactive manager built from both
            // rule sets; `list`/`remove` below stay as the scriptable text path.
            crate::tui::runtime_actions::open_permissions_manager(
                app,
                permissions,
                domain_permissions,
                String::new(),
                0,
            );
        }
        Ok(PermissionsCommandRequest::List) => {
            let (deny_floor, defaults) = permissions.builtin_counts();
            let rules = permissions.user_rules();
            let domain_rules = domain_permissions.user_rules();
            let decisions = match session_id {
                Some(session_id) => {
                    match storage.recent_authorization_decisions(session_id, 10).await {
                        Ok(decisions) => decisions,
                        Err(error) => {
                            tracing::warn!(%error, "failed to load authorization decisions");
                            Vec::new()
                        }
                    }
                }
                None => Vec::new(),
            };
            let mut list = crate::commands::permissions::format_permission_rules(
                &rules,
                deny_floor,
                defaults,
                &domain_rules,
                &decisions,
            );
            if let Some([mcp, hooks]) = permissions.extensions() {
                for (title, manager) in [
                    ("MCP", mcp),
                    ("Hooks (restart to unload active definitions)", hooks),
                ] {
                    let rules = manager.user_rules();
                    if !rules.is_empty() {
                        list.push_str(&format!("\n{title}"));
                        for rule in rules {
                            crate::commands::permissions::append_rule_line(&mut list, &rule);
                        }
                    }
                }
            }
            push_command_message(app, CommandOutputKind::Status, &list);
        }
        // `remove` deletes by id and is kind-agnostic at the storage layer, so a
        // domain rule can be pruned through the bash manager; refresh the domain
        // manager afterward so its cache drops the deleted row too.
        Ok(PermissionsCommandRequest::Remove(id)) => match permissions.remove(id).await {
            Ok(true) => {
                if let Some(extensions) = permissions.extensions() {
                    for manager in extensions {
                        if let Err(err) = manager.refresh().await {
                            push_command_message(
                                app,
                                CommandOutputKind::Error,
                                &format!("Rule removed. Failed to refresh extension rules: {err}"),
                            );
                        }
                    }
                }
                if let Err(err) = domain_permissions.refresh().await {
                    tracing::warn!(%err, "failed to refresh domain rules after remove");
                }
                push_command_message(
                    app,
                    CommandOutputKind::Status,
                    &format!("Removed permission rule #{id}."),
                );
            }
            Ok(false) => push_command_message(
                app,
                CommandOutputKind::Status,
                &format!("No persisted permission rule #{id}."),
            ),
            Err(err) => push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("Failed to remove rule #{id}: {err:#}"),
            ),
        },
        Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
    }
}

/// Dispatch a slash command typed while the agent is running. Routing comes
/// from the single declared table (`crate::commands::busy_behavior_for`), and
/// the executors below are shared verbatim with the busy-command modal's
/// "Open read-only view" action (`tui::runtime_actions::submit_busy_command`),
/// so a command behaves identically no matter which non-idle path catches it.
pub(in crate::tui::run) async fn handle_running_slash_command(
    input: &str,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    yolo_mode: &YoloMode,
    state: &mut PersistenceCommandState<'_>,
) -> bool {
    if slash_command_name(input).is_none() {
        return false;
    }

    match crate::commands::busy_behavior_for(input) {
        crate::commands::BusyCommandBehavior::ReadOnlyNow => {
            submit_running_command(app, input);
            apply_non_idle_read_only_command(input, app, deps, state).await;
        }
        crate::commands::BusyCommandBehavior::RunNow => {
            submit_running_command(app, input);
            apply_non_idle_immediate_command(input, app, deps, yolo_mode, state).await;
        }
        crate::commands::BusyCommandBehavior::DeferUntilIdle
        | crate::commands::BusyCommandBehavior::Block => {
            submit_running_command(app, input);
            open_busy_command_modal(app, input, crate::commands::busy_behavior_for(input));
        }
    }

    true
}

/// Serve a `ReadOnlyNow`-classified command from cached / lock-free state.
/// Shared by the running composer path and the busy-command modal path — the
/// arms here must never take the agent lock (held for a run's whole duration).
pub(in crate::tui) async fn apply_non_idle_read_only_command(
    input: &str,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    state: &mut PersistenceCommandState<'_>,
) {
    if let Some(handler) = crate::commands::registry::busy_read_handler(input) {
        handler(busy::BusyContext {
            input,
            app,
            deps,
            state,
        })
        .await;
    } else {
        open_busy_command_modal(app, input, crate::commands::BusyCommandBehavior::Block);
    }
}

/// Shared non-idle message for `/ctx` and `/episodes` when no report has been
/// cached yet: explains the declared idle-only capability instead of a bare
/// apology.
const CTX_UNAVAILABLE_WHILE_BUSY: &str =
    "Context report is not available yet — the live context preview opens when the agent is idle.";

/// Apply a `RunNow`-classified command mid-run. Shared by the running composer
/// path and (transitively) the busy-command modal; every arm must stay
/// lock-free with respect to the agent mutex. Commands classified `RunNow` in
/// `crate::commands::busy_behavior_for` must have an arm here (or be handled
/// by the any-task-state block in event_loop.rs / the persistence fallback);
/// the final arm reports instead of silently dropping input, so a
/// classification/executor mismatch is user-visible rather than a no-op.
async fn apply_non_idle_immediate_command(
    input: &str,
    app: &mut AppState,
    deps: PersistenceCommandDeps<'_>,
    yolo_mode: &YoloMode,
    state: &mut PersistenceCommandState<'_>,
) {
    if let Some(handler) = crate::commands::registry::busy_immediate_handler(input) {
        handler
            .execute(
                busy::BusyContext {
                    input,
                    app,
                    deps,
                    state,
                },
                yolo_mode,
            )
            .await;
    } else {
        let command_name = slash_command_name(input).unwrap_or_default();
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("{command_name} is not wired to run while the agent is busy."),
        );
    }
}

/// Mid-run `/remember`: writes through the memory service directly (the file
/// store, agent-lock-free), mirroring the headless handler in
/// `commands::handlers::common`.
async fn apply_remember_command(
    input: &str,
    app: &mut AppState,
    memory: Option<&crate::memory::MemoryService>,
) {
    let request = match crate::commands::parse_remember_command(input) {
        Ok(request) => request,
        Err(message) => {
            push_command_message(app, CommandOutputKind::Error, &message);
            return;
        }
    };
    let Some(memory) = memory else {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Memory is unavailable in this session.",
        );
        return;
    };
    let entry_type = match request.tier {
        crate::memory::entry::MemoryTier::User => crate::memory::entry::MemoryEntryType::Preference,
        crate::memory::entry::MemoryTier::Project => crate::memory::entry::MemoryEntryType::Project,
    };
    match memory
        .write(
            request.tier,
            entry_type,
            None,
            &request.fact,
            &request.fact,
            None,
        )
        .await
    {
        Ok(written) => push_command_message(
            app,
            CommandOutputKind::Status,
            &format!(
                "remembered: {} ({}) — indexed next session",
                written.entry.description,
                written.entry.path.display()
            ),
        ),
        Err(err) => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Could not save memory: {err:#}"),
        ),
    }
}

/// Mid-run `/memory forget <name>`: deletes through the memory service
/// (agent-lock-free). List/view forms are classified `ReadOnlyNow` and open
/// the manager modal instead.
async fn apply_memory_forget_command(
    input: &str,
    app: &mut AppState,
    memory: Option<&crate::memory::MemoryService>,
) {
    let request = match crate::commands::parse_memory_command(input) {
        Ok(request) => request,
        Err(message) => {
            push_command_message(app, CommandOutputKind::Error, &message);
            return;
        }
    };
    let Some(memory) = memory else {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Memory is unavailable in this session.",
        );
        return;
    };
    let crate::commands::MemoryCommandRequest::Forget { name } = request else {
        // List/view are ReadOnlyNow; getting here means the classification
        // and this executor disagree — surface it.
        push_command_message(
            app,
            CommandOutputKind::Error,
            crate::commands::memory::MEMORY_USAGE,
        );
        return;
    };
    if memory.store().get(&name).is_none() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &crate::commands::unknown_memory_entry_message(&name, &memory.store().entries()),
        );
        return;
    }
    match memory.forget(&name).await {
        Ok(path) => push_command_message(
            app,
            CommandOutputKind::Status,
            &format!("Forgot memory entry {name} ({})", path.display()),
        ),
        Err(err) => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Could not forget {name}: {err:#}"),
        ),
    }
}

pub(in crate::tui) fn cached_usage_report_text(
    report: Option<&crate::agent::ContextReport>,
) -> String {
    let Some(report) = report else {
        return "Usage: session\nNo usage data is available yet.".to_string();
    };
    let mut lines = vec!["Usage: session".to_string()];
    lines.extend(
        crate::context_view::telemetry::CostTelemetry::from_report(report).usage_lines(report),
    );
    lines.join("\n")
}

fn open_perf_report_modal(app: &mut AppState, title: &str, text: &str) {
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::perf_report(title, text),
    )));
}

pub(in crate::tui) fn open_cached_usage_report_modal(app: &mut AppState) {
    let text = cached_usage_report_text(app.latest_context_report.as_ref());
    open_perf_report_modal(app, "Usage", &text);
}

fn open_busy_command_modal(
    app: &mut AppState,
    input: &str,
    behavior: crate::commands::BusyCommandBehavior,
) {
    let rows = busy_command_rows(behavior);
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Detail(
        crate::tui::event::DetailModal::BusyCommand {
            input: input.trim().to_string(),
            rows,
            cursor: 0,
        },
    ))));
}

pub(in crate::tui::run) fn busy_command_rows(
    behavior: crate::commands::BusyCommandBehavior,
) -> Vec<crate::tui::event::BusyCommandRow> {
    use crate::commands::BusyCommandBehavior;
    use crate::tui::event::BusyCommandRow;

    match behavior {
        BusyCommandBehavior::ReadOnlyNow => vec![
            BusyCommandRow::open_read_only(),
            BusyCommandRow::cancel_current_run(),
            BusyCommandRow::dismiss(),
        ],
        BusyCommandBehavior::DeferUntilIdle => vec![
            BusyCommandRow::queue(),
            BusyCommandRow::cancel_current_run(),
            BusyCommandRow::dismiss(),
        ],
        BusyCommandBehavior::RunNow => vec![BusyCommandRow::dismiss()],
        BusyCommandBehavior::Block => vec![
            BusyCommandRow::cancel_current_run(),
            BusyCommandRow::dismiss(),
        ],
    }
}

fn slash_command_name(input: &str) -> Option<&str> {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    trimmed.split_whitespace().next()
}

pub(in crate::tui) async fn open_context_modal_with_preview(
    app: &mut AppState,
    agent: Arc<Mutex<Agent>>,
    agent_busy: bool,
    include_draft: bool,
) {
    if !agent_busy {
        let preview = context_preview_input(app, include_draft);
        let mut agent = agent.lock().await;
        agent.refresh_read_evidence_freshness().await;
        let report = agent.context_report_with_preview(preview).await;
        app.reduce(AppAction::Context(ContextAction::OpenContextPreviewModal(
            Box::new(report),
        )));
        return;
    }
    app.reduce(AppAction::Context(ContextAction::OpenContextModal));
}

pub(in crate::tui) async fn apply_context_control_action(
    app: &mut AppState,
    agent: Arc<Mutex<Agent>>,
    action: ContextControlAction,
) {
    if !app.context_state().view_mode.is_ledger() {
        return;
    }
    let Some(node_id) = app
        .inspector()
        .and_then(|view| view.selected_context_node_id())
    else {
        return;
    };
    let preview = context_preview_input(app, true);
    let mut agent = agent.lock().await;
    if !agent.apply_context_control_action(&node_id, action) {
        return;
    }
    agent.refresh_read_evidence_freshness().await;
    let report = agent.context_report_with_preview(preview).await;
    app.reduce(AppAction::Context(ContextAction::RefreshContextModal(
        Box::new(report),
    )));
}

fn context_preview_input(app: &AppState, include_draft: bool) -> ContextPreviewInput {
    let composer_draft = include_draft
        .then(|| app.input().trim().to_string())
        .filter(|text| !text.is_empty() && !text.starts_with('/'));
    let target_mode = context_preview_target_mode(app);
    let queued_inputs = app
        .queue
        .queued_inputs
        .iter()
        .map(|queued| ContextPreviewUserInput {
            id: Some(queued.id),
            text: queued.text.clone(),
            mode: app.active_mode(),
        })
        .collect();
    ContextPreviewInput {
        composer_draft,
        queued_inputs,
        plan_markdown: (!app.plan.is_empty()).then(|| app.plan.to_markdown()),
        todo_markdown: (!app.todo.is_empty()).then(|| todo_markdown(&app.todo)),
        target_mode,
    }
}

/// Map a [`View`] to the [`AgentMode`] it defaults to. Retained for tests;
/// the runtime source of truth is `app.active_mode()` (synced by the reducer's
/// `default_mode_for_view`).
#[cfg(test)]
pub(in crate::tui::run) fn agent_mode_for_view(view: View) -> AgentMode {
    match view {
        View::Agent => AgentMode::Coding,
        View::Plan => AgentMode::Planning,
    }
}

/// Sync the agent to `app.active_mode()` and regenerate the persisted context
/// report so the tool-schema count (and persona) reflect the current mode.
/// Skipped while the agent is busy to avoid contending for the agent lock;
/// the running task emits a fresh report on completion.
pub(in crate::tui::run) async fn sync_agent_mode_and_refresh(
    app: &mut AppState,
    agent: Arc<Mutex<Agent>>,
) {
    if app.task_state.is_busy() {
        return;
    }
    let mut guard = agent.lock().await;
    // Only reapply on a real change: `set_persona` on a same-name custom
    // persona would re-inject a "switched from X to X" transition message
    // (built-in same-mode is already a no-op in `set_mode`). This runs both on
    // persona-change frames and unconditionally after every run finishes, so
    // it must be idempotent.
    if guard.active_persona() != &app.persona.active_persona {
        guard.set_persona(app.persona.active_persona.clone());
    }
    app.refresh_agent_mirrors(&guard);
    let report = guard.context_report();
    drop(guard);
    app.reduce(AppAction::Context(ContextAction::RefreshContextModal(
        Box::new(report),
    )));
}

/// The persona `/ctx` should preview: the active persona's built-in mode (a
/// custom persona maps to a neutral built-in for the preview).
fn context_preview_target_mode(app: &AppState) -> Option<AgentMode> {
    Some(app.active_mode())
}

fn todo_markdown(todos: &[crate::todo::TodoItem]) -> String {
    let mut markdown = String::from("Todo list:\n");
    for todo in todos {
        markdown.push_str(&format!("- [{}] {}\n", todo.status.label(), todo.content));
    }
    markdown
}

/// Outcome of matching a composer submit against the custom slash commands.
#[derive(Debug)]
pub(in crate::tui::run) enum CustomCommandSubmit {
    /// Not a custom command; route the submit as usual.
    NotCustom,
    /// A custom command that cannot run; the error is already in the
    /// transcript and the composer is left intact.
    Rejected,
    /// Run this rewritten submission as an ordinary prompt. `routing_input`
    /// replaces the display text for summary labels and routing.
    Run {
        submission: crate::tui::app::ComposerSubmission,
        routing_input: String,
    },
}

/// Resolve an idle composer submit that invokes a custom command
/// (`.bonsai/commands/<name>.md`). The command files are re-scanned first so
/// edits apply without a restart. The transcript keeps what the user typed;
/// the model receives the expanded prompt, with pasted chips already spliced
/// into the arguments.
pub(in crate::tui::run) fn resolve_custom_command_submit(
    app: &mut AppState,
    submission: &crate::tui::app::ComposerSubmission,
    input: &str,
) -> CustomCommandSubmit {
    if input.trim_start().starts_with("/mcp:") {
        return CustomCommandSubmit::NotCustom;
    }
    let Some(name) = slash_command_name(input) else {
        return CustomCommandSubmit::NotCustom;
    };
    // Re-scan on every slash submit (cheap: a handful of directory reads), so
    // `/help` and a just-written command file reflect the disk immediately.
    let registry = app.resources.custom_commands.reload();
    if crate::commands::is_builtin_command(name) {
        return CustomCommandSubmit::NotCustom;
    }
    // Expand from the model payload so pasted chips in the arguments carry
    // their content; fall back to the display text.
    let resolved = match registry.resolve(&submission.input.text) {
        Ok(None) => registry.resolve(input),
        other => other,
    };
    let expansion = match resolved {
        Ok(Some(expansion)) => expansion,
        Ok(None) => return CustomCommandSubmit::NotCustom,
        Err(err) => {
            push_command_message(app, CommandOutputKind::Error, &format!("{err}."));
            return CustomCommandSubmit::Rejected;
        }
    };
    let mut rewritten = submission.clone();
    rewritten.transcript_text = input.trim().to_string();
    rewritten.input.text = expansion.prompt.clone();
    CustomCommandSubmit::Run {
        submission: rewritten,
        routing_input: expansion.prompt,
    }
}

fn submit_running_command(app: &mut AppState, input: &str) {
    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
    app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
        input.trim().to_string(),
    )));
}

pub(in crate::tui::run) fn enqueue_running_follow_up(
    app: &mut AppState,
    tasks: &TaskController,
    delivery: FollowUpDelivery,
    registry: &crate::provider::ProviderRegistry,
    catalog: Option<&crate::model_catalog::ModelCatalog>,
) -> bool {
    // Snapshot the composer: `display` is what the transcript shows and what the
    // slash-command guards test; the retained content rebuilds the expanded
    // model payload when the pending foreground turn starts.
    let submission = app.composer.submission();
    let display = submission.display_text.trim().to_string();

    if display.is_empty() {
        return false;
    }
    if display.starts_with('/') {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Slash commands cannot be sent as a busy-state follow-up.",
        );
        return false;
    }
    // Vision gate against the running model, so a queued image can't reach a
    // model that can't see it.
    if submission.input.has_images()
        && !crate::model_resolution::model_supports_vision(
            registry,
            catalog,
            &app.provider,
            &app.model,
        )
    {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "This model can't see images — remove the [Image N] chip or switch models.",
        );
        return false;
    }

    let content = app.composer.content();
    let id = app.next_queued_input_id();
    let mode = tasks
        .active_agent_mode()
        .unwrap_or_else(|| app.active_mode());
    let action = match delivery {
        FollowUpDelivery::Steer => AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id,
                text: display,
                content,
                mode,
            },
        )),
        FollowUpDelivery::Queue => AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::QueueNextInput {
                id,
                text: display,
                content,
                mode,
            },
        )),
    };
    app.reduce(action);
    if delivery == FollowUpDelivery::Queue {
        super::goal::send_running_follow_up(app, tasks);
    }
    true
}

pub(in crate::tui) fn push_command_message(
    app: &mut AppState,
    kind: CommandOutputKind,
    text: &str,
) {
    app.reduce(AppAction::Core(CoreAction::CommandOutput {
        kind,
        text: text.to_string(),
    }));
}

pub(in crate::tui) fn push_transient_notice(app: &mut AppState, text: &str) {
    app.set_session_toast(text);
}

pub(in crate::tui) fn non_empty_trimmed(value: String) -> Option<String> {
    let value = value.trim().to_string();
    (!value.is_empty()).then_some(value)
}

pub(in crate::tui) async fn open_cached_model_picker(
    app: &mut AppState,
    session_store: Arc<Mutex<SessionStore>>,
    registry: Arc<ProviderRegistry>,
    model_catalog: Arc<ModelCatalog>,
) {
    let entries = {
        let session = session_store.lock().await;
        cached_model_picker_entries(&registry, &session, Some(&model_catalog))
    };
    if entries.is_empty() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Authorize a provider before running /model. Try `/authorize <provider>`.",
        );
        return;
    }

    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::ModelPicker {
            entries,
            state: Default::default(),
        },
    ))));
}

fn cached_model_picker_entries(
    registry: &ProviderRegistry,
    session: &SessionStore,
    catalog: Option<&ModelCatalog>,
) -> Vec<ModelOption> {
    registry
        .all()
        .iter()
        .flat_map(|factory| {
            let metadata = factory.metadata();
            let provider_id = metadata.id.as_ref();
            let Some(provider_session) = session.providers.get(provider_id) else {
                return Vec::new();
            };
            if !factory.is_authorized(provider_session) {
                return Vec::new();
            }
            let provider_label = metadata.display_name.to_string();
            crate::model_catalog::available_model_ids_for_provider(
                catalog,
                provider_id,
                metadata,
                &provider_session.model,
            )
            .into_iter()
            .map(|model| {
                ModelOption::from_provider_model(
                    catalog,
                    provider_id,
                    &provider_label,
                    session,
                    metadata,
                    model,
                )
            })
            .collect::<Vec<_>>()
        })
        .collect()
}

/// Build the focused workflow prompt used by `/commit`.
pub(in crate::tui) fn commit_workflow_prompt() -> String {
    "Create a git commit for the current repository changes.\n\n\
Workflow:\n\
1. Inspect the worktree using the `git` read tool: `status`, staged `diff`, and unstaged `diff`. For untracked files shown by status, read them as needed to understand what would be committed.\n\
2. If the staged diff has changes, commit only the staged index. Do not run `git add` or stage extra files; preserve the user's partial-commit workflow.\n\
3. If nothing is staged but worktree changes or untracked files exist, run `git add -A` through `bash`, then inspect the staged diff again with the `git` tool.\n\
4. If the repository is clean, stop and say there is nothing to commit.\n\
5. Generate a Conventional Commit message from the committed changes: `type(scope): summary`, <=70 chars; add a body only when useful.\n\
6. Create the commit with `git commit` through `bash` only. Do not edit files, change branches, reset/revert, or amend existing commits.\n\
7. After committing, report the commit hash and message. If git refuses to commit, stop and show the error."
        .to_string()
}

/// Build the focused workflow prompt used by `/init`.
pub(in crate::tui) fn init_workflow_prompt() -> String {
    "Create concise, project-aware root `AGENTS.md` guidance through the normal read/write tools and permission flow. Do not use direct filesystem APIs or invent unverified commands.\n\n\
Workflow:\n\
1. Inspect a bounded set of authoritative project sources: relevant manifests, README or contributor documentation, CI and task-runner configuration, and the shallow source layout. Read further only when one of those sources points to a specific project rule.\n\
2. Check whether root `AGENTS.md` exists. If it exists, use the `question` tool with exactly two choices: leave it unchanged, or review and improve it while preserving useful verified project rules. If the user chooses leave it unchanged, make no mutation and report that choice.\n\
3. When creating or improving the file, include only verified, actionable facts. Keep it compact and adaptive: include a one- or two-line purpose and primary stack, exact everyday setup/run/build/test/format/lint commands only when verified, a selective map of key entry points or directories for common changes, and material project-specific conventions or hazards such as test placement or generated-file boundaries. Omit sections that have no evidence.\n\
4. Do not add generic coding etiquette, TODO placeholders, exhaustive dependency or file lists, volatile machine state, secrets, prose already obvious from standard manifests, a redundant `# AGENTS.md` title, or copied detailed documentation. Prefer a pointer to detailed docs when useful.\n\
5. Write only root `AGENTS.md` with the normal file tools after reading its current contents when it exists. Preserve useful verified rules during an improvement; do not overwrite it when the user chose leave unchanged.\n\
6. Finish by summarizing the evidence used and the concise guidance written. State that newly written steering is loaded on the next launch."
        .to_string()
}

/// Build the focused workflow prompt used by `/pr`.
pub(in crate::tui) fn pr_workflow_prompt() -> String {
    "Create or update a GitHub pull request for the current branch.\n\n\
Workflow:\n\
1. Inspect repository state using supported `git` read-tool operations: `status` for the current branch and worktree state, then `log` and `diff` against the likely base. Try common base refs such as `origin/main`, `origin/master`, `main`, and `master`; if none work, stop and say the base branch could not be determined.\n\
2. Require committed changes on a non-default feature branch. If there are uncommitted changes, stop and ask the user to commit or stash them first. If there are no commits ahead of the base, stop.\n\
3. Check GitHub CLI availability and auth with `gh` through `bash` (`gh --version`, then an auth/status command). If `gh` is missing or unauthenticated, stop with the exact blocker.\n\
4. Check for an existing PR for the current branch with `gh pr view` through `bash`. If one exists, reuse it; do not create a duplicate.\n\
5. If no PR exists, generate a concise title and body from the branch diff/log, then create the PR with `gh pr create` through `bash`. Do not push, force-push, change branches, reset/revert, amend, or edit files.\n\
6. After creating or finding the PR, read review/comments with `gh pr view --comments` through `bash` and summarize any actionable feedback.\n\
7. Report the PR URL, title, and whether it was created or already existed. If a command fails, stop and show the error."
        .to_string()
}

async fn start_focused_coding_workflow(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    prompt: String,
    completion_contract: crate::agent::TaskCompletionContract,
    status: &str,
) -> bool {
    if app.task_state.is_busy() {
        return false;
    }

    app.reduce(AppAction::Core(CoreAction::SetView(View::Agent)));
    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(std::time::Instant::now());
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        status.to_string(),
    ))));
    sync_agent_self_review_mode(app.modes.self_review_mode, &agent).await;
    if let Err(err) = tasks.start_focused_coding_run(agent, prompt, completion_contract, sink) {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
        return false;
    }
    true
}

/// Starts a focused coding-agent workflow that inspects the worktree and creates
/// one Conventional Commit when there are pending changes.
pub(in crate::tui) async fn commit_changes(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
) -> bool {
    start_focused_coding_workflow(
        app,
        tasks,
        agent,
        sink,
        commit_workflow_prompt(),
        crate::agent::TaskCompletionContract::action(),
        "Committing pending changes",
    )
    .await
}

/// Starts a focused coding-agent workflow that creates or improves root project
/// steering using ordinary permissioned tools.
pub(in crate::tui) async fn initialize_agents_md(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
) -> bool {
    start_focused_coding_workflow(
        app,
        tasks,
        agent,
        sink,
        init_workflow_prompt(),
        crate::agent::TaskCompletionContract::workspace_action(),
        "Preparing project-aware AGENTS.md guidance",
    )
    .await
}

async fn run_verification_profile(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    project_root: &Path,
    kind: crate::verification::VerificationKind,
) -> bool {
    let workflow = {
        let guard = agent.lock().await;
        let profile = crate::verification::VerificationProfile::resolve(
            project_root,
            &guard.config().verification,
        );
        profile
            .workflow_prompt(kind)
            .map(|prompt| crate::verification::VerificationWorkflow {
                kind,
                checks: profile.checks(kind).to_vec(),
                prompt,
            })
    };
    let workflow = match workflow {
        Ok(workflow) => workflow,
        Err(message) => {
            push_command_message(app, CommandOutputKind::Error, &message);
            return false;
        }
    };
    if app.task_state.is_busy() {
        return false;
    }
    app.reduce(AppAction::Core(CoreAction::SetView(View::Agent)));
    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(std::time::Instant::now());
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        format!("Running {} verification", kind.label()),
    ))));
    sync_agent_self_review_mode(app.modes.self_review_mode, &agent).await;
    if let Err(err) = tasks.start_verification_run(agent, workflow, sink) {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
        return false;
    }
    true
}

pub(in crate::tui) async fn run_test_profile(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    project_root: &Path,
) -> bool {
    run_verification_profile(
        app,
        tasks,
        agent,
        sink,
        project_root,
        crate::verification::VerificationKind::Test,
    )
    .await
}

pub(in crate::tui) async fn run_build_profile(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    project_root: &Path,
) -> bool {
    run_verification_profile(
        app,
        tasks,
        agent,
        sink,
        project_root,
        crate::verification::VerificationKind::Build,
    )
    .await
}

pub(in crate::tui::run) struct RetryCommandDeps<'a> {
    pub(in crate::tui::run) agent: Arc<Mutex<Agent>>,
    pub(in crate::tui::run) sink: SharedSink,
    pub(in crate::tui::run) session_store: Arc<Mutex<SessionStore>>,
    pub(in crate::tui::run) registry: Arc<ProviderRegistry>,
    pub(in crate::tui::run) model_catalog: Arc<ModelCatalog>,
    pub(in crate::tui::run) storage: &'a Storage,
    pub(in crate::tui::run) session_id: SessionId,
}

pub(in crate::tui::run) async fn retry_last_turn(
    input: &str,
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: RetryCommandDeps<'_>,
) -> bool {
    let request = match crate::commands::retry::parse_retry_command(input) {
        Ok(request) => request,
        Err(message) => {
            push_command_message(app, CommandOutputKind::Error, &message);
            return false;
        }
    };
    if app.task_state.is_busy() {
        return false;
    }
    if !deps.agent.lock().await.can_retry_last_turn() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "No user turn is available to retry in this conversation.",
        );
        return false;
    }

    if let Some(shortcut) = request.model_shortcut {
        let switched = switch_retry_model(shortcut, &deps).await;
        let selection = match switched {
            Ok(selection) => selection,
            Err(message) => {
                push_command_message(app, CommandOutputKind::Error, &message);
                return false;
            }
        };
        app.provider = selection.provider.clone();
        app.model = selection.model.clone();
        app.reasoning = selection.reasoning;
        app.refresh_agent_mirrors(&*deps.agent.lock().await);
        push_transient_notice(
            app,
            &format!(
                "Retry model set to {} ({}, reasoning: {}).",
                selection.model,
                shortcut.as_command(),
                selection.reasoning
            ),
        );
    }

    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(std::time::Instant::now());
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        "Retrying latest turn".to_string(),
    ))));
    sync_agent_self_review_mode(app.modes.self_review_mode, &deps.agent).await;
    let persona = app.persona.active_persona.clone();
    if let Err(err) = tasks.start_agent_retry(deps.agent, deps.sink, persona) {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
        return false;
    }
    true
}

async fn switch_retry_model(
    shortcut: crate::model_role::ModelShortcutKey,
    deps: &RetryCommandDeps<'_>,
) -> Result<ProviderRunSelection, String> {
    let (selection, prepared) = {
        let mut session = deps.session_store.lock().await;
        let original_session = session.clone();
        let Some(shortcut_selection) = crate::model_role::resolve_model_shortcut(
            &deps.registry,
            &session,
            Some(&deps.model_catalog),
            shortcut,
        ) else {
            return Err(format!(
                "No model shortcut is assigned to {}. Open /model, focus the Reasoning pane, and press {} on a model to assign it.",
                shortcut.as_command(),
                shortcut.as_char()
            ));
        };
        let resolved = crate::commands::ResolvedModelSelection::from(&shortcut_selection);
        let reasoning = crate::commands::apply_model_selection(
            &deps.registry,
            &mut session,
            Some(&deps.model_catalog),
            &resolved,
            shortcut_selection.reasoning,
        );
        let selection = ProviderRunSelection {
            provider: session.provider_label().to_string(),
            model: session.current_session().model.clone(),
            reasoning,
        };
        if let Err(err) = session.save_async().await {
            *session = original_session;
            return Err(format!("Failed to save retry model: {err:#}"));
        }

        (
            selection,
            PreparedModel::new(&session, &deps.registry, &deps.model_catalog),
        )
    };
    prepared.install(&mut *deps.agent.lock().await, &deps.registry);
    if let Err(err) = deps
        .storage
        .set_session_run_selection(
            deps.session_id,
            &selection.provider,
            &selection.model,
            selection.reasoning,
        )
        .await
    {
        tracing::warn!(
            error = %format!("{err:#}"),
            "failed to persist retry model on active session"
        );
    }
    Ok(selection)
}
struct PreparedModel {
    session: SessionStore,
    provider: Box<dyn crate::provider::Provider>,
    window: usize,
    estimator: crate::provider::PromptEstimator,
}
impl PreparedModel {
    fn new(session: &SessionStore, registry: &ProviderRegistry, catalog: &ModelCatalog) -> Self {
        Self {
            session: session.clone(),
            provider: build_provider(registry, session, Some(catalog)),
            window: context_window_for_current_model_with_catalog(registry, session, Some(catalog))
                as usize,
            estimator: prompt_estimator_for_current_model_with_catalog(
                registry,
                session,
                Some(catalog),
            ),
        }
    }
    fn install(self, agent: &mut Agent, registry: &ProviderRegistry) {
        agent.set_provider(
            self.provider,
            self.window,
            self.estimator,
            crate::model_resolution::active_model_identity(&self.session),
        );
        agent.set_project_info_provider(crate::model_resolution::project_info_provider_state(
            registry,
            &self.session,
        ));
    }
}

/// Starts a focused coding-agent workflow that creates or reuses a pull request
/// for the current branch through the existing `bash`/`gh` path.
pub(in crate::tui) async fn create_pull_request(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
) -> bool {
    start_focused_coding_workflow(
        app,
        tasks,
        agent,
        sink,
        pr_workflow_prompt(),
        crate::agent::TaskCompletionContract::action(),
        "Preparing pull request",
    )
    .await
}

pub(in crate::tui) async fn implement_plan(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    todo_store: SharedTodoStore,
    plan_store: SharedPlanStore,
) -> bool {
    implement_plan_with_context(
        app,
        tasks,
        agent,
        sink,
        todo_store,
        plan_store,
        crate::agent::PlanContextMode::Clean,
    )
    .await
}

pub(in crate::tui) async fn open_start_plan_choice(
    app: &mut AppState,
    plan_store: &SharedPlanStore,
) {
    if app.task_state.is_busy() {
        return;
    }
    let shared_plan = plan_store.lock().await.clone();
    let plan = if shared_plan.is_empty() {
        &app.plan
    } else {
        app.plan = shared_plan;
        &app.plan
    };
    if plan.is_empty() {
        app.reduce(AppAction::Core(CoreAction::CommandOutput {
            kind: CommandOutputKind::Status,
            text: "The plan canvas is empty — press Shift+Tab to switch to the plan agent and draft it first, then type /start."
                .to_string(),
        }));
        return;
    }
    if plan.is_phased() && plan.next_phase_with_pending(None).is_none() {
        app.reduce(AppAction::Core(CoreAction::CommandOutput {
            kind: CommandOutputKind::Status,
            text: "Every phase is already complete — nothing to implement.".to_string(),
        }));
        return;
    }
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::StartPlanChoice { cursor: 0 },
    ))));
}

pub(in crate::tui) async fn implement_plan_with_context(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    todo_store: SharedTodoStore,
    plan_store: SharedPlanStore,
    context_mode: crate::agent::PlanContextMode,
) -> bool {
    if app.task_state.is_busy() {
        return false;
    }

    let Some((plan, phase)) = pending_plan(app, &plan_store).await else {
        return false;
    };
    seed_plan_todos(app, &todo_store, &plan, phase).await;
    app.reduce(AppAction::Core(CoreAction::SetView(View::Agent)));
    if !plan.title.trim().is_empty() {
        app.session.summary = plan.title.clone();
    }
    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(std::time::Instant::now());
    let thinking = match phase.and_then(|index| plan.phases.get(index)) {
        Some(plan_phase) => format!("Implementing {}", plan_phase.name),
        None => "Implementing the plan".to_string(),
    };
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        thinking,
    ))));
    sync_agent_self_review_mode(app.modes.self_review_mode, &agent).await;
    if let Err(err) =
        tasks.start_implement_plan_with_context(agent, plan, sink, phase, context_mode)
    {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
        app.plan_run.plan_execution = None;
        return false;
    }
    true
}
async fn pending_plan(
    app: &mut AppState,
    plan_store: &SharedPlanStore,
) -> Option<(crate::plan::PlanDoc, Option<usize>)> {
    let shared_plan = plan_store.lock().await.clone();
    let plan = if shared_plan.is_empty() {
        app.plan.clone()
    } else {
        app.plan = shared_plan.clone();
        shared_plan
    };

    if plan.is_empty() {
        app.reduce(AppAction::Core(CoreAction::CommandOutput {
            kind: CommandOutputKind::Status,
            text: "The plan canvas is empty — press Shift+Tab to switch to the plan agent and draft it first, then type /start."
                .to_string(),
        }));
        return None;
    }

    // Phased plans run one phase at a time and auto-advance; flat plans hand
    // off the whole checklist. Start with the first phase that still has
    // pending tasks and seed only its todos.
    let phase = if plan.is_phased() {
        match plan.next_phase_with_pending(None) {
            Some(index) => Some(index),
            None => {
                app.reduce(AppAction::Core(CoreAction::CommandOutput {
                    kind: CommandOutputKind::Status,
                    text: "Every phase is already complete — nothing to implement.".to_string(),
                }));
                return None;
            }
        }
    } else {
        None
    };

    Some((plan, phase))
}
async fn seed_plan_todos(
    app: &mut AppState,
    todo_store: &SharedTodoStore,
    plan: &crate::plan::PlanDoc,
    phase: Option<usize>,
) {
    let todos = match phase {
        Some(index) => plan.phase_todo_items(index),
        None => plan.tasks_as_todo_items(),
    };

    {
        let mut store = todo_store.lock().await;
        if todos.is_empty() {
            store.clear();
        } else {
            store.set_todos(todos.clone());
        }
    }
    app.todo = todos;
    app.plan_run.plan_execution =
        phase.map(|phase_index| crate::tui::app::PlanExecution { phase_index });
    // A fresh phased run follows its own live phase; drop any resting phase left
    // over from a previous run so the card doesn't briefly show the old one.
    app.plan_run.resting_todo_phase = None;
    app.plan_run.phase_advance = None;
}

/// Hands the pending changes to the coding agent for review: switches to the
/// agent view, pre-seeds the conversation with the `git` diff for `scope` and
/// a review instruction, and kicks off a fresh run. With no changes in the
/// chosen scope the agent loop is skipped and a status line explains why.
pub(in crate::tui) async fn review_changes(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    scope: crate::agent::ReviewScope,
    sink: SharedSink,
    preflight: ReviewCanvasPreflightDeps<'_>,
) -> bool {
    review_changes_with_workflow(
        app,
        tasks,
        agent,
        scope,
        sink,
        preflight,
        ReviewCommandWorkflow::General,
    )
    .await
}

/// Run the curated security reviewer over the uncommitted diff. It shares the
/// normal review persona's enforced read-only registry.
pub(in crate::tui) async fn security_review_changes(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    sink: SharedSink,
    preflight: ReviewCanvasPreflightDeps<'_>,
) -> bool {
    review_changes_with_workflow(
        app,
        tasks,
        agent,
        crate::agent::ReviewScope::Uncommitted,
        sink,
        preflight,
        ReviewCommandWorkflow::Security,
    )
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewCommandWorkflow {
    General,
    Security,
}

async fn review_changes_with_workflow(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: Arc<Mutex<Agent>>,
    scope: crate::agent::ReviewScope,
    sink: SharedSink,
    preflight: ReviewCanvasPreflightDeps<'_>,
    workflow: ReviewCommandWorkflow,
) -> bool {
    if app.task_state.is_busy() {
        return false;
    }

    app.reduce(AppAction::Core(CoreAction::SetView(View::Agent)));
    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.mark_run_started(std::time::Instant::now());
    let activity = match workflow {
        ReviewCommandWorkflow::General => format!("Reviewing: {}", scope.label()),
        ReviewCommandWorkflow::Security => {
            format!("Security review: {}", scope.label())
        }
    };
    app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
        activity,
    ))));
    sync_agent_self_review_mode(app.modes.self_review_mode, &agent).await;
    let started = match workflow {
        ReviewCommandWorkflow::General => {
            tasks.start_review(app, agent, scope, sink, preflight).await
        }
        ReviewCommandWorkflow::Security => {
            tasks
                .start_security_review(app, agent, scope, sink, preflight)
                .await
        }
    };
    match started {
        Ok(true) => true,
        Ok(false) => {
            app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));
            push_command_message(
                app,
                CommandOutputKind::Status,
                &format!("No changes to review for {}.", scope.label()),
            );
            false
        }
        Err(err) => {
            app.reduce(AppAction::Core(CoreAction::Runtime(
                RuntimeEvent::TaskPanicked(err),
            )));
            false
        }
    }
}

pub(in crate::tui) async fn mark_started_saved_plan(
    app: &mut AppState,
    storage: &Storage,
    current_session_id: SessionId,
) {
    let Some(plan_id) = app.session.saved_plan_id else {
        return;
    };
    match storage.mark_plan_started(plan_id, current_session_id).await {
        Ok(true) => {}
        Ok(false) => {
            push_command_message(
                app,
                CommandOutputKind::Error,
                &format!(
                    "Saved plan #{plan_id} is no longer in the library; execution was not linked."
                ),
            );
        }
        Err(err) => {
            push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("Failed to link saved plan #{plan_id}: {err:#}"),
            );
        }
    }
}

pub(in crate::tui) fn switch_model_selection(
    selection: ModelSelection,
    app: &mut AppState,
    agent: Arc<Mutex<Agent>>,
    session_store: Arc<Mutex<SessionStore>>,
    registry: Arc<ProviderRegistry>,
    model_catalog: Arc<ModelCatalog>,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
) {
    if app.task_state.is_busy() {
        return;
    }
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Command,
    )));
    let generation = app.command_generation();
    // Captured before the spawn: the picker choice is recorded against the
    // mode that was active when the user made it.
    let active_mode = app.persona.active_persona.builtin();
    tracing::info!(
        provider = %selection.provider_id,
        connection = %selection.connection_id,
        model = %selection.model,
        model_id = selection.model_id.as_deref().unwrap_or(""),
        reasoning = %selection.reasoning,
        "switching model"
    );
    tokio::spawn(async move {
        let result = apply_picker_selection(
            selection,
            active_mode,
            &session_store,
            &registry,
            &model_catalog,
            &agent,
        )
        .await;
        let event = match result {
            Ok((provider, status_messages, context_report)) => {
                let mut messages = Vec::new();
                for text in status_messages {
                    messages.push(CommandOutputEvent {
                        kind: CommandOutputKind::Status,
                        text,
                    });
                }
                RuntimeEvent::Command(CommandEvent::Finished(Box::new(
                    CommandOutcomeEvent::Applied {
                        generation: Some(generation),
                        clear_transcript: false,
                        messages,
                        provider: Some(Box::new(provider)),
                        context_report: Some(Box::new(context_report)),
                        quit: false,
                        open_modal: None,
                    },
                )))
            }
            Err(err) => {
                tracing::warn!(error = %err, "model switch failed");
                RuntimeEvent::Command(CommandEvent::Finished(Box::new(
                    CommandOutcomeEvent::Applied {
                        generation: Some(generation),
                        clear_transcript: false,
                        messages: vec![CommandOutputEvent {
                            kind: CommandOutputKind::Error,
                            text: format!("Failed to save model selection: {err:#}"),
                        }],
                        provider: None,
                        context_report: None,
                        quit: false,
                        open_modal: None,
                    },
                )))
            }
        };
        let _ = sender.send(event);
    });
}
async fn apply_picker_selection(
    selection: ModelSelection,
    active_mode: Option<crate::agent::AgentMode>,
    store: &Mutex<SessionStore>,
    registry: &ProviderRegistry,
    catalog: &ModelCatalog,
    agent: &Mutex<Agent>,
) -> anyhow::Result<(
    ProviderRunSelection,
    Vec<String>,
    crate::agent::ContextReport,
)> {
    let (prepared, selection, messages) = {
        let mut session = store.lock().await;
        let reasoning = selection.reasoning;
        let model_selection = resolve_picker_selection(selection, &session, registry, catalog)?;
        let display_name = registry
            .lookup(&model_selection.provider_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown provider '{}'", model_selection.provider_id))?
            .metadata()
            .display_name
            .to_string();
        let old_context_window =
            crate::model_resolution::context_window_for_current_model_with_catalog(
                registry,
                &session,
                Some(catalog),
            ) as usize;
        let previous_selection = session.current_model_selection_input();
        let normalized_reasoning = crate::commands::apply_model_selection(
            registry,
            &mut session,
            Some(catalog),
            &model_selection,
            reasoning,
        );
        crate::commands::record_active_mode_model(&mut session, active_mode, previous_selection);
        let mut messages = Vec::new();
        if let Some(fallback) = (normalized_reasoning != reasoning).then(|| {
            format!(
                "Reasoning {} is not supported by {} / {}; using default.",
                reasoning, display_name, model_selection.model
            )
        }) {
            messages.push(fallback);
        }
        let new_context_window =
            crate::model_resolution::context_window_for_current_model_with_catalog(
                registry,
                &session,
                Some(catalog),
            ) as usize;
        if let Some(warning) = crate::commands::context_window_downgrade_warning(
            old_context_window,
            new_context_window,
        ) {
            messages.push(warning);
        }
        let selection = ProviderRunSelection {
            provider: session.provider_label().to_string(),
            model: session.current_session().model.clone(),
            reasoning: normalized_reasoning,
        };

        (
            PreparedModel::new(&session, registry, catalog),
            selection,
            messages,
        )
    };
    prepared.session.save_async().await?;
    let mut guard = agent.lock().await;
    prepared.install(&mut guard, registry);
    Ok((selection, messages, guard.context_report()))
}
fn resolve_picker_selection(
    selection: ModelSelection,
    session: &SessionStore,
    registry: &ProviderRegistry,
    catalog: &ModelCatalog,
) -> anyhow::Result<crate::commands::ResolvedModelSelection> {
    let ModelSelection {
        provider_id,
        connection_id: selected_connection_id,
        model_id: selected_model_id,
        model,
        selection_input,
        ..
    } = selection;
    let resolved_selection = selection_input.as_deref().and_then(|input| {
        crate::commands::resolve_model_selection(registry, session, Some(catalog), input)
    });
    if let Some(resolved) = resolved_selection {
        return Ok(resolved);
    }
    let connection_id = selected_connection_id
        .parse::<crate::model_catalog::ConnectionId>()
        .ok();
    let model_id = selected_model_id
        .as_deref()
        .map(str::parse::<crate::model_catalog::ModelId>)
        .transpose()
        .context("Invalid selected model id")?;
    Ok(crate::commands::ResolvedModelSelection {
        provider_id,
        connection_id,
        model_id,
        model,
    })
}

pub(in crate::tui::run) fn summarize_input(input: &str) -> String {
    const MAX_CHARS: usize = 120;
    let text = input.trim();
    if text.chars().count() <= MAX_CHARS {
        text.to_string()
    } else {
        let truncated: String = text.chars().take(MAX_CHARS).collect();
        format!("{}…", truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::QueuedInput;

    fn app() -> AppState {
        AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        )
    }

    #[test]
    fn transient_notice_does_not_create_a_transcript_row() {
        let mut app = app();

        push_transient_notice(&mut app, "SMOL preference set to on.");

        assert!(app.transcript.is_empty());
        assert_eq!(
            app.notices
                .session_toast
                .as_ref()
                .map(|toast| toast.text.as_str()),
            Some("SMOL preference set to on.")
        );
    }

    fn idle_signature(input: &str) -> Option<(&'static str, &str, bool)> {
        idle_slash_command(input).map(|command| {
            (
                command.name,
                command.argument,
                command.dispatches_model_work(),
            )
        })
    }

    #[test]
    fn idle_slash_command_parses_exact_form_commands_without_args_only() {
        for name in [
            "/model",
            "/ctx",
            "/episodes",
            "/start",
            "/test",
            "/build",
            "/init",
            "/security-review",
            "/settings",
        ] {
            assert_eq!(
                idle_signature(name).map(|(command, _, _)| command),
                Some(name)
            );
        }
        assert_eq!(idle_signature("/models"), Some(("/model", "", false)));
        assert_eq!(
            idle_signature("/review external local --scope staged"),
            Some(("/review", "external local --scope staged", false))
        );
        assert_eq!(idle_signature("/retry f"), Some(("/retry", "f", true)));
        assert_eq!(idle_signature("/retry\tf"), Some(("/retry", "f", true)));
        for input in [
            "/model sonnet",
            "/ctx foo",
            "/episodes now",
            "/security-review now",
        ] {
            assert!(
                idle_slash_command(input).is_none(),
                "{input} must reach the generic command handler"
            );
        }
        assert_eq!(
            idle_signature("/init improve"),
            Some(("/init", "improve", false))
        );
        assert_eq!(
            idle_signature("/initfoo"),
            Some(("/init", "foo", false)),
            "prefixed init typos must report usage without starting model work"
        );
    }

    #[test]
    fn model_work_classification_covers_inline_run_commands() {
        for input in [
            "/start",
            "/continue",
            "/test",
            "/build",
            "/retry",
            "/commit",
            "/init",
            "/pr",
            "/review",
            "/security-review",
        ] {
            assert!(
                idle_slash_command(input).is_some_and(IdleSlashCommand::dispatches_model_work),
                "{input} should be gated before model work"
            );
        }
        for input in ["/ctx", "/model", "/settings", "/skills", "/theme"] {
            assert!(
                idle_slash_command(input).is_some_and(|command| !command.dispatches_model_work()),
                "{input} should remain available without a budget warning"
            );
        }
    }

    #[test]
    fn init_workflow_prompt_requires_evidence_preservation_and_next_launch_notice() {
        let prompt = init_workflow_prompt();

        for required in [
            "bounded set of authoritative project sources",
            "exactly two choices",
            "leave it unchanged",
            "preserving useful verified project rules",
            "only verified, actionable facts",
            "exact everyday setup/run/build/test/format/lint commands only when verified",
            "compact and adaptive",
            "generic coding etiquette",
            "normal file tools",
            "loaded on the next launch",
        ] {
            assert!(
                prompt.contains(required),
                "missing prompt contract: {required}"
            );
        }
        assert!(!prompt.contains("cargo build"));
        assert!(!prompt.contains("npm test"));
    }

    #[test]
    fn idle_slash_command_distinguishes_agents_browser_and_composer() {
        assert_eq!(idle_signature("/agents"), Some(("/agents", "", false)));
        assert_eq!(
            idle_signature("/agents new"),
            Some(("/agents", "new", false))
        );
        assert!(idle_slash_command("/agents delete").is_none());
    }

    #[test]
    fn idle_slash_command_routes_token_form_commands_with_any_args() {
        for (input, name, argument) in [
            ("/yolo on", "/yolo", "on"),
            ("/autonomy", "/autonomy", ""),
            ("/smol status", "/smol", "status"),
            ("/serenity status", "/serenity", "status"),
            ("/self-review off", "/self-review", "off"),
            ("/sandbox on", "/sandbox", "on"),
            ("/wizard local", "/wizard", "local"),
        ] {
            assert_eq!(idle_signature(input), Some((name, argument, false)));
        }
    }

    #[test]
    fn idle_slash_command_wraps_theme_and_persistence_parsers() {
        for (input, name, argument) in [
            ("/theme", "/theme", ""),
            ("/theme dark", "/theme", "dark"),
            ("/resume abc", "/resume", "abc"),
            ("/sessions", "/sessions", ""),
            ("/sessions all", "/sessions", "all"),
        ] {
            assert_eq!(idle_signature(input), Some((name, argument, false)));
        }
        assert_eq!(
            persistence_command("/resume abc"),
            Some(PersistenceCommand::Resume("abc"))
        );
        assert_eq!(
            persistence_command("/sessions all"),
            Some(PersistenceCommand::DiagnosticSessions)
        );
    }

    #[test]
    fn idle_slash_command_rejects_other_input() {
        for input in ["/cost", "hello world", "/themepark"] {
            assert!(idle_slash_command(input).is_none());
        }
    }

    #[test]
    fn ctx_persona_follows_active_mode_not_queue_or_last_run() {
        let mut app = app();

        // Agent view → coding persona, even with a planning message queued
        // (the queue head's mode only drives dispatch, not the preview).
        app.view = View::Agent;
        app.persona.active_persona = crate::agent::ActivePersona::Builtin(AgentMode::Coding);
        app.queue.queued_inputs.push(QueuedInput {
            id: 1,
            text: "draft a plan".to_string(),
            content: crate::tui::app::ComposerContent::default(),
            mode: AgentMode::Planning,
            delivery: FollowUpDelivery::Queue,
        });
        assert_eq!(
            context_preview_target_mode(&app),
            Some(AgentMode::Coding),
            "Agent view must preview the coding persona regardless of the queue"
        );

        // Switching to Plan view flips the persona to planning.
        app.view = View::Plan;
        app.persona.active_persona = crate::agent::ActivePersona::Builtin(AgentMode::Planning);
        assert_eq!(context_preview_target_mode(&app), Some(AgentMode::Planning));
    }
}

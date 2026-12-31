//! Built-in slash commands in `bonsai -p`, answered without an agent run.
//!
//! The commands themselves are the shared handlers the TUI uses. This module
//! decides whether a prompt is a command, gives it an engine that needs no
//! connected provider, and prints what the TUI would show in a dialog.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow};
use tokio::sync::Mutex;

use super::{
    HeadlessConfig, HeadlessError, HeadlessProviderRuntime, HeadlessStatus, PromptSource,
    apply_reasoning_override, resolve_autonomy, resolve_resume_snapshot, setup,
};
use crate::commands::metadata::{
    CommandSurface, HeadlessRoute, headless_route, unknown_command_message,
};
use crate::commands::{
    COMMANDS, CommandMessage, CommandMessageKind, CommandModalRequest, CommandOutcome,
    CommandRuntimeContext,
};
use crate::extension::status::{ExtensionRegistry, ExtensionState};
use crate::interaction::InteractionService;
use crate::model_catalog::ModelCatalog;
use crate::model_resolution::ProviderSelection;
use crate::provider::ProviderRegistry;
use crate::resource::command::CommandRegistry;
use crate::runtime::{RuntimeBuildRequest, RuntimeBuilder, RuntimeCore, SurfaceKind};
use crate::session::SessionStore;
use crate::storage::{SessionOwnerGuard, SessionSnapshot, Storage};
use crate::workspace_trust::{WorkspaceTrust, WorkspaceTrustGate};

/// The command never ran: nobody defines it, or it needs a running session.
const UNAVAILABLE_EXIT_CODE: i32 = 2;
/// How long `/mcp` and `/ctx` wait for configured servers to connect.
const MCP_STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const MCP_STARTUP_POLL: Duration = Duration::from_millis(50);
/// Commands about a conversation, which `-c` can point at a saved one.
const CONVERSATION_COMMANDS: &[&str] = &["/ctx", "/perf", "/cost", "/compact"];

/// What a slash command printed, and how the process ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CommandReport {
    pub(super) command: String,
    pub(super) exit_code: i32,
    pub(super) session_id: Option<i64>,
    pub(super) messages: Vec<CommandMessage>,
}

impl CommandReport {
    fn new(command: &str, messages: Vec<CommandMessage>) -> Self {
        let failed = messages
            .iter()
            .any(|message| message.kind == CommandMessageKind::Error);
        Self {
            command: command.to_owned(),
            exit_code: i32::from(failed),
            session_id: None,
            messages,
        }
    }

    fn failed(command: &str, exit_code: i32, text: String) -> Self {
        Self {
            exit_code,
            ..Self::new(command, vec![error(text)])
        }
    }

    pub(super) fn text(&self) -> String {
        self.messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Where a command runs. Tests supply their own storage and provider.
pub(super) struct CommandEnvironment {
    pub(super) storage: Storage,
    pub(super) project_root: PathBuf,
    pub(super) provider_runtime: Option<HeadlessProviderRuntime>,
}

impl CommandEnvironment {
    async fn open() -> anyhow::Result<Self> {
        Ok(Self {
            storage: Storage::open().await?,
            project_root: std::env::current_dir()
                .context("Failed to determine current directory")?,
            provider_runtime: None,
        })
    }

    async fn trust(&self) -> anyhow::Result<WorkspaceTrustGate> {
        let project = self.storage.ensure_project(&self.project_root).await?;
        WorkspaceTrustGate::load(self.storage.clone(), project).await
    }
}

/// Answer the prompt when it is a slash command. `None` means it needs an
/// agent run: ordinary text, a custom command, `/test` or `/build`.
///
/// Only a prompt given as an argument is checked. Piped text is data, and a
/// file may well start with a slash.
pub(super) async fn answer(config: &HeadlessConfig) -> Option<CommandReport> {
    let PromptSource::Inline(input) = &config.prompt else {
        return None;
    };
    let name = command_name(input)?;
    let route = headless_route(input);
    if config.prompt_budget || route == Some(HeadlessRoute::AgentRun) {
        return None;
    }
    let result = match CommandEnvironment::open().await {
        Ok(environment) => {
            let work = answer_in(config, input, name, route, environment);
            match config.timeout {
                Some(limit) => tokio::time::timeout(limit, work).await.unwrap_or_else(|_| {
                    Ok(Some(CommandReport::failed(
                        name,
                        HeadlessStatus::TimedOut.exit_code(),
                        format!("{name} did not finish within {}s.", limit.as_secs()),
                    )))
                }),
                None => work.await,
            }
        }
        Err(error) => Err(error.into()),
    };
    result.unwrap_or_else(|error| {
        Some(CommandReport::failed(
            name,
            error.exit_code(),
            format!("{error:#}"),
        ))
    })
}

/// The leading `/name` of a prompt. Paths and comments (`/etc/hosts`, `//`,
/// `/*`) are ordinary text.
fn command_name(input: &str) -> Option<&str> {
    let name = input.split_whitespace().next()?;
    let word = name.strip_prefix('/')?;
    let is_name = word.starts_with(|first: char| first.is_ascii_alphanumeric())
        && (word.starts_with("mcp:")
            || word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')));
    is_name.then_some(name)
}

async fn answer_in(
    config: &HeadlessConfig,
    input: &str,
    name: &str,
    route: Option<HeadlessRoute>,
    environment: CommandEnvironment,
) -> Result<Option<CommandReport>, HeadlessError> {
    let explanation = match route {
        Some(HeadlessRoute::AgentRun) => return Ok(None),
        Some(HeadlessRoute::Explain(message)) => message.to_owned(),
        Some(HeadlessRoute::Local) => match needs_running_session(input) {
            Some(message) => message,
            None => return run(config, input, name, environment).await.map(Some),
        },
        None => match undefined(input, name, &environment).await? {
            Some(message) => message,
            None => return Ok(None),
        },
    };
    Ok(Some(CommandReport::failed(
        name,
        UNAVAILABLE_EXIT_CODE,
        explanation,
    )))
}

/// Forms of an otherwise headless command that only touch live connections and
/// would be gone when this process exits.
fn needs_running_session(input: &str) -> Option<String> {
    let words: Vec<&str> = input.split_whitespace().collect();
    match words.as_slice() {
        ["/mcp", verb @ ("auth" | "callback" | "reload"), ..] => Some(format!(
            "/mcp {verb} needs a running session. Use it inside the bonsai TUI."
        )),
        ["/mcp", "disable", server, "--session"] => Some(format!(
            "`bonsai -p` ends right after this command. Use /mcp disable {server} to turn the server off for good."
        )),
        ["/hooks", verb @ ("enable" | "disable"), ..] => Some(format!(
            "/hooks {verb} changes a running session. To keep the change, set `enabled` in the hook's [[hooks]] entry."
        )),
        _ => None,
    }
}

/// Why nobody defines `name`, or `None` when it is a custom command.
async fn undefined(
    input: &str,
    name: &str,
    environment: &CommandEnvironment,
) -> anyhow::Result<Option<String>> {
    let root = &environment.project_root;
    let trusted = environment.trust().await?.state() == WorkspaceTrust::Trusted;
    if CommandRegistry::load(root, trusted).expand(input).is_some() {
        return Ok(None);
    }
    if !trusted && CommandRegistry::load(root, true).expand(input).is_some() {
        return Ok(Some(format!(
            "{name} is defined by this project, which you have not trusted yet. Open bonsai here once and trust the folder to use it."
        )));
    }
    Ok(Some(format!(
        "{}\nIf this is a prompt, put a word before the slash.",
        unknown_command_message(name)
    )))
}

/// Run one command against an engine built like a headless run's.
async fn run(
    config: &HeadlessConfig,
    input: &str,
    name: &str,
    environment: CommandEnvironment,
) -> Result<CommandReport, HeadlessError> {
    let trust = environment.trust().await?;
    let trusted = trust.state() == WorkspaceTrust::Trusted;
    // These two are the registry itself and need no engine.
    match name {
        "/help" => {
            let custom = CommandRegistry::load(&environment.project_root, trusted);
            return Ok(CommandReport::new(name, vec![status(help_text(&custom))]));
        }
        "/keys" => {
            let config = crate::config::load_without_project_config(
                &environment.project_root,
                environment.storage.home_dir(),
            );
            let keys = crate::tui::widgets::modal::shortcuts_text(&config.keys);
            return Ok(CommandReport::new(name, vec![status(keys)]));
        }
        _ => {}
    }
    let about_conversation = CONVERSATION_COMMANDS.contains(&name);
    if config.resume.is_some() && !about_conversation {
        return Ok(CommandReport::failed(
            name,
            UNAVAILABLE_EXIT_CODE,
            format!("{name} does not use a saved session. Run it without -c."),
        ));
    }
    if config.resume.is_none() && name == "/compact" {
        return Ok(CommandReport::failed(
            name,
            UNAVAILABLE_EXIT_CODE,
            "There is no conversation to compact. Add -c to compact the last session, or -c <id> for another one.".to_owned(),
        ));
    }

    let CommandEnvironment {
        storage,
        project_root,
        provider_runtime,
    } = environment;
    let provider_runtime = match provider_runtime {
        Some(runtime) => runtime,
        None => {
            setup::load_provider_runtime(&storage, trusted.then_some(project_root.as_path()))
                .await?
        }
    };
    let HeadlessProviderRuntime {
        model_catalog,
        registry,
        mut session_store,
        retry_backoff,
    } = provider_runtime;
    let saved = match config.resume {
        Some(target) => Some(SavedSession::open(&storage, &project_root, target).await?),
        None => None,
    };
    select_model(
        config,
        &registry,
        &mut session_store,
        &model_catalog,
        saved.as_ref().map(|saved| &saved.snapshot),
        about_conversation,
    )?;

    let autonomy = resolve_autonomy(
        config.autonomy,
        std::env::var("BONSAI_AUTONOMY").ok().as_deref(),
    )?;
    let run_budget = setup::budget_overrides(config).load(&storage).await?;
    let session_id = saved.as_ref().map(|saved| saved.snapshot.summary.id);
    let mut core = RuntimeBuilder::new(RuntimeBuildRequest {
        surface: SurfaceKind::HeadlessCommand,
        storage,
        project_root: project_root.clone(),
        session_project_root: project_root.clone(),
        model_catalog,
        registry,
        session_store: Arc::new(Mutex::new(session_store)),
        run_budget,
        interaction: Arc::new(InteractionService::noninteractive()),
        active_session_id: Arc::new(Mutex::new(session_id)),
        yolo_mode: crate::yolo::YoloMode::with_level(autonomy),
        current_session_id: None,
        system_prompt_suffix: config.append_system_prompt.clone(),
        add_dirs: config.add_dirs.clone(),
        work_mode: config.work_mode,
        workspace_trust: trust,
    })
    .build()
    .await?;
    core.agent.set_retry_backoff(retry_backoff);
    if let Some(saved) = &saved {
        crate::runtime::session::restore(
            &mut core.agent,
            &core.storage,
            saved.snapshot.summary.id,
            &core.todo_store,
            &core.plan_store,
            Some(&saved.snapshot),
        )
        .await?;
    }
    if name == "/ctx" || name.starts_with("/mcp") {
        wait_for_mcp(core.agent.extensions()).await;
    }

    let session_store = core.session_store.clone();
    let mut session_store = session_store.lock().await;
    let outcome = crate::commands::handle_command_with_catalog(
        input,
        &mut core.agent,
        &mut session_store,
        &project_root,
        core.registry.clone(),
        CommandRuntimeContext {
            defer_session_reset: false,
            catalog: Some(&core.model_catalog),
            storage: Some(&core.storage),
            active_mode: None,
        },
    )
    .await?;
    let messages = printed(outcome, &core, &session_store)?;
    drop(session_store);
    let mut report = CommandReport::new(name, messages);
    report.session_id = session_id.map(|id| id.as_i64());
    let previews = input.split_whitespace().any(|word| word == "preview");
    if let Some(saved) = &saved
        && name == "/compact"
        && report.exit_code == 0
        && !previews
    {
        saved.save(&core).await?;
    }
    Ok(report)
}

/// A saved conversation this process owns while the command runs, so no other
/// bonsai can open it in between.
struct SavedSession {
    snapshot: SessionSnapshot,
    _owner: SessionOwnerGuard,
}

impl SavedSession {
    async fn open(
        storage: &Storage,
        root: &std::path::Path,
        target: crate::cli::ResumeTarget,
    ) -> Result<Self, HeadlessError> {
        let id = resolve_resume_snapshot(storage, root, target)
            .await?
            .summary
            .id;
        let live = || anyhow!("Session #{id} is live in another bonsai process.");
        let owner = storage.try_session_owner(id)?.with_context(live)?;
        // Another process can claim the session between lookup and locking.
        if storage.is_session_live(id).await? {
            return Err(live().into());
        }
        let snapshot = storage
            .load_runtime_session_snapshot(id)
            .await?
            .with_context(|| format!("No session #{id}."))?;
        Ok(Self {
            snapshot,
            _owner: owner,
        })
    }

    async fn save(&self, core: &RuntimeCore) -> anyhow::Result<()> {
        crate::runtime::session::persist(
            &core.storage,
            self.snapshot.summary.id,
            &core.agent,
            &core.todo_store,
            &core.plan_store,
            &self.snapshot.transcript,
        )
        .await
    }
}

/// Point the store at the model the command is about. Nothing has to be
/// connected: most commands never call it.
fn select_model(
    config: &HeadlessConfig,
    registry: &ProviderRegistry,
    store: &mut SessionStore,
    catalog: &ModelCatalog,
    saved: Option<&SessionSnapshot>,
    about_conversation: bool,
) -> Result<(), HeadlessError> {
    let saved = saved.map(|snapshot| &snapshot.summary).and_then(|summary| {
        let factory = registry.get(&summary.provider_id)?;
        Some(crate::model_resolution::restore_model(
            store,
            catalog,
            factory.metadata(),
            &summary.model,
            summary.reasoning,
        ))
    });
    let mut selection = match saved {
        Some(selection) => selection,
        None => {
            let requested = std::env::var("BONSAI_PROVIDER").ok();
            match ProviderSelection::select(registry, store, requested.as_deref()) {
                Ok((selection, _)) => selection,
                Err(error) => {
                    tracing::warn!(%error, "no provider selected for a headless command");
                    return Ok(());
                }
            }
        }
    };
    // Other commands save the store, and a flag for one run must not stick.
    if about_conversation {
        if let Some(model) = config.model.as_deref() {
            selection.override_model(store, catalog, model);
        }
        if let Some(reasoning) = config.reasoning {
            apply_reasoning_override(registry, store, catalog, &selection, reasoning)?;
        }
    }
    Ok(())
}

async fn wait_for_mcp(extensions: &ExtensionRegistry) {
    let loading = || {
        extensions
            .mcp_snapshot()
            .iter()
            .any(|server| matches!(server.state, ExtensionState::Loading))
    };
    let _ = tokio::time::timeout(MCP_STARTUP_TIMEOUT, async {
        while loading() {
            tokio::time::sleep(MCP_STARTUP_POLL).await;
        }
    })
    .await;
}

/// The outcome as text, including what the TUI shows in a dialog.
fn printed(
    outcome: CommandOutcome,
    core: &RuntimeCore,
    store: &SessionStore,
) -> anyhow::Result<Vec<CommandMessage>> {
    if let Some(draft) = outcome.mcp_prompt_draft {
        return Ok(vec![status(draft)]);
    }
    let mut messages = outcome.messages;
    let Some(modal) = outcome.modal else {
        return Ok(messages);
    };
    let shown = match modal {
        CommandModalRequest::ContextReport(report) => status(report.summary_text()),
        CommandModalRequest::Doctor(report) => {
            status(report.render(crate::doctor::DoctorOutputFormat::Text)?)
        }
        CommandModalRequest::McpServers { .. } => {
            status(crate::commands::format_mcp_view(core.agent.extensions()))
        }
        CommandModalRequest::ModelPicker => {
            status(models_text(&core.registry, store, &core.model_catalog))
        }
        CommandModalRequest::AuthorizeProviderPicker { providers }
        | CommandModalRequest::UnauthorizeProviderPicker { providers } => {
            status(providers_text(&providers))
        }
        CommandModalRequest::ApiKeyPrompt { provider_id } => {
            // "Opening the prompt…" is about a dialog that never opens here.
            messages.clear();
            error(api_key_text(&core.registry, &provider_id))
        }
        // Printed by `run`, TUI-only, or already worded in `messages`.
        CommandModalRequest::CommandHelp
        | CommandModalRequest::Keys
        | CommandModalRequest::Episodes(_)
        | CommandModalRequest::SandboxStatus => return Ok(messages),
    };
    messages.push(shown);
    Ok(messages)
}

fn help_text(custom: &CommandRegistry) -> String {
    let (here, terminal): (Vec<_>, Vec<_>) = COMMANDS
        .iter()
        .partition(|spec| !matches!(spec.surface, CommandSurface::TuiOnly { .. }));
    let built_in = |specs: Vec<&crate::commands::CommandMetadata>| -> Vec<(String, String)> {
        specs
            .iter()
            .map(|spec| (spec.name.to_owned(), spec.description.to_owned()))
            .collect()
    };
    let custom = custom
        .iter()
        .map(|command| (command.slash_name(), command.description.clone()))
        .collect();
    [
        ("Your commands", custom),
        ("Commands for `bonsai -p`", built_in(here)),
        ("Only in the bonsai TUI", built_in(terminal)),
    ]
    .into_iter()
    .filter(|(_, rows)| !rows.is_empty())
    .map(|(title, rows)| format!("{title}\n{}", columns(&rows)))
    .collect::<Vec<_>>()
    .join("\n\n")
}

fn providers_text(providers: &[crate::commands::inventory::ProviderOption]) -> String {
    if providers.is_empty() {
        return "No provider is connected.".to_owned();
    }
    let rows: Vec<_> = providers
        .iter()
        .map(|provider| {
            let state = match (provider.authorized, provider.current) {
                (true, true) => "connected, current",
                (true, false) => "connected",
                (false, _) => "not connected",
            };
            (provider.provider_id.clone(), state.to_owned())
        })
        .collect();
    columns(&rows)
}

/// The current model, then every model of a connected provider in the form
/// `/model` accepts.
fn models_text(
    registry: &ProviderRegistry,
    store: &SessionStore,
    catalog: &ModelCatalog,
) -> String {
    let mut lines = vec![format!(
        "Current model: {}:{}",
        store.current_kind_id(),
        store.current_session().model
    )];
    for factory in registry.all() {
        let metadata = factory.metadata();
        let Some(session) = store
            .session_if_present(&metadata.id)
            .filter(|session| factory.is_authorized(session))
        else {
            continue;
        };
        lines.extend(
            crate::model_catalog::available_model_ids_for_provider(
                Some(catalog),
                &metadata.id,
                metadata,
                &session.model,
            )
            .into_iter()
            .map(|model| format!("  {}:{model}", metadata.id)),
        );
    }
    lines.join("\n")
}

fn api_key_text(registry: &ProviderRegistry, provider: &str) -> String {
    let factory = registry.get(provider);
    match factory
        .as_ref()
        .and_then(|factory| factory.metadata().env_var_api_key.as_deref())
    {
        Some(variable) => format!(
            "`bonsai -p` cannot ask for a key. Set {variable}, or run /authorize {provider} inside the bonsai TUI."
        ),
        None => format!("Run /authorize {provider} inside the bonsai TUI."),
    }
}

fn columns(rows: &[(String, String)]) -> String {
    let width = rows
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(0);
    rows.iter()
        .map(|(label, text)| format!("  {label:<width$}  {text}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn status(text: String) -> CommandMessage {
    CommandMessage {
        kind: CommandMessageKind::Status,
        text,
    }
}

fn error(text: String) -> CommandMessage {
    CommandMessage {
        kind: CommandMessageKind::Error,
        text,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::super::tests::{
        ProviderScenario, headless_test_config, run_headless_scenario, scenario_factory,
        scenario_runtime,
    };
    use super::*;
    use crate::cli::ResumeTarget;
    use crate::storage::test_utils::TestStorage;

    async fn answer_with(
        fixture: &TestStorage,
        config: &HeadlessConfig,
        provider_runtime: HeadlessProviderRuntime,
    ) -> Option<CommandReport> {
        let PromptSource::Inline(input) = &config.prompt else {
            panic!("commands are inline prompts");
        };
        let environment = CommandEnvironment {
            storage: fixture.storage.clone(),
            project_root: fixture.project_path().to_path_buf(),
            provider_runtime: Some(provider_runtime),
        };
        let name = command_name(input).expect("a command");
        answer_in(config, input, name, headless_route(input), environment)
            .await
            .unwrap_or_else(|error| panic!("{input}: {error:#}"))
    }

    #[test]
    fn only_a_leading_name_makes_a_prompt_a_command() {
        for (input, name) in [
            ("/ctx", Some("/ctx")),
            ("  /doctor json", Some("/doctor")),
            ("/mcp:docs:review now", Some("/mcp:docs:review")),
            ("/modle", Some("/modle")),
            ("explain /ctx", None),
            ("/etc/hosts looks wrong", None),
            ("// what does this do", None),
            ("/* license */", None),
            ("/", None),
            ("", None),
        ] {
            assert_eq!(command_name(input), name, "{input:?}");
        }
    }

    /// Every registered command does what its surface declares, and none of
    /// them calls the model or leaves a session behind.
    #[tokio::test]
    async fn every_registered_command_follows_its_surface_without_a_model_call() {
        let fixture = TestStorage::new().await;
        let (factory, _, attempts) = scenario_factory(ProviderScenario::Offline);
        for spec in COMMANDS {
            // `/rewind` has its own path, and `/refresh` is a network request.
            if matches!(spec.name, "/rewind" | "/refresh") {
                continue;
            }
            let report = answer_with(
                &fixture,
                &headless_test_config(spec.name, None),
                scenario_runtime(factory.clone()),
            )
            .await;
            let expected = match (&spec.surface, spec.name) {
                (CommandSurface::AgentRun, _) => {
                    assert_eq!(report, None, "{} is an agent run", spec.name);
                    continue;
                }
                (CommandSurface::TuiOnly { .. }, _) => 2,
                // Needs a saved conversation, which `-c` names.
                (CommandSurface::Both, "/compact") => 2,
                // These need an argument and answer with their usage.
                (CommandSurface::Both, "/bug" | "/remember") => 1,
                (CommandSurface::Both, _) => 0,
            };
            let report = report.unwrap_or_else(|| panic!("{} went to the model", spec.name));
            assert_eq!(report.exit_code, expected, "{}: {report:?}", spec.name);
            assert!(!report.text().trim().is_empty(), "{} is silent", spec.name);
            if let CommandSurface::TuiOnly {
                headless_message, ..
            } = spec.surface
            {
                assert_eq!(report.text(), headless_message);
            }
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        let sessions = fixture
            .storage
            .recent_sessions_for_project(fixture.project_path(), 10)
            .await
            .unwrap();
        assert!(sessions.is_empty(), "{sessions:?}");
    }

    #[tokio::test]
    async fn local_reports_need_no_connected_provider() {
        let fixture = TestStorage::new().await;
        for input in [
            "/ctx",
            "/cost",
            "/doctor",
            "/config",
            "/memory",
            "/providers",
        ] {
            let (factory, _, _) = scenario_factory(ProviderScenario::Offline);
            let mut runtime = scenario_runtime(factory);
            runtime
                .session_store
                .session_mut("opencode")
                .api_key
                .clear();
            let report = answer_with(&fixture, &headless_test_config(input, None), runtime)
                .await
                .expect("a local command");
            assert_eq!(report.exit_code, 0, "{report:?}");
        }
    }

    #[tokio::test]
    async fn unknown_and_untrusted_commands_say_why_they_did_not_run() {
        let fixture = TestStorage::new().await;
        let commands = fixture.project_path().join(".bonsai/commands");
        std::fs::create_dir_all(&commands).unwrap();
        std::fs::write(commands.join("ship-it.md"), "Ship it").unwrap();
        for (input, reason) in [
            ("/modle", "Did you mean /model?"),
            ("/ship-it now", "not trusted yet"),
            ("/test everything", "take no arguments"),
            ("/mcp auth docs", "needs a running session"),
            ("/hooks disable fmt", "[[hooks]]"),
        ] {
            let (factory, _, _) = scenario_factory(ProviderScenario::Offline);
            let report = answer_with(
                &fixture,
                &headless_test_config(input, None),
                scenario_runtime(factory),
            )
            .await
            .expect("not a prompt");
            assert_eq!(report.exit_code, UNAVAILABLE_EXIT_CODE, "{report:?}");
            assert!(report.text().contains(reason), "{report:?}");
        }
    }

    #[tokio::test]
    async fn conversation_commands_read_and_keep_the_saved_session() {
        let fixture = TestStorage::new().await;
        let (factory, _, attempts) = scenario_factory(ProviderScenario::Success);
        let session = run_headless_scenario(
            &fixture,
            headless_test_config("first prompt", None),
            scenario_runtime(factory.clone()),
        )
        .await
        .unwrap()
        .session_id
        .expect("a run has a session");
        let calls = attempts.load(Ordering::SeqCst);
        let before = fixture
            .storage
            .load_runtime_session_snapshot(session)
            .await
            .unwrap()
            .expect("saved session");
        let target = Some(ResumeTarget::Session(session.as_i64()));

        for input in ["/ctx", "/cost", "/compact deterministic"] {
            let report = answer_with(
                &fixture,
                &headless_test_config(input, target),
                scenario_runtime(factory.clone()),
            )
            .await
            .expect("a local command");
            assert_eq!(report.exit_code, 0, "{report:?}");
            assert_eq!(report.session_id, Some(session.as_i64()));
        }
        assert_eq!(attempts.load(Ordering::SeqCst), calls);

        let after = fixture
            .storage
            .load_runtime_session_snapshot(session)
            .await
            .unwrap()
            .expect("saved session");
        assert_eq!(
            format!("{:?}", after.transcript),
            format!("{:?}", before.transcript)
        );
        assert_eq!(after.summary.status, before.summary.status);

        let refused = answer_with(
            &fixture,
            &headless_test_config("/doctor", target),
            scenario_runtime(factory),
        )
        .await
        .expect("a local command");
        assert_eq!(refused.exit_code, UNAVAILABLE_EXIT_CODE);
    }
}

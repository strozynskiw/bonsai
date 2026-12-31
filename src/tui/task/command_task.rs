//! Background command execution and its TUI projection.
use super::*;
use crate::commands::{CommandMessage, CommandOutcome};
use crate::tui::event::CommandEvent;
use crate::tui::event::{DetailModal, ManagerModal, PickerModal};

impl TaskController {
    /// Keep the preview and untrusted findings in a scrollable, transient report.
    pub(in crate::tui) fn start_external_review(
        &mut self,
        args: Vec<String>,
        generation: u64,
        agent: Arc<tokio::sync::Mutex<Agent>>,
        sink: SharedSink,
        root: PathBuf,
    ) -> Result<(), UiError> {
        use crate::acp::external;
        let sender = self.sender.clone();
        self.spawn_command(async move {
            let result = async {
                if !args.is_empty() {
                    let agent = agent.lock().await;
                    anyhow::ensure!(
                        agent.workspace_trust() == crate::workspace_trust::WorkspaceTrust::Trusted,
                        "external review requires a trusted workspace"
                    );
                    external::check_session(&agent.session_budget_usage())?;
                }
                external::execute(
                    &root,
                    &args,
                    tokio_util::sync::CancellationToken::new(),
                    |text| sink.transient_status(text),
                )
                .await
            }
            .await;
            let (messages, open_modal) = match result {
                Ok(report) => (
                    Vec::new(),
                    Some(ModalKind::Detail(DetailModal::PlainText {
                        title: report.title,
                        lines: report.body.lines().map(str::to_owned).collect(),
                    })),
                ),
                Err(error) => (
                    vec![CommandOutputEvent {
                        kind: crate::tui::event::CommandOutputKind::Error,
                        text: format!("External review failed — {error:#}"),
                    }],
                    None,
                ),
            };
            let _ = sender.send(RuntimeEvent::Command(CommandEvent::Finished(Box::new(
                CommandOutcomeEvent::Applied {
                    generation: Some(generation),
                    clear_transcript: false,
                    messages,
                    provider: None,
                    context_report: None,
                    quit: false,
                    open_modal,
                },
            ))));
        })
    }
}

/// One command task retains its runtime handles through event publication.
pub(super) struct CommandJob {
    pub(super) input: String,
    pub(super) generation: u64,
    pub(super) deps: CommandTaskDeps,
    pub(super) runtime: Option<SessionRuntimeBudget>,
}

impl std::fmt::Debug for CommandJob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommandJob")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

struct ExecutedCommand {
    session: tokio::sync::OwnedMutexGuard<SessionStore>,
    outcome: CommandOutcome,
    context_report: crate::agent::ContextReport,
    memory_modal: Option<ModalKind>,
}

struct CommandPublication {
    event: RuntimeEvent,
    mcp_draft: Option<String>,
}

impl CommandJob {
    /// Execute, project and publish the command before its optional reviewed draft.
    pub(super) async fn run(self, sender: mpsc::UnboundedSender<RuntimeEvent>) {
        let publication = match self.execute(&sender).await {
            Ok(executed) => self.project(executed),
            Err(error) => CommandPublication {
                event: RuntimeEvent::Command(CommandEvent::Finished(Box::new(
                    CommandOutcomeEvent::failed(self.generation, format!("{error:#}")),
                ))),
                mcp_draft: None,
            },
        };
        let _ = sender.send(publication.event);
        if let Some(text) = publication.mcp_draft {
            let _ = sender.send(RuntimeEvent::Command(CommandEvent::McpPromptDraft {
                generation: self.generation,
                text,
            }));
        }
    }

    async fn execute(
        &self,
        sender: &mpsc::UnboundedSender<RuntimeEvent>,
    ) -> anyhow::Result<ExecutedCommand> {
        self.record_provider_probe().await?;
        // Every command acquires session_store before agent, including commands
        // whose authorization work overlaps an orphaned background mutation.
        let mut session = self.deps.session_store.clone().lock_owned().await;
        if let Some(command) = crate::commands::model_switch::ModelCommand::parse(&self.input) {
            let (outcome, prepared) = command.prepare(
                &self.deps.registry,
                &session,
                Some(&self.deps.model_catalog),
                self.deps.active_mode,
            )?;
            let (session, context_report) = match prepared {
                Some(selection) => {
                    let session_id = match &self.runtime {
                        Some(runtime) => *runtime.active_session_id.lock().await,
                        None => None,
                    };
                    commit_selection(
                        session,
                        self.deps.agent.clone(),
                        selection,
                        session_id,
                        Some(sender.clone()),
                    )
                    .await?
                }
                None => (session, self.deps.agent.lock().await.context_report()),
            };
            return Ok(ExecutedCommand {
                session,
                outcome,
                context_report,
                memory_modal: None,
            });
        }
        let mut agent = self.deps.agent.lock().await;
        if let Some(hub) = agent.mcp_hub() {
            hub.set_credential_persistence(self.deps.credential_persistence);
        }
        let outcome = handle_command_with_catalog(
            &self.input,
            &mut agent,
            &mut session,
            &self.deps.project_root,
            self.deps.registry.clone(),
            crate::commands::CommandRuntimeContext {
                defer_session_reset: self.deps.storage.is_some(),
                catalog: Some(&self.deps.model_catalog),
                storage: self.deps.storage.as_ref(),
                active_mode: self.deps.active_mode,
            },
        )
        .await?;
        let context_report = agent.context_report();
        let memory_modal = agent
            .memory()
            .and_then(|memory| memory_command_modal(&self.input, memory));
        drop(agent);
        Ok(ExecutedCommand {
            session,
            outcome,
            context_report,
            memory_modal,
        })
    }

    async fn record_provider_probe(&self) -> anyhow::Result<()> {
        // `/provider` is a legacy probe-only spelling, not a dispatch alias.
        if matches!(
            self.input.split_whitespace().next(),
            Some("/authorize" | "/unauthorize" | "/model" | "/provider" | "/refresh")
        ) && let Some(runtime) = &self.runtime
            && let Some(session_id) = *runtime.active_session_id.lock().await
        {
            runtime.storage.record_provider_probe(session_id).await?;
        }
        Ok(())
    }

    fn project(&self, executed: ExecutedCommand) -> CommandPublication {
        let ExecutedCommand {
            session,
            outcome,
            context_report,
            memory_modal,
        } = executed;
        let provider = Some(Box::new(ProviderRunSelection::from(&*session)));
        let report_title = perf_report_title(&self.input);
        let perf_report = report_title.and_then(|title| {
            outcome
                .messages
                .iter()
                .find(|message| matches!(message.kind, CommandMessageKind::Status))
                .map(|message| ModalKind::perf_report(title, &message.text))
        });
        // Only a bare, successful lookup is temporary. Keep explicit results
        // and diagnostics even if the command also produced a status.
        let local_report = match outcome.messages.as_slice() {
            [
                CommandMessage {
                    kind: CommandMessageKind::Status,
                    text,
                },
            ] => match self.input.trim() {
                "/config" => Some(ModalKind::plain_text("Configuration", text)),
                "/hooks" => Some(ModalKind::plain_text("Hooks", text)),
                "/lsp" => Some(ModalKind::plain_text("Language servers", text)),
                _ => None,
            },
            _ => None,
        };
        let local_report_open = local_report.is_some();
        let opens_api_key_prompt = matches!(
            &outcome.modal,
            Some(CommandModalRequest::ApiKeyPrompt { .. })
        );
        let opens_episodes = matches!(&outcome.modal, Some(CommandModalRequest::Episodes(_)));
        let memory_modal_open = memory_modal.is_some();
        let open_modal = memory_modal.or(perf_report).or(local_report).or_else(|| {
            outcome
                .modal
                .map(|request| self.project_modal(request, &session))
        });
        let messages = if report_title.is_some()
            || opens_api_key_prompt
            || opens_episodes
            || memory_modal_open
            || local_report_open
        {
            Vec::new()
        } else {
            project_messages(&self.input, outcome.messages)
        };
        CommandPublication {
            event: RuntimeEvent::Command(CommandEvent::Finished(Box::new(
                CommandOutcomeEvent::Applied {
                    // A cancelled task may already have enqueued an event; only its
                    // stale generation is discarded by the event-loop owner.
                    generation: Some(self.generation),
                    clear_transcript: outcome.clear_transcript,
                    messages,
                    provider,
                    context_report: Some(Box::new(context_report)),
                    quit: outcome.quit,
                    open_modal,
                },
            ))),
            mcp_draft: outcome.mcp_prompt_draft,
        }
    }

    fn project_modal(&self, request: CommandModalRequest, session: &SessionStore) -> ModalKind {
        match request {
            CommandModalRequest::CommandHelp => ModalKind::Detail(DetailModal::CommandHelp),
            CommandModalRequest::Keys => ModalKind::Detail(DetailModal::Help),
            CommandModalRequest::ContextReport(report) => {
                ModalKind::Detail(DetailModal::context(*report))
            }
            CommandModalRequest::Episodes(rows) => {
                ModalKind::Detail(DetailModal::Episodes { rows, cursor: 0 })
            }
            CommandModalRequest::ModelPicker => ModalKind::Picker(PickerModal::ModelPicker {
                entries: crate::tui::pickers::authorized_model_options(
                    &self.deps.registry,
                    session,
                    Some(&self.deps.model_catalog),
                ),
                state: Default::default(),
            }),
            CommandModalRequest::AuthorizeProviderPicker { providers } => {
                ModalKind::Picker(PickerModal::AuthorizeProviderPicker {
                    offset: Default::default(),
                    providers,
                    query: String::new(),
                    cursor: 0,
                })
            }
            CommandModalRequest::UnauthorizeProviderPicker { providers } => {
                ModalKind::Picker(PickerModal::UnauthorizeProviderPicker {
                    offset: Default::default(),
                    providers,
                    query: String::new(),
                    cursor: 0,
                })
            }
            CommandModalRequest::ApiKeyPrompt { provider_id } => {
                self.api_key_prompt(provider_id, session)
            }
            CommandModalRequest::McpServers { servers } => {
                let rows = crate::tui::mcp::mcp_server_rows(servers);
                ModalKind::Manager(ManagerModal::McpServers { rows, cursor: 0 })
            }
            CommandModalRequest::SandboxStatus => {
                ModalKind::Manager(ManagerModal::SandboxStatus { cursor: 0 })
            }
            CommandModalRequest::Doctor(mut report) => {
                // Problems first: on a small screen the end of the list is hidden.
                report.checks.sort_by_key(|check| match check.status {
                    crate::doctor::DoctorStatus::Fail => 0,
                    crate::doctor::DoctorStatus::Warning => 1,
                    crate::doctor::DoctorStatus::Pass => 2,
                });
                ModalKind::Manager(ManagerModal::Doctor { report, cursor: 0 })
            }
        }
    }

    fn api_key_prompt(&self, provider_id: String, session: &SessionStore) -> ModalKind {
        let endpoint_form = self
            .deps
            .registry
            .lookup(&provider_id)
            .is_some_and(|factory| factory.metadata().auth_requirement.uses_endpoint_setup());
        let origins = provider_id
            .parse::<crate::model_catalog::ConnectionId>()
            .ok()
            .and_then(|id| self.deps.model_catalog.connection(&id))
            .map(|connection| connection.origins.clone())
            .unwrap_or_default();
        let form = crate::tui::app::ProviderAuthForm::from_provider_session(
            session.session(&provider_id),
            self.deps.credential_persistence,
            origins,
            endpoint_form,
        );
        ModalKind::Detail(DetailModal::ApiKeyPrompt { provider_id, form })
    }
}

fn project_messages(input: &str, messages: Vec<CommandMessage>) -> Vec<CommandOutputEvent> {
    messages
        .into_iter()
        .filter(|message| !suppress_redundant_tui_status(input, message))
        .map(|message| CommandOutputEvent {
            kind: match message.kind {
                CommandMessageKind::Status => crate::tui::event::CommandOutputKind::Status,
                CommandMessageKind::Error => crate::tui::event::CommandOutputKind::Error,
            },
            text: message.text,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(input: &str) -> CommandJob {
        let (context, _) = super::super::tests::completion_context();
        let mut sessions = SessionStore::default();
        sessions.ensure_provider("codex");
        sessions.set_current_kind_id("codex");
        CommandJob {
            input: input.to_string(),
            generation: 71,
            runtime: None,
            deps: CommandTaskDeps {
                agent: context.agent,
                session_store: Arc::new(tokio::sync::Mutex::new(sessions)),
                project_root: PathBuf::from("."),
                registry: Arc::new(ProviderRegistry::default_registry()),
                model_catalog: Arc::new(ModelCatalog::load_builtin().unwrap()),
                storage: None,
                credential_persistence: CredentialPersistence::Session,
                active_mode: None,
            },
        }
    }

    fn status(text: &str) -> CommandMessage {
        CommandMessage {
            kind: CommandMessageKind::Status,
            text: text.to_string(),
        }
    }

    async fn execution_result(
        job: &CommandJob,
        outcome: CommandOutcome,
        memory_modal: Option<ModalKind>,
    ) -> ExecutedCommand {
        ExecutedCommand {
            session: job.deps.session_store.clone().lock_owned().await,
            outcome,
            memory_modal,
            context_report: job.deps.agent.lock().await.context_report(),
        }
    }

    async fn model_job(input: &str) -> (CommandJob, Storage, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let storage = Storage::open_at(root.path().join("models.db"))
            .await
            .unwrap();
        let mut job = job(input);
        job.deps.active_mode = Some(AgentMode::Coding);
        let mut store = job.deps.session_store.lock().await;
        store.ensure_provider("anthropic");
        store.session_mut("anthropic").api_key = "test".into();
        store.session_mut("codex").api_key = "test".into();
        store.session_mut("codex").account_id = "account".into();
        store.set_active_model_target("anthropic", None, None, "claude-sonnet-4-5");
        store.record_mode_model("coding", None);
        store.set_model_shortcut_binding(
            "f".parse().unwrap(),
            crate::model_role::ModelShortcutBinding {
                provider_id: "codex".parse().unwrap(),
                connection_id: Some("codex".parse().unwrap()),
                model_id: Some("openai/gpt-5.5".parse().unwrap()),
                model: "gpt-5.5".into(),
                reasoning: crate::provider::ReasoningSelection::High,
            },
        );
        storage
            .save_session_store_with_auth_policy(
                &store,
                crate::session::SaveAuthPolicy::PreserveExisting,
            )
            .await
            .unwrap();
        *store = SessionStore::load_with_storage(&storage).await.unwrap();
        drop(store);
        (job, storage, root)
    }

    #[tokio::test]
    async fn failed_model_save_keeps_the_live_and_reopened_bindings_and_tags_the_error() {
        for input in ["/model codex:gpt-5.5", "/f", "/model f"] {
            let (job, storage, _root) = model_job(input).await;
            crate::tui::task::fail_model_save(&storage).await;
            let sessions = job.deps.session_store.clone();
            let original = sessions.lock().await.current_model_selection_input();
            let (sender, mut rx) = mpsc::unbounded_channel();
            job.run(sender).await;
            let Some(RuntimeEvent::Command(CommandEvent::Finished(event))) = rx.recv().await else {
                panic!("expected failed command");
            };
            let CommandOutcomeEvent::Applied {
                generation,
                messages,
                provider,
                ..
            } = *event;
            assert_eq!(generation, Some(71));
            assert!(provider.is_none());
            assert_eq!(messages.len(), 1);
            assert!(
                messages[0].text.contains("binding failure"),
                "{}",
                messages[0].text
            );
            for store in [
                sessions.lock().await.clone(),
                SessionStore::load_with_storage(&storage).await.unwrap(),
            ] {
                assert_eq!(store.current_model_selection_input(), original);
                assert_eq!(store.mode_model("coding"), Some(original.as_str()));
            }
        }
    }

    #[tokio::test]
    async fn canceled_model_save_releases_agent_and_serializes_the_next_selection() {
        let (mut first, storage, root) = model_job("/f").await;
        let id = storage
            .start_session(
                root.path(),
                "anthropic",
                "claude-sonnet-4-5",
                crate::provider::ReasoningSelection::Default,
            )
            .await
            .unwrap();
        let (sender, mut rx) = mpsc::unbounded_channel();
        let mut tasks = TaskController::new(sender.clone());
        tasks.configure_session_runtime_budget(
            storage.clone(),
            Arc::new(tokio::sync::Mutex::new(Some(id))),
            None,
            Arc::new(SubagentRegistry::new()),
        );
        first.runtime = tasks.session_runtime_budget.clone();
        let mut second = job("/model anthropic:claude-sonnet-4-5");
        second.deps = first.deps.clone();
        let tx = storage.begin_write().await.unwrap();
        second.runtime = first.runtime.clone();
        let mut in_flight = Box::pin(first.execute(&sender));
        assert!(futures::poll!(&mut in_flight).is_pending());
        assert!(first.deps.session_store.try_lock().is_err());
        assert!(first.deps.agent.try_lock().is_ok());
        drop(in_flight);
        let mut next = Box::pin(second.execute(&sender));
        assert!(futures::poll!(&mut next).is_pending());
        tx.rollback().await.unwrap();
        let executed = next.await.unwrap();
        for provider in ["codex", "anthropic"] {
            let RuntimeEvent::Run(crate::tui::event::RunEvent::ModelCommitted {
                session_id,
                selection,
            }) = rx.try_recv().unwrap()
            else {
                panic!("expected committed selection");
            };
            assert_eq!(session_id, id);
            assert_eq!(selection.provider, provider);
        }
        assert_eq!(
            storage
                .session_summary(id)
                .await
                .unwrap()
                .unwrap()
                .provider_id,
            "anthropic"
        );
        assert_eq!(executed.session.current_kind_id(), "anthropic");
        assert_eq!(
            executed.session.session("codex").reasoning,
            crate::provider::ReasoningSelection::High
        );
        let saved = SessionStore::load_with_storage(&storage).await.unwrap();
        assert_eq!(
            saved.mode_model("coding"),
            Some(saved.current_model_selection_input().as_str())
        );
        assert_eq!(
            saved.current_model_selection_input(),
            executed.session.current_model_selection_input()
        );
        let RuntimeEvent::Command(CommandEvent::Finished(event)) = second.project(executed).event
        else {
            panic!("expected the second command result");
        };
        let CommandOutcomeEvent::Applied { provider, .. } = *event;
        assert_eq!(provider.unwrap().model, saved.current_session().model);
    }

    #[tokio::test]
    async fn retry_override_wins_once_then_plain_dispatch_uses_the_coding_binding() {
        let (job, storage, _root) = model_job("/f").await;
        let deps = PersonaModelDeps {
            agent: job.deps.agent.clone(),
            session_store: job.deps.session_store.clone(),
            registry: job.deps.registry.clone(),
            model_catalog: job.deps.model_catalog.clone(),
            custom_agents: crate::resource::agent::shared_registry(
                crate::resource::agent::AgentRegistry::empty(),
            ),
        };
        let persona = crate::agent::ActivePersona::Builtin(AgentMode::Coding);
        let (shortcut, original) = {
            let session = deps.session_store.lock().await;
            (
                crate::model_role::resolve_model_shortcut(
                    &deps.registry,
                    &session,
                    Some(&deps.model_catalog),
                    "f".parse().unwrap(),
                )
                .unwrap(),
                session.mode_model("coding").unwrap().to_string(),
            )
        };
        let selected = apply_run_model(&deps, &persona, Some(&shortcut), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(selected.provider, "codex");
        assert_eq!(
            selected.reasoning,
            crate::provider::ReasoningSelection::High
        );
        assert_eq!(
            deps.session_store.lock().await.mode_model("coding"),
            Some(original.as_str())
        );
        let plain = apply_run_model(&deps, &persona, None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(plain.provider, "anthropic");
        crate::tui::task::fail_model_save(&storage).await;
        assert!(
            apply_run_model(&deps, &persona, None, None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            apply_run_model(&deps, &persona, Some(&shortcut), None)
                .await
                .is_err()
        );
        assert_eq!(
            deps.session_store.lock().await.current_kind_id(),
            "anthropic"
        );
    }

    #[tokio::test]
    async fn model_options_are_built_only_for_the_picker_in_registry_order() {
        let job = job("/help");
        let registry = &job.deps.registry;
        let mut session = job.deps.session_store.lock().await;
        for id in ["codex", "anthropic", "openai"] {
            session.ensure_provider(id);
        }
        session.session_mut("codex").api_key = "token".into();
        session.session_mut("codex").account_id = "account".into();
        session.session_mut("anthropic").api_key = "token".into();
        session.session_mut("openai").api_key.clear();
        let expected = registry
            .ids()
            .into_iter()
            .filter(|id| matches!(*id, "anthropic" | "codex"))
            .collect::<Vec<_>>();
        drop(session);

        for (request, calls) in [
            (CommandModalRequest::CommandHelp, 0),
            (CommandModalRequest::ModelPicker, 1),
        ] {
            let outcome = CommandOutcome {
                modal: Some(request),
                ..Default::default()
            };
            let executed = execution_result(&job, outcome, None).await;
            crate::tui::pickers::OPTION_QUERIES.set(0);
            let publication = job.project(executed);
            assert_eq!(crate::tui::pickers::OPTION_QUERIES.get(), calls);
            let RuntimeEvent::Command(CommandEvent::Finished(event)) = publication.event else {
                panic!("expected command result");
            };
            if let CommandOutcomeEvent::Applied {
                open_modal: Some(ModalKind::Picker(PickerModal::ModelPicker { entries, .. })),
                ..
            } = *event
            {
                let mut ids = entries
                    .iter()
                    .map(|entry| entry.provider_id.as_str())
                    .collect::<Vec<_>>();
                ids.dedup();
                assert_eq!(ids, expected);
            } else {
                assert_eq!(calls, 0);
            }
        }
    }

    #[tokio::test]
    async fn projection_preserves_memory_report_and_command_modal_priority() {
        let job = job("/cost");
        let outcome = CommandOutcome {
            messages: vec![status("Totals")],
            modal: Some(CommandModalRequest::CommandHelp),
            mcp_prompt_draft: Some("Review this remote prompt".to_string()),
            ..CommandOutcome::default()
        };
        let executed = execution_result(
            &job,
            outcome,
            Some(ModalKind::Manager(ManagerModal::SandboxStatus {
                cursor: 0,
            })),
        )
        .await;
        let publication = job.project(executed);
        assert_eq!(
            publication.mcp_draft.as_deref(),
            Some("Review this remote prompt")
        );
        let RuntimeEvent::Command(CommandEvent::Finished(event)) = publication.event else {
            panic!("expected applied command");
        };
        let CommandOutcomeEvent::Applied {
            messages,
            open_modal,
            ..
        } = *event;
        assert!(messages.is_empty());
        assert!(matches!(
            open_modal,
            Some(ModalKind::Manager(ManagerModal::SandboxStatus { .. }))
        ));

        let outcome = CommandOutcome {
            messages: vec![status("Totals")],
            modal: Some(CommandModalRequest::CommandHelp),
            ..CommandOutcome::default()
        };
        let publication = job.project(execution_result(&job, outcome, None).await);
        let RuntimeEvent::Command(CommandEvent::Finished(event)) = publication.event else {
            panic!("expected applied command");
        };
        let CommandOutcomeEvent::Applied {
            messages,
            open_modal,
            ..
        } = *event;
        assert!(messages.is_empty());
        assert!(
            matches!(open_modal, Some(ModalKind::Detail(DetailModal::PerfReport { title, .. })) if title == "Usage")
        );
    }

    #[tokio::test]
    async fn command_notices_show_reports_without_hiding_results_or_errors() {
        for input in ["/config", "/hooks", "/lsp"] {
            let job = job(input);
            let executed = job.execute(&mpsc::unbounded_channel().0).await.unwrap();
            let RuntimeEvent::Command(CommandEvent::Finished(event)) = job.project(executed).event
            else {
                panic!("expected {input} report");
            };
            let CommandOutcomeEvent::Applied {
                messages,
                open_modal,
                ..
            } = *event;
            assert!(messages.is_empty(), "{input}");
            let Some(ModalKind::Detail(DetailModal::PlainText { lines, .. })) = open_modal else {
                panic!("expected scrollable {input} report");
            };
            assert!(!lines.is_empty());
            if input == "/lsp" {
                assert!(
                    lines
                        .iter()
                        .any(|line| line.contains("/lsp restart <path>"))
                );
            }
        }

        for (input, message) in [
            ("/config validate", status("Validated")),
            ("/lsp restart src/main.rs", status("Restarted")),
            (
                "/lsp",
                CommandMessage {
                    kind: CommandMessageKind::Error,
                    text: "Server error".into(),
                },
            ),
        ] {
            let job = job(input);
            let outcome = CommandOutcome {
                messages: vec![message],
                ..Default::default()
            };
            let result = execution_result(&job, outcome, None).await;
            let RuntimeEvent::Command(CommandEvent::Finished(event)) = job.project(result).event
            else {
                panic!("expected {input} result");
            };
            let CommandOutcomeEvent::Applied {
                messages,
                open_modal,
                ..
            } = *event;
            assert!(open_modal.is_none());
            assert_eq!(messages.len(), 1);
        }
    }

    #[tokio::test]
    async fn projection_retains_errors_state_and_generation_while_filtering_confirmations() {
        let job = job("/model selected-model");
        let outcome = CommandOutcome {
            clear_transcript: true,
            quit: true,
            messages: vec![
                status("Model set to selected-model"),
                CommandMessage {
                    kind: CommandMessageKind::Error,
                    text: "Selection warning".to_string(),
                },
            ],
            modal: Some(CommandModalRequest::CommandHelp),
            ..CommandOutcome::default()
        };
        let publication = job.project(execution_result(&job, outcome, None).await);
        let RuntimeEvent::Command(CommandEvent::Finished(event)) = publication.event else {
            panic!("expected applied command");
        };
        let CommandOutcomeEvent::Applied {
            generation,
            clear_transcript,
            quit,
            messages,
            provider,
            context_report,
            open_modal,
        } = *event;
        assert_eq!(generation, Some(71));
        assert!(clear_transcript && quit);
        assert!(provider.is_some() && context_report.is_some());
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].kind,
            crate::tui::event::CommandOutputKind::Error
        );
        assert_eq!(messages[0].text, "Selection warning");
        assert!(matches!(
            open_modal,
            Some(ModalKind::Detail(DetailModal::CommandHelp))
        ));
    }

    #[tokio::test]
    async fn execution_locks_session_before_agent_and_publishes_the_command_generation() {
        let job = job("/help");
        let agent = job.deps.agent.clone();
        let sessions = job.deps.session_store.clone();
        let guard = agent.lock().await;
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let task = tokio::spawn(job.run(sender));
        tokio::time::timeout(Duration::from_secs(5), async {
            while sessions.try_lock().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("command must acquire session before waiting for the held agent lock");
        drop(guard);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        let RuntimeEvent::Command(CommandEvent::Finished(event)) = receiver.recv().await.unwrap()
        else {
            panic!("expected applied command");
        };
        let CommandOutcomeEvent::Applied {
            generation,
            open_modal,
            ..
        } = *event;
        assert_eq!(generation, Some(71));
        assert!(matches!(
            open_modal,
            Some(ModalKind::Detail(DetailModal::CommandHelp))
        ));
        assert!(receiver.try_recv().is_err());
    }
}

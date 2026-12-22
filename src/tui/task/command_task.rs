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
    pub(super) transcript: Vec<TranscriptItem>,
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
        let publication = match self.execute().await {
            Ok(executed) => self.project(executed).await,
            Err(error) => CommandPublication {
                event: RuntimeEvent::TaskPanicked(UiError::new(
                    "Task panicked",
                    format!("{error:#}"),
                )),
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

    async fn execute(&self) -> anyhow::Result<ExecutedCommand> {
        self.record_provider_probe().await?;
        // Every command acquires session_store before agent, including commands
        // whose authorization work overlaps an orphaned background mutation.
        let mut session = self.deps.session_store.lock().await;
        let mut agent = self.deps.agent.lock().await;
        if let Some(hub) = agent.mcp_hub() {
            hub.set_credential_persistence(self.deps.credential_persistence);
        }
        let outcome = handle_command_with_catalog(
            &self.input,
            &mut agent,
            &mut session,
            &self.deps.project_root,
            &self.transcript,
            self.deps.registry.clone(),
            crate::commands::CommandRuntimeContext {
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
        Ok(ExecutedCommand {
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

    async fn project(&self, executed: ExecutedCommand) -> CommandPublication {
        let ExecutedCommand {
            outcome,
            context_report,
            memory_modal,
        } = executed;
        let session = self.deps.session_store.lock().await;
        let provider = Some(Box::new(ProviderRunSelection {
            provider: session.provider_label().to_string(),
            model: session.current_session().model.clone(),
            reasoning: session.current_session().reasoning,
        }));
        let model_entries = self.model_options(&session);
        let report_title = perf_report_title(&self.input);
        let perf_report = report_title.and_then(|title| {
            outcome
                .messages
                .iter()
                .find(|message| matches!(message.kind, CommandMessageKind::Status))
                .map(|message| ModalKind::perf_report(title, &message.text))
        });
        let opens_api_key_prompt = matches!(
            &outcome.modal,
            Some(CommandModalRequest::ApiKeyPrompt { .. })
        );
        let opens_episodes = matches!(&outcome.modal, Some(CommandModalRequest::Episodes(_)));
        let memory_modal_open = memory_modal.is_some();
        let open_modal = memory_modal.or(perf_report).or_else(|| {
            outcome
                .modal
                .map(|request| self.project_modal(request, &session, model_entries))
        });
        let messages = if report_title.is_some()
            || opens_api_key_prompt
            || opens_episodes
            || memory_modal_open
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

    fn model_options(&self, session: &SessionStore) -> Vec<ModelOption> {
        let mut entries = Vec::new();
        for (provider_id, provider_session) in &session.providers {
            let Some(factory) = self.deps.registry.lookup(provider_id.as_str()) else {
                continue;
            };
            if !factory.is_authorized(provider_session) {
                continue;
            }
            let metadata = factory.metadata();
            let label = metadata.display_name.to_string();
            let models = crate::model_catalog::available_model_ids_for_provider(
                Some(&self.deps.model_catalog),
                provider_id.as_str(),
                metadata,
                &provider_session.model,
            );
            for model in models {
                entries.push(ModelOption::from_provider_model(
                    Some(&self.deps.model_catalog),
                    provider_id.as_str(),
                    &label,
                    session,
                    metadata,
                    model,
                ));
            }
        }
        entries
    }

    fn project_modal(
        &self,
        request: CommandModalRequest,
        session: &SessionStore,
        entries: Vec<ModelOption>,
    ) -> ModalKind {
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
                entries,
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
            CommandModalRequest::McpServers { rows } => {
                ModalKind::Manager(ManagerModal::McpServers { rows, cursor: 0 })
            }
            CommandModalRequest::SandboxStatus => {
                ModalKind::Manager(ManagerModal::SandboxStatus { cursor: 0 })
            }
            CommandModalRequest::Doctor(report) => {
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
            transcript: Vec::new(),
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
            outcome,
            memory_modal,
            context_report: job.deps.agent.lock().await.context_report(),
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
        let publication = job.project(executed).await;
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
        let publication = job
            .project(execution_result(&job, outcome, None).await)
            .await;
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
        let publication = job
            .project(execution_result(&job, outcome, None).await)
            .await;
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

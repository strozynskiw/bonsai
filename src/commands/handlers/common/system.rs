use super::*;

pub(in crate::commands) fn config<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_config_command(input) {
            Ok(ConfigCommandRequest::View) => {
                outcome
                    .messages
                    .push(status(format_config_view(agent.config())));
            }
            Ok(ConfigCommandRequest::Validate) => {
                let layers = &agent.config().layers;
                let reloaded = crate::config::load(&layers.project_root, &layers.bonsai_home);
                outcome
                    .messages
                    .push(status(format_config_diagnostics(&reloaded.diagnostics)));
            }
            Ok(ConfigCommandRequest::Edit(scope)) => {
                outcome
                    .messages
                    .push(status(config_edit_message(agent.config(), scope)));
            }
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn bug<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext {
            agent,
            session_store,
            project_root,
            registry,
            runtime,
            parsed,
            ..
        } = context;
        let ParsedCommand { arg, .. } = parsed;
        let catalog = runtime.catalog;
        let storage = runtime.storage;
        let mut outcome = CommandOutcome::default();
        let description = arg.unwrap_or_default().trim().to_string();
        if description.is_empty() {
            outcome.messages.push(error(
                "Usage: /bug <description of the problem>".to_string(),
            ));
        } else {
            match crate::commands::bug::run_bug_flow(
                &description,
                agent,
                storage,
                catalog,
                session_store,
                &registry,
                project_root,
            )
            .await
            {
                Ok(message) => outcome.messages.push(status(message)),
                Err(message) => outcome.messages.push(error(message)),
            }
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn doctor<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext {
            agent,
            session_store,
            project_root,
            registry,
            runtime,
            parsed,
            ..
        } = context;
        let ParsedCommand { arg, .. } = parsed;
        let catalog = runtime.catalog;
        let storage = runtime.storage;
        let mut outcome = CommandOutcome::default();
        match crate::doctor::DoctorRequest::parse_slash_args(arg.unwrap_or_default()) {
            Ok(request) => {
                let sandbox = agent.sandbox();
                let (mcp_reachability, release_status) = if request.network
                    == crate::doctor::DoctorNetworkMode::Online
                {
                    let release = crate::release::check();
                    match agent.mcp_hub().cloned() {
                        Some(hub) => {
                            let (mcp, release) = tokio::join!(hub.probe_reachability(), release);
                            (Some(mcp), Some(release))
                        }
                        None => (None, Some(release.await)),
                    }
                } else {
                    (None, None)
                };
                let release_status = match release_status {
                    Some(status) => Some(
                        crate::update::refine_release_status(
                            status,
                            &agent.config().layers.bonsai_home,
                        )
                        .await,
                    ),
                    None => None,
                };
                let report = crate::doctor::collect(crate::doctor::DoctorContext {
                    project_root,
                    storage,
                    catalog,
                    catalog_loaded_cleanly: catalog.is_some(),
                    config: agent.config(),
                    session_store: Some(session_store),
                    registry: Some(&registry),
                    sandbox: &sandbox,
                    network_mode: request.network,
                    disabled_mcp_servers: agent.extensions().disabled_mcp_servers(),
                    mcp_reachability: mcp_reachability.as_ref(),
                    release_status: release_status.as_ref(),
                })
                .await;
                // Text mode opens the summary modal; `json` stays a
                // transcript dump for the machine-readable support form.
                match request.format {
                    crate::doctor::DoctorOutputFormat::Json => {
                        match report.render(crate::doctor::DoctorOutputFormat::Json) {
                                Ok(report) => outcome.messages.push(status(report)),
                                Err(_) => outcome.messages.push(error(
                                    "Doctor report could not be serialized. Rerun `/doctor` without `json`."
                                        .to_string(),
                                )),
                            }
                    }
                    crate::doctor::DoctorOutputFormat::Text => {
                        outcome.modal = Some(CommandModalRequest::Doctor(Box::new(report)));
                    }
                }
            }
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn add_dir<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        outcome.messages.push(
            match crate::commands::add_dir(input, agent.read_folders()) {
                Ok(message) => status(message),
                Err(message) => error(message),
            },
        );
        Ok(outcome)
    })
}

pub(in crate::commands) fn lsp<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { agent, parsed, .. } = context;
        let ParsedCommand { arg, .. } = parsed;
        let mut outcome = CommandOutcome::default();
        let args = arg.unwrap_or_default().trim();
        if args.is_empty() {
            let summary = match agent.lsp_hub() {
                Some(hub) => hub.status().await,
                None => "Language servers are unavailable in this session.".into(),
            };
            outcome.messages.push(status(format!(
                "{summary}\n\nRestart a server with /lsp restart <path>."
            )));
            return Ok(outcome);
        }
        let path = args.strip_prefix("restart ").map(str::trim);
        match path {
            Some(path) if !path.is_empty() => match agent.lsp_hub() {
                Some(hub) => match hub.restart_for_path(path).await {
                    Ok(message) => outcome.messages.push(status(message)),
                    Err(err) => outcome
                        .messages
                        .push(error(format!("Failed to restart language server: {err}"))),
                },
                None => outcome
                    .messages
                    .push(error("LSP is unavailable in this session.".to_string())),
            },
            _ => outcome
                .messages
                .push(error("Usage: /lsp restart <path>".to_string())),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn mcp<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_mcp_command(input) {
            Ok(McpCommandRequest::View) => {
                outcome.modal = Some(CommandModalRequest::McpServers {
                    servers: agent.extensions().mcp_snapshot(),
                });
            }
            Ok(request) => {
                let hub = agent.mcp_hub().map(std::sync::Arc::as_ref);
                let surface = crate::commands::McpSurface {
                    hub,
                    extensions: agent.extensions(),
                    layers: &agent.config().layers,
                };
                match apply_mcp_command(request, surface).await {
                    Ok(message) => outcome.messages.push(status(message)),
                    Err(message) => outcome.messages.push(error(message)),
                }
            }
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn hooks<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_hooks_command(input) {
            Ok(request) => {
                match apply_hooks_command(request, agent.hooks(), agent.extensions()).await {
                    Ok(message) => outcome.messages.push(status(message)),
                    Err(message) => outcome.messages.push(error(message)),
                }
            }
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn tasks<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { agent, parsed, .. } = context;
        let ParsedCommand { parts, .. } = parsed;
        let mut outcome = CommandOutcome::default();
        match parts.get(1).copied() {
            None => {
                outcome
                    .messages
                    .push(status(agent.background_tasks_report().await));
            }
            Some("stop") => {
                let Some(task_id) = parts.get(2).copied() else {
                    outcome
                        .messages
                        .push(error("Usage: /tasks stop <id>".to_string()));
                    return Ok(outcome);
                };
                match agent.stop_background_task(task_id).await {
                    Ok(report) => outcome.messages.push(status(report)),
                    Err(err) => outcome
                        .messages
                        .push(error(format!("Failed to stop {task_id}: {err:#}"))),
                }
            }
            Some(_) => outcome
                .messages
                .push(error("Usage: /tasks or /tasks stop <id>".to_string())),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn mcp_prompt<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match agent.mcp_hub() {
            Some(hub) => {
                match hub.prompt_draft(input).await {
                    Ok(draft) => {
                        outcome.messages.push(status(format!("MCP prompt prepared for review; press Enter to submit the draft.\n{draft}")));
                        outcome.mcp_prompt_draft = Some(draft);
                    }
                    Err(error) => outcome.messages.push(crate::commands::error(
                        crate::redact::redact(&format!("{error:#}")).into_owned(),
                    )),
                }
            }
            None => outcome
                .messages
                .push(error("MCP is unavailable in this session.")),
        }
        Ok(outcome)
    })
}

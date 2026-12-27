use super::*;

pub(in crate::commands) fn help<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let _context = context;
        Ok(CommandOutcome {
            modal: Some(CommandModalRequest::CommandHelp),
            ..CommandOutcome::default()
        })
    })
}

pub(in crate::commands) fn keys<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let _context = context;
        Ok(CommandOutcome {
            modal: Some(CommandModalRequest::Keys),
            ..CommandOutcome::default()
        })
    })
}

pub(in crate::commands) fn ctx<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { agent, parsed, .. } = context;
        let mut outcome = CommandOutcome::default();
        if parsed.arg == Some("size") {
            // The terminal opens its picker instead of coming here.
            let sizes = agent.context_sizes().unwrap_or_default();
            let used = agent.context_report().used_tokens();
            let rows = sizes.choices(Some(used)).into_iter().map(|choice| {
                let mark = if choice.chosen { ">" } else { " " };
                format!("{mark} {:<10} {}", choice.label, choice.note)
            });
            let rows = rows.collect::<Vec<_>>().join("\n");
            outcome.messages.push(status(format!(
                "Context size\n{rows}\nChange it with /ctx size 200k, or /ctx size automatic."
            )));
            return Ok(outcome);
        }
        agent.refresh_read_evidence_freshness().await;
        outcome.modal = Some(CommandModalRequest::ContextReport(Box::new(
            agent.context_report(),
        )));
        Ok(outcome)
    })
}

pub(in crate::commands) fn perf<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { agent, parsed, .. } = context;
        let mut outcome = CommandOutcome::default();
        let report = if parsed.parts.first() == Some(&"/cost") {
            agent.cost_report_text()
        } else {
            agent.perf_report_text()
        };
        outcome.messages.push(status(report));
        Ok(outcome)
    })
}

pub(in crate::commands) fn episodes<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        let rows = agent.episode_reports();
        // Headless callers ignore modal requests; keep the text report as
        // their command result. The TUI suppresses this duplicate status
        // when it opens the richer Episodes modal.
        outcome
            .messages
            .push(status(agent.episodes_command_report(&rows)));
        outcome.modal = Some(CommandModalRequest::Episodes(rows));
        Ok(outcome)
    })
}

pub(in crate::commands) fn compact<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { agent, parsed, .. } = context;
        let ParsedCommand { parts, .. } = parsed;
        let mut outcome = CommandOutcome::default();
        match parse_compaction_request(&parts) {
            Ok(request) => match agent.compact_context(request).await {
                Ok(report) => {
                    outcome
                        .messages
                        .push(status(format_compaction_report(&report)));
                }
                Err(err) => outcome
                    .messages
                    .push(error(format!("Context compaction failed: {err:#}"))),
            },
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

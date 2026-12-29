use super::*;

#[cfg(unix)]
pub(in crate::commands) fn rewind<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let _context = context;
        let mut outcome = CommandOutcome::default();
        outcome.messages.push(error(
            "Use /rewind without arguments in the idle TUI, or run bonsai -p '/rewind'."
                .to_string(),
        ));
        Ok(outcome)
    })
}

pub(in crate::commands) fn clear<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { agent, parsed, .. } = context;
        let ParsedCommand { parts, .. } = parsed;
        let mut outcome = CommandOutcome::default();
        if !context.runtime.defer_session_reset {
            agent.clear().await;
        }
        outcome.clear_transcript = true;
        let message = if parts.first() == Some(&"/new") {
            "Started new session"
        } else {
            "Conversation cleared"
        };
        outcome.messages.push(status(message.to_string()));
        Ok(outcome)
    })
}

pub(in crate::commands) fn quit<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let _context = context;
        let mut outcome = CommandOutcome {
            quit: true,
            ..CommandOutcome::default()
        };
        outcome.messages.push(status("Goodbye!".to_string()));
        Ok(outcome)
    })
}

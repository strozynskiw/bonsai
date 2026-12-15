use super::*;

pub(in crate::commands) fn remember<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_remember_command(input) {
            Ok(request) => match agent.memory().cloned() {
                Some(memory) => {
                    // `/remember` is deliberate: the fact is both description
                    // (index line) and body. Tier picks the matching type.
                    let entry_type = match request.tier {
                        MemoryTier::User => MemoryEntryType::Preference,
                        MemoryTier::Project => MemoryEntryType::Project,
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
                        Ok(written) => outcome.messages.push(status(format!(
                            "remembered: {} ({}) — indexed next session",
                            written.entry.description,
                            written.entry.path.display()
                        ))),
                        Err(err) => outcome
                            .messages
                            .push(error(format!("Could not save memory: {err:#}"))),
                    }
                }
                None => outcome
                    .messages
                    .push(error("Memory is unavailable in this session.")),
            },
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn memory<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_memory_command(input) {
            Ok(request) => match agent.memory().cloned() {
                Some(memory) => match request {
                    MemoryCommandRequest::List => {
                        let store = memory.store();
                        outcome.messages.push(status(format_memory_list(
                            &store.entries(),
                            store.dir(MemoryTier::User),
                            store.dir(MemoryTier::Project),
                        )));
                    }
                    MemoryCommandRequest::View { name } => match memory.store().get(&name) {
                        Some(entry) => outcome.messages.push(status(format_memory_view(&entry))),
                        None => outcome.messages.push(error(unknown_memory_entry_message(
                            &name,
                            &memory.store().entries(),
                        ))),
                    },
                    MemoryCommandRequest::Forget { name } => {
                        if memory.store().get(&name).is_none() {
                            outcome.messages.push(error(unknown_memory_entry_message(
                                &name,
                                &memory.store().entries(),
                            )));
                        } else {
                            match memory.forget(&name).await {
                                Ok(path) => outcome.messages.push(status(format!(
                                    "Forgot memory entry {name} ({})",
                                    path.display()
                                ))),
                                Err(err) => outcome
                                    .messages
                                    .push(error(format!("Could not forget {name}: {err:#}"))),
                            }
                        }
                    }
                },
                None => outcome
                    .messages
                    .push(error("Memory is unavailable in this session.")),
            },
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

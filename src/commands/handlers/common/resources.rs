use super::*;

pub(in crate::commands) fn skills<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext {
            agent,
            project_root,
            parsed,
            ..
        } = context;
        let ParsedCommand { parts, arg, .. } = parsed;
        let mut outcome = CommandOutcome::default();
        match (parts.get(1).copied(), parts.get(2).copied()) {
            (None, _) => {
                outcome
                    .messages
                    .push(status(format_skills_list(&agent.skills())));
            }
            (Some(action @ ("disable" | "enable")), _) => {
                let disable = action == "disable";
                let bonsai_home = agent.config().layers.bonsai_home.clone();
                outcome.messages.push(toggle_skill_message(
                    agent,
                    project_root,
                    &bonsai_home,
                    arg.and_then(|tail| tail.strip_prefix(action))
                        .map(str::trim)
                        .filter(|name| !name.is_empty()),
                    disable,
                ));
            }
            (Some(other), _) => {
                outcome.messages.push(error(format!(
                    "Unknown /skills subcommand '{other}'. Use /skills, /skills disable <name>, or /skills enable <name>."
                )));
            }
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn skill<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { agent, parsed, .. } = context;
        let ParsedCommand { arg, .. } = parsed;
        let mut outcome = CommandOutcome::default();
        let Some(name) = arg.filter(|value| !value.is_empty()) else {
            outcome
                .messages
                .push(error("Usage: /skill <name>".to_string()));
            return Ok(outcome);
        };
        // Resolve the body under an immutable borrow, then inject under a
        // mutable one.
        let loaded = agent
            .skills()
            .get(name)
            .map(|skill| (skill.name.clone(), skill.render_for_context()));
        match loaded {
            Some((skill_name, body)) => {
                agent.push_user_context_note(&body);
                agent.mark_skill_loaded(&skill_name);
                outcome
                    .messages
                    .push(status(format!("Loaded skill '{skill_name}' into context.")));
            }
            None => {
                outcome.messages.push(error(format!(
                    "Unknown skill '{name}'.{}",
                    available_skills_hint(&agent.skills())
                )));
            }
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn agents<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext {
            agent,
            project_root,
            parsed,
            ..
        } = context;
        let ParsedCommand { parts, .. } = parsed;
        let mut outcome = CommandOutcome::default();
        match parts.get(1).copied() {
            Some("init") => {
                let directory = project_root.join(".bonsai/agents");
                let path = directory.join("example.md");
                if path.exists() {
                    outcome.messages.push(status(format!(
                        "{} already exists — not overwriting. Edit it directly.",
                        path.display()
                    )));
                } else {
                    let write = std::fs::create_dir_all(&directory)
                        .and_then(|()| std::fs::write(&path, example_agent_md()));
                    match write {
                        Ok(()) => outcome.messages.push(status(format!(
                            "Created {} — a disabled example. Edit it, set `enabled: true`, and relaunch.",
                            path.display()
                        ))),
                        Err(err) => outcome
                            .messages
                            .push(error(format!("Failed to write example agent: {err}"))),
                    }
                }
            }
            Some(other) => outcome.messages.push(error(format!(
                "Unknown /agents subcommand '{other}'. Usage: /agents or /agents init"
            ))),
            None => outcome.messages.push(status(format_agents_list(
                &agent.custom_agents(),
                &agent.builtin_subagent_settings(),
                &|name| agent.declared_agent_tool_resolves(name),
            ))),
        }
        Ok(outcome)
    })
}

use super::*;

pub(in crate::commands) fn authorize<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext {
            agent,
            session_store,
            registry,
            runtime,
            parsed,
            ..
        } = context;
        let ParsedCommand { arg, .. } = parsed;
        let catalog = runtime.catalog;
        let mut outcome = CommandOutcome::default();
        handle_authorize(arg, agent, session_store, &registry, catalog, &mut outcome).await?;
        Ok(outcome)
    })
}

pub(in crate::commands) fn unauthorize<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext {
            agent,
            session_store,
            registry,
            runtime,
            parsed,
            ..
        } = context;
        let ParsedCommand { arg, .. } = parsed;
        let catalog = runtime.catalog;
        let mut outcome = CommandOutcome::default();
        handle_unauthorize(arg, agent, session_store, &registry, catalog, &mut outcome).await?;
        Ok(outcome)
    })
}

pub(in crate::commands) fn model<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext {
            agent,
            session_store,
            registry,
            runtime,
            ..
        } = context;
        let mut outcome = CommandOutcome::default();
        if let Some(notice) = runtime
            .catalog
            .and_then(ModelCatalog::models_dev_refresh_notice)
        {
            outcome.messages.push(status(notice));
        }
        match open_model_picker(&registry, session_store, agent, None, runtime.catalog).await? {
            ModelPickerOutcome::Open => outcome.modal = Some(CommandModalRequest::ModelPicker),
            ModelPickerOutcome::Rejected(message) => outcome.messages.push(message),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn providers<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext {
            session_store,
            registry,
            runtime,
            parsed,
            ..
        } = context;
        let ParsedCommand { parts, .. } = parsed;
        let catalog = runtime.catalog;
        let mut outcome = CommandOutcome::default();
        let messages = crate::commands::providers_manage::providers_command_messages(
            &parts[1..],
            session_store,
            &registry,
            catalog,
        )
        .await;
        outcome.messages.extend(messages);
        Ok(outcome)
    })
}

pub(in crate::commands) fn refresh<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext {
            session_store,
            registry,
            runtime,
            ..
        } = context;
        let catalog = runtime.catalog;
        let mut outcome = CommandOutcome::default();
        let Some(catalog) = catalog else {
            outcome.messages.push(error(
                "Refresh failed: model catalog is unavailable".to_string(),
            ));
            return Ok(outcome);
        };
        match refresh_all_provider_models(&registry, session_store, catalog).await {
            Ok(report) => outcome.messages.push(status(report)),
            Err(err) => outcome
                .messages
                .push(error(format!("Refresh failed: {err:#}"))),
        }
        Ok(outcome)
    })
}

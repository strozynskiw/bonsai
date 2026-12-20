use super::*;

pub(in crate::commands) fn autonomy<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_autonomy_command(input) {
            Ok(AutonomyCommandRequest::Set(level)) => {
                agent.set_approval_level(level);
                outcome.messages.push(status(autonomy_set_message(level)));
            }
            Ok(AutonomyCommandRequest::Status) => {
                outcome.messages.push(status(autonomy_status_message(
                    agent.approval_level(),
                    Some(&agent.sandbox()),
                )));
            }
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn self_review<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_self_review_command(input) {
            Ok(SelfReviewCommandRequest::Set(mode)) => {
                agent.set_self_review_mode(mode);
                outcome.messages.push(status(self_review_set_message(
                    mode,
                    agent.approval_level(),
                )));
            }
            Ok(SelfReviewCommandRequest::Status) => {
                outcome.messages.push(status(self_review_status_message(
                    agent.self_review_mode(),
                    agent.approval_level(),
                )));
            }
            // The reviewer-model picker is a TUI modal; this shared/headless
            // path has no modal or catalog handles. Point the user at the TUI.
            Ok(
                SelfReviewCommandRequest::OpenModelPicker | SelfReviewCommandRequest::ClearModel,
            ) => {
                outcome.messages.push(error(
                    "`/self-review model` is available in the TUI.".to_string(),
                ));
            }
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn pure<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_pure_command(input) {
            Ok(request) => {
                let target = match request {
                    PureCommandRequest::Toggle => {
                        if agent.pure_mode() {
                            PureTarget::Off
                        } else {
                            PureTarget::On
                        }
                    }
                    PureCommandRequest::Set(target) => target,
                    PureCommandRequest::Status => {
                        outcome
                            .messages
                            .push(status(pure_status_message(agent.pure_mode())));
                        return Ok(outcome);
                    }
                };
                if agent.set_pure_mode(matches!(target, PureTarget::On)) {
                    outcome.messages.push(status(pure_set_message(target)));
                }
            }
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn smol<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_smol_command(input) {
            Ok(request) => match request.target_preference(agent.smol_profile()) {
                Some(preference) => {
                    agent.set_smol_preference(preference);
                    outcome
                        .messages
                        .push(status(smol_set_message(agent.smol_profile())));
                }
                None => {
                    outcome
                        .messages
                        .push(status(smol_status_message(agent.smol_profile())));
                }
            },
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn yolo<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_yolo_command(input) {
            Ok(YoloCommandRequest::Set(on)) => {
                let level = if on {
                    ApprovalLevel::Yolo
                } else {
                    ApprovalLevel::Ask
                };
                agent.set_approval_level(level);
                outcome.messages.push(status(autonomy_set_message(level)));
            }
            Ok(YoloCommandRequest::Toggle) => {
                let level = if agent.approval_level() == ApprovalLevel::Yolo {
                    ApprovalLevel::Ask
                } else {
                    ApprovalLevel::Yolo
                };
                agent.set_approval_level(level);
                outcome.messages.push(status(autonomy_set_message(level)));
            }
            Ok(YoloCommandRequest::Status) => {
                outcome.messages.push(status(autonomy_status_message(
                    agent.approval_level(),
                    Some(&agent.sandbox()),
                )));
            }
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

pub(in crate::commands) fn sandbox<'a>(context: SharedCommandContext<'a>) -> CommandFuture<'a> {
    Box::pin(async move {
        let SharedCommandContext { input, agent, .. } = context;
        let mut outcome = CommandOutcome::default();
        match parse_sandbox_command(input) {
            Ok(SandboxCommandRequest::Set(on)) => {
                let sandbox = agent.sandbox();
                if on && !sandbox.backend().is_available() {
                    outcome.messages.push(error(sandbox_unavailable_message()));
                } else {
                    sandbox.set_enabled(on);
                    outcome
                        .messages
                        .push(status(sandbox_set_message(on, &sandbox)));
                }
            }
            Ok(SandboxCommandRequest::SetNet(mode)) => {
                let sandbox = agent.sandbox();
                sandbox.set_network_mode(mode);
                outcome.messages.push(status(sandbox_net_message(&sandbox)));
            }
            Ok(SandboxCommandRequest::Status) => {
                outcome.modal = Some(CommandModalRequest::SandboxStatus);
            }
            Err(message) => outcome.messages.push(error(message)),
        }
        Ok(outcome)
    })
}

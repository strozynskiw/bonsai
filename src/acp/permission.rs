//! `InteractionRequest` ⇄ ACP `session/request_permission`.
//!
//! The client only ever carries the user's *decision* for one pending prompt.
//! Every mapping here is at most as broad as the TUI's narrowest equivalent:
//! "always" is session-scoped (never a persisted project rule), sandbox
//! escalation stays within its advertised scope, and anything unrecognized — an unknown
//! option, a cancelled request, a transport failure — is a denial.

use agent_client_protocol::v1::schema::{
    ContentBlock, PermissionOption, PermissionOptionKind, RequestPermissionOutcome, TextContent,
    ToolCallContent, ToolCallStatus, ToolCallUpdateFields, ToolKind,
};

use crate::interaction::{
    ApprovalScope, EscalationDecision, InteractionAnswer, InteractionOutcome, InteractionRequest,
    PermissionDecision, SandboxAccess, SandboxEscalationKind,
};

pub(crate) const ALLOW_ONCE: &str = "allow_once";
pub(crate) const ALLOW_SESSION: &str = "allow_session";
const ALLOW_SIMILAR: &str = "allow_similar";
const ASK_SEPARATELY: &str = "ask_separately";
pub(crate) const REJECT: &str = "reject";
const CHOICE_PREFIX: &str = "choice_";

/// The options offered for a request, or `None` when ACP v1 cannot present
/// it (multi-select questions) and bonsai must decline it itself.
pub(crate) fn options(request: &InteractionRequest) -> Option<Vec<PermissionOption>> {
    let standard = |once: &str, always: &str| {
        vec![
            PermissionOption::new(ALLOW_ONCE, once, PermissionOptionKind::AllowOnce),
            PermissionOption::new(ALLOW_SESSION, always, PermissionOptionKind::AllowAlways),
            PermissionOption::new(REJECT, "Reject", PermissionOptionKind::RejectOnce),
        ]
    };
    match request {
        InteractionRequest::Permission { scope, .. } => {
            let session = if matches!(
                scope,
                ApprovalScope::HttpsRead | ApprovalScope::SuggestedHttpsRead
            ) {
                "Allow anonymous reads of this resource in this session"
            } else if scope.family().is_some() {
                "Allow this exact command in this session"
            } else {
                "Allow this scope in this session"
            };
            let mut options = standard("Allow once", session);
            if let Some(detail) = scope.family() {
                options.insert(
                    if scope.recommends_reuse() { 0 } else { 2 },
                    PermissionOption::new(
                        ALLOW_SIMILAR,
                        format!("Similar in this directory for this session · {detail}"),
                        PermissionOptionKind::AllowAlways,
                    ),
                );
            }
            if *scope == ApprovalScope::SuggestedHttpsRead {
                options.swap(0, 1);
            }
            if !scope.session() {
                options.remove(1);
            }
            if let ApprovalScope::Group(count) = scope {
                options = vec![
                    PermissionOption::new(
                        ALLOW_ONCE,
                        format!("Allow all {count} once"),
                        PermissionOptionKind::AllowOnce,
                    ),
                    PermissionOption::new(
                        ASK_SEPARATELY,
                        "Decide one by one",
                        PermissionOptionKind::RejectOnce,
                    ),
                    PermissionOption::new(REJECT, "Reject all", PermissionOptionKind::RejectOnce),
                ];
            }
            Some(options)
        }
        InteractionRequest::WebDomain { .. }
        | InteractionRequest::ExtensionTool { .. }
        | InteractionRequest::HookTrust { .. } => {
            Some(standard("Allow once", "Always allow in this session"))
        }
        InteractionRequest::SandboxEscalation { kind, .. } => {
            let mut options = standard(
                "Run outside the sandbox once",
                "Allow this exact command outside the sandbox for this session",
            );
            if let SandboxEscalationKind::Family { access, detail } = kind {
                let label = match access {
                    SandboxAccess::Network => "Allow network only, keep writes confined",
                    SandboxAccess::Outside => "Run outside the sandbox",
                };
                options.insert(
                    0,
                    PermissionOption::new(
                        ALLOW_SIMILAR,
                        format!("{label} for variants here this session · {detail}"),
                        PermissionOptionKind::AllowAlways,
                    ),
                );
            }
            if !kind.session() {
                options.remove(1);
            }
            Some(options)
        }
        InteractionRequest::Question {
            options, multiple, ..
        } => (!multiple && !options.is_empty()).then(|| {
            options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    PermissionOption::new(
                        format!("{CHOICE_PREFIX}{index}"),
                        option.label.clone(),
                        PermissionOptionKind::AllowOnce,
                    )
                })
                .chain(std::iter::once(PermissionOption::new(
                    REJECT,
                    "Skip",
                    PermissionOptionKind::RejectOnce,
                )))
                .collect()
        }),
    }
}

/// Title and kind for the tool-call card the prompt is attached to.
pub(crate) fn describe(request: &InteractionRequest) -> ToolCallUpdateFields {
    let (title, kind) = match request {
        InteractionRequest::Permission { command, scope, .. } => {
            let kind = match scope {
                ApprovalScope::HttpsRead | ApprovalScope::SuggestedHttpsRead => ToolKind::Fetch,
                ApprovalScope::Files => ToolKind::Edit,
                ApprovalScope::FileRead => ToolKind::Read,
                _ => ToolKind::Execute,
            };
            (command.clone(), kind)
        }
        InteractionRequest::SandboxEscalation {
            command,
            kind:
                SandboxEscalationKind::Family {
                    access: SandboxAccess::Network,
                    ..
                },
            ..
        } => (
            format!("Allow network access or run outside the sandbox: {command}"),
            ToolKind::Execute,
        ),
        InteractionRequest::SandboxEscalation { command, .. } => (
            format!("Run outside the sandbox: {command}"),
            ToolKind::Execute,
        ),
        InteractionRequest::WebDomain {
            url,
            host,
            redirected_from,
            ..
        } => (
            match redirected_from {
                Some(from) => format!("Fetch {url} (redirected from {from} to {host})"),
                None => format!("Fetch {url}"),
            },
            ToolKind::Fetch,
        ),
        InteractionRequest::Question { prompt, .. } => (prompt.clone(), ToolKind::Other),
        InteractionRequest::ExtensionTool {
            id, args_preview, ..
        } => (format!("{id} {args_preview}"), ToolKind::Other),
        InteractionRequest::HookTrust {
            name,
            event,
            action_preview,
            ..
        } => (
            format!("Trust hook {name} ({event}): {action_preview}"),
            ToolKind::Execute,
        ),
    };
    let fields = ToolCallUpdateFields::new()
        .title(title)
        .kind(kind)
        .status(ToolCallStatus::Pending);
    // Keep the action (including any diff) intact. The caller is display
    // context for this request, never part of a command or a choice.
    let origin = match request {
        InteractionRequest::Permission { origin, .. }
        | InteractionRequest::SandboxEscalation { origin, .. }
        | InteractionRequest::WebDomain { origin, .. }
        | InteractionRequest::Question { origin, .. } => origin,
        InteractionRequest::ExtensionTool { .. } | InteractionRequest::HookTrust { .. } => {
            return fields;
        }
    };
    let Some(origin) = origin else { return fields };
    let plain = crate::util::ansi::strip_terminal_controls(origin);
    let line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return fields;
    }
    let label = format!("Requested by {}", crate::redact::redact(&line));
    fields.content(vec![ToolCallContent::from(ContentBlock::Text(
        TextContent::new(label),
    ))])
}

/// Translate the client's answer. Fails closed.
pub(crate) fn outcome(
    request: &InteractionRequest,
    answer: Option<&RequestPermissionOutcome>,
) -> InteractionOutcome {
    let selected = match answer {
        Some(RequestPermissionOutcome::Selected(selected)) => selected.option_id.0.as_ref(),
        _ => return deny(request),
    };
    if let InteractionRequest::Permission { scope, .. } = request
        && selected == ALLOW_SESSION
        && !scope.session()
    {
        return deny(request);
    }
    match request {
        InteractionRequest::Permission {
            scope: ApprovalScope::CommandFamily(_) | ApprovalScope::SuggestedFamily(_),
            ..
        } if selected == ALLOW_SIMILAR => {
            InteractionOutcome::Permission(PermissionDecision::AllowSimilar)
        }
        InteractionRequest::Permission {
            scope: ApprovalScope::Group(_),
            ..
        } if selected == ASK_SEPARATELY => {
            InteractionOutcome::Permission(PermissionDecision::AskSeparately)
        }
        InteractionRequest::Permission { .. }
        | InteractionRequest::WebDomain { .. }
        | InteractionRequest::ExtensionTool { .. }
        | InteractionRequest::HookTrust { .. } => match selected {
            ALLOW_ONCE => InteractionOutcome::Permission(PermissionDecision::AllowOnce),
            ALLOW_SESSION => InteractionOutcome::Permission(PermissionDecision::AllowMatching),
            _ => deny(request),
        },
        InteractionRequest::SandboxEscalation { kind, .. } => match selected {
            ALLOW_SIMILAR if matches!(kind, SandboxEscalationKind::Family { .. }) => {
                InteractionOutcome::SandboxEscalation(EscalationDecision::AllowSimilar)
            }
            ALLOW_ONCE => InteractionOutcome::SandboxEscalation(EscalationDecision::AllowOnce),
            ALLOW_SESSION if kind.session() => {
                InteractionOutcome::SandboxEscalation(EscalationDecision::AllowForSession)
            }
            _ => deny(request),
        },
        InteractionRequest::Question {
            options, multiple, ..
        } => selected
            .strip_prefix(CHOICE_PREFIX)
            .and_then(|index| index.parse::<usize>().ok())
            .filter(|index| !multiple && *index < options.len())
            .map_or_else(
                || deny(request),
                |index| InteractionOutcome::Question(Some(InteractionAnswer::Choices(vec![index]))),
            ),
    }
}

pub(crate) fn deny(request: &InteractionRequest) -> InteractionOutcome {
    match request {
        InteractionRequest::SandboxEscalation { .. } => {
            InteractionOutcome::SandboxEscalation(EscalationDecision::Deny)
        }
        InteractionRequest::Question { .. } => InteractionOutcome::Question(None),
        _ => InteractionOutcome::Permission(PermissionDecision::Deny),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::SelectedPermissionOutcome;

    fn all_requests() -> Vec<InteractionRequest> {
        vec![
            InteractionRequest::Permission {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id: 1,
                command: "rm -rf build".into(),
                origin: None,
            },
            InteractionRequest::SandboxEscalation {
                request_id: 2,
                command: "curl example.com".into(),
                origin: None,
                kind: crate::interaction::SandboxEscalationKind::CommandAndSandbox,
            },
            InteractionRequest::WebDomain {
                request_id: 3,
                url: "https://example.com".into(),
                host: "example.com".into(),
                redirected_from: None,
                origin: None,
            },
            InteractionRequest::Question {
                request_id: 4,
                prompt: "Which?".into(),
                header: None,
                options: vec![
                    crate::interaction::QuestionOption::new("A", ""),
                    crate::interaction::QuestionOption::new("B", ""),
                ],
                multiple: false,
                allow_custom: true,
                origin: None,
            },
            InteractionRequest::ExtensionTool {
                request_id: 5,
                id: "mcp.x.y".into(),
                server: "x".into(),
                capabilities: Vec::new(),
                args_preview: "{}".into(),
            },
            InteractionRequest::HookTrust {
                request_id: 6,
                name: "fmt".into(),
                event: "PreToolUse".into(),
                action_kind: "shell".into(),
                action_preview: "cargo fmt".into(),
            },
        ]
    }

    #[test]
    fn permission_origin_is_separate_from_the_action_and_choices() {
        use agent_client_protocol::v1::schema::{ToolCallId, ToolCallUpdate};
        use serde_json::json;

        let card = |request: &InteractionRequest| {
            serde_json::to_value(ToolCallUpdate::new(
                ToolCallId::new("call-1"),
                describe(request),
            ))
            .unwrap()
        };
        let file = InteractionRequest::Permission {
            scope: ApprovalScope::Files,
            request_id: 7,
            command: "write: \"report.txt\" [workspace-write]\n\n[Diff preview] +1 -0\n+ok".into(),
            origin: None,
        };
        for mut request in all_requests().into_iter().chain([file]) {
            let mut expected = card(&request);
            assert!(expected.get("content").is_none());
            let choices = serde_json::to_value(options(&request)).unwrap();
            let origin = match &mut request {
                InteractionRequest::Permission { origin, .. }
                | InteractionRequest::SandboxEscalation { origin, .. }
                | InteractionRequest::WebDomain { origin, .. }
                | InteractionRequest::Question { origin, .. } => origin,
                InteractionRequest::ExtensionTool { .. } | InteractionRequest::HookTrust { .. } => {
                    continue;
                }
            };
            *origin = Some("task 'parse', subagent batch (sub-1)".into());
            expected["content"] = json!([{
                "type": "content",
                "content": {
                    "type": "text",
                    "text": "Requested by task 'parse', subagent batch (sub-1)"
                }
            }]);
            assert_eq!(card(&request), expected);
            assert_eq!(serde_json::to_value(options(&request)).unwrap(), choices);
        }
    }

    #[test]
    fn permission_origin_is_one_line_even_when_the_command_is_not() {
        let request = InteractionRequest::Permission {
            request_id: 8,
            command: "first\nsecond".into(),
            scope: ApprovalScope::Once,
            origin: Some("\x1b[31mworker\x1b[0m\n\t(batch)".into()),
        };
        let fields = serde_json::to_value(describe(&request)).unwrap();
        assert_eq!(fields["title"], "first\nsecond");
        assert_eq!(
            fields["content"][0]["content"]["text"],
            "Requested by worker (batch)"
        );
        let blank = InteractionRequest::Permission {
            request_id: 9,
            command: "print".into(),
            scope: ApprovalScope::Once,
            origin: Some("\x1b[0m \t\n".into()),
        };
        assert!(describe(&blank).content.is_none());
    }

    fn select(id: &str) -> RequestPermissionOutcome {
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            agent_client_protocol::v1::schema::PermissionOptionId::new(id),
        ))
    }

    #[test]
    fn similar_is_distinct_from_exact_and_rejected_by_other_requests() {
        for request in all_requests() {
            assert!(is_denial(&outcome(&request, Some(&select(ALLOW_SIMILAR)))));
        }
        let request = InteractionRequest::Permission {
            request_id: 1,
            command: "git log".into(),
            origin: None,
            scope: crate::interaction::ApprovalScope::CommandFamily("Git log limits"),
        };
        assert_eq!(options(&request).unwrap().len(), 4);
        assert!(matches!(
            outcome(&request, Some(&select(ALLOW_SIMILAR))),
            InteractionOutcome::Permission(PermissionDecision::AllowSimilar)
        ));
        assert!(matches!(
            outcome(&request, Some(&select(ALLOW_SESSION))),
            InteractionOutcome::Permission(PermissionDecision::AllowMatching)
        ));
    }

    #[test]
    fn sandbox_recommendation_is_scoped_to_the_advertised_access() {
        for access in [SandboxAccess::Network, SandboxAccess::Outside] {
            let request = InteractionRequest::SandboxEscalation {
                request_id: 1,
                command: "cmd".into(),
                origin: None,
                kind: SandboxEscalationKind::Family {
                    access,
                    detail: "same target",
                },
            };
            let choices = options(&request).unwrap();
            assert_eq!(choices[0].option_id.0.as_ref(), ALLOW_SIMILAR);
            assert!(choices[0].name.contains("same target"));
            assert!(matches!(
                outcome(&request, Some(&select(ALLOW_SIMILAR))),
                InteractionOutcome::SandboxEscalation(EscalationDecision::AllowSimilar)
            ));
            assert!(matches!(
                outcome(&request, Some(&select(ALLOW_ONCE))),
                InteractionOutcome::SandboxEscalation(EscalationDecision::AllowOnce)
            ));
        }
    }

    #[test]
    fn one_time_approval_rejects_an_unoffered_session_answer() {
        let request = InteractionRequest::Permission {
            request_id: 1,
            command: "change".into(),
            origin: None,
            scope: crate::interaction::ApprovalScope::Once,
        };
        assert_eq!(options(&request).unwrap().len(), 2);
        assert!(is_denial(&outcome(&request, Some(&select(ALLOW_SESSION)))));
        let request = InteractionRequest::SandboxEscalation {
            request_id: 2,
            command: "change".into(),
            origin: None,
            kind: crate::interaction::SandboxEscalationKind::DestructiveCommandAndSandbox,
        };
        assert_eq!(options(&request).unwrap().len(), 2);
        assert!(is_denial(&outcome(&request, Some(&select(ALLOW_SESSION)))));
    }

    #[test]
    fn a_group_offers_all_none_or_one_by_one_and_nothing_lasting() {
        let request = InteractionRequest::Permission {
            request_id: 1,
            command: "1. rm a\n2. rm b".into(),
            origin: None,
            scope: ApprovalScope::Group(2),
        };
        let offered = options(&request).unwrap();
        let ids: Vec<_> = offered.iter().map(|o| o.option_id.0.as_ref()).collect();
        assert_eq!(ids, [ALLOW_ONCE, ASK_SEPARATELY, REJECT]);
        assert!(matches!(
            outcome(&request, Some(&select(ASK_SEPARATELY))),
            InteractionOutcome::Permission(PermissionDecision::AskSeparately)
        ));
        assert!(is_denial(&outcome(&request, Some(&select(ALLOW_SESSION)))));
        assert!(is_denial(&outcome(&request, None)));
        // Nothing else understands this answer.
        for other in all_requests() {
            assert!(is_denial(&outcome(&other, Some(&select(ASK_SEPARATELY)))));
        }
    }

    fn is_denial(outcome: &InteractionOutcome) -> bool {
        matches!(
            outcome,
            InteractionOutcome::Permission(PermissionDecision::Deny)
                | InteractionOutcome::SandboxEscalation(EscalationDecision::Deny)
                | InteractionOutcome::Question(None)
        )
    }

    /// No answer an ACP client can send may persist a project rule, broaden a
    /// sandbox escape beyond the advertised scope, or turn into anything but a
    /// denial when it is cancelled, unknown, or forged.
    #[test]
    fn no_client_answer_escalates_beyond_the_narrowest_grant() {
        let forged = [
            "allow_for_project",
            "allow_always",
            "approve_all",
            "yolo",
            "choice_9",
            "choice_-1",
            "",
        ];
        for request in all_requests() {
            assert!(is_denial(&outcome(&request, None)));
            assert!(is_denial(&outcome(
                &request,
                Some(&RequestPermissionOutcome::Cancelled)
            )));
            assert!(is_denial(&outcome(&request, Some(&select(REJECT)))));
            for id in forged {
                assert!(
                    is_denial(&outcome(&request, Some(&select(id)))),
                    "forged option {id:?} must deny {request:?}"
                );
            }
            for option in options(&request).unwrap() {
                let granted = outcome(&request, Some(&select(&option.option_id.0)));
                assert!(
                    !matches!(
                        granted,
                        InteractionOutcome::Permission(
                            PermissionDecision::AllowForProject
                                | PermissionDecision::DenyForProject
                        )
                    ),
                    "ACP must never write persistent project rules"
                );
            }
        }
    }

    #[test]
    fn standard_options_map_to_once_session_and_reject() {
        let request = &all_requests()[0];
        assert!(matches!(
            outcome(request, Some(&select(ALLOW_ONCE))),
            InteractionOutcome::Permission(PermissionDecision::AllowOnce)
        ));
        assert!(matches!(
            outcome(request, Some(&select(ALLOW_SESSION))),
            InteractionOutcome::Permission(PermissionDecision::AllowMatching)
        ));
        let sandbox = &all_requests()[1];
        assert!(matches!(
            outcome(sandbox, Some(&select(ALLOW_SESSION))),
            InteractionOutcome::SandboxEscalation(EscalationDecision::AllowForSession)
        ));
    }

    #[test]
    fn single_select_questions_map_choices_and_multi_select_is_declined() {
        let question = &all_requests()[3];
        assert!(matches!(
            outcome(question, Some(&select("choice_1"))),
            InteractionOutcome::Question(Some(InteractionAnswer::Choices(ref c))) if c == &[1]
        ));
        let multi = InteractionRequest::Question {
            request_id: 9,
            prompt: "Pick".into(),
            header: None,
            options: vec![crate::interaction::QuestionOption::new("A", "")],
            multiple: true,
            allow_custom: false,
            origin: None,
        };
        assert!(options(&multi).is_none());
        assert!(is_denial(&outcome(&multi, Some(&select("choice_0")))));
        let typed = InteractionRequest::Question {
            request_id: 10,
            prompt: "Which branch?".into(),
            header: None,
            options: Vec::new(),
            multiple: false,
            allow_custom: false,
            origin: None,
        };
        assert!(options(&typed).is_none(), "ACP v1 has no text field");
        assert!(is_denial(&outcome(&typed, Some(&select("choice_0")))));
    }
}

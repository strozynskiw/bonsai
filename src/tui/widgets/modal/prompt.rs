use super::common::*;
use super::common::{ModalCaches, ModalLines, ModalScrollView};
use super::picker_common::pad_ascii;
use super::*;
use unicode_width::UnicodeWidthStr;

type Choice = (&'static str, &'static str);
type ApprovalScopes = &'static [Choice];

/// A one-shot approval dialog: a heading, optional dim subtitle lines, a body,
/// and a scoped once/session/(project/)deny footer. The five approval prompts
/// are data now, not five copies of the same header/body/footer plumbing — a
/// new one (the M5.x pattern keeps adding them) is a spec builder plus a
/// `ModalKind` arm.
pub(super) struct ConfirmPrompt {
    pub title: &'static str,
    pub heading: Line<'static>,
    pub subtitle: Vec<Line<'static>>,
    /// What the lasting choices cover. Shown right above them.
    pub note: Option<&'static str>,
    pub body: Vec<Line<'static>>,
    pub scopes: ApprovalScopes,
}

/// The choices that last, then the immediate answers on the bottom row, where
/// every popup keeps its dismiss key.
fn split_choices(scopes: ApprovalScopes) -> (Vec<Choice>, Vec<Choice>) {
    scopes
        .iter()
        .copied()
        .partition(|(_, label)| super::hints::short_lasting_choice(label).is_some())
}

/// One row for each choice that lasts, below what those choices cover.
pub(super) fn approval_footer(prompt: &ConfirmPrompt) -> Vec<Line<'static>> {
    let (lasting, now) = split_choices(prompt.scopes);
    let mut lines = Vec::with_capacity(lasting.len() + 2);
    if !lasting.is_empty() {
        lines.extend(prompt.note.map(modal_subtitle));
    }
    lines.extend(
        lasting
            .into_iter()
            .map(|choice| footer_hint_line(&[choice])),
    );
    lines.push(footer_hint_line(&now));
    lines
}

/// The short labels, for a terminal too small to spell the choices out.
fn compact_approval_footer(scopes: ApprovalScopes) -> Vec<Line<'static>> {
    let (lasting, now) = split_choices(scopes);
    let mut lines = Vec::with_capacity(2);
    if !lasting.is_empty() {
        let short: Vec<_> = lasting
            .into_iter()
            .map(|(key, label)| {
                (
                    key,
                    super::hints::short_lasting_choice(label).unwrap_or(label),
                )
            })
            .collect();
        lines.push(footer_hint_line(&short));
    }
    lines.push(footer_hint_line(&now));
    lines
}

/// The fixed header above a confirm prompt: the decision, then its subtitles.
/// Render and scroll metrics share this builder, and the shell owns the blank
/// row that separates the header from the body.
pub(super) fn confirm_prompt_header_lines(prompt: &ConfirmPrompt) -> Vec<Line<'static>> {
    let mut header_lines = Vec::with_capacity(prompt.subtitle.len() + 1);
    header_lines.push(prompt.heading.clone());
    header_lines.extend(prompt.subtitle.iter().cloned());
    header_lines
}

/// Rows an approval prompt needs, measured with the same header, body and footer
/// builders the renderer draws through the shell.
pub(super) fn confirm_prompt_rows(area: Rect, prompt: &ConfirmPrompt) -> u16 {
    super::rows::decision_rows(
        &confirm_prompt_header_lines(prompt),
        &prompt.body,
        &approval_footer(prompt),
        super::rows::decision_inner_width(area),
    )
}

struct DecisionView<'a> {
    header: Vec<Line<'static>>,
    body: std::borrow::Cow<'a, [Line<'static>]>,
    footer: Vec<Line<'static>>,
}

fn decision_view<'a>(area: Rect, app: &AppState, prompt: &'a ConfirmPrompt) -> DecisionView<'a> {
    let mut header_lines = confirm_prompt_header_lines(prompt);
    let inner = theme::frame("", true).inner(area);
    let width = inner.width.max(1) as usize;
    let footer = match app.modal_ui.confirmation {
        Some(crate::tui::event::PendingConfirmation::Denial {
            ref explanation, ..
        }) => {
            header_lines[0] = modal_heading("Deny and explain");
            let marker = "Instead ";
            let field = crate::tui::widgets::text::filter_field(
                explanation.parts(),
                width.saturating_sub(marker.len()),
            );
            vec![
                Line::from(vec![
                    Span::styled(marker, theme::label(theme::palette().tool)),
                    Span::styled(field, theme::body(theme::palette().text)),
                ]),
                footer_hint_line(DENIAL_HINTS),
            ]
        }
        Some(crate::tui::event::PendingConfirmation::Project { decision, .. }) => {
            let rule = if decision == crate::tui::event::PromptDecision::AllowProject {
                "save project allow rule"
            } else {
                "save project deny rule"
            };
            let effect = if decision == crate::tui::event::PromptDecision::AllowProject {
                "Allow future matches in this project?"
            } else {
                "Deny future matches in this project?"
            };
            header_lines[0] = modal_heading(effect);
            if let Some(ModalKind::Detail(DetailModal::PermissionPrompt {
                origin, scope, ..
            })) = &app.modal
            {
                // A stored command rule never includes the suggested family.
                header_lines.truncate(1);
                header_lines.extend(origin_subtitle(origin.as_deref()));
                header_lines.push(modal_subtitle(
                    if matches!(
                        scope,
                        crate::interaction::ApprovalScope::Files
                            | crate::interaction::ApprovalScope::FileRead
                    ) {
                        "Only these targets and effects."
                    } else {
                        "Only this exact command in this directory."
                    },
                ));
            }
            vec![footer_hint_line(&[("Y", rule), ("Esc", "back")])]
        }
        _ => {
            let full = approval_footer(prompt);
            // Three rows stay free for what is being approved.
            if wrapped_lines_height(&header_lines, width) + action_height(&full, width) + 3
                <= usize::from(inner.height)
            {
                full
            } else {
                header_lines.extend(prompt.note.map(modal_subtitle));
                compact_approval_footer(prompt.scopes)
            }
        }
    };
    let regions = split_scrollable_modal_lines(area, &header_lines, &footer);
    let mut body = std::borrow::Cow::Borrowed(prompt.body.as_slice());
    if wrapped_lines_height(&header_lines, width) > usize::from(regions.header.height) {
        // Keep the question pinned. Overflowing scope or origin information
        // belongs in the selectable scrollback, never under a clipped header.
        let mut evidence = header_lines.split_off(1);
        evidence.extend_from_slice(&prompt.body);
        body = std::borrow::Cow::Owned(evidence);
    }
    DecisionView {
        header: header_lines,
        body,
        footer,
    }
}

pub(super) fn render_confirm_prompt(
    f: &mut Frame,
    area: Rect,
    app: &AppState,
    prompt: &ConfirmPrompt,
    modal_scroll: u16,
) {
    let mut view = decision_view(area, app, prompt);
    // Keep decision keys pinned. A paging hint may use spare columns on
    // an existing row, never another row at the expense of the evidence.
    let body = split_scrollable_modal_lines(area, &view.header, &view.footer).body;
    let hint = footer_hint_line(&[("PgUp/PgDn", "scroll")]);
    if !matches!(
        app.modal_ui.confirmation,
        Some(crate::tui::event::PendingConfirmation::Denial { .. })
    ) && let Some(row) = view
        .footer
        .iter_mut()
        .rev()
        .find(|line| line.width() + 2 + hint.width() <= usize::from(body.width))
        && (view.body.len() > usize::from(body.height)
            || scroll_text_area(body, &view.body).width < body.width)
    {
        row.spans.push(Span::raw("  "));
        row.spans.extend(hint.spans);
    }
    render_scrollable_modal(
        f,
        area,
        prompt.title,
        ModalLines {
            header: &view.header,
            body: &view.body,
            footer: &view.footer,
        },
        ModalScrollView {
            scroll: modal_scroll,
            selection: app.modal_ui.modal_selection.map(|s| s.range()),
        },
        ModalCaches {
            body: &app.modal_ui.modal_body_lines,
            body_rect: &app.modal_ui.modal_body_rect,
        },
    );
}

pub(super) fn confirm_prompt_max_scroll(area: Rect, app: &AppState, prompt: &ConfirmPrompt) -> u16 {
    let view = decision_view(area, app, prompt);
    scrollable_modal_max_scroll(area, &view.header, &view.footer, &view.body)
}

fn origin_subtitle(origin: Option<&str>) -> Vec<Line<'static>> {
    origin
        .map(|origin| Line::from(Span::styled(format!("from {origin}"), theme::dim())))
        .into_iter()
        .collect()
}

/// The dim line every approval prompt carries, so the popup explains itself even
/// when no origin is recorded.
fn approval_subtitle(origin: Option<&str>, explanation: &str) -> Vec<Line<'static>> {
    let mut subtitle = origin_subtitle(origin);
    subtitle.push(Line::from(Span::styled(
        explanation.to_string(),
        theme::dim(),
    )));
    subtitle
}

/// Keep the request and all aliases verbatim. Collapse only redundant
/// unified-diff headers with the *same* path. Unrecognized headers, additional
/// files and truncation markers remain visible.
fn edit_preview(request: &str) -> Vec<Line<'static>> {
    let Some((targets, preview)) = request.split_once("\n\n[Diff preview]") else {
        return request
            .lines()
            .map(|line| Line::from(line.to_owned()))
            .collect();
    };
    let mut lines = targets
        .lines()
        .map(|s| modal_heading(s.to_owned()))
        .collect::<Vec<_>>();
    let mut diff = preview.lines().peekable();
    if let Some(stats) = diff.next() {
        let n = preview
            .lines()
            .filter(|l| l.starts_with("diff --bonsai "))
            .count();
        let mut summary = format!(
            "Diff preview{} · {n} file{}",
            stats,
            if n == 1 { "" } else { "s" }
        );
        if preview.contains("truncated") {
            summary.push_str(" · truncated");
        }
        lines.push(modal_subtitle(summary));
    }
    while let Some(line) = diff.next() {
        let header = line.strip_prefix("diff --bonsai ").and_then(|rest| {
            let (change, path) = rest.split_once(' ')?;
            match change {
                "modified" => Some((path, path, path.to_owned())),
                "created" => Some(("/dev/null", path, format!("{path} · new file"))),
                "deleted" => Some((path, "/dev/null", format!("{path} · deleted"))),
                _ => None,
            }
        });
        if let Some((old, new, heading)) = header {
            let mut probe = diff.clone();
            if probe.next().and_then(|l| l.strip_prefix("--- ")) == Some(old)
                && probe.next().and_then(|l| l.strip_prefix("+++ ")) == Some(new)
            {
                diff = probe;
                lines.push(modal_heading(heading));
                continue;
            }
        }
        let style = match line.as_bytes().first() {
            Some(b'+') => theme::body(theme::palette().success),
            Some(b'-') => theme::body(theme::palette().error),
            Some(b'@') => theme::dim(),
            _ => theme::body(theme::palette().text),
        };
        lines.push(Span::styled(line.to_string(), style).into());
    }
    lines
}

/// The command, then a gap and the reason bonsai asks. Every line of the
/// request stays as it is, so a command that imitates a reason hides nothing.
fn command_preview(command: &str) -> Vec<Line<'static>> {
    let mut lines: Vec<_> = command.lines().collect();
    let reasons = lines
        .iter()
        .skip(1)
        .rev()
        .take_while(|line| {
            line.starts_with("Always ask · ") || line.starts_with("Needs approval · ")
        })
        .count();
    let reasons = lines.split_off(lines.len() - reasons);
    let styled = |line: &str, color| Line::from(Span::styled(line.to_owned(), theme::body(color)));
    let mut body: Vec<_> = lines
        .into_iter()
        .map(|line| styled(line, theme::palette().text))
        .collect();
    if !reasons.is_empty() {
        body.push(Line::default());
        body.extend(
            reasons
                .into_iter()
                .map(|line| styled(line, theme::palette().todo)),
        );
    }
    body
}

pub(super) fn permission_prompt(
    command: &str,
    origin: Option<&str>,
    scope: crate::interaction::ApprovalScope,
) -> ConfirmPrompt {
    use crate::interaction::ApprovalScope;
    // What the lasting choices cover belongs beside them, not up here.
    let note = match scope {
        ApprovalScope::Files => Some("S, P and N cover only these files and this kind of change."),
        ApprovalScope::FileRead => Some("S, P and N cover only this file."),
        ApprovalScope::SuggestedFamily(_)
        | ApprovalScope::CommandFamily(_)
        | ApprovalScope::ExactCommand => {
            Some("S, P and N cover only this exact command in this directory.")
        }
        ApprovalScope::SuggestedHttpsRead
        | ApprovalScope::HttpsRead
        | ApprovalScope::Once
        | ApprovalScope::Group(_) => None,
    };
    let (heading, explanation) = match scope {
        ApprovalScope::Files => ("Allow this file change?", None),
        ApprovalScope::FileRead => ("Show this credential file to the model?", None),
        ApprovalScope::SuggestedHttpsRead => (
            "Allow an anonymous HTTPS read?",
            Some("Enter covers this resource for this session. A runs once."),
        ),
        ApprovalScope::HttpsRead => (
            "Allow an anonymous HTTPS read?",
            Some("Bonsai HTTP client · no shell or redirects · S covers this resource only."),
        ),
        ApprovalScope::Once => (
            "Allow this action once?",
            Some("This action requires confirmation on every run."),
        ),
        ApprovalScope::Group(_) => (
            "Allow all of these commands once?",
            Some("Only the commands listed here, in this order."),
        ),
        ApprovalScope::SuggestedFamily(_) => (
            "Allow this command and similar variants?",
            Some("Enter covers variants here for this session. A runs once."),
        ),
        ApprovalScope::CommandFamily(_) => (
            "Allow this command to run?",
            Some("F covers similar commands here for this session."),
        ),
        ApprovalScope::ExactCommand => ("Allow this command to run?", None),
    };
    // The policy reason already says "Always ask" below the command.
    let mut subtitle = if scope == ApprovalScope::Once
        && command
            .rsplit_once("\nAlways ask · ")
            .is_some_and(|(_, reason)| !reason.is_empty() && !reason.contains('\n'))
    {
        origin_subtitle(origin)
    } else {
        explanation.map_or_else(
            || origin_subtitle(origin),
            |explanation| approval_subtitle(origin, explanation),
        )
    };
    if let Some(detail) = scope.family() {
        let shortcut = if scope.recommends_reuse() {
            "Enter"
        } else {
            "F"
        };
        subtitle.push(Line::from(Span::styled(
            format!("{shortcut} · {detail}"),
            theme::body(theme::palette().todo),
        )));
    }
    ConfirmPrompt {
        title: "Permission",
        heading: Line::from(Span::styled(heading, theme::label(theme::palette().tool))),
        subtitle,
        note,
        body: if scope == ApprovalScope::Files {
            edit_preview(command)
        } else {
            command_preview(command)
        },
        scopes: super::hints::permission_hints(scope),
    }
}

pub(super) fn sandbox_escalation_prompt(
    command: &str,
    origin: Option<&str>,
    kind: crate::interaction::SandboxEscalationKind,
) -> ConfirmPrompt {
    use crate::interaction::{SandboxAccess, SandboxEscalationKind};
    let network = matches!(
        kind,
        SandboxEscalationKind::Family {
            access: SandboxAccess::Network,
            ..
        }
    );
    let mut subtitle = approval_subtitle(
        origin,
        if network {
            "Enter allows network for these variants this session. Writes stay confined."
        } else if matches!(kind, SandboxEscalationKind::Family { .. }) {
            "Enter bypasses file and network limits for these variants here this session."
        } else if kind.session() {
            "Bypasses file and network limits. Session covers this exact command and directory."
        } else {
            "Destructive command · bypasses file and network limits for one run only."
        },
    );
    if let SandboxEscalationKind::Family { detail, .. } = kind {
        subtitle.push(Line::from(Span::styled(
            detail,
            theme::body(theme::palette().todo),
        )));
        if network {
            subtitle.push(Line::from(Span::styled(
                "A/S lift both limits for this command only, once or for this session.",
                theme::dim(),
            )));
        }
    }
    if kind.combined() {
        subtitle.push(Line::from(Span::styled(
            "This single decision approves both the command and its sandbox escape.",
            theme::body(theme::palette().todo),
        )));
    }
    ConfirmPrompt {
        title: if network {
            "Sandbox network"
        } else {
            "Sandbox escape"
        },
        heading: Line::from(Span::styled(
            if network {
                "⚠ Allow network access inside the sandbox?"
            } else if kind.combined() {
                "⚠ Allow this command to run OUTSIDE the sandbox?"
            } else {
                "⚠ Run this command OUTSIDE the sandbox?"
            },
            theme::label(theme::palette().error),
        )),
        subtitle,
        note: None,
        body: vec![Line::from(Span::styled(
            command.to_string(),
            theme::body(theme::palette().text),
        ))],
        scopes: super::hints::sandbox_hints(kind),
    }
}

pub(super) fn web_domain_prompt(
    host: &str,
    url: &str,
    redirected_from: Option<&str>,
    origin: Option<&str>,
) -> ConfirmPrompt {
    let mut subtitle = origin_subtitle(origin);
    if let Some(from) = redirected_from {
        // A cross-domain redirect: make it explicit the user is approving a NEW
        // domain reached via redirect, not the one they originally allowed.
        subtitle.push(Line::from(Span::styled(
            format!("⚠ Redirected from {from} — new host {host}."),
            theme::body(theme::palette().error),
        )));
    }
    ConfirmPrompt {
        title: "Web access",
        heading: Line::from(Span::styled(
            "Allow web access to this domain?",
            theme::label(theme::palette().tool),
        )),
        subtitle,
        note: Some("S, P and N cover this host."),
        body: vec![
            Line::from(Span::styled(
                host.to_string(),
                theme::label(theme::palette().text),
            )),
            Line::from(Span::styled(url.to_string(), theme::dim())),
        ],
        scopes: approval_hints(true),
    }
}

pub(super) fn extension_tool_prompt(
    id: &str,
    server: &str,
    capabilities: &[String],
    args_preview: &str,
) -> ConfirmPrompt {
    let caps_line = if capabilities.is_empty() {
        "capabilities: undeclared".to_string()
    } else {
        format!("capabilities: {}", capabilities.join(", "))
    };
    let mut body = vec![
        Line::from(Span::styled(
            id.to_string(),
            theme::label(theme::palette().text),
        )),
        Line::from(Span::styled(caps_line, theme::dim())),
    ];
    if !args_preview.is_empty() {
        body.push(Line::from(Span::styled(
            args_preview.to_string(),
            theme::dim(),
        )));
    }
    ConfirmPrompt {
        title: "Extension tool",
        heading: Line::from(Span::styled(
            "Allow this extension tool call?",
            theme::label(theme::palette().tool),
        )),
        subtitle: vec![Line::from(Span::styled(
            format!("from {server} · results come back as untrusted data"),
            theme::dim(),
        ))],
        note: None,
        body,
        scopes: approval_hints(true),
    }
}

pub(super) fn hook_trust_prompt(
    name: &str,
    event: &str,
    action_kind: &str,
    action_preview: &str,
) -> ConfirmPrompt {
    ConfirmPrompt {
        title: "Hook trust",
        heading: Line::from(Span::styled(
            "Trust this project-config hook?",
            theme::label(theme::palette().tool),
        )),
        subtitle: vec![Line::from(Span::styled(
            format!("fires on {event} · {action_kind} · runs with your user permissions"),
            theme::dim(),
        ))],
        note: None,
        body: vec![
            Line::from(Span::styled(
                name.to_string(),
                theme::label(theme::palette().text),
            )),
            Line::from("Once and session trust this loaded definition. It may run repeatedly."),
            Line::from(Span::styled(action_preview.to_string(), theme::dim())),
        ],
        scopes: HOOK_TRUST,
    }
}

/// The question being asked and the state of its option list.
pub(super) struct QuestionPromptView<'a> {
    pub(super) prompt: &'a str,
    pub(super) header: Option<&'a str>,
    pub(super) origin: Option<&'a str>,
    pub(super) options: &'a [crate::interaction::QuestionOption],
    pub(super) multiple: bool,
    pub(super) cursor: usize,
    pub(super) selected: &'a [bool],
    /// Text was typed at the question, so Enter does not answer it.
    pub(super) typed: bool,
    pub(super) mode: &'a crate::tui::event::QuestionMode,
    /// The typed answer around its caret.
    pub(super) answer: (&'a str, &'a str),
}

pub(super) fn render_question_prompt(
    f: &mut Frame,
    area: Rect,
    question: QuestionPromptView<'_>,
    modal_scroll: u16,
) {
    let QuestionPromptView {
        prompt,
        header,
        origin,
        options,
        multiple,
        cursor,
        selected,
        typed,
        answer,
        mode,
    } = question;
    use crate::tui::event::QuestionMode;
    let mut header_lines =
        question_prompt_header_lines(prompt, origin, multiple && !mode.editing());

    let width = theme::frame(String::new(), true).inner(area).width;
    if mode.editing() {
        let label = if let QuestionMode::Note(indices) = mode {
            let names = indices
                .iter()
                .filter_map(|i| options.get(*i))
                .map(|opt| opt.label.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("Note for {names}")
        } else {
            "Other answer".to_owned()
        };
        header_lines.push(modal_subtitle(super::picker_common::truncate_ascii(
            &label,
            usize::from(width),
        )));
    }
    let body_lines = if options.is_empty() || mode.editing() {
        let room = usize::from(width).saturating_sub(ANSWER_MARKER.len());
        vec![Line::from(vec![
            Span::styled(ANSWER_MARKER, theme::label(theme::palette().tool)),
            Span::styled(
                crate::tui::widgets::text::filter_field(answer, room),
                theme::body(theme::palette().text),
            ),
        ])]
    } else {
        question_prompt_body(options, multiple, cursor, selected, width).lines
    };

    let footer_lines = if let Some(hints) = custom_question_hints(mode, multiple, typed) {
        vec![footer_hint_line(hints)]
    } else {
        question_prompt_footer_lines(options, multiple, typed)
    };

    render_scrollable_modal(
        f,
        area,
        header.unwrap_or("Question"),
        ModalLines {
            header: &header_lines,
            body: &body_lines,
            footer: &footer_lines,
        },
        ModalScrollView {
            scroll: modal_scroll,
            selection: None,
        },
        ModalCaches {
            body: &std::cell::RefCell::new(Vec::new()),
            body_rect: &std::cell::Cell::new(None),
        },
    );
}

/// Stands before a typed answer. The field takes exactly one row.
const ANSWER_MARKER: &str = "> ";

pub(super) fn question_prompt_footer_lines(
    options: &[crate::interaction::QuestionOption],
    multiple: bool,
    typed: bool,
) -> Vec<Line<'static>> {
    vec![footer_hint_line(question_hints(
        QuestionInput::of(options, multiple),
        typed,
    ))]
}

/// Builds the fixed header above a question's scrollable options: the one dim
/// line explaining what the popup is for, then the question itself as the accent
/// heading. Rendering and scroll metrics share this builder, and the shell owns
/// the blank row below it.
pub(super) fn question_prompt_header_lines(
    prompt: &str,
    origin: Option<&str>,
    multiple: bool,
) -> Vec<Line<'static>> {
    let mut header_lines = if origin.is_some() {
        origin_subtitle(origin)
    } else {
        vec![modal_subtitle("Waiting for your answer.")]
    };
    header_lines.extend(prompt.lines().map(modal_heading));
    if multiple {
        header_lines.push(modal_subtitle("Pick any that apply with Space."));
    }
    header_lines
}

/// Wrapped rows the option body occupies at `inner_width` — measured through
/// [`question_prompt_body`], the same builder the renderer draws.
pub(super) fn question_prompt_body_height(
    options: &[crate::interaction::QuestionOption],
    multiple: bool,
    inner_width: u16,
) -> u16 {
    let wrap = inner_width.max(1) as usize;
    question_prompt_body(options, multiple, 0, &[], inner_width)
        .lines
        .iter()
        .fold(0u16, |rows, line| {
            rows.saturating_add(wrapped_line_count(line, wrap))
        })
}

/// Total rows the question prompt draws at `inner_width`: the wrapped header,
/// the option body and the hint footer, plus the shell chrome. Sizing and
/// drawing agree because both walk these builders.
pub(super) fn question_prompt_rows(
    prompt: &str,
    origin: Option<&str>,
    options: &[crate::interaction::QuestionOption],
    multiple: bool,
    inner_width: u16,
) -> u16 {
    let wrap = inner_width.max(1) as usize;
    let header = wrapped_lines_height(
        &question_prompt_header_lines(prompt, origin, multiple),
        wrap,
    ) as u16;
    let body = question_prompt_body_height(options, multiple, inner_width);
    let footer = wrapped_lines_height(
        &question_prompt_footer_lines(options, multiple, false),
        wrap,
    ) as u16;
    shell_modal_rows(header, body, footer)
}

/// The scrollable option body of the question prompt, plus the logical line
/// index where each option's block begins (with a trailing end sentinel).
/// Render draws `lines`; `question_prompt_metrics` walks the
/// same list to clamp the scroll and place the auto-follow anchor, so the two
/// can never disagree about option geometry.
pub(super) struct QuestionPromptBody {
    pub lines: Vec<Line<'static>>,
    pub option_offsets: Vec<usize>,
}

pub(super) fn question_prompt_body(
    options: &[crate::interaction::QuestionOption],
    multiple: bool,
    cursor: usize,
    selected: &[bool],
    width: u16,
) -> QuestionPromptBody {
    // One label column for every option, so the descriptions line up down the
    // list; `pad_ascii` pads by display width, so CJK labels align too.
    let label_width = options
        .iter()
        .map(|option| UnicodeWidthStr::width(option.label.as_str()))
        .max()
        .unwrap_or(0);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut option_offsets: Vec<usize> = Vec::with_capacity(options.len() + 1);
    if options.is_empty() {
        lines.push(Line::from(ANSWER_MARKER));
    }
    for (idx, opt) in options.iter().enumerate() {
        if idx > 0 && width >= 65 {
            // One blank row between blocks: this is a decision to read, not a
            // wall of labels.
            lines.push(Line::from(""));
        }
        option_offsets.push(lines.len());
        let label = pad_ascii(&opt.label, label_width);
        let description = ((width >= 65 || idx == cursor) && !opt.description.trim().is_empty())
            .then_some(opt.description.as_str());
        lines.extend(row_block(
            &RowBlock {
                selected: idx == cursor,
                checkbox: multiple.then(|| selected.get(idx).copied().unwrap_or(false)),
                label: &label,
                description,
            },
            width,
        ));
    }
    // The trailing sentinel makes `option_offsets[i+1]` the end of option i.
    option_offsets.push(lines.len());
    QuestionPromptBody {
        lines,
        option_offsets,
    }
}

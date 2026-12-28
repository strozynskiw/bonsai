use super::markdown::*;
use super::*;
use crate::tui::keymap::bindings::{KeyAction, KeyBindings};

pub(crate) fn tool_result_body(text: &str) -> String {
    if let Some(body) = tool_result_preview(text) {
        body
    } else if text.trim().is_empty() {
        "(empty result)".to_string()
    } else {
        text.to_string()
    }
}

pub(super) fn tool_result_preview(text: &str) -> Option<String> {
    let mut parts = text.lines();
    let first = parts.next()?;
    if let Some(count) = first.strip_prefix("[Output truncated: ") {
        return Some(format!(
            "{}\n[truncated] {}",
            parts.collect::<Vec<_>>().join("\n"),
            count.trim_end_matches(']').trim()
        ));
    }
    None
}

/// Truncate `text` to `width` display cells and pad with spaces so the result
/// occupies exactly `width` cells. Wide (CJK/emoji) graphemes count as 2 cells
/// and are never split, so columns stay aligned.
pub(super) fn fill(text: &str, width: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    let mut value = String::new();
    let mut used = 0usize;
    for grapheme in text.graphemes(true) {
        let w = UnicodeWidthStr::width(grapheme);
        if used + w > width {
            break;
        }
        value.push_str(grapheme);
        used += w;
    }
    if used < width {
        value.push_str(&" ".repeat(width - used));
    }
    value
}

/// Empty chats show setup until a provider is connected, then common tasks.
/// The plan view has its own authoring commands.
pub(super) fn empty_state(app: &AppState, width: usize) -> Vec<Line<'static>> {
    // At 40 columns the composer can leave just five lines for the chat.
    // Spend the first screen on actions, keeping the command column aligned.
    let narrow = width < 43;
    let mut lines = match app.view {
        View::Agent if !app.choices.has_authorized_provider => no_provider_welcome(narrow),
        View::Agent => agent_welcome(&app.resources.keys, narrow),
        View::Plan => plan_welcome(),
    };
    if !narrow {
        lines.insert(0, Line::default());
    }
    lines
}

fn no_provider_welcome(narrow: bool) -> Vec<Line<'static>> {
    let mut lines = welcome_heading("Welcome to bonsai", "No provider is authorized yet.");
    welcome_section(
        &mut lines,
        if narrow { "" } else { "Use a provider account" },
        &[(
            "/authorize",
            if narrow {
                "sign in"
            } else {
                "sign in or add an API key"
            },
        )],
    );
    welcome_section(
        &mut lines,
        "Run a local model",
        &[
            (
                "/providers add",
                if narrow {
                    "find local servers"
                } else {
                    "find Ollama, LM Studio and other servers"
                },
            ),
            ("/wizard <id>", "use a custom URL"),
        ],
    );
    welcome_section(
        &mut lines,
        "Then",
        &[("/model", "choose a model"), ("/help", "see all commands")],
    );
    lines
}

fn agent_welcome(keys: &KeyBindings, narrow: bool) -> Vec<Line<'static>> {
    let mut lines = welcome_heading("Welcome to bonsai", "Describe a task to get started.");
    welcome_section(
        &mut lines,
        if narrow { "" } else { "Your work" },
        &[
            ("/sessions", "resume a chat"),
            (
                "/work",
                &format!("{} · view tasks", keys.label(KeyAction::Work)),
            ),
            ("/changes", "inspect diffs"),
            ("/review", "review changes"),
            (
                "/find",
                &format!("{} · search chat", keys.label(KeyAction::Find)),
            ),
            ("/new", "start a new chat"),
        ],
    );
    welcome_section(
        &mut lines,
        "Controls",
        &[
            ("/mode", "change approvals"),
            ("/sandbox", "command isolation"),
        ],
    );
    welcome_section(
        &mut lines,
        "Models",
        &[
            ("/model", "switch models"),
            ("/authorize", "connect a provider"),
        ],
    );
    welcome_section(
        &mut lines,
        "Local models",
        &[
            ("/providers add", "find local servers"),
            ("/wizard <id>", "use a custom URL"),
        ],
    );
    lines
}

fn plan_welcome() -> Vec<Line<'static>> {
    let mut lines = welcome_heading("Plan mode", "Draft the plan, then build.");
    welcome_section(
        &mut lines,
        "Plan commands",
        &[
            ("/start", "build"),
            ("/save", "save"),
            ("/export", "export file"),
            ("Shift+Tab", "coding agent"),
        ],
    );
    lines
}

/// The title and a muted line of guidance.
fn welcome_heading(title: &str, blurb: &str) -> Vec<Line<'static>> {
    vec![
        Line::from(vec![
            Span::raw("  "),
            Span::styled(title.to_string(), md_bold(theme::palette().border_active)),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(blurb.to_string(), md(theme::palette().muted)),
        ]),
    ]
}

/// Push a blank spacer, an accent section heading, and one aligned
/// `command  description` row per entry.
fn welcome_section(lines: &mut Vec<Line<'static>>, title: &str, rows: &[(&str, &str)]) {
    lines.push(Line::from(""));
    if !title.is_empty() {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(title.to_string(), md_bold(theme::palette().border_active)),
        ]));
    }
    for (cmd, what) in rows {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{cmd:<16}"), md_bold(theme::palette().user)),
            Span::styled((*what).to_string(), md(theme::palette().dim)),
        ]));
    }
}

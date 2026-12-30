use super::*;
use crate::onboarding::FirstRunStep;
use crate::tui::widgets::bonsai::BonsaiTree;

/// Fixed seed for the wizard tree. The bonsai's silhouette is hardcoded in
/// `TreeBuilder::build`; the seed only jitters leaf tones and pad edges, so
/// any seed reads well — a constant keeps renders (and tests) deterministic.
const ONBOARDING_TREE_SEED: u32 = 0x00B0_45A1;

/// Minimum columns the side-by-side layout needs: a tree wide enough to read
/// plus a content column that fits the choice rows without heavy wrapping.
const TREE_MIN_WIDTH: u16 = crate::tui::widgets::bonsai::MIN_AREA.0;
const CONTENT_MIN_WIDTH: u16 = 48;

pub(super) fn render_onboarding(
    f: &mut Frame,
    area: Rect,
    app: &AppState,
    step: FirstRunStep,
    cursor: usize,
) {
    let compact = area.height <= 18 || area.width < 70;
    let title = if compact {
        format!(
            "Welcome to Bonsai · {}/{}",
            step.number(),
            FirstRunStep::TOTAL
        )
    } else {
        "Welcome to Bonsai".to_owned()
    };
    let inner = render_wizard_frame(f, area, &title);
    if step == FirstRunStep::Safety && !safety_choices_fit(area) {
        f.render_widget(
            Paragraph::new("Resize to choose workspace trust").wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let mut lines = match step {
        FirstRunStep::Provider => provider_lines(app, cursor),
        FirstRunStep::Safety => safety_lines(app, cursor),
    };
    if !compact {
        lines.insert(0, setup_progress_line(step));
        lines.insert(1, Line::default());
    }
    lines.push(Line::default());
    lines.push(super::common::footer_hint_line(onboarding_hints(step)));

    // Decide how much text fits before measuring the two columns. The
    // illustration must never force a shorter explanation on its own.
    if !step_fits(&lines, inner.width, inner.height) {
        lines = brief_lines(app, step, cursor, inner);
    }
    let tree_width = inner.width.saturating_sub(64).clamp(TREE_MIN_WIDTH, 40);
    let show_tree = !app.modes.screen_reader_mode
        && inner.width >= TREE_MIN_WIDTH + CONTENT_MIN_WIDTH
        && inner.height > crate::tui::widgets::bonsai::MIN_AREA.1
        && step_fits(&lines, (inner.width - tree_width).min(84), inner.height);
    if show_tree {
        // The real procedural bonsai (the site hero) grows with setup: each
        // completed step advances its reveal, and finishing the wizard is the
        // fully grown tree. Tree on the left, step content on the right.
        // Content wins the width contest: choice rows read poorly when
        // wrapped, while the tree scales down gracefully. Only columns beyond
        // a comfortable reading width (64) go to the tree, and past ~40 cols
        // the tree hits MAX_SCALE and would only gain empty margin anyway.
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(tree_width), Constraint::Min(0)])
            .split(inner);
        let tree_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(0), Constraint::Length(1)])
            .split(columns[0]);
        let progress = step.number() as f64 / FirstRunStep::TOTAL as f64;
        BonsaiTree::generate(
            tree_rows[0].width,
            tree_rows[0].height,
            ONBOARDING_TREE_SEED,
        )
        .render(tree_rows[0], f.buffer_mut(), progress);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(step_caption(step), theme::dim())))
                .alignment(ratatui::layout::Alignment::Center),
            tree_rows[1],
        );
        // In a short frame keep the key hints level with the caption.
        render_step(f, centered_reading_area(columns[1]), lines, !compact);
    } else {
        render_step(f, inner, lines, false);
    }
}

const PROVIDER_TITLE: &str = "Connect a provider";
const SAFETY_TITLE: &str = "Choose what this project may do";

const PROVIDER_CHOICES: [(&str, &str); 3] = [
    ("Connect", "choose where to sign in"),
    ("Local model server", "e.g. Ollama or LM Studio"),
    ("Later", "ask on first use"),
];

const SAFETY_CHOICES: [(&str, &str); 3] = [
    ("Trust this workspace", "enable now"),
    ("Keep restricted", "use your own settings"),
    ("Sandbox and autonomy", "review settings"),
];

/// At least one row must fit the marker and the longest choice inside the frame.
pub(crate) fn safety_choices_fit(area: Rect) -> bool {
    let inner = theme::frame("", true).inner(area);
    inner.height > 0
        && SAFETY_CHOICES
            .iter()
            .all(|(label, _)| label.len() + 2 <= usize::from(inner.width))
}

/// Measure the actual model name, posture and wrapped hints before reserving
/// a column for the tree or replacing the full explanation.
fn step_fits(lines: &[Line<'static>], width: u16, height: u16) -> bool {
    let Some((hints, body)) = lines.split_last() else {
        return true;
    };
    let width = usize::from(width.max(1));
    let rows = body
        .iter()
        .map(|line| hang_wrap(line.clone(), width).len())
        .sum::<usize>();
    rows + action_rows(hints, width).len() <= usize::from(height)
}

/// Keep all three alternatives stationary. When there is no useful second
/// column, explain trust above the list instead of splitting individual words.
fn brief_lines(
    app: &AppState,
    step: FirstRunStep,
    cursor: usize,
    inner: Rect,
) -> Vec<Line<'static>> {
    let columns = inner.width >= 45;
    let (title, explanation, choices, details) = match step {
        FirstRunStep::Provider => (
            PROVIDER_TITLE,
            "Choose where to send your prompts.",
            PROVIDER_CHOICES,
            ["sign in", "Ollama or LM Studio", "ask on first use"],
        ),
        FirstRunStep::Safety => (
            SAFETY_TITLE,
            if columns {
                "Trust takes effect now."
            } else {
                "Trust enables project tools and instructions now."
            },
            SAFETY_CHOICES,
            [
                "use its tools and instructions",
                "use your settings",
                "review settings",
            ],
        ),
    };
    let mut lines = intro(title, explanation);
    for (index, (label, _)) in choices.into_iter().enumerate() {
        lines.push(choice_line(
            index == cursor,
            label,
            if columns { details[index] } else { "" },
        ));
    }
    if columns || step == FirstRunStep::Provider {
        lines.push(Line::default());
    }
    let end_of_choices = lines.len();
    let setting = |label: &str, value: &str| {
        if columns {
            key_value_line(label, value)
        } else {
            Line::from(Span::styled(format!("{label} · {value}"), theme::dim()))
        }
    };
    match step {
        FirstRunStep::Provider => {
            lines.push(setting("Credentials", app.credential_persistence.label()))
        }
        FirstRunStep::Safety => {
            let summary = sandbox_posture(app);
            if !columns && app.sandbox.is_some() {
                // Compact setup preserves the command and web-tool limits.
                lines.extend(
                    summary
                        .split(" · ")
                        .take(2)
                        .map(super::common::modal_subtitle),
                );
            } else {
                lines.push(setting("Sandbox", summary));
            }
            lines.push(setting("Autonomy", app.modes.approval_level.label()));
        }
    }
    if columns || step == FirstRunStep::Provider {
        lines.push(Line::default());
    }
    let hints = super::common::footer_hint_line(onboarding_hints(step));
    lines.push(hints.clone());
    if !step_fits(&lines, inner.width, inner.height) {
        lines.truncate(end_of_choices);
        lines.push(hints);
    }
    lines
}

/// Both layouts reserve the key hints and measure the actual wrapped rows.
/// Even if a description fills the body, keep the selected label visible.
fn render_step(f: &mut Frame, inner: Rect, mut lines: Vec<Line<'static>>, center: bool) {
    let Some(hints) = lines.pop() else {
        return;
    };
    let width = usize::from(inner.width.max(1));
    let hint_rows = action_rows(&hints, width);
    let mut rows = Vec::new();
    let mut selected_rows = None;
    for line in lines {
        let start = rows.len();
        let selected = line.spans.first().is_some_and(|span| span.content == "> ");
        rows.extend(hang_wrap(line, width));
        if selected {
            selected_rows = Some(start..rows.len());
        }
    }
    let inner = if center {
        let height = u16::try_from(rows.len() + hint_rows.len()).unwrap_or(u16::MAX);
        vertically_centered(inner, height)
    } else {
        inner
    };
    let hint_height = u16::try_from(hint_rows.len())
        .map_or(u16::MAX, |rows| rows.min(inner.height.saturating_sub(1)));
    let body = Rect {
        height: inner.height.saturating_sub(hint_height),
        ..inner
    };
    let footer = Rect {
        y: body.bottom(),
        height: hint_height,
        ..inner
    };
    let scroll = selected_rows.map_or(0, |selected| {
        let top = selected
            .end
            .saturating_sub(usize::from(body.height))
            .min(selected.start);
        u16::try_from(top).unwrap_or(u16::MAX)
    });
    f.render_widget(
        Paragraph::new(rows)
            .style(theme::panel())
            .scroll((scroll, 0)),
        body,
    );
    f.render_widget(Paragraph::new(hint_rows).style(theme::panel()), footer);
}

/// Wraps a choice or key/value row so continuation rows hang under its last
/// column (the description) instead of falling back to the left edge.
fn hang_wrap(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    const MIN_DETAIL_WIDTH: usize = 8;
    if line.width() <= width {
        return vec![line];
    }
    let Some((detail, prefix)) = line.spans.split_last() else {
        return vec![line];
    };
    let indent: usize = prefix.iter().map(Span::width).sum();
    if prefix.is_empty() || indent + MIN_DETAIL_WIDTH > width {
        return super::common::wrap_line(&line, width);
    }
    let chunks = super::common::wrap_line(&Line::from(detail.clone()), width - indent);
    chunks
        .into_iter()
        .enumerate()
        .map(|(index, chunk)| {
            let mut spans = if index == 0 {
                prefix.to_vec()
            } else {
                vec![Span::raw(" ".repeat(indent))]
            };
            spans.extend(chunk.spans);
            Line::from(spans).style(line.style)
        })
        .collect()
}

/// One quiet line of bonsai wisdom per step, matched to what the step does:
/// light (provider) and roots (trust).
fn step_caption(step: FirstRunStep) -> &'static str {
    match step {
        FirstRunStep::Provider => "choose your light",
        FirstRunStep::Safety => "let roots take hold",
    }
}

fn centered_reading_area(area: Rect) -> Rect {
    let width = area.width.min(84);
    Rect::new(
        area.x.saturating_add(area.width.saturating_sub(width) / 2),
        area.y,
        width,
        area.height,
    )
}

/// Center a known-height block vertically so short steps don't hug the top
/// edge while the tree fills the full column beside them.
fn vertically_centered(area: Rect, content_height: u16) -> Rect {
    let offset = area.height.saturating_sub(content_height) / 2;
    Rect::new(
        area.x,
        area.y.saturating_add(offset),
        area.width,
        area.height.min(content_height),
    )
}

fn setup_progress_line(step: FirstRunStep) -> Line<'static> {
    let palette = theme::palette();
    let total = FirstRunStep::TOTAL;
    let mut spans = Vec::with_capacity(total * 2 + 1);
    for index in 1..=total {
        let complete = index <= step.number();
        spans.push(Span::styled(
            if complete { "●" } else { "○" },
            theme::body(if complete {
                palette.success
            } else {
                palette.dim
            }),
        ));
        if index < total {
            spans.push(Span::styled("  ", theme::dim()));
        }
    }
    spans.push(Span::styled(
        format!("    step {} of {total}", step.number()),
        theme::muted(),
    ));
    Line::from(spans).centered()
}

fn provider_lines(app: &AppState, cursor: usize) -> Vec<Line<'static>> {
    let mut lines = intro(
        PROVIDER_TITLE,
        "A provider is where your prompts run: Anthropic, OpenAI, a gateway, or your own machine.",
    );
    for (index, (label, detail)) in PROVIDER_CHOICES.into_iter().enumerate() {
        lines.push(choice_line(index == cursor, label, detail));
    }
    lines.push(Line::from(""));
    lines.push(key_value_line(
        "Credentials",
        &format!(
            "{}; Ctrl+P at sign-in changes it",
            app.credential_persistence.label()
        ),
    ));
    lines
}

fn safety_lines(app: &AppState, cursor: usize) -> Vec<Line<'static>> {
    let mut lines = intro(
        SAFETY_TITLE,
        "Trust lets a project load its own tools and instructions.",
    );
    for (index, (label, detail)) in SAFETY_CHOICES.into_iter().enumerate() {
        lines.push(choice_line(index == cursor, label, detail));
    }
    lines.push(Line::from(""));
    lines.push(key_value_line("Sandbox", sandbox_posture(app)));
    let autonomy = app.modes.approval_level;
    lines.push(key_value_line(
        "Autonomy",
        &format!("{}: {}", autonomy.label(), autonomy.summary()),
    ));
    lines.push(key_value_line(
        "Model",
        &format!(
            "{} / {}",
            app.provider,
            crate::tui::pickers::short_model_label(&app.model)
        ),
    ));
    lines.push(Line::from(""));
    lines.push(if app.input().is_empty() {
        Line::from(Span::styled(
            "  Later, use /sandbox, /autonomy or /model.",
            theme::muted(),
        ))
    } else if app.onboarding.launch_in.is_some() && app.is_launch_prompt() {
        Line::from("  Your message will send after you choose. Esc keeps it as a draft.")
    } else {
        Line::from("  Your message is kept. Choose above, then send it.")
    });
    lines
}

/// The sandbox in force, in words that also say what it does not cover.
fn sandbox_posture(app: &AppState) -> &'static str {
    app.sandbox
        .as_ref()
        .map_or("detecting", crate::sandbox::CommandSandbox::network_summary)
}

fn intro(title: &'static str, detail: &'static str) -> Vec<Line<'static>> {
    vec![
        Line::from(Span::styled(title, theme::body(theme::palette().text))),
        Line::from(Span::styled(detail, theme::dim())),
        Line::from(""),
    ]
}

fn choice_line(selected: bool, label: &str, detail: &str) -> Line<'static> {
    let palette = theme::palette();
    Line::from(vec![
        Span::styled(
            if selected { "> " } else { "  " },
            theme::body(if selected {
                palette.success
            } else {
                palette.muted
            }),
        ),
        Span::styled(
            if detail.is_empty() {
                label.to_owned()
            } else {
                format!("{label:<24}")
            },
            if selected {
                theme::label(palette.text)
            } else {
                theme::body(palette.text)
            },
        ),
        Span::styled(detail.to_string(), theme::dim()),
    ])
}

fn key_value_line(key: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("  {key:<24}"), theme::muted()),
        Span::styled(value.to_string(), theme::body(theme::palette().text)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn rendered(step: FirstRunStep, cursor: usize) -> String {
        rendered_at_size(step, cursor, 100, 28)
    }

    fn rendered_at_size(step: FirstRunStep, cursor: usize, width: u16, height: u16) -> String {
        let app = AppState::new("codex", "gpt-test".to_string(), ".".to_string(), None);
        rendered_for(&app, step, cursor, width, height)
    }

    fn rendered_for(
        app: &AppState,
        step: FirstRunStep,
        cursor: usize,
        width: u16,
        height: u16,
    ) -> String {
        let area = Rect::new(0, 0, width, height);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test backend should initialize");
        terminal
            .draw(|frame| render_onboarding(frame, area, app, step, cursor))
            .expect("onboarding should render");
        let buffer = terminal.backend().buffer();
        let mut output = String::new();
        for y in 0..height {
            for x in 0..width {
                output.push_str(buffer[(x, y)].symbol());
            }
            output.push('\n');
        }
        output
    }

    #[test]
    fn skip_is_visible_on_the_first_step_at_small_terminal_sizes() {
        assert!(rendered_at_size(FirstRunStep::Provider, 0, 50, 12).contains("S skip setup"));
        assert!(!rendered(FirstRunStep::Safety, 0).contains("S skip setup"));
    }

    #[test]
    fn provider_step_connects_first_and_names_the_credential_store() {
        let text = rendered(FirstRunStep::Provider, 0);
        assert!(text.contains("Connect a provider"));
        assert!(text.contains("> Connect"));
        assert!(text.contains("Ollama"));
        assert!(text.contains("Later"));
        assert!(text.contains("protected file; Ctrl+P"));
        assert!(text.contains("step 1 of 2"));
    }

    #[test]
    fn safety_step_keeps_trust_sandbox_and_autonomy_in_view() {
        let text = rendered(FirstRunStep::Safety, 1);
        assert!(text.contains("Trust this workspace"));
        assert!(text.contains("> Keep restricted"));
        assert!(text.contains("Sandbox and autonomy"));
        assert!(text.contains("detecting"));
        assert!(text.contains("balanced: "), "the default level: {text}");
        assert!(text.contains("codex / gpt-test"));
        for command in ["/sandbox", "/autonomy", "/model"] {
            assert!(text.contains(command), "{command}");
        }
    }

    #[test]
    fn safety_step_names_the_provider_once() {
        let app = AppState::new(
            "opencode",
            "opencode/qwen-test".to_string(),
            ".".to_string(),
            None,
        );
        let text = safety_lines(&app, 0)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("opencode / qwen-test"), "{text}");
    }

    #[test]
    fn network_display_in_setup_matches_the_sandbox() {
        let mut app = AppState::new("codex", "gpt-test".to_string(), ".".to_string(), None);
        let sandbox = crate::sandbox::CommandSandbox::new(
            crate::sandbox::SandboxBackend::test_seatbelt(),
            std::path::Path::new("."),
        );
        sandbox.set_enabled(true);
        sandbox.set_network_mode(crate::sandbox::NetworkMode::Auto);
        app.sandbox = Some(sandbox);
        for (width, height) in [(128, 34), (40, 14)] {
            let text = rendered_for(&app, FirstRunStep::Safety, 0, width, height);
            for label in ["commands offline", "web tools blocked"] {
                assert!(text.contains(label), "{text}");
            }
            if width >= 80 {
                assert!(
                    text.contains("localhost") && text.contains("HTTPS"),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn sandbox_posture_never_claims_protection_that_is_off() {
        let mut app = AppState::new("codex", "gpt-test".to_string(), ".".to_string(), None);
        app.sandbox = Some(crate::sandbox::CommandSandbox::disabled());
        assert!(!sandbox_posture(&app).starts_with("on"));
    }

    /// The procedural tree paints half-block cells; counting them tracks how
    /// much of the bonsai is revealed at a given step.
    fn tree_cells(text: &str) -> usize {
        text.chars().filter(|&c| c == '▀' || c == '▄').count()
    }

    #[test]
    fn key_hints_match_on_both_setup_steps_even_on_narrow_screens() {
        let mut app = AppState::new("codex", "test".into(), ".".into(), None);
        for reader in [false, true] {
            app.modes.screen_reader_mode = reader;
            for width in [40, 49, 140] {
                for step in [FirstRunStep::Provider, FirstRunStep::Safety] {
                    let text = rendered_for(&app, step, 0, width, 34);
                    let positions = ["Enter continue", "Up/Down move", "Esc later"].map(|pair| {
                        text.find(pair)
                            .unwrap_or_else(|| panic!("missing {pair}: {text}"))
                    });
                    assert!(positions.is_sorted(), "{text}");
                    if step == FirstRunStep::Provider {
                        assert!(text.contains("S skip setup"), "{text}");
                    }
                }
            }
        }
    }

    #[test]
    fn screen_reader_setup_omits_decorative_tree() {
        let mut app = AppState::new("codex", "gpt-test".to_string(), ".".to_string(), None);
        app.modes.screen_reader_mode = true;
        let text = rendered_for(&app, FirstRunStep::Safety, 0, 180, 55);
        assert!(text.contains("/model"));
        assert_eq!(tree_cells(&text), 0);
    }

    #[test]
    fn bonsai_grows_as_setup_advances() {
        let sprout = rendered(FirstRunStep::Provider, 0);
        let mature = rendered(FirstRunStep::Safety, 0);

        let (early, full) = (tree_cells(&sprout), tree_cells(&mature));
        assert!(early > 0, "step 1 should already show the pot and roots");
        assert!(
            full > early,
            "the tree must keep growing: step 1 = {early} cells, step 2 = {full} cells"
        );
        assert!(sprout.contains("choose your light"));
        assert!(mature.contains("let roots take hold"));
    }

    /// Eyeball the wizard layout in a real terminal:
    /// `cargo test onboarding_visual_dump -- --ignored --nocapture`
    #[test]
    #[ignore = "visual inspection helper, not an assertion"]
    fn onboarding_visual_dump() {
        for step in [FirstRunStep::Provider, FirstRunStep::Safety] {
            println!("{}", rendered_at_size(step, 0, 120, 32));
        }
    }

    #[test]
    fn short_setup_shows_the_decision_and_every_alternative() {
        for (width, height) in [(40, 12), (49, 16), (50, 12), (64, 15), (75, 12)] {
            for (step, title, labels) in [
                (
                    FirstRunStep::Safety,
                    "Choose what this project may do",
                    [
                        "Trust this workspace",
                        "Keep restricted",
                        "Sandbox and autonomy",
                    ],
                ),
                (
                    FirstRunStep::Provider,
                    "Connect a provider",
                    ["Connect", "Local model server", "Later"],
                ),
            ] {
                for (cursor, selected) in labels.iter().enumerate() {
                    let text = rendered_at_size(step, cursor, width, height);
                    for part in [title, "Enter", "Esc later"].into_iter().chain(labels) {
                        assert!(
                            text.contains(part),
                            "missing {part} at {width}×{height}\n{text}"
                        );
                    }
                    assert!(text.contains(&format!("> {selected}")), "{text}");
                    assert_eq!(text.matches("> ").count(), 1, "{text}");
                    if step == FirstRunStep::Safety && cursor == 0 {
                        for part in ["tools", "instructions", "now"] {
                            assert!(text.contains(part), "missing {part}\n{text}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn short_setup_aligns_the_current_settings_with_choice_details() {
        let text = rendered_at_size(FirstRunStep::Safety, 0, 49, 16);
        let column = text
            .lines()
            .find_map(|line| line.find("use its tools"))
            .unwrap();
        for value in ["detecting", "balanced"] {
            assert_eq!(
                text.lines().find_map(|line| line.find(value)),
                Some(column),
                "{text}"
            );
        }
    }

    #[test]
    fn standard_setup_keeps_the_action_and_its_timing_together() {
        for (width, height) in [
            (64, 22),
            (75, 22),
            (80, 24),
            (100, 30),
            (120, 38),
            (160, 46),
        ] {
            let trust = rendered_at_size(FirstRunStep::Safety, 0, width, height);
            assert!(
                trust
                    .lines()
                    .any(|row| row.contains("> Trust this workspace") && row.contains("now")),
                "{trust}"
            );
            assert!(
                trust
                    .lines()
                    .any(|row| row.contains("/sandbox") && row.contains("/model")),
                "keep the settings shortcuts together at {width}×{height}\n{trust}"
            );
            let connect = rendered_at_size(FirstRunStep::Provider, 0, width, height);
            assert!(
                connect
                    .lines()
                    .any(|row| row.contains("> Connect") && row.contains("sign in")),
                "{connect}"
            );
        }
    }

    #[test]
    fn compact_setup_keeps_the_tree_when_the_visible_choices_fit_beside_it() {
        let app = AppState::new(
            "openai-compatible",
            "mock-model".to_string(),
            ".".to_string(),
            None,
        );
        let step = FirstRunStep::Safety;
        for (cursor, (choice, _)) in SAFETY_CHOICES.into_iter().enumerate() {
            let frame = rendered_for(&app, step, cursor, 80, 15);
            assert!(frame.contains(&format!("> {choice}")), "{frame}");
            assert!(frame.contains("Trust takes effect now."), "{frame}");
            assert!(
                frame.contains("Autonomy") && frame.contains("Esc later"),
                "{frame}"
            );
            assert!(tree_cells(&frame) > 0, "{frame}");
            let separated = frame.lines().any(|row| {
                row.split_once("let roots take hold")
                    .is_some_and(|(_, rest)| {
                        rest.starts_with("  ") && rest.trim_start().starts_with("Enter continue")
                    })
            });
            assert!(separated, "leave a gap before the key hints\n{frame}");
        }
        let shorter = rendered_for(&app, step, 2, 80, 14);
        assert_eq!(tree_cells(&shorter), 0);
        assert!(
            shorter.contains("> Sandbox and autonomy") && shorter.contains("Esc later"),
            "{shorter}"
        );
    }

    #[test]
    fn illustration_leaves_room_for_the_last_setup_hint() {
        let app = AppState::new(
            "openai-compatible",
            "mock-model".to_string(),
            ".".to_string(),
            None,
        );
        for (width, height) in [(80, 24), (100, 28)] {
            let text = rendered_for(&app, FirstRunStep::Safety, 0, width, height);
            for command in ["/sandbox", "/autonomy", "/model"] {
                assert!(text.contains(command), "missing {command}\n{text}");
            }
        }
    }

    #[test]
    fn small_terminal_hangs_wrapped_descriptions_under_their_column() {
        let text = rendered_at_size(FirstRunStep::Safety, 0, 50, 12);
        let rows = text.lines().collect::<Vec<_>>();
        let detail_column = rows
            .iter()
            .find_map(|row| row.find("use its tools"))
            .expect("the first choice's description renders");
        for (index, row) in rows.iter().enumerate() {
            if row.contains("use its tools") {
                let next = rows.get(index + 1).copied().unwrap_or_default();
                let start = next.find(|ch: char| ch.is_alphanumeric());
                assert_eq!(
                    start,
                    Some(detail_column),
                    "a wrapped description continues under its column:\n{text}"
                );
            }
        }
        assert!(
            rows.iter().any(|row| row.contains("Esc later")),
            "a key stays on the row with its action:\n{text}"
        );
    }

    #[test]
    fn choices_and_keys_survive_wrapping_in_both_layouts() {
        for (width, height) in [(50, 12), (80, 15), (80, 18), (30, 6), (30, 3), (26, 3)] {
            for (cursor, (label, _)) in SAFETY_CHOICES.into_iter().enumerate() {
                let text = rendered_at_size(FirstRunStep::Safety, cursor, width, height);
                assert!(
                    text.contains(&format!("> {label}")),
                    "{width}×{height}\n{text}"
                );
                assert!(height < 12 || text.contains("Enter"), "{text}");
            }
        }
        assert!(!safety_choices_fit(Rect::new(0, 0, 20, 12)));
        assert!(!safety_choices_fit(Rect::new(0, 0, 80, 2)));
    }

    #[test]
    fn narrow_layout_drops_the_tree_but_keeps_setup_controls() {
        let text = rendered_at_size(FirstRunStep::Provider, 0, 60, 18);

        assert_eq!(
            tree_cells(&text),
            0,
            "no room for a readable tree at 60 cols"
        );
        assert!(text.contains("Connect a provider"));
    }
}

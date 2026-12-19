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
    let inner = render_wizard_frame(f, area, "Welcome to Bonsai");
    if step == FirstRunStep::Autonomy && !autonomy_choices_fit(area) {
        f.render_widget(
            Paragraph::new("Resize to choose autonomy").wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let mut lines = match step {
        FirstRunStep::CredentialStorage => credential_lines(cursor),
        FirstRunStep::Provider => provider_lines(),
        FirstRunStep::Model => model_lines(app),
        FirstRunStep::WorkspaceTrust => workspace_trust_lines(cursor),
        FirstRunStep::Sandbox => sandbox_lines(app, cursor),
        FirstRunStep::Autonomy => autonomy_lines(cursor),
        FirstRunStep::FirstPrompt => first_prompt_lines(),
    };
    lines.insert(0, setup_progress_line(step));
    lines.insert(1, Line::default());
    if step != FirstRunStep::CredentialStorage {
        lines.push(Line::default());
    }
    lines.push(super::common::footer_hint_line(onboarding_hints(step)));

    let show_tree = inner.width >= TREE_MIN_WIDTH + CONTENT_MIN_WIDTH
        && inner.height > crate::tui::widgets::bonsai::MIN_AREA.1;
    if show_tree {
        // The real procedural bonsai (the site hero) grows with setup: each
        // completed step advances its reveal, and finishing the wizard is the
        // fully grown tree. Tree on the left, step content on the right.
        // Content wins the width contest: choice rows read poorly when
        // wrapped, while the tree scales down gracefully. Only columns beyond
        // a comfortable reading width (64) go to the tree, and past ~40 cols
        // the tree hits MAX_SCALE and would only gain empty margin anyway.
        let tree_width = inner.width.saturating_sub(64).clamp(TREE_MIN_WIDTH, 40);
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
        render_step(f, centered_reading_area(columns[1]), lines, true);
    } else {
        render_step(f, inner, lines, false);
    }
}

/// At least one row must fit the marker and the longest choice inside the frame.
pub(crate) fn autonomy_choices_fit(area: Rect) -> bool {
    let inner = theme::frame("", true).inner(area);
    inner.height > 0
        && crate::tool::ApprovalLevel::ALL
            .iter()
            .all(|level| level.label().len() + 2 <= usize::from(inner.width))
}

/// Both layouts reserve the key hints and measure the actual wrapped rows.
/// Even if a description fills the body, keep the selected label visible.
fn render_step(f: &mut Frame, inner: Rect, mut lines: Vec<Line<'static>>, center: bool) {
    let Some(hints) = lines.pop() else {
        return;
    };
    let width = usize::from(inner.width.max(1));
    let hint_rows = wrap_hint_pairs(&hints, width);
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
        return wrap_step_line(&line, width);
    }
    let chunks = wrap_step_line(&Line::from(detail.clone()), width - indent);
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

/// Wrap a styled line to `width` columns, breaking at spaces. A word wider
/// than the whole width is hard-broken; whitespace at a wrap point is dropped,
/// while the line's own leading indentation is kept. Styles survive per span.
fn wrap_step_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return vec![line.clone()];
    }
    let mut wrapper = WordWrapper::new(width);
    for span in &line.spans {
        for token in split_word_tokens(span.content.as_ref()) {
            wrapper.push(token, span.style);
        }
    }
    let mut out = wrapper.finish();
    for wrapped in &mut out {
        wrapped.style = line.style;
    }
    out
}

/// Whitespace runs and non-whitespace runs, in order.
fn split_word_tokens(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let is_space = first.is_whitespace();
        let end = rest
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace() != is_space)
            .map_or(rest.len(), |(index, _)| index);
        let (token, tail) = rest.split_at(end);
        rest = tail;
        Some(token)
    })
}

/// Greedy word wrapper behind [`wrap_step_line`].
struct WordWrapper {
    width: usize,
    out: Vec<Line<'static>>,
    spans: Vec<Span<'static>>,
    used: usize,
    /// Whitespace seen since the last word, emitted only if the next word
    /// lands on the same row.
    pending_space: Vec<(String, Style)>,
    pending_space_width: usize,
    /// Still on the first row before any word: leading indentation is kept.
    at_line_start: bool,
}

impl WordWrapper {
    fn new(width: usize) -> Self {
        Self {
            width,
            out: Vec::new(),
            spans: Vec::new(),
            used: 0,
            pending_space: Vec::new(),
            pending_space_width: 0,
            at_line_start: true,
        }
    }

    fn push(&mut self, token: &str, style: Style) {
        use unicode_width::UnicodeWidthStr;
        if token.chars().next().is_some_and(char::is_whitespace) {
            self.pending_space_width += token.width();
            self.pending_space.push((token.to_string(), style));
            return;
        }
        let word_width = token.width();
        if self.used > 0 && self.used + self.pending_space_width + word_width > self.width {
            self.break_row();
        } else {
            self.flush_space();
        }
        if word_width <= self.width.saturating_sub(self.used) {
            self.append(token, word_width, style);
        } else {
            self.hard_break(token, style);
        }
        self.at_line_start = false;
    }

    /// Emit the pending whitespace on the current row, clipped to the width.
    fn flush_space(&mut self) {
        use unicode_width::UnicodeWidthStr;
        for (space, style) in std::mem::take(&mut self.pending_space) {
            let room = self.width.saturating_sub(self.used);
            let take: String = space.chars().take(room).collect();
            if !take.is_empty() {
                self.used += take.width();
                self.spans.push(Span::styled(take, style));
            }
        }
        self.pending_space_width = 0;
    }

    fn break_row(&mut self) {
        self.out.push(Line::from(std::mem::take(&mut self.spans)));
        self.used = 0;
        self.pending_space.clear();
        self.pending_space_width = 0;
    }

    fn append(&mut self, text: &str, text_width: usize, style: Style) {
        self.used += text_width;
        self.spans.push(Span::styled(text.to_string(), style));
    }

    fn hard_break(&mut self, word: &str, style: Style) {
        use unicode_width::UnicodeWidthChar;
        let mut chunk = String::new();
        let mut chunk_width = 0usize;
        for ch in word.chars() {
            let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
            if self.used + chunk_width + ch_width > self.width && (self.used + chunk_width) > 0 {
                let text = std::mem::take(&mut chunk);
                if !text.is_empty() {
                    self.append(&text, chunk_width, style);
                }
                chunk_width = 0;
                self.break_row();
            }
            chunk.push(ch);
            chunk_width += ch_width;
        }
        if !chunk.is_empty() {
            self.append(&chunk, chunk_width, style);
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        if self.at_line_start {
            // A whitespace-only line keeps its (clipped) whitespace.
            self.flush_space();
        }
        if !self.spans.is_empty() || self.out.is_empty() {
            self.out.push(Line::from(self.spans));
        }
        self.out
    }
}

/// Packs `footer_hint_line` key/label pairs into rows, breaking only between
/// pairs so a key never lands on a different row from its action.
fn wrap_hint_pairs(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for pair in line.spans.chunks(2) {
        let pair_width: usize = pair.iter().map(Span::width).sum();
        let trimmed = pair_width
            - pair.last().map_or(0, |label| {
                label.content.len() - label.content.trim_end().len()
            });
        if used > 0 && used + trimmed > width {
            rows.push(Line::from(std::mem::take(&mut current)));
            used = 0;
        }
        current.extend(pair.iter().cloned());
        used += pair_width;
    }
    if !current.is_empty() {
        rows.push(Line::from(current));
    }
    rows
}

/// One quiet line of bonsai wisdom per step, matched to what the step does:
/// soil (storage), light (provider), seed (model), roots (trust), pruning
/// (sandbox), tending (autonomy), growth (first prompt).
fn step_caption(step: FirstRunStep) -> &'static str {
    match step {
        FirstRunStep::CredentialStorage => "start with good soil",
        FirstRunStep::Provider => "choose your light",
        FirstRunStep::Model => "pick your seed",
        FirstRunStep::WorkspaceTrust => "let roots take hold",
        FirstRunStep::Sandbox => "prune with care",
        FirstRunStep::Autonomy => "choose how to tend",
        FirstRunStep::FirstPrompt => "now, watch it grow",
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

fn credential_lines(cursor: usize) -> Vec<Line<'static>> {
    let choices = crate::session::CredentialPersistence::ALL;
    let details = [
        file_storage_detail(),
        "may prompt for access",
        "cleared on exit",
    ];
    let mut lines = intro(
        "Choose credential storage",
        "Set the default for new provider credentials.",
    );
    for (index, persistence) in choices.iter().enumerate() {
        lines.push(choice_line(
            index == cursor,
            persistence.label(),
            details[index],
        ));
    }
    lines
}

fn provider_lines() -> Vec<Line<'static>> {
    let mut lines = intro(
        "Connect a provider",
        "A provider is where your prompts run: Anthropic, OpenAI, a gateway, or your own machine.",
    );
    lines.push(hint_line("/authorize", "pick a provider and sign in"));
    lines.push(hint_line(
        "/wizard",
        "add a local model server (Ollama, LM Studio…)",
    ));
    lines.push(Line::from(""));
    lines.push(choice_line(
        true,
        "Continue",
        "connect whenever you're ready",
    ));
    lines
}

fn model_lines(app: &AppState) -> Vec<Line<'static>> {
    let mut lines = intro(
        "Choose a model",
        "Each provider starts on a sensible default; switching is one command away.",
    );
    lines.push(Line::from(vec![
        Span::styled("Current  ", theme::muted()),
        Span::styled(
            format!("{} / {}", app.provider, app.model),
            theme::body(theme::palette().text),
        ),
    ]));
    lines.push(Line::from(""));
    lines.push(hint_line(
        "/model",
        "pick model + reasoning effort, mid-session too",
    ));
    lines.push(hint_line(
        "/smol",
        "SMOL mode: trims tools + context for small models",
    ));
    lines.push(Line::from(""));
    lines.push(choice_line(
        true,
        "Continue",
        "keep the current model for now",
    ));
    lines
}

fn workspace_trust_lines(cursor: usize) -> Vec<Line<'static>> {
    let mut lines = intro(
        "Choose workspace trust",
        "Allow this repository to load its own tools and instructions.",
    );
    lines.push(choice_line(
        cursor == 0,
        "Trust this workspace",
        "enable project features on the next launch",
    ));
    lines.push(choice_line(
        cursor == 1,
        "Keep restricted",
        "use built-ins and your global configuration",
    ));
    lines
}

fn sandbox_lines(app: &AppState, cursor: usize) -> Vec<Line<'static>> {
    let backend = app.sandbox.as_ref().map_or(("detecting", true), |sandbox| {
        let backend = sandbox.backend();
        (backend.label(), backend.is_available())
    });
    let (backend_label, backend_available) = backend;
    let mut lines = intro(
        "Choose a sandbox posture",
        "The sandbox confines commands at the OS level, independent of approvals.",
    );
    lines.push(key_value_line("Backend", backend_label));
    if !backend_available {
        lines.push(Line::from(Span::styled(
            "No sandbox backend is available here; approval rules still protect you.",
            theme::dim(),
        )));
    }
    lines.push(Line::from(""));
    lines.push(choice_line(
        cursor == 0,
        "Sandbox, no network",
        "recommended — network egress blocked",
    ));
    lines.push(choice_line(
        cursor == 1,
        "Sandbox with network",
        "confined, network egress allowed",
    ));
    lines.push(choice_line(
        cursor == 2,
        "No sandbox",
        "approval prompts only",
    ));
    lines.push(Line::from(""));
    lines.push(hint_line(
        "/sandbox",
        "change anytime; /sandbox net on|off for egress",
    ));
    lines
}

fn autonomy_lines(cursor: usize) -> Vec<Line<'static>> {
    let mut lines = intro(
        "Choose autonomy",
        "How much Bonsai does without asking. Everything short of yolo keeps the safety floor.",
    );
    for (index, level) in crate::tool::ApprovalLevel::ALL.iter().enumerate() {
        lines.push(choice_line(index == cursor, level.label(), level.summary()));
    }
    lines.push(Line::from(""));
    lines.push(hint_line(
        "/autonomy",
        "change anytime; /yolo toggles full autonomy on and off",
    ));
    lines
}

fn first_prompt_lines() -> Vec<Line<'static>> {
    let mut lines = intro(
        "Run your first task",
        "Setup completes after Bonsai finishes one real prompt.",
    );
    lines.push(choice_line(
        true,
        "Write first prompt",
        "return to the composer and start coding",
    ));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Everything you just set has a command:",
        theme::muted(),
    )));
    lines.push(hint_line("/authorize", "providers and sign-in"));
    lines.push(hint_line("/model", "model and reasoning effort"));
    lines.push(hint_line("/sandbox", "confinement and network"));
    lines.push(hint_line(
        "/autonomy",
        "approval level (/yolo for all of it)",
    ));
    lines.push(hint_line("/wizard", "local and custom providers"));
    lines.push(hint_line("/smol", "small-model profile"));
    lines.push(hint_line("/help", "everything else"));
    lines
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
            format!("{label:<24}"),
            if selected {
                theme::label(palette.text)
            } else {
                theme::body(palette.text)
            },
        ),
        Span::styled(detail.to_string(), theme::dim()),
    ])
}

/// A command teaser: the slash command in the tool accent (matching /help),
/// the payoff dimmed.
fn hint_line(command: &'static str, detail: &'static str) -> Line<'static> {
    Line::from(vec![
        Span::styled("  ", theme::dim()),
        Span::styled(
            format!("{command:<12}"),
            theme::label(theme::palette().tool),
        ),
        Span::styled(detail, theme::dim()),
    ])
}

fn key_value_line(key: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{key:<13}"), theme::muted()),
        Span::styled(value.to_string(), theme::body(theme::palette().text)),
    ])
}

#[cfg(windows)]
fn file_storage_detail() -> &'static str {
    "encrypted with DPAPI"
}

#[cfg(not(windows))]
fn file_storage_detail() -> &'static str {
    "only you can read it"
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
        let area = Rect::new(0, 0, width, height);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test backend should initialize");
        let app = AppState::new("codex", "gpt-test".to_string(), ".".to_string(), None);
        terminal
            .draw(|frame| render_onboarding(frame, area, &app, step, cursor))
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
    fn credential_step_explains_all_choices_and_marks_only_selection() {
        let text = rendered(FirstRunStep::CredentialStorage, 1);
        assert!(text.contains("protected file"));
        assert!(text.contains("> OS credential store"));
        assert!(text.contains("this session only"));
        assert!(text.contains("Esc later"));
    }

    #[test]
    fn skip_is_visible_on_the_first_step_at_small_terminal_sizes() {
        assert!(
            rendered_at_size(FirstRunStep::CredentialStorage, 0, 50, 12).contains("S skip setup")
        );
        assert!(!rendered(FirstRunStep::Provider, 0).contains("S skip setup"));
    }

    #[test]
    fn guided_steps_name_every_release_requirement() {
        let cases = [
            (FirstRunStep::Provider, "Connect a provider"),
            (FirstRunStep::Model, "Choose a model"),
            (FirstRunStep::WorkspaceTrust, "Choose workspace trust"),
            (FirstRunStep::Sandbox, "Choose a sandbox posture"),
            (FirstRunStep::Autonomy, "Choose autonomy"),
            (FirstRunStep::FirstPrompt, "Run your first task"),
        ];
        for (step, expected) in cases {
            assert!(rendered(step, 0).contains(expected));
        }
    }

    #[test]
    fn provider_step_teaches_authorize_instead_of_launching_it() {
        let text = rendered(FirstRunStep::Provider, 0);
        assert!(text.contains("/authorize"));
        assert!(text.contains("/wizard"));
        assert!(text.contains("Ollama"));
        assert!(
            text.contains("> Continue"),
            "the only action is moving on; /authorize is taught, not run"
        );
    }

    #[test]
    fn model_step_teaches_model_command_instead_of_opening_the_picker() {
        let text = rendered(FirstRunStep::Model, 0);
        assert!(text.contains("/model"));
        assert!(text.contains("/smol"));
        assert!(text.contains("SMOL mode"));
        assert!(text.contains("codex / gpt-test"), "shows the kept default");
        assert!(
            text.contains("> Continue"),
            "the only action is moving on; /model is taught, not opened"
        );
    }

    #[test]
    fn sandbox_step_offers_three_postures_and_the_command() {
        let text = rendered(FirstRunStep::Sandbox, 1);
        assert!(text.contains("Sandbox, no network"));
        assert!(text.contains("> Sandbox with network"));
        assert!(text.contains("No sandbox"));
        assert!(text.contains("/sandbox net"));
    }

    #[test]
    fn autonomy_step_lists_every_level_with_yolo_called_out() {
        let text = rendered(FirstRunStep::Autonomy, 2);
        for level in crate::tool::ApprovalLevel::ALL {
            assert!(
                text.contains(level.label()),
                "missing autonomy level {}",
                level.label()
            );
        }
        assert!(text.contains("> balanced"), "default should be balanced");
        assert!(text.contains("/yolo"));
    }

    #[test]
    fn first_prompt_step_recaps_the_commands() {
        let text = rendered(FirstRunStep::FirstPrompt, 0);
        for command in ["/authorize", "/model", "/sandbox", "/autonomy", "/help"] {
            assert!(text.contains(command), "missing recap for {command}");
        }
    }

    /// The procedural tree paints half-block cells; counting them tracks how
    /// much of the bonsai is revealed at a given step.
    fn tree_cells(text: &str) -> usize {
        text.chars().filter(|&c| c == '▀' || c == '▄').count()
    }

    #[test]
    fn bonsai_grows_as_setup_advances() {
        let sprout = rendered(FirstRunStep::CredentialStorage, 0);
        let mature = rendered(FirstRunStep::FirstPrompt, 0);

        let (early, full) = (tree_cells(&sprout), tree_cells(&mature));
        assert!(early > 0, "step 1 should already show the pot and roots");
        assert!(
            full > early,
            "the tree must keep growing: step 1 = {early} cells, step 6 = {full} cells"
        );
        assert!(sprout.contains("start with good soil"));
        assert!(mature.contains("now, watch it grow"));
    }

    /// Eyeball the wizard layout in a real terminal:
    /// `cargo test onboarding_visual_dump -- --ignored --nocapture`
    #[test]
    #[ignore = "visual inspection helper, not an assertion"]
    fn onboarding_visual_dump() {
        for step in [
            FirstRunStep::CredentialStorage,
            FirstRunStep::Sandbox,
            FirstRunStep::Autonomy,
            FirstRunStep::FirstPrompt,
        ] {
            println!("{}", rendered_at_size(step, step.default_choice(), 120, 32));
        }
    }

    fn wrapped_text(line: Line<'static>, width: usize) -> Vec<String> {
        wrap_step_line(&line, width)
            .into_iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn wrap_line_breaks_at_spaces_not_mid_word() {
        let rows = wrapped_text(Line::from("open the native terminal pane"), 18);
        assert_eq!(rows, vec!["open the native", "terminal pane"]);
    }

    #[test]
    fn wrap_line_hard_breaks_only_words_wider_than_the_row() {
        let rows = wrapped_text(Line::from("see abcdefghijklmnop end"), 8);
        assert_eq!(rows, vec!["see", "abcdefgh", "ijklmnop", "end"]);
    }

    #[test]
    fn wrap_line_keeps_leading_indent_and_span_styles() {
        let bold = Style::default().add_modifier(ratatui::style::Modifier::BOLD);
        let line = Line::from(vec![
            Span::raw("  key "),
            Span::styled("context lifecycle", bold),
        ]);
        let wrapped = wrap_step_line(&line, 14);
        let rows: Vec<String> = wrapped
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        assert_eq!(rows, vec!["  key context", "lifecycle"]);
        assert!(wrapped[1].spans.iter().all(|span| span.style == bold));
    }

    #[test]
    fn wrap_line_keeps_empty_and_fitting_lines_whole() {
        assert_eq!(wrapped_text(Line::from(""), 10), vec![""]);
        assert_eq!(wrapped_text(Line::from("a b"), 10), vec!["a b"]);
    }

    #[test]
    fn small_terminal_hangs_wrapped_descriptions_under_their_column() {
        let text = rendered_at_size(FirstRunStep::Autonomy, 0, 50, 12);
        let rows = text.lines().collect::<Vec<_>>();
        let detail_column = rows
            .iter()
            .find_map(|row| row.find("confirm every"))
            .expect("the first choice's description renders");
        for (index, row) in rows.iter().enumerate() {
            if row.contains("confirm every") {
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
    fn small_terminal_keeps_the_selected_choice_and_keys_in_view() {
        // Autonomy has the most choices; the last one is furthest down.
        let last = crate::tool::ApprovalLevel::ALL.len() - 1;
        let label = crate::tool::ApprovalLevel::ALL[last].label();
        let text = rendered_at_size(FirstRunStep::Autonomy, last, 50, 12);
        assert!(text.contains(&format!("> {label}")), "{text}");
        assert!(text.contains("Enter"), "key hints stay pinned: {text}");
    }

    #[test]
    fn autonomy_marker_survives_wrapping_in_both_layouts() {
        for (width, height) in [(50, 12), (80, 15), (80, 18), (30, 6), (30, 3), (18, 3)] {
            for (cursor, level) in crate::tool::ApprovalLevel::ALL.iter().enumerate() {
                let text = rendered_at_size(FirstRunStep::Autonomy, cursor, width, height);
                assert!(
                    text.contains(&format!("> {}", level.label())),
                    "{width}×{height}\n{text}"
                );
            }
        }
        assert!(!autonomy_choices_fit(Rect::new(0, 0, 10, 12)));
        assert!(!autonomy_choices_fit(Rect::new(0, 0, 80, 2)));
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

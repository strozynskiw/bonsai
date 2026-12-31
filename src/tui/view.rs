use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::tui::app::AppState;
use crate::tui::{layout, theme, widgets};
use crate::work_mode::WorkMode;

pub(crate) const UNAUTHORIZED_MODEL_LABEL: &str = "⚠ not authorized";

pub fn draw(f: &mut Frame, app: &AppState) {
    let area = f.area();
    // Inspection owns every cell. Avoid rendering the covered transcript,
    // updating its hit targets, or placing a hidden composer cursor.
    if matches!(
        app.modal,
        Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::Inspect(_)
        ))
    ) {
        widgets::modal::render(f, area, app);
        return;
    }
    f.render_widget(Paragraph::new("").style(theme::base()), area);

    let regions = layout::for_app(area, app);
    draw_header(f, regions.header, app, regions.show_input);
    // Tool details occupy the workspace between the two status rows.
    // Avoid painting a covered transcript or exposing a draft underneath.
    if matches!(
        app.modal,
        Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::ToolDetail { .. }
        ))
    ) {
        if regions.show_input {
            let footer = widgets::input::meta_line(app, regions.input_footer.width as usize);
            f.render_widget(Paragraph::new(footer), regions.input_footer);
        }
        widgets::modal::render(f, area, app);
        return;
    }
    if !regions.main.is_empty() {
        widgets::transcript::render(f, regions.main, app);
        widgets::transcript::render_jump_to_bottom(f, regions.main, app);
    }

    if let Some(plan) = regions.plan {
        widgets::plan::render(f, plan, app);
    }

    if let Some(sidebar) = regions.sidebar {
        widgets::sidebar::render(f, sidebar, app);
    }

    if regions.show_input {
        widgets::input::render(f, regions.input, regions.input_footer, app);
        widgets::input::set_cursor(f, regions.input, app);
    }
    // The theme picker previews its colors on the screen behind it.
    let previews = matches!(
        app.modal,
        Some(crate::tui::event::ModalKind::Picker(
            crate::tui::event::PickerModal::ThemePicker { .. }
        ))
    );
    if app.modal.is_some() && !previews {
        for region in [Some(regions.main), regions.plan, regions.sidebar]
            .into_iter()
            .flatten()
            .chain(regions.show_input.then_some(regions.input))
        {
            dim_backdrop(f, region);
        }
    }
    widgets::modal::render(f, area, app);
}

/// Fade what stays visible around a popup, so cut-off lines do not compete with
/// it. The header and the status row keep their colors: they stay current.
fn dim_backdrop(f: &mut Frame, area: Rect) {
    use ratatui::style::Color;
    const FADE: f32 = 0.6;
    let base = theme::palette().bg;
    let buffer = f.buffer_mut();
    for position in area.intersection(buffer.area).positions() {
        let cell = &mut buffer[position];
        match (cell.fg, base) {
            (Color::Rgb(..), Color::Rgb(..)) => {
                cell.fg = theme::mix(cell.fg, base, FADE);
                if matches!(cell.bg, Color::Rgb(..)) {
                    cell.bg = theme::mix(cell.bg, base, FADE);
                }
            }
            // Colors that cannot be blended are left to the terminal.
            _ => cell.modifier.insert(Modifier::DIM),
        }
    }
}

pub(crate) fn draw_header(f: &mut Frame, area: Rect, app: &AppState, show_input: bool) {
    if area.is_empty() {
        return;
    }
    f.render_widget(
        Paragraph::new(header_line(app, show_input, area.width as usize)).style(theme::base()),
        area,
    );
}

fn header_line(app: &AppState, show_input: bool, width: usize) -> Line<'static> {
    // The brand sits at the top-left. Status normally lives in the composer's
    // helper row, near the prompt; on short terminals where the composer is
    // hidden, the status falls back to row 0 so it stays visible.
    let mut spans = header_left_spans(app, show_input, width);

    // The context chip is the single, always-visible context readout. It stays
    // pinned to the top-right corner, so the left side can absorb the compact
    // workspace badges without losing the usage gauge.
    if let Some(report) = &app.latest_context_report {
        let title_width = spans_width(&spans);
        let hint = header_chip_hint(app, show_input, width);
        let label_width = context_chip_label(report, hint).chars().count();
        if let Some(offset) = context_chip_x_offset(title_width, label_width, width) {
            spans.push(Span::styled(
                " ".repeat(offset.saturating_sub(title_width)),
                theme::base(),
            ));
            spans.extend(context_chip_spans(report, hint));
        }
    }

    Line::from(spans)
}

/// Keep the text readable at every fill level. Only the meter changes color.
fn context_chip_spans(report: &crate::agent::ContextReport, width: usize) -> Vec<Span<'static>> {
    let label = context_chip_label(report, width);
    let p = theme::palette();
    if let Some((meter, text)) = label.split_once("  ctx ") {
        let filled = meter.trim_end_matches('░');
        return vec![
            Span::styled(filled.to_string(), theme::body(context_chip_color(report))),
            Span::styled(
                meter[filled.len()..].to_string(),
                theme::body(blend_toward_dark(p.muted, p.border, 50)),
            ),
            Span::styled(format!("  ctx {text}"), theme::body(p.text)),
        ];
    }
    vec![Span::styled(
        label,
        theme::body(if report.budget_tokens == 0 {
            p.muted
        } else {
            context_chip_color(report)
        }),
    )]
}

/// Blend `base` toward `dark` by `pct` percent (0 = pure base, 100 = pure dark).
fn blend_toward_dark(
    base: ratatui::style::Color,
    dark: ratatui::style::Color,
    pct: u8,
) -> ratatui::style::Color {
    match (base, dark) {
        (ratatui::style::Color::Rgb(br, bg, bb), ratatui::style::Color::Rgb(dr, dg, db)) => {
            let lerp = |b: u8, d: u8| -> u8 {
                let diff = d as i16 - b as i16;
                (b as i16 + diff * pct as i16 / 100) as u8
            };
            ratatui::style::Color::Rgb(lerp(br, dr), lerp(bg, dg), lerp(bb, db))
        }
        // Non-RGB (256-color/monochrome adapted palettes): blending isn't
        // possible, so use `dark` — a panel-anchored background — rather than
        // `base`, which is a foreground/accent that would read as a contrast hazard.
        _ => dark,
    }
}

fn header_prefix_spans(app: &AppState, show_input: bool) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled("  ", theme::base())];
    if !show_input {
        spans.push(Span::styled(
            "Input paused · 10 rows min  ",
            theme::label(theme::palette().todo),
        ));
        spans.extend(header_status_pill(app));
    }
    spans
}

/// Columns occupied by the header's left side (brand + session id + compact
/// workspace badges), before the right-aligned context chip.
fn header_title_width(app: &AppState, show_input: bool, width: usize) -> usize {
    let spans = header_left_spans(app, show_input, width);
    spans_width(&spans)
}

/// Left column of the context chip within a header of `width`. Pins the chip
/// flush against the right edge, but clamps it so it always keeps a 3-space gap
/// after the title; `None` when the title leaves no room for the chip at all.
/// Shared by [`header_line`] (filler pad) and [`header_context_chip_rect`]
/// (mouse hit-testing) so the drawn chip and its click target never drift.
fn context_chip_x_offset(title_width: usize, label_width: usize, width: usize) -> Option<usize> {
    let min_offset = title_width.saturating_add(3);
    if min_offset >= width {
        return None;
    }
    let right_offset = width.saturating_sub(label_width);
    Some(right_offset.max(min_offset))
}

pub(crate) fn header_context_chip_rect(
    area: Rect,
    app: &AppState,
    show_input: bool,
) -> Option<Rect> {
    if area.is_empty() {
        return None;
    }
    let report = app.latest_context_report.as_ref()?;
    let title_width = header_title_width(app, show_input, area.width as usize);
    let label = context_chip_label(
        report,
        header_chip_hint(app, show_input, area.width as usize),
    );
    let label_width = label.chars().count();
    let offset = context_chip_x_offset(title_width, label_width, area.width as usize)?;
    let x = area.x.saturating_add(offset as u16);
    if x >= area.right() {
        return None;
    }
    Some(Rect {
        x,
        y: area.y,
        width: (label_width as u16).min(area.right().saturating_sub(x)),
        height: 1,
    })
}

/// The width the context chip is labelled for. The chip's optional details
/// (cost, cache, token counts) give way before the project and branch badges
/// do: the widest detail tier that still leaves the left side its natural
/// width wins, else the bare `ctx N%`. Without this an 80-column header kept
/// `cost n/a (unpriced model)` and cut the branch to `⎇ …`.
fn header_chip_hint(app: &AppState, show_input: bool, width: usize) -> usize {
    let Some(report) = &app.latest_context_report else {
        return width;
    };
    let mut natural = header_prefix_spans(app, show_input);
    natural.push(Span::styled("✦ bonsai", theme::title()));
    natural.extend(header_session_spans(app));
    append_header_workspace_spans(&mut natural, app, usize::MAX);
    let natural_width = spans_width(&natural);
    [width, 159, 119, 103, 87, 71]
        .into_iter()
        .filter(|hint| *hint <= width)
        .find(|hint| natural_width + 3 + context_chip_label(report, *hint).chars().count() <= width)
        .unwrap_or(0)
}

fn context_chip_label(report: &crate::agent::ContextReport, width: usize) -> String {
    use crate::context_view::telemetry::{
        compact_tokens, context_percent, context_share, session_cost_label,
    };
    let used = compact_tokens(report.used_tokens());
    if report.budget_tokens == 0 {
        return format!(" ctx {used}/? ");
    }
    let share = context_share(report);
    let mut label = if width >= 104 {
        let filled = context_percent(report).min(100) / 10;
        format!(
            "{}{}  ctx {share}",
            "█".repeat(filled),
            "░".repeat(10 - filled)
        )
    } else {
        format!(" ctx {share}")
    };
    if width >= 72 {
        label.push_str(&format!(" {used}/{}", compact_tokens(report.budget_tokens)));
    }
    if width >= 160 {
        let detail = crate::context_view::telemetry::CostTelemetry::from_report(report)
            .header_label(report, width);
        if let Some((_, metrics)) = detail.split_once(" · ") {
            label.push_str(" · ");
            label.push_str(metrics.trim_end());
        }
    } else if width >= 88
        && (report.session_input_tokens() > 0 || report.session_completion_tokens > 0)
    {
        label.push_str(" · ");
        if width >= 120 {
            label.push_str(&session_cost_label(report));
        } else if report.session_cost_micros.is_some() {
            label.push_str(session_cost_label(report).trim_start_matches("cost "));
        } else {
            label.push_str("cost n/a");
        }
    }
    label.push(' ');
    label
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

fn header_left_spans(app: &AppState, show_input: bool, width: usize) -> Vec<Span<'static>> {
    let mut spans = header_prefix_spans(app, show_input);
    spans.push(Span::styled("✦ bonsai", theme::title()));
    if show_input && width < 80 && app.activity.incomplete.is_none() {
        if width >= 64
            && let Some(id) = app.session.id
        {
            spans.push(Span::styled(format!("  #{id}"), theme::muted()));
        }
    } else {
        spans.extend(header_session_spans(app));
    }
    let available_width = app.latest_context_report.as_ref().map_or(width, |report| {
        let hint = header_chip_hint(app, show_input, width);
        width.saturating_sub(context_chip_label(report, hint).chars().count() + 3)
    });
    append_header_workspace_spans(&mut spans, app, available_width);
    spans
}

fn header_session_spans(app: &AppState) -> Vec<Span<'static>> {
    let Some(label) = header_session_label(app) else {
        return Vec::new();
    };
    vec![
        Span::styled("   ", theme::base()),
        Span::styled(truncate_header_session(&label, 56), theme::dim()),
    ]
}

fn header_session_label(app: &AppState) -> Option<String> {
    use crate::agent::CompletionFailureOutcome;
    use crate::storage::SessionStatus;
    let session_id = app.session.id?;
    let status = match (&app.session.status, app.activity.incomplete) {
        (SessionStatus::Failed, Some(CompletionFailureOutcome::Blocked)) => "blocked",
        (SessionStatus::Failed, Some(_)) => "incomplete",
        (status, _) => status.label(),
    };
    Some(match app.view {
        crate::tui::event::View::Plan => format!("#{session_id}"),
        crate::tui::event::View::Agent => format!("#{session_id} {status}"),
    })
}

fn append_header_workspace_spans(spans: &mut Vec<Span<'static>>, app: &AppState, width: usize) {
    let mut remaining_width = width.saturating_sub(spans_width(spans));
    let cwd = header_cwd_label(&app.workspace.cwd);
    let branch = header_branch_label(app.workspace.branch.as_deref());
    let elapsed = app.session_goal.as_ref().map_or_else(
        || app.elapsed_label(),
        |goal| {
            format!(
                "goal {} · {}",
                goal.state.label(),
                AppState::format_elapsed_label(app.activity.goal_elapsed)
            )
        },
    );
    let elapsed_width = elapsed.width().min(40);
    let elapsed_badge_width = if app.session_goal.is_some() || remaining_width >= 44 {
        header_badge_width(elapsed_width)
    } else {
        0
    };

    match (&cwd, &branch) {
        (Some(_), Some(branch)) if remaining_width < 26 && remaining_width > 8 => {
            append_header_badge(
                spans,
                "⎇",
                branch,
                remaining_width.saturating_sub(header_badge_width(0)),
            );
        }
        (Some(cwd), Some(branch)) => {
            let available_width =
                remaining_width.saturating_sub(header_badge_width(0) * 2 + elapsed_badge_width);
            let (cwd_width, branch_width) =
                header_workspace_label_widths(cwd.width(), branch.width(), available_width);
            if cwd_width > 0 {
                append_header_badge(spans, "⌂", cwd, cwd_width);
            }
            if branch_width > 0 {
                append_header_badge(spans, "⎇", branch, branch_width);
            }
        }
        (Some(cwd), None) => {
            let label_width = remaining_width
                .saturating_sub(header_badge_width(0) + elapsed_badge_width)
                .min(cwd.width());
            if label_width > 0 {
                append_header_badge(spans, "⌂", cwd, label_width);
            }
        }
        (None, Some(branch)) => {
            let label_width = remaining_width
                .saturating_sub(header_badge_width(0) + elapsed_badge_width)
                .min(branch.width());
            if label_width > 0 {
                append_header_badge(spans, "⎇", branch, label_width);
            }
        }
        (None, None) => {}
    }
    remaining_width = width.saturating_sub(spans_width(spans));

    if elapsed_badge_width > 0 && remaining_width >= elapsed_badge_width {
        append_header_badge(spans, "⏱", &elapsed, elapsed_width);
    }
}

fn header_workspace_label_widths(
    cwd_width: usize,
    branch_width: usize,
    available_width: usize,
) -> (usize, usize) {
    if cwd_width.saturating_add(branch_width) <= available_width {
        return (cwd_width, branch_width);
    }

    let cwd_allocation = cwd_width.min(available_width / 2);
    let branch_allocation = branch_width.min(available_width.saturating_sub(cwd_allocation));
    let remaining_width = available_width.saturating_sub(cwd_allocation + branch_allocation);
    (
        cwd_allocation + remaining_width.min(cwd_width.saturating_sub(cwd_allocation)),
        branch_allocation,
    )
}

fn header_badge_width(label_width: usize) -> usize {
    5 + label_width
}

fn append_header_badge(
    spans: &mut Vec<Span<'static>>,
    icon: &'static str,
    label: &str,
    label_width: usize,
) {
    let accent = if icon == "⎇" {
        theme::body(theme::palette().peer)
    } else {
        theme::muted()
    };
    spans.extend([
        Span::styled("   ", theme::base()),
        Span::styled(icon, accent),
        Span::styled(" ", theme::dim()),
        Span::styled(truncate_header_workspace(label, label_width), accent),
    ]);
}

fn header_cwd_label(cwd: &str) -> Option<String> {
    let path = std::path::Path::new(cwd);
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .or_else(|| (!cwd.trim().is_empty()).then(|| cwd.to_string()))
}

fn header_branch_label(branch: Option<&str>) -> Option<String> {
    branch.and_then(|branch| {
        let branch = branch.trim();
        (!branch.is_empty()).then(|| branch.to_string())
    })
}

fn truncate_header_workspace(label: &str, width: usize) -> String {
    if label.width() <= width {
        return label.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut head = String::new();
    let mut tail = label.len();
    let mut budget = width - 1;
    for g in label.graphemes(true) {
        if head.width() + g.width() > width / 2 {
            break;
        }
        head.push_str(g);
        budget = budget.saturating_sub(g.width());
    }
    for (i, g) in label.grapheme_indices(true).rev() {
        let Some(left) = budget.checked_sub(g.width()) else {
            break;
        };
        tail = i;
        budget = left;
    }
    format!("{head}…{}", &label[tail..])
}

fn truncate_header_session(label: &str, max_chars: usize) -> String {
    if label.chars().count() <= max_chars {
        label.to_string()
    } else {
        let truncated: String = label.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{truncated}…")
    }
}

fn context_chip_color(report: &crate::agent::ContextReport) -> ratatui::style::Color {
    let percent = crate::context_view::telemetry::context_percent(report);
    let p = theme::palette();
    if percent >= 95 {
        p.error
    } else if percent >= 85 {
        p.edit
    } else if percent >= 70 {
        p.todo
    } else {
        p.success
    }
}

/// Bare status indicator for the composer's meta line: a single glyph (spinner
/// frame when busy, filled dot when idle) carrying the state color directly,
/// with no surrounding pill or label. The composer's meta line assembles the
/// rest of the left side (agent name, model, autonomy, sandbox) around it.
pub(crate) fn status_dot_spans(app: &AppState) -> Vec<Span<'static>> {
    let p = theme::palette();
    if app.task_state.is_busy() {
        vec![Span::styled(
            theme::spinner_frame(app.animation_tick()),
            theme::body(p.todo),
        )]
    } else {
        vec![Span::styled("●", theme::body(p.success))]
    }
}

/// Status color for the approval level: red for `yolo` (no guardrails), amber
/// for elevated levels and neutral text for interactive approval.
fn approval_color(level: crate::tool::ApprovalLevel) -> ratatui::style::Color {
    match level {
        crate::tool::ApprovalLevel::Yolo => theme::palette().error,
        crate::tool::ApprovalLevel::Ask => theme::palette().text,
        _ => theme::palette().todo,
    }
}

/// Composer meta-line marker for the current approval level.
fn approval_marker_label(app: &AppState) -> &'static str {
    let level = app.modes.approval_level;
    if app
        .sandbox
        .as_ref()
        .is_some_and(|s| s.bash_level(level) != level)
    {
        "auto-accept · Bash → balanced"
    } else {
        level.label()
    }
}

pub(crate) fn approval_marker_span(app: &AppState) -> Span<'static> {
    Span::styled(
        approval_marker_label(app),
        theme::body(approval_color(app.modes.approval_level))
            .add_modifier(ratatui::style::Modifier::BOLD),
    )
}

fn work_mode_color(mode: WorkMode) -> Option<ratatui::style::Color> {
    match mode {
        WorkMode::Full => None,
        WorkMode::Smol | WorkMode::Tiny => Some(theme::palette().edit),
        WorkMode::Pure => Some(theme::palette().success),
    }
}

/// The work mode in the meta line, when it is not Full.
pub(crate) fn work_mode_marker_span(app: &AppState) -> Option<Span<'static>> {
    let mode = app.modes.work_modes.active();
    Some(Span::styled(
        mode.as_str(),
        theme::body(work_mode_color(mode)?).add_modifier(ratatui::style::Modifier::BOLD),
    ))
}

pub(crate) fn serenity_marker_span() -> Span<'static> {
    Span::styled(
        "serenity",
        theme::body(theme::palette().muted).add_modifier(ratatui::style::Modifier::BOLD),
    )
}

/// Meta-line marker shown while mouse capture is released ("copy mode") — a cue
/// that in-app scroll/click are off and the terminal owns click-drag selection.
pub(crate) fn select_mode_marker_span() -> Span<'static> {
    Span::styled(
        "⊙ select",
        theme::body(theme::palette().todo).add_modifier(ratatui::style::Modifier::BOLD),
    )
}

fn work_mode_status_pill(app: &AppState) -> Option<Span<'static>> {
    let mode = app.modes.work_modes.active();
    Some(Span::styled(
        format!(" {} ", mode.as_str()),
        theme::pill(work_mode_color(mode)?),
    ))
}

fn serenity_status_pill() -> Span<'static> {
    Span::styled(" serenity ", theme::pill(theme::palette().muted))
}

/// Header-fallback pill for a non-`ask` approval level — the deviation worth
/// flagging on a compact header.
fn approval_status_pill(app: &AppState) -> Span<'static> {
    Span::styled(
        format!(" {} ", approval_marker_label(app)),
        theme::pill(approval_color(app.modes.approval_level)),
    )
}

/// Compact label for the OS sandbox posture.
fn sandbox_label(sandbox: &crate::sandbox::CommandSandbox) -> &'static str {
    sandbox.network_label()
}

fn sandbox_marker_style(sandbox: &crate::sandbox::CommandSandbox) -> Style {
    if sandbox.is_active() {
        theme::body(theme::palette().success).add_modifier(Modifier::BOLD)
    } else if !sandbox.backend().is_available() {
        theme::dim()
    } else {
        theme::composer_meta()
    }
}

/// Composer-meta marker for the current OS sandbox posture.
pub(crate) fn sandbox_marker_span(sandbox: &crate::sandbox::CommandSandbox) -> Span<'static> {
    Span::styled(sandbox_label(sandbox), sandbox_marker_style(sandbox))
}

/// Header-fallback pill for the OS sandbox posture (short terminals).
fn sandbox_status_pill(sandbox: &crate::sandbox::CommandSandbox) -> Span<'static> {
    let color = if sandbox.is_active() {
        theme::palette().success
    } else {
        theme::palette().border
    };
    Span::styled(format!(" {} ", sandbox_label(sandbox)), theme::pill(color))
}

/// Full status pill used as a fallback in the top header on short terminals
/// where the composer is hidden. Keeps the labeled pill (spinner + word, or
/// `● ready`) so the header stays self-explanatory without the meta line.
pub(crate) fn header_status_pill(app: &AppState) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if let Some(notice) = &app.notices.shutdown {
        spans.push(Span::styled(
            format!(" {notice} "),
            theme::pill(theme::palette().edit),
        ));
    } else if let Some(hint) = &app.notices.session_hint {
        // Surface the actionable interrupted-session hint even on short terminals
        // where the composer (and its meta line) is hidden, until it expires.
        spans.push(Span::styled(
            format!(" {} ", hint.text),
            theme::pill(theme::palette().todo),
        ));
    } else if let Some(toast) = &app.notices.session_toast {
        // Resume confirmations are transient UI, not transcript rows. When the
        // composer is hidden, surface them in the header so they remain visible.
        spans.push(Span::styled(
            format!(" {} ", toast.text),
            theme::pill(theme::palette().muted),
        ));
    } else if app.task_state.is_busy() {
        spans.push(Span::styled(
            format!(
                " {} {} ",
                theme::spinner_frame(app.animation_tick()),
                app.task_state.label()
            ),
            theme::pill(theme::palette().todo),
        ));
    } else if app.active_provider_needs_authorization() {
        spans.push(Span::styled(
            format!(" {UNAUTHORIZED_MODEL_LABEL} "),
            theme::pill(theme::palette().todo),
        ));
    } else {
        spans.push(Span::styled(
            " ● ready ",
            theme::pill(theme::palette().success),
        ));
    }
    if app.resources.mcp_loading > 0 {
        spans.push(mcp_loading_span(app));
    }
    if !app.modes.approval_level.is_ask() {
        spans.push(Span::styled("  ", theme::base()));
        spans.push(approval_status_pill(app));
    }
    if let Some(pill) = work_mode_status_pill(app) {
        spans.push(Span::styled("  ", theme::base()));
        spans.push(pill);
    }
    if app.modes.serenity_mode {
        spans.push(Span::styled("  ", theme::base()));
        spans.push(serenity_status_pill());
    }
    if let Some(sandbox) = app.sandbox.as_ref() {
        spans.push(Span::styled("  ", theme::base()));
        spans.push(sandbox_status_pill(sandbox));
    }
    // The phase label only applies while busy, and is suppressed once a
    // shutdown notice is armed so the header doesn't read both the exit
    // pill and a stale "Working: ..." line.
    if app.task_state.is_busy()
        && app.notices.shutdown.is_none()
        && let Some(phase) = run_phase(app)
    {
        spans.push(Span::styled("  ", theme::base()));
        spans.push(Span::styled(truncate_phase(phase, 48), theme::dim()));
    }
    spans
}

pub(crate) fn run_phase(app: &AppState) -> Option<&str> {
    if app
        .modal
        .as_ref()
        .and_then(crate::tui::event::PromptFamily::of_modal)
        .is_some()
    {
        Some("Awaiting permission")
    } else if matches!(
        app.modal,
        Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::QuestionPrompt { .. }
        ))
    ) {
        Some("Waiting for you")
    } else {
        app.activity.phase.as_deref()
    }
}

pub(crate) fn truncate_phase(phase: &str, max_chars: usize) -> String {
    if phase.chars().count() <= max_chars {
        phase.to_string()
    } else {
        let truncated: String = phase.chars().take(max_chars).collect();
        format!("{truncated}…")
    }
}

/// Text that cannot end the escape sequence it is written in. The model names
/// the session, and a control character in the name would let the rest of it
/// reach the terminal as commands.
fn single_line(text: &str) -> String {
    crate::util::ansi::strip_terminal_controls(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Compute the terminal tab/window title string.
///
/// The terminal tab reflects the current session and agent state:
///   `[!] bonsai · <title>` — modal needs user attention
///   `⠙ bonsai · <title>`  — agent running (animated spinner)
///   `[done] bonsai · <title>` — a long run finished, until work resumes
///   `bonsai · <title>`    — idle with a session title
///   `bonsai`              — idle, no session title
pub fn terminal_title(app: &AppState) -> String {
    use crate::tui::event::ModalKind;

    let needs_attention = app.modal.as_ref().is_some_and(|m| {
        matches!(
            m,
            ModalKind::Detail(crate::tui::event::DetailModal::PermissionPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::SandboxEscalationPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::WebDomainPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::ExtensionToolPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::HookTrustPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::ApiKeyPrompt { .. })
                | ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt { .. })
                | ModalKind::Picker(crate::tui::event::PickerModal::AuthorizeProviderPicker { .. })
                | ModalKind::Picker(
                    crate::tui::event::PickerModal::UnauthorizeProviderPicker { .. }
                )
                | ModalKind::Confirm(crate::tui::event::ConfirmModal::Unauthorize { .. })
        )
    });

    let prefix = if needs_attention {
        "[!] ".to_string()
    } else if app.task_state.is_busy() {
        format!("{} ", theme::spinner_frame(app.animation_tick() / 2))
    } else if app.activity.notice == Some(crate::tui::attention::Attention::RunFinished) {
        "[done] ".to_string()
    } else {
        String::new()
    };

    match app.current_session_title() {
        Some(title) => format!("{prefix}bonsai · {}", single_line(&title)),
        None => format!("{prefix}bonsai"),
    }
}

/// Background discovery is independent of the agent's ready/busy state.
pub(crate) fn mcp_loading_span(app: &AppState) -> Span<'static> {
    Span::styled(
        format!(
            " · {} loading MCP ({})",
            theme::spinner_frame(app.animation_tick()),
            app.resources.mcp_loading
        ),
        theme::body(theme::palette().progress),
    )
}

#[cfg(test)]
mod tests {
    use crate::tui::event::{CoreAction, InputAction, ModalAction};

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::tui::event::{AppAction, UiEvent};

    #[tokio::test]
    async fn header_shows_cumulative_goal_time_and_state_without_losing_context() {
        let mut app = AppState::new("codex", "model".into(), "workspace".into(), None);
        app.session_goal = Some(
            crate::goal::GoalService::default()
                .set("Build the feature")
                .await
                .unwrap(),
        );
        app.activity.goal_elapsed = std::time::Duration::from_secs(3725);
        let text = header_line(&app, true, 120)
            .spans
            .into_iter()
            .map(|span| span.content.into_owned())
            .collect::<String>();
        assert!(text.contains("goal active · 1h 2m 5s"), "{text}");
        app.session_goal.as_mut().unwrap().state = crate::goal::GoalState::Paused;
        let text = header_line(&app, false, 120)
            .spans
            .into_iter()
            .map(|span| span.content.into_owned())
            .collect::<String>();
        assert!(text.contains("goal paused · 1h 2m 5s"), "{text}");
        app.clear_session_identity();
        assert!(app.session_goal.is_none());
        assert_eq!(app.activity.goal_elapsed, std::time::Duration::ZERO);
    }

    #[test]
    fn terminal_title_tracks_idle_and_consecutive_busy_frames() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "bonsai".to_string(),
            None,
        );
        app.session.summary = "Polish terminal title".to_string();

        assert_eq!(terminal_title(&app), "bonsai · Polish terminal title");

        app.task_state = crate::tui::event::TaskState::Running;
        app.tick = 0;
        assert_eq!(terminal_title(&app), "⠋ bonsai · Polish terminal title");

        app.tick = 2;
        assert_eq!(terminal_title(&app), "⠙ bonsai · Polish terminal title");
    }

    #[test]
    fn terminal_title_shows_a_finished_run_until_work_resumes() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "bonsai".to_string(),
            None,
        );
        app.session.summary = "Fix it".to_string();
        app.activity.notice = Some(crate::tui::attention::Attention::RunFinished);
        assert_eq!(terminal_title(&app), "[done] bonsai · Fix it");

        app.task_state = crate::tui::event::TaskState::Running;
        assert_eq!(terminal_title(&app), "⠋ bonsai · Fix it");
    }

    #[test]
    fn terminal_title_carries_no_control_characters() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "bonsai".to_string(),
            None,
        );
        for (summary, title) in [
            ("Fix\u{7}\u{1b}]52;c;cm0=\u{7} it", "bonsai · Fix it"),
            ("Fix\u{1b}\\\u{1b}[2Jit", "bonsai · Fixit"),
            ("Fix\u{9c}\u{9b}2J it", "bonsai · Fix2J it"),
            ("Fix\nthe\ttitle", "bonsai · Fix the title"),
        ] {
            app.session.summary = summary.to_string();
            assert_eq!(terminal_title(&app), title);
        }
    }

    #[test]
    fn reduced_motion_freezes_busy_terminal_title() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "bonsai".to_string(),
            None,
        );
        app.session.summary = "Accessible run".to_string();
        app.task_state = crate::tui::event::TaskState::Running;
        app.modes.reduced_motion = true;

        app.tick = 0;
        let first = terminal_title(&app);
        app.tick = 42;
        assert_eq!(terminal_title(&app), first);
        assert_eq!(first, "⠋ bonsai · Accessible run");
    }

    #[test]
    fn terminal_title_prioritizes_attention_over_busy_spinner() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "bonsai".to_string(),
            None,
        );
        app.session.summary = "Approve command".to_string();
        app.task_state = crate::tui::event::TaskState::Running;
        app.modal = Some(crate::tui::event::ModalKind::Detail(
            crate::tui::event::DetailModal::PermissionPrompt {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id: 1,
                command: "cargo test".to_string(),
                origin: None,
            },
        ));

        assert_eq!(terminal_title(&app), "[!] bonsai · Approve command");
    }

    #[test]
    fn blend_toward_dark_falls_back_to_dark_for_non_rgb() {
        use ratatui::style::Color;
        // RGB blend interpolates as usual.
        assert_eq!(
            blend_toward_dark(Color::Rgb(100, 100, 100), Color::Rgb(0, 0, 0), 50),
            Color::Rgb(50, 50, 50)
        );
        // Non-RGB (256-color-adapted) inputs can't blend — anchor on `dark`, not
        // `base`, so a foreground accent never lands as a background.
        assert_eq!(
            blend_toward_dark(Color::Indexed(200), Color::Indexed(233), 50),
            Color::Indexed(233)
        );
    }

    fn context_report(tokens: usize, budget: usize) -> crate::agent::ContextReport {
        use crate::agent::{ContextEntry, ContextRole};
        crate::agent::ContextReport {
            budget_tokens: budget,
            entries: vec![
                ContextEntry {
                    role: ContextRole::System,
                    tokens: tokens / 4,
                    text: "system".to_string(),
                },
                ContextEntry {
                    role: ContextRole::User,
                    tokens: tokens / 4,
                    text: "user".to_string(),
                },
                ContextEntry {
                    role: ContextRole::Assistant,
                    tokens: tokens / 4,
                    text: "assistant".to_string(),
                },
                ContextEntry {
                    role: ContextRole::Tool,
                    tokens: tokens.saturating_sub((tokens / 4) * 3),
                    text: "tool".to_string(),
                },
            ],
            last_prompt_tokens: Some(7_900),
            last_completion_tokens: Some(640),
            session_prompt_tokens: 12_500,
            session_completion_tokens: 1_200,
            ..Default::default()
        }
    }

    #[test]
    fn welcome_prioritizes_work_on_a_connected_narrow_terminal() {
        for (columns, rows) in [(49, 18), (75, 23)] {
            let mut app = crate::tui::test_utils::app();
            let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
            app.choices.has_authorized_provider = false;
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let setup = buffer_text(terminal.backend().buffer());
            assert!(setup.contains("/authorize"), "{setup}");
            assert!(!setup.contains("/sessions"), "{setup}");

            app.choices.has_authorized_provider = true;
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let ready = buffer_text(terminal.backend().buffer());
            for label in ["Describe a task", "/sessions", "/work", "/changes"] {
                assert!(
                    ready.contains(label),
                    "missing {label} at {columns}×{rows}\n{ready}"
                );
            }
            assert!(!ready.contains("/authorize"), "{ready}");
        }
    }

    fn buffer_text(buffer: &ratatui::buffer::Buffer) -> String {
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }

    /// Fills `app` with one of every transcript component kind, plus sidebar
    /// todos and a plan canvas, so rendering tests exercise populated state.
    fn populate_sample(app: &mut AppState) {
        use crate::diff::{DiffHunk, DiffLine, DiffLineKind, DiffStatus, FileDiff};
        use crate::todo::{TodoItem, TodoStatus};
        use crate::tui::app::{ToolActivity, ToolStatus, TranscriptItem};
        use crate::tui::event::{CommandOutputKind, UiError};
        use std::time::{Duration, Instant};

        let now = Instant::now();
        let started = now.checked_sub(Duration::from_millis(12)).unwrap_or(now);
        app.transcript.extend([
            TranscriptItem::CommandOutput {
                kind: CommandOutputKind::Status,
                text: "Sample data — nothing was sent to a model.".to_string(),
            },
            TranscriptItem::UserMessage {
                text: "Show me everything bonsai can render.".to_string(),
            },
            TranscriptItem::ReasoningSummary {
                text: "I will read a file, apply an edit, and summarize.".to_string(),
            },
            TranscriptItem::TodoUpdate {
                text: "Render the markdown showcase".to_string(),
            },
            TranscriptItem::ToolActivity(ToolActivity {
                id: "sample-read".to_string(),
                name: "read".to_string(),
                arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Succeeded,
                result: Some("120 lines read".to_string()),
                diff: None,
                started_at: started,
                finished_at: Some(now),
                timing: Default::default(),
            }),
            TranscriptItem::ToolActivity(ToolActivity {
                id: "sample-edit".to_string(),
                name: "edit".to_string(),
                arguments: r#"{"file_path":"src/lib.rs"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Succeeded,
                result: Some("Edited src/lib.rs (+2 / -1)".to_string()),
                diff: Some(Box::new(FileDiff {
                    path: "src/lib.rs".to_string(),
                    status: DiffStatus::Modified,
                    hunks: vec![DiffHunk {
                        old_start: 4,
                        new_start: 4,
                        lines: vec![
                            DiffLine {
                                kind: DiffLineKind::Context,
                                content: "fn main() {".to_string(),
                                old_line: Some(4),
                                new_line: Some(4),
                            },
                            DiffLine {
                                kind: DiffLineKind::Removed,
                                content: "    println!(\"hi\");".to_string(),
                                old_line: Some(5),
                                new_line: None,
                            },
                            DiffLine {
                                kind: DiffLineKind::Added,
                                content: "    println!(\"hello\");".to_string(),
                                old_line: None,
                                new_line: Some(5),
                            },
                        ],
                    }],
                    truncated: false,
                    old_size: Some(40),
                    new_size: 41,
                    added_lines: 2,
                    removed_lines: 1,
                    additional_files: Box::default(),
                    net: None,
                })),
                started_at: started,
                finished_at: Some(now),
                timing: Default::default(),
            }),
            TranscriptItem::ToolActivity(ToolActivity {
                id: "sample-bash".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo test"}"#.to_string(),
                delegated_model: None,
                tool_result: None,
                status: ToolStatus::Running,
                result: None,
                diff: None,
                started_at: now,
                finished_at: None,
                timing: Default::default(),
            }),
            TranscriptItem::Edit {
                text: "src/lib.rs — tweaked greeting (+2 / -1)".to_string(),
            },
            TranscriptItem::AssistantMessage {
                text: "# Sample\n\nPlain, **bold**, `code`, and a [link](https://ratatui.rs).\n\n\
                       - bullet one\n- bullet two\n\n| Col | Val |\n| --- | --- |\n| a | 1 |"
                    .to_string(),
            },
            TranscriptItem::Error {
                error: UiError::new(
                    "Provider error (sample)",
                    "429 Too Many Requests — retrying.",
                ),
            },
            TranscriptItem::CommandOutput {
                kind: CommandOutputKind::Error,
                text: "Unknown command.".to_string(),
            },
        ]);
        app.todo = vec![
            TodoItem {
                content: "Render the markdown showcase".to_string(),
                status: TodoStatus::Completed,
            },
            TodoItem {
                content: "Animate the running bash card".to_string(),
                status: TodoStatus::InProgress,
            },
            TodoItem {
                content: "Review the diff preview modal".to_string(),
                status: TodoStatus::Pending,
            },
        ];
        app.plan.edit().set_title("Sample plan");
        app.plan
            .edit()
            .set_section("Goal", "Exercise every plan renderer.");
        app.plan.edit().set_section(
            "Approach",
            "| Step | Area |\n| --- | --- |\n| 1 | view |\n| 2 | tests |",
        );
        app.plan.edit().add_task("Define the approach");
        app.plan.edit().add_task("Write the tests");
        app.plan.edit().check_task("Define the approach");
        app.activity.active_tools = vec![("bash".to_string(), Instant::now())];
        app.scroll_to_bottom_current();
    }

    #[test]
    fn renders_empty_tui() {
        let backend = TestBackend::new(100, 28);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );

        terminal
            .draw(|frame| draw(frame, &app))
            .expect("empty TUI should render");
    }

    #[test]
    fn header_renders_compact_session_and_chat_title() {
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            Some("master".to_string()),
        );
        app.set_session_identity(
            crate::storage::SessionId::from_raw(42),
            "workspace",
            "Polish resume picker",
        );

        terminal
            .draw(|frame| draw(frame, &app))
            .expect("TUI should render");

        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("✦ bonsai"));
        assert!(text.contains("#42 active"));
        assert!(text.contains("⌂"));
        assert!(text.contains("⎇ master"));
        assert!(text.contains("⏱"));
        assert!(
            text.contains("Chat · Polish resume picker"),
            "chat frame should carry the session title"
        );
    }

    #[test]
    fn header_workspace_badges_use_remaining_width() {
        let workspace = "workspace-with-a-descriptive-name";
        let branch = "feat/keep-the-whole-branch-name";
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            workspace.to_string(),
            Some(branch.to_string()),
        );
        app.set_session_identity(crate::storage::SessionId::from_raw(27), "", "");

        let text = header_line(&app, true, 120)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();

        assert!(text.contains(workspace), "{text}");
        assert!(text.contains(branch), "{text}");
    }

    #[test]
    fn header_renders_workspace_badges_in_plan_view() {
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            Some("main".to_string()),
        );
        app.set_session_identity(crate::storage::SessionId::from_raw(42), "", "");
        app.reduce(AppAction::Core(CoreAction::SetView(
            crate::tui::event::View::Plan,
        )));

        let line = header_line(&app, true, 100);
        let text = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();

        assert!(text.contains("✦ bonsai"));
        assert!(text.contains("#42"));
        assert!(text.contains("⌂ workspace"));
        assert!(text.contains("⎇ main"));
        assert!(text.contains("⏱"));

        let narrow_line = header_line(&app, true, 22);
        let narrow_text = narrow_line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();

        assert!(narrow_text.contains("✦ bonsai"), "{narrow_text}");
        assert!(narrow_text.contains("⎇ main"), "{narrow_text}");
        assert!(!narrow_text.contains("⌂"));
        assert!(spans_width(&narrow_line.spans) <= 22, "{narrow_text}");
    }

    #[test]
    fn transcript_frame_keeps_plain_chat_title_in_plan_view() {
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.reduce(AppAction::Core(CoreAction::SetView(
            crate::tui::event::View::Plan,
        )));

        terminal
            .draw(|frame| draw(frame, &app))
            .expect("plan view should render");

        let text = buffer_text(terminal.backend().buffer());
        assert!(text.contains("Chat"));
        assert!(
            !text.contains("Chat ·"),
            "plan view chat pane should not carry the session title"
        );
    }

    #[test]
    fn fresh_tui_focuses_input_with_cursor_on_the_prompt() {
        let backend = TestBackend::new(100, 28);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );

        terminal
            .draw(|frame| draw(frame, &app))
            .expect("empty TUI should render");

        let area = terminal.backend().buffer().area;
        let regions = crate::tui::layout::split(area, crate::agent::PersonaView::Todo);
        assert!(regions.show_input, "input must be visible on a fresh start");

        let buffer = terminal.backend().buffer();
        let mut first_prompt: Option<(u16, u16)> = None;
        for y in regions.input.y..regions.input.y + regions.input.height {
            for x in regions.input.x..regions.input.x + regions.input.width {
                if buffer[(x, y)].symbol() == ">" {
                    first_prompt = Some((x, y));
                    break;
                }
            }
            if first_prompt.is_some() {
                break;
            }
        }
        let (prompt_x, prompt_y) = first_prompt.expect("input should render a '>' prompt");

        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!(
            cursor.x,
            prompt_x + 2,
            "terminal cursor should sit just past the prompt on start (cursor={cursor:?}, prompt=({prompt_x},{prompt_y}))"
        );
        assert_eq!(
            cursor.y, prompt_y,
            "terminal cursor should be on the input's first line (cursor={cursor:?}, prompt=({prompt_x},{prompt_y}))"
        );
    }

    #[test]
    fn typing_lands_in_the_visible_input() {
        let backend = TestBackend::new(100, 28);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );

        app.reduce(AppAction::Input(InputAction::InputChar('h')));
        app.reduce(AppAction::Input(InputAction::InputChar('i')));

        terminal
            .draw(|frame| draw(frame, &app))
            .expect("typed TUI should render");

        let area = terminal.backend().buffer().area;
        let regions = crate::tui::layout::split(area, crate::agent::PersonaView::Todo);
        let buffer = terminal.backend().buffer();
        let body_row = regions.input.y + 1;
        let mut rendered = String::new();
        for x in regions.input.x..regions.input.x + regions.input.width {
            rendered.push_str(buffer[(x, body_row)].symbol());
        }
        assert!(
            rendered.contains("> hi"),
            "typed text should appear in the input body, got {rendered:?}"
        );
    }

    #[test]
    fn exact_wrap_boundary_keeps_cursor_inside_input_body() {
        let backend = TestBackend::new(80, 20);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        let regions = crate::tui::layout::split(
            terminal.backend().buffer().area,
            crate::agent::PersonaView::Todo,
        );
        let content_width = crate::tui::widgets::input::body_content_width(regions.input) as usize;
        for _ in 0..content_width {
            app.reduce(AppAction::Input(InputAction::InputChar('a')));
        }

        terminal
            .draw(|frame| draw(frame, &app))
            .expect("wrapped input should render");

        let cursor = terminal.get_cursor_position().unwrap();
        let input_body_y = regions.input.y + 1;
        let continuation_y = input_body_y + 1;
        assert_eq!(
            cursor.y, continuation_y,
            "cursor at an exact wrap boundary must stay in the body, not the helper row"
        );

        let buffer = terminal.backend().buffer();
        let mut body_row = String::new();
        for x in regions.input.x..regions.input.x + regions.input.width {
            body_row.push_str(buffer[(x, continuation_y)].symbol());
        }
        assert!(
            body_row.contains("  "),
            "body should render the empty continuation prompt, got {body_row:?}"
        );
    }

    #[test]
    fn renders_populated_tui() {
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.reduce(AppAction::Input(InputAction::SubmitInput(
            "hello".to_string(),
        )));
        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Thinking(
            "planning".to_string(),
        ))));
        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::AssistantDelta(
            "hi".to_string(),
        ))));

        terminal
            .draw(|frame| draw(frame, &app))
            .expect("populated TUI should render");
    }

    #[test]
    fn renders_command_completion_popover() {
        let backend = TestBackend::new(120, 24);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.focus = crate::tui::event::Focus::Input;
        app.reduce(AppAction::Input(InputAction::InputChar('/')));
        terminal
            .draw(|frame| draw(frame, &app))
            .expect("composer with completion popover should render");

        let buffer = terminal.backend().buffer();
        let mut rendered = String::new();
        for y in buffer.area.y..buffer.area.y + buffer.area.height {
            for x in buffer.area.x..buffer.area.x + buffer.area.width {
                rendered.push_str(buffer[(x, y)].symbol());
            }
            rendered.push('\n');
        }

        assert!(
            rendered.contains("Tab to accept"),
            "completion popover frame should be visible, got {rendered:?}"
        );
        for command in ["/help", "/new", "/model", "/settings", "/finish"] {
            assert!(
                rendered.contains(command),
                "a lone slash should show {command}, got {rendered:?}"
            );
        }
        for command in ["/authorize", "/bonsai", "/yolo", "/wizard"] {
            assert!(
                !rendered.contains(command),
                "{command} should wait until something is typed, got {rendered:?}"
            );
        }
    }

    #[test]
    fn a_popup_keeps_the_welcome_tree_and_fades_what_is_behind_it() {
        let _guard = theme::TEST_LOCK.blocking_lock();
        let area = Rect::new(0, 0, 120, 36);
        let draw_with = |modal| {
            let mut app = AppState::new("codex", "m".to_string(), "bonsai".to_string(), None);
            app.modal = modal;
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            terminal.backend().buffer().clone()
        };
        let plain = draw_with(None);
        let mode = draw_with(Some(crate::tui::event::ModalKind::Picker(
            crate::tui::event::PickerModal::ModePicker {
                rows: Vec::new(),
                cursor: 0,
            },
        )));
        let theme_picker = draw_with(Some(crate::tui::event::ModalKind::Picker(
            crate::tui::event::PickerModal::ThemePicker {
                cursor: 0,
                original_theme: "forest".to_string(),
            },
        )));
        // The welcome title, left of and above every dialog.
        let title = (4..20)
            .map(|x| (x, 3))
            .find(|at| plain[*at].symbol() == "W")
            .expect("welcome title");
        assert_ne!(mode[title].fg, plain[title].fg, "the chat fades");
        assert_eq!(theme_picker[title].fg, plain[title].fg, "previews do not");
        for at in [(2, 0), (4, area.height - 1)] {
            assert_eq!(mode[at], plain[at], "status rows stay as they are");
        }
        let right = |buffer: &ratatui::buffer::Buffer| {
            (0..8)
                .flat_map(|y| (80..120).map(move |x| (x, y)))
                .map(|at| buffer[at].symbol().to_owned())
                .collect::<String>()
        };
        assert_eq!(right(&mode), right(&plain), "the tree panel is unchanged");
        assert!(right(&mode).contains("Bonsai"));
    }

    #[test]
    fn renders_context_modal() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        use crate::agent::{
            ContextEntry, ContextInclusion, ContextNode, ContextNodeKind, ContextRole,
            ContextUsageReconciliation,
        };
        use crate::provider::{EstimateConfidence, TokenCounterKind};
        let report = crate::agent::ContextReport {
            budget_tokens: 120_000,
            entries: vec![
                ContextEntry {
                    role: ContextRole::System,
                    tokens: 2_000,
                    text: "You are a coding agent.\n\n# Project context\n- cwd: /repo".to_string(),
                },
                ContextEntry {
                    role: ContextRole::User,
                    tokens: 500,
                    text: "fix the bug in main.rs".to_string(),
                },
                ContextEntry {
                    role: ContextRole::Tool,
                    tokens: 5_000,
                    text: "file contents…".to_string(),
                },
            ],
            ledger: vec![
                ContextNode {
                    id: "tool-output-row".into(),
                    kind: ContextNodeKind::ToolsRoot,
                    inclusion: ContextInclusion::Included,
                    role: Some(ContextRole::Tool),
                    label: "Tool output row".to_string(),
                    tokens: 5_000,
                    chars: 4_000,
                    bytes: 4_000,
                    source: TokenCounterKind::Tiktoken,
                    confidence: EstimateConfidence::High,
                    preview: String::new(),
                    sources: Vec::new(),
                    children: Vec::new(),
                },
                ContextNode {
                    id: "tiktoken-row".into(),
                    kind: ContextNodeKind::ChatMessage,
                    inclusion: ContextInclusion::Included,
                    role: Some(ContextRole::User),
                    label: "Tiktoken row".to_string(),
                    tokens: 123,
                    chars: 456,
                    bytes: 789,
                    source: TokenCounterKind::Tiktoken,
                    confidence: EstimateConfidence::High,
                    preview: String::new(),
                    sources: Vec::new(),
                    children: Vec::new(),
                },
            ],
            estimate_source: TokenCounterKind::Tiktoken,
            estimate_confidence: EstimateConfidence::High,
            reconciliation: Some(ContextUsageReconciliation {
                estimated_prompt_tokens: 7_800,
                actual_prompt_tokens: 7_900,
                actual_completion_tokens: 640,
                provider_delta_tokens: 100,
                estimate_source: TokenCounterKind::Tiktoken,
                estimate_confidence: EstimateConfidence::High,
            }),
            last_prompt_tokens: Some(7_900),
            last_completion_tokens: Some(640),
            last_input_cache: Some(crate::provider::InputCacheUsage::new(1_975, 0, 7_900)),
            session_prompt_tokens: 12_500,
            session_completion_tokens: 1_200,
            session_input_cache: Some(crate::provider::InputCacheUsage::new(3_000, 500, 12_500)),
            ..Default::default()
        };
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            crate::tui::event::ModalKind::Detail(crate::tui::event::DetailModal::context(report)),
        )));
        app.inspector_mut().unwrap().state.view_mode = crate::tui::app::ContextViewMode::Ledger;
        terminal
            .draw(|frame| draw(frame, &app))
            .expect("context modal should render");

        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("cache 25.0%"),
            "/ctx should render last-turn input cache hit rate"
        );
        assert!(
            !text.contains("session total"),
            "session totals moved to the Turns view; the header stays slim"
        );
        assert!(
            text.contains("tool result 5k"),
            "/ctx should attribute tool-output context separately, got {text:?}"
        );
        assert!(text.contains("123 tok"), "/ctx should keep token counts");
        assert!(
            text.contains("est tiktoken/high"),
            "/ctx should surface the estimate source and confidence"
        );
        assert!(!text.contains("chars"), "/ctx should hide character counts");
        assert!(!text.contains("bytes"), "/ctx should hide byte counts");
    }

    #[test]
    fn renders_context_modal_cache_unavailable() {
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        let report = crate::agent::ContextReport {
            budget_tokens: 120_000,
            last_prompt_tokens: Some(100),
            last_completion_tokens: Some(20),
            session_prompt_tokens: 100,
            session_completion_tokens: 20,
            ..Default::default()
        };
        app.reduce(AppAction::Modal(ModalAction::OpenModal(
            crate::tui::event::ModalKind::Detail(crate::tui::event::DetailModal::context(report)),
        )));
        app.inspector_mut().unwrap().state.view_mode = crate::tui::app::ContextViewMode::Ledger;
        terminal
            .draw(|frame| draw(frame, &app))
            .expect("context modal should render");

        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("cache n/a"),
            "/ctx should render unavailable input cache metrics"
        );
    }

    #[test]
    fn header_chip_is_the_only_context_readout_when_sidebar_is_visible() {
        // The dedicated CONTEXT sidebar card is gone: context now lives solely
        // in the always-visible header chip, in both views, so the readout no
        // longer jumps location when the sidebar appears or you switch views.
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new("codex", "gpt-5.5".to_string(), "bonsai".to_string(), None);
        app.latest_context_report = Some(context_report(102_000, 120_000));

        terminal
            .draw(|frame| draw(frame, &app))
            .expect("context header chip should render");

        let text = buffer_text(terminal.backend().buffer());
        assert!(
            !text.contains("CONTEXT"),
            "the standalone CONTEXT sidebar card should no longer render"
        );
        assert!(
            text.contains("ctx 85%"),
            "header chip should carry the context percentage even with the sidebar visible"
        );
        assert!(
            text.contains("╭Bonsai"),
            "the welcome tree should own the full sidebar"
        );
    }

    #[test]
    fn renders_header_context_chip_when_sidebar_is_hidden() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new("codex", "gpt-5.5".to_string(), "bonsai".to_string(), None);
        app.latest_context_report = Some(context_report(84_000, 120_000));

        terminal
            .draw(|frame| draw(frame, &app))
            .expect("header context chip should render");

        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("ctx 70%"),
            "header chip should render, got {text:?}"
        );
        assert!(!text.contains("CONTEXT"), "sidebar card should be hidden");
    }

    #[test]
    fn header_drops_chip_details_before_workspace_badges() {
        let mut app = AppState::new("codex", "gpt-5.5".to_string(), "bonsai".to_string(), None);
        app.workspace.cwd = "/home/dev/proj".to_string();
        app.workspace.branch = Some("feature/header".to_string());
        app.latest_context_report = Some(context_report(84_000, 120_000));
        let text: String = header_line(&app, true, 80)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains("feature/header"), "{text:?}");
        assert!(text.contains("proj"), "{text:?}");
        assert!(text.contains("ctx 70%"), "{text:?}");
        assert!(text.chars().count() <= 80, "{text:?}");
    }

    #[test]
    fn wide_context_chip_label_includes_unknown_cost() {
        let report = context_report(84_000, 120_000);

        let label = context_chip_label(&report, 130);

        assert!(
            label.contains("cost n/a"),
            "wide context chip should render unknown pricing as unavailable"
        );
    }

    #[test]
    fn renders_populated_transcript() {
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        populate_sample(&mut app);
        terminal
            .draw(|frame| draw(frame, &app))
            .expect("populated content should render");
    }

    #[test]
    fn jump_to_latest_pill_appears_only_when_scrolled_up() {
        use crate::tui::app::TranscriptItem;

        let backend = TestBackend::new(160, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        for i in 0..60 {
            app.transcript.push(TranscriptItem::AssistantMessage {
                text: format!("reply number {i}"),
            });
        }

        // Caught up at the bottom (the default): no pill.
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        assert!(
            !buffer_text(terminal.backend().buffer()).contains("Ctrl+End"),
            "the jump-to-latest pill must stay hidden while auto-following the bottom"
        );

        // Scroll up: the pill appears with a count of the unseen replies.
        app.scroll.transcript_autoscroll = false;
        app.scroll.transcript_scroll = 0;
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("new messages") && text.contains("Ctrl+End"),
            "scrolling up should surface the jump-to-latest pill, got:\n{text}"
        );
        // The pill sits in the frame's bottom border, not over a chat row.
        let pill_row = text
            .lines()
            .find(|row| row.contains("Ctrl+End"))
            .expect("pill row");
        assert!(
            pill_row.contains('╰') || pill_row.contains('└') || pill_row.contains('─'),
            "the pill should share the border row: {pill_row:?}"
        );
        assert!(
            !pill_row.contains("reply number"),
            "the pill must not cover chat text: {pill_row:?}"
        );
    }

    #[test]
    fn renders_plan_view_with_sample_canvas() {
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        populate_sample(&mut app);
        app.reduce(AppAction::Core(CoreAction::SetView(
            crate::tui::event::View::Plan,
        )));
        terminal
            .draw(|frame| draw(frame, &app))
            .expect("plan view should render");

        let buffer = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("Chat"), "chat pane should render its frame");
        assert!(text.contains("Plan ·"), "canvas frame should render");
        assert!(
            text.contains("Define the approach") && text.contains("Write the tests"),
            "plan view should surface sample plan content"
        );
    }

    #[test]
    fn visual_smoke_dump() {
        // Renders the sample showcase and dumps it for manual inspection:
        //   cargo test visual_smoke_dump -- --nocapture
        let backend = TestBackend::new(130, 90);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.3-codex".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        populate_sample(&mut app);
        app.task_state = crate::tui::event::TaskState::Running;
        app.tick = 3;
        terminal
            .draw(|frame| draw(frame, &app))
            .expect("sample TUI should render");
        let buffer = terminal.backend().buffer().clone();
        for y in 0..buffer.area.height {
            let mut line = String::new();
            for x in 0..buffer.area.width {
                line.push_str(buffer[(x, y)].symbol());
            }
            eprintln!("|{line}|");
        }
    }

    #[test]
    fn chrome_rows_have_no_stray_background_chips() {
        let _theme_guard = theme::TEST_LOCK.blocking_lock();
        // Row 0 is the whole header now. It sits on the canvas background;
        // only the status pill may chip with panel_dark. Anything else is a
        // leaked span background (the old "black boxes" bug). There is no tab
        // row anymore — the agent switch moved to the composer footer.
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        populate_sample(&mut app);
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();

        let palette = theme::palette();
        for x in 0..buffer.area.width {
            let bg = buffer[(x, 0)].bg;
            assert!(
                bg == palette.bg || bg == palette.panel_dark,
                "row 0 cell {x} leaked background {bg:?}"
            );
        }
    }

    #[test]
    fn header_drops_status_pill_when_composer_is_visible() {
        let _theme_guard = theme::TEST_LOCK.blocking_lock();
        // On a terminal tall enough to show the input, the status pill lives in
        // the composer's helper row — the header should stay on the base
        // canvas background with no panel_dark chip in row 0.
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.task_state = crate::tui::event::TaskState::Running;
        app.activity.phase = Some("Running read".to_string());
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();

        let palette = theme::palette();
        for x in 0..buffer.area.width {
            let bg = buffer[(x, 0)].bg;
            assert_ne!(
                bg, palette.panel_dark,
                "row 0 must not carry the status pill background when composer is visible"
            );
        }
    }

    #[test]
    fn composer_meta_line_uses_dot_agent_model_without_provider_or_phase() {
        // The status row above the input should read: <dot> · Agent · <model>,
        // with no provider, labeled pill, spinner word, or busy phase text.
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "opencode-zen",
            "opencode-zen/big-pickle".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.task_state = crate::tui::event::TaskState::Running;
        app.activity.phase = Some("Running read".to_string());
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();

        // The composer lives in the lower half; scan every row for the new
        // sequence. The previous text (" ● ready " / " running ") must not
        // appear anywhere in the rendered frame.
        let mut combined = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                combined.push(buffer[(x, y)].symbol().chars().next().unwrap_or(' '));
            }
            combined.push('\n');
        }
        assert!(
            !combined.contains("ready"),
            "meta line should no longer carry the `ready` pill label"
        );
        assert!(
            !combined.contains(" running "),
            "meta line should no longer carry the labeled `running` pill"
        );
        // The expected order: dot · Coding · model (the default persona name).
        // `·` may be styled with a different fg color, so we look for each
        // substring independently rather than the joined sequence.
        for needle in ["Coding", "big-pickle"] {
            assert!(
                combined.contains(needle),
                "meta line should contain `{needle}` (combined buffer did not)"
            );
        }
        assert!(
            !combined.contains("opencode-zen"),
            "composer footer should not show the provider name"
        );
        assert!(
            !combined.contains("opencode-zen/big-pickle"),
            "composer footer should use the short model name"
        );
        // The busy phase is the only live cue for what a run is doing while
        // its answer is still being generated, so the footer names it.
        assert!(
            combined.contains("Running read"),
            "composer footer should show the current busy phase"
        );
    }

    #[test]
    fn composer_meta_line_shows_the_work_mode() {
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        for mode in [WorkMode::Smol, WorkMode::Tiny, WorkMode::Pure] {
            app.modes.work_modes.enter(mode);
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let buffer = terminal.backend().buffer().clone();
            assert!(buffer_text(&buffer).contains(mode.as_str()));
        }
    }

    #[test]
    fn active_model_authorization_warning_is_visible_on_short_terminals() {
        let mut app = AppState::new("opencode", "a-long-model-name".into(), ".".into(), None);
        app.choices.provider_choices = crate::tui::test_utils::provider_options();
        app.choices.provider_choices[0].authorized = true;

        for height in [8, 12] {
            let mut terminal = Terminal::new(TestBackend::new(50, height)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let text = buffer_text(terminal.backend().buffer());
            assert!(text.contains(UNAUTHORIZED_MODEL_LABEL), "{text}");
            if height == 12 {
                assert!(text.contains("/model"), "{text}");
            }
        }

        let mut terminal = Terminal::new(TestBackend::new(50, 12)).unwrap();
        app.provider = "anthropic".into();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        assert!(!buffer_text(terminal.backend().buffer()).contains(UNAUTHORIZED_MODEL_LABEL));
    }

    #[test]
    fn composer_meta_line_shows_select_marker_only_when_capture_is_off() {
        let render = |mouse_capture: bool| {
            let backend = TestBackend::new(130, 40);
            let mut terminal = Terminal::new(backend).expect("test backend should initialize");
            let mut app = AppState::new(
                "codex",
                "gpt-5.5".to_string(),
                "bonsai".to_string(),
                Some("master".to_string()),
            );
            app.modes.mouse_capture = mouse_capture;
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            buffer_text(&terminal.backend().buffer().clone())
        };

        assert!(
            !render(true).contains("select"),
            "no select marker while capture is on"
        );
        assert!(
            render(false).contains("select"),
            "select marker appears when capture is released"
        );
    }

    #[test]
    fn composer_meta_line_shows_serenity_marker() {
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.modes.serenity_mode = true;

        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();

        assert!(buffer_text(&buffer).contains("serenity"));
    }

    #[test]
    fn composer_meta_line_shows_shutdown_notice() {
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.notices.shutdown = Some("Ctrl+C again to exit".to_string());

        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();

        assert!(buffer_text(&buffer).contains("Ctrl+C again to exit"));
    }

    #[test]
    fn composer_meta_line_shows_update_notice_instead_of_version() {
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.notices.update = Some("updated to v9.9.9 — restart to apply".to_string());

        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();

        let text = buffer_text(&buffer);
        assert!(text.contains("updated to v9.9.9"));
        assert!(!text.contains(concat!("v", env!("CARGO_PKG_VERSION"))));
    }

    #[test]
    fn steering_message_renders_in_transcript_without_composer_footer_summary() {
        let backend = TestBackend::new(130, 40);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new("codex", "gpt-5.5".to_string(), "bonsai".to_string(), None);
        app.task_state = crate::tui::event::TaskState::Running;
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 1,
                text: "follow-up instruction".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: crate::agent::AgentMode::Coding,
            },
        )));

        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let mut combined = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                combined.push(buffer[(x, y)].symbol().chars().next().unwrap_or(' '));
            }
            combined.push('\n');
        }

        assert!(
            combined.contains("steer"),
            "pending transcript block should be labeled steer"
        );
        assert!(
            !combined.contains("steer: follow-up instruction"),
            "the visible transcript row should not be duplicated in the composer footer"
        );
    }

    #[test]
    fn header_keeps_status_pill_when_composer_is_hidden() {
        let _theme_guard = theme::TEST_LOCK.blocking_lock();
        // On a short terminal where the input is hidden, the status pill falls
        // back to the header so it stays visible.
        let backend = TestBackend::new(130, 8);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.task_state = crate::tui::event::TaskState::Running;
        app.activity.phase = Some("Running read".to_string());
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();

        let palette = theme::palette();
        let header_has_pill =
            (0..buffer.area.width).any(|x| buffer[(x, 0)].bg == palette.panel_dark);
        assert!(
            header_has_pill,
            "row 0 should carry the status pill background when composer is hidden"
        );
    }

    #[test]
    fn header_status_pill_includes_auto_accept_when_composer_is_hidden() {
        let _theme_guard = theme::TEST_LOCK.blocking_lock();
        let backend = TestBackend::new(130, 8);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.modes.approval_level = crate::tool::ApprovalLevel::AutoAccept;

        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let header = (0..buffer.area.width)
            .map(|x| buffer[(x, 0)].symbol())
            .collect::<String>();
        let policy_cell_is_amber = (0..buffer.area.width)
            .any(|x| buffer[(x, 0)].symbol() == "a" && buffer[(x, 0)].fg == theme::palette().todo);

        assert!(header.contains("auto-accept"));
        assert!(
            policy_cell_is_amber,
            "auto-accept header pill should use the caution (todo) color"
        );
    }

    #[test]
    fn header_status_pill_includes_serenity_when_composer_is_hidden() {
        let _theme_guard = theme::TEST_LOCK.blocking_lock();
        let backend = TestBackend::new(130, 8);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.modes.serenity_mode = true;

        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let header = (0..buffer.area.width)
            .map(|x| buffer[(x, 0)].symbol())
            .collect::<String>();

        assert!(header.contains("serenity"));
    }

    #[test]
    fn header_status_pill_shows_shutdown_notice_when_composer_is_hidden() {
        let backend = TestBackend::new(130, 8);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.notices.shutdown = Some("Ctrl+C again to exit".to_string());

        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let header = (0..buffer.area.width)
            .map(|x| buffer[(x, 0)].symbol())
            .collect::<String>();

        assert!(header.contains("Ctrl+C again to exit"));
    }

    #[test]
    fn session_save_card_keeps_its_heading_and_recovery_command_at_40_columns() {
        let mut app = AppState::new("codex", "test".into(), "project".into(), None);
        let error = crate::tui::event::UiError::session_save_failed();
        let title = error.title.clone();
        app.transcript
            .push(crate::tui::app::TranscriptItem::Error { error });
        let mut terminal = Terminal::new(TestBackend::new(40, 16)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let screen = buffer_text(terminal.backend().buffer());
        assert!(screen.contains(&title), "{screen}");
        assert!(screen.contains("/doctor"), "{screen}");
    }

    #[test]
    fn header_status_pill_shows_session_toast_when_composer_is_hidden() {
        let backend = TestBackend::new(130, 8);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "gpt-5.5".to_string(),
            "bonsai".to_string(),
            Some("master".to_string()),
        );
        app.set_session_toast("Resumed session #42.");

        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let header = (0..buffer.area.width)
            .map(|x| buffer[(x, 0)].symbol())
            .collect::<String>();

        assert!(header.contains("Resumed session #42."));
    }

    #[test]
    fn frames_carry_view_identity_colors() {
        let _theme_guard = theme::TEST_LOCK.blocking_lock();
        use ratatui::layout::Rect;

        let area = Rect::new(0, 0, 130, 40);
        let backend = TestBackend::new(area.width, area.height);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        populate_sample(&mut app);

        // Agent view: blue transcript frame.
        let regions = crate::tui::layout::split(area, crate::agent::PersonaView::Todo);
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let corner = terminal.backend().buffer()[(regions.main.x, regions.main.y)].clone();
        assert!(
            corner.fg == theme::palette().agent_border
                || corner.fg == theme::palette().agent_accent,
            "agent view frame should be blue, got {:?}",
            corner.fg
        );

        // Plan view: yellow chat and canvas frames.
        app.reduce(AppAction::Core(CoreAction::SetView(
            crate::tui::event::View::Plan,
        )));
        let regions = crate::tui::layout::split(area, crate::agent::PersonaView::Canvas);
        let plan = regions.plan.expect("plan view should have a canvas");
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        for (x, y, label) in [
            (regions.main.x, regions.main.y, "chat"),
            (plan.x, plan.y, "canvas"),
        ] {
            let cell = buffer[(x, y)].clone();
            assert!(
                cell.fg == theme::palette().plan_border || cell.fg == theme::palette().plan_accent,
                "plan view {label} frame should be yellow, got {:?}",
                cell.fg
            );
        }
    }

    #[test]
    fn renders_completion_popover() {
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.focus = crate::tui::event::Focus::Input;
        app.reduce(AppAction::Input(InputAction::InputChar('/')));
        app.reduce(AppAction::Input(InputAction::InputChar('h')));
        app.reduce(AppAction::Input(InputAction::InputChar('e')));
        terminal
            .draw(|frame| draw(frame, &app))
            .expect("completion popover should render");
    }
}

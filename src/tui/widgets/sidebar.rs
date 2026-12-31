use super::text::{FileLabels, wrap_text};
use std::borrow::Cow;
use unicode_width::UnicodeWidthStr;

use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, ScrollbarOrientation, ScrollbarState};

use self::Link::Open;
use crate::todo::{TodoItem, TodoStatus};
use crate::tui::app::AppState;
use crate::tui::event::{AppAction, Focus, InputAction, ScrollAction};
use crate::tui::inspect::{Section, Start};
use crate::tui::keymap::bindings::KeyAction;
use crate::tui::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Link {
    Open(Start),
    DraftNextStep,
}

impl From<Link> for AppAction {
    fn from(link: Link) -> Self {
        match link {
            Open(start) => crate::tui::inspect::Action::Open(start).into(),
            Link::DraftNextStep => Self::Input(InputAction::DraftNextStep),
        }
    }
}

// A file's rank can change between keypresses when another edit arrives.
// Keep the full path, never a clipped label or an index into an old list.
#[derive(PartialEq, Eq)]
enum Anchor {
    File(String),
    MoreFiles,
    Action(Link),
}

#[derive(Default)]
pub(crate) struct Navigation {
    area: Rect,
    max: u16,
    selected: Option<Anchor>,
    jump: Option<String>,
}

type Fact = (Line<'static>, Link);

impl Navigation {
    pub(crate) fn clear(&mut self) {
        self.selected = None;
    }

    /// A review may temporarily occupy the entire terminal. Drop stale hit
    /// boxes immediately and validate the saved anchor when the panel returns.
    pub(crate) fn hide(&mut self, returning: bool) {
        let selected = if returning {
            self.selected.take()
        } else {
            None
        };
        *self = Self {
            selected,
            ..Self::default()
        };
    }

    pub(crate) fn handles_arrow(&self, scroll: u16, down: bool) -> bool {
        !self.area.is_empty() && (self.selected.is_some() || (down && scroll >= self.max))
    }

    fn row(&self, app: &AppState, facts: &[Fact]) -> Option<usize> {
        let target = match self.selected.as_ref()? {
            Anchor::Action(link) => *link,
            Anchor::File(path) => {
                let rank = app
                    .transcript
                    .changed_files()
                    .keys()
                    .take(facts.len())
                    .position(|p| p == path)?;
                Open(Start::File(rank))
            }
            Anchor::MoreFiles => {
                return facts.iter().enumerate().skip(1).find_map(|(i, (_, link))| {
                    (*link == Open(Start::Section(Section::Files))).then_some(i)
                });
            }
        };
        facts.iter().position(|(_, link)| *link == target)
    }
}

pub(crate) fn step_link(app: &mut AppState, down: bool) {
    let nav = &app.scroll.sidebar_nav;
    let facts = checklist_facts(app, nav.area);
    let current = nav.row(app, &facts);
    // A wrapped check summary is one action, even across several lines.
    let index = match current {
        None => 0,
        Some(i) if down => (i + 1..facts.len())
            .find(|&j| facts[j].1 != facts[i].1)
            .unwrap_or(i),
        Some(0) if nav.max > 0 => return app.scroll.sidebar_nav.clear(),
        Some(i) => i.saturating_sub(1),
    };
    let Some((_, link)) = facts.get(index) else {
        return;
    };
    app.scroll.sidebar_nav.selected = match *link {
        Open(Start::File(rank)) => app
            .transcript
            .changed_files()
            .keys()
            .nth(rank)
            .cloned()
            .map(Anchor::File),
        Open(Start::Section(Section::Files)) if index > 0 => Some(Anchor::MoreFiles),
        other => Some(Anchor::Action(other)),
    };
}

/// The label and its hit box share the same width, even on a short terminal.
/// A selected file or shortcut always owns Enter until the selection clears.
pub(crate) fn task_jump(app: &AppState, area: Rect) -> Option<(Rect, String)> {
    let nav = &app.scroll.sidebar_nav;
    if nav.area != area || area.height < 3 || nav.selected.is_some() {
        return None;
    }
    let label = nav.jump.as_ref()?;
    let key = if app.focus == Focus::Todo {
        "Enter "
    } else {
        ""
    };
    let text = format!(" {key}{label} ");
    if text.width() > usize::from(area.width.saturating_sub(2)) {
        return None;
    }
    Some((
        Rect::new(area.x + 1, area.bottom() - 1, text.width() as u16, 1),
        text,
    ))
}

pub(crate) fn enter_action(app: &AppState) -> Option<AppAction> {
    if app.scroll.sidebar_nav.selected.is_some() {
        return selected_link(app).map(Into::into);
    }
    task_jump(app, app.scroll.sidebar_nav.area)?;
    Some(AppAction::Scroll(ScrollAction::FollowSidebar))
}

pub(crate) fn selected_link(app: &AppState) -> Option<Link> {
    let nav = &app.scroll.sidebar_nav;
    nav.selected.as_ref()?;
    let facts = checklist_facts(app, nav.area);
    Some(facts[nav.row(app, &facts)?].1)
}

// Hide even a historical report after the next turn or transcript change.
fn reported_check(app: &AppState) -> Option<&'static str> {
    let (session, revision, summary) = app.activity.reported_check?;
    (session == app.session.id && revision == app.transcript.revision()).then_some(summary)
}

fn has_facts(app: &AppState) -> bool {
    reported_check(app).is_some()
        || !app.queue.queued_inputs.is_empty()
        || app.background_tasks.iter().any(|t| !t.status.is_finished())
        || !app.transcript.changed_files().is_empty()
}

pub(crate) fn has_content(app: &AppState) -> bool {
    (!app.modes.screen_reader_mode
        && app.transcript.is_empty()
        && app.modal_ui.hidden_questions.is_empty())
        || !sidebar_todo_items(app).is_empty()
        || (!app.plan.phases.is_empty() && !work_finished_earlier(app))
        || has_facts(app)
}

pub(crate) fn next_item(tasks: &[TodoItem]) -> Option<usize> {
    tasks
        .iter()
        .position(|t| t.status == TodoStatus::InProgress)
        .or_else(|| tasks.iter().position(|t| t.status == TodoStatus::Pending))
}

pub(crate) fn next_task(app: &AppState) -> Option<String> {
    let tasks = sidebar_todo_items(app);
    let task = &tasks[next_item(&tasks)?];
    Some(
        task.content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

pub fn render(f: &mut Frame, area: Rect, app: &AppState) {
    render_todo(f, area, app);
}

pub(crate) fn optional_cost_micros(cost_micros: Option<u64>) -> String {
    cost_micros
        .map(format_cost_micros)
        .unwrap_or_else(|| "n/a".to_string())
}

pub(crate) fn format_cost_micros(cost_micros: u64) -> String {
    if cost_micros == 0 {
        return "$0".to_string();
    }
    let dollars = cost_micros as f64 / 1_000_000.0;
    if cost_micros >= 1_000_000 {
        format!("${dollars:.2}")
    } else if cost_micros >= 1_000 {
        format!("${dollars:.4}")
    } else {
        format!("${dollars:.6}")
    }
}

fn render_todo(f: &mut Frame, area: Rect, app: &AppState) {
    if sidebar_bonsai_active(app) {
        render_bonsai_todo(f, area, app);
        return;
    }
    let focused = matches!(app.focus, Focus::Todo);
    let mut title = todo_panel_title(app);
    let tasks = sidebar_todo_items(app);
    if !tasks.is_empty() && app.plan.phases.len() <= 1 {
        let done = tasks
            .iter()
            .filter(|t| t.status == TodoStatus::Completed)
            .count();
        title = format!("Tasks · {done}/{}", tasks.len());
    }
    let facts = checklist_facts(app, area);
    let selected = app.scroll.sidebar_nav.row(app, &facts);
    let mut frame = theme::frame(title, focused);
    if let Some((button, text)) = task_jump(app, area) {
        let mut footer = vec![Span::styled(text, theme::label(theme::palette().todo))];
        if focused {
            let mut hints = Vec::new();
            if !facts.is_empty() {
                let key = if app.scroll.sidebar_scroll < app.scroll.sidebar_nav.max {
                    "End then Down"
                } else {
                    "Down"
                };
                hints.push((key, "links"));
            }
            hints.push(("Esc", "input"));
            let room = usize::from(area.width.saturating_sub(4 + button.width));
            let hint = super::key_hints::text(&hints, room);
            footer.push(Span::styled(format!(" {hint} "), theme::muted()));
        }
        frame = frame.title_bottom(Line::from(footer));
    } else if focused && !facts.is_empty() {
        let hints: &[(&str, &str)] = match selected.map(|i| facts[i].1) {
            Some(Link::DraftNextStep) => {
                &[("Enter", "draft"), ("Up/Down", "move"), ("Esc", "input")]
            }
            Some(_) => &[("Enter", "open"), ("Up/Down", "move"), ("Esc", "input")],
            None if app.scroll.sidebar_scroll < app.scroll.sidebar_nav.max => {
                &[("End then Down", "links"), ("Esc", "input")]
            }
            None => &[("Down", "links"), ("Esc", "input")],
        };
        let hint = super::key_hints::text(hints, usize::from(area.width.saturating_sub(4)));
        frame = frame.title_bottom(Line::styled(format!(" {hint} "), theme::muted()));
    }
    let inner = frame.inner(area);
    let style = if focused {
        theme::input()
    } else {
        theme::panel()
    };
    f.render_widget(frame.style(style), area);
    let facts_height = facts.len() as u16;
    let track = task_track(area, facts_height);
    let task_rows = track.height;
    let facts_top = if tasks.is_empty() {
        inner.y
    } else {
        inner.y + task_rows
    };
    f.render_widget(
        Paragraph::new(
            facts
                .into_iter()
                .enumerate()
                .map(|(i, (mut line, _))| {
                    let arrow = if focused && selected == Some(i) {
                        "> "
                    } else {
                        "  "
                    };
                    line.spans
                        .insert(0, Span::styled(arrow, theme::label(theme::palette().todo)));
                    line
                })
                .collect::<Vec<_>>(),
        ),
        Rect {
            y: facts_top,
            height: facts_height,
            ..inner
        },
    );
    let content = Rect {
        height: if tasks.is_empty() { 0 } else { task_rows },
        ..inner
    };
    let lines = todo_lines(app, content.width as usize);
    let viewport = content.height as usize;
    let max_scroll = lines.len().saturating_sub(viewport) as u16;
    let scroll = app.scroll.sidebar_scroll.min(max_scroll);
    let used = lines.len().min(viewport) as u16;
    f.render_widget(
        Paragraph::new(lines).style(style).scroll((scroll, 0)),
        content,
    );

    // Draw only in spare rows, after wrapping tasks and reserving the
    // clickable facts. A static tree needs no animation frames.
    if !app.modes.screen_reader_mode && (!tasks.is_empty() || facts_height > 0) {
        let tree = if tasks.is_empty() {
            Rect {
                y: inner.y + facts_height,
                height: task_rows,
                ..inner
            }
        } else {
            // Keep a gap on each side and anchor above the shortcuts so
            // adding short tasks doesn't move or resize the tree.
            let height = task_rows.saturating_sub(used).saturating_sub(2).min(18);
            Rect {
                y: facts_top.saturating_sub(height + 1),
                height,
                ..inner
            }
        };
        app.sidebar_bonsai.render(tree, f.buffer_mut(), 1.0);
    }

    if max_scroll > 0 {
        let mut state = ScrollbarState::new(max_scroll as usize + 1)
            .position(scroll as usize)
            .viewport_content_length(viewport)
            .content_length(max_scroll as usize + 1);
        let scrollbar = theme::scrollbar(ScrollbarOrientation::VerticalRight);
        f.render_stateful_widget(scrollbar, track, &mut state);
    }
}

pub(crate) fn work_hit(app: &AppState, area: Rect, y: u16) -> Option<Link> {
    if sidebar_bonsai_active(app) || y <= area.y || y >= area.bottom().saturating_sub(1) {
        return None;
    }
    let facts = checklist_facts(app, area);
    let top = if sidebar_todo_items(app).is_empty() {
        area.y + 1
    } else {
        area.bottom().saturating_sub(1 + facts.len() as u16)
    };
    facts
        .get(y.checked_sub(top)? as usize)
        .map(|(_, target)| *target)
}

/// The scrollbar is in the right padding of the checklist. Pinned links
/// below it are outside the track, even at their rightmost column.
fn task_track(area: Rect, facts_height: u16) -> Rect {
    let mut track = area.inner(Margin {
        vertical: 1,
        horizontal: 1,
    });
    track.height = track.height.saturating_sub(facts_height);
    track
}

pub(crate) struct TaskScroll {
    pub track: Rect,
    pub max: u16,
    pub follow: u16,
    next_rows: Option<(usize, std::ops::Range<usize>)>,
}

impl TaskScroll {
    fn jump_label(&self, app: &AppState) -> Option<String> {
        if let Some(active) = app.plan_run.plan_execution
            && let Some(viewed) = app.resolved_todo_phase()
            && viewed != active.phase_index
        {
            return Some(format!("Live phase {}", active.phase_index + 1));
        }
        if app.scroll.sidebar_follow || self.track.height == 0 {
            return None;
        }
        let (index, rows) = self.next_rows.as_ref()?;
        let top = usize::from(app.scroll.sidebar_scroll.min(self.max));
        let bottom = top + usize::from(self.track.height);
        // Include clipped labels, but don't offer a no-op for a task
        // taller than the viewport that's already at its first line.
        let arrow = if rows.start < top {
            "↑"
        } else if rows.start > top && rows.end > bottom {
            "↓"
        } else {
            return None;
        };
        Some(format!("{arrow} Task {}", index + 1))
    }
}

pub(crate) fn sync_navigation(app: &mut AppState, area: Rect) -> TaskScroll {
    let facts = checklist_facts(app, area);
    let tasks = measure_tasks(app, area, facts.len());
    let selected = app.scroll.sidebar_nav.row(app, &facts);
    let jump = tasks.jump_label(app);
    let nav = &mut app.scroll.sidebar_nav;
    nav.jump = jump;
    nav.area = area;
    nav.max = tasks.max;
    if app.focus != Focus::Modal && (app.focus != Focus::Todo || selected.is_none()) {
        nav.clear();
    }
    tasks
}

pub(crate) fn task_scroll(app: &AppState, area: Rect) -> TaskScroll {
    measure_tasks(app, area, checklist_facts(app, area).len())
}

fn measure_tasks(app: &AppState, area: Rect, facts: usize) -> TaskScroll {
    let track = task_track(area, facts as u16);
    let width = area.width.saturating_sub(4) as usize;
    let items = sidebar_todo_items(app);
    let next = next_item(&items);
    let mut rows = 0usize;
    let mut next_rows = None;
    for (index, item) in items.iter().enumerate() {
        let start = rows;
        rows += todo_item(item, width).len();
        if Some(index) == next {
            next_rows = Some((index, start..rows));
        }
    }
    let max = rows
        .saturating_sub(usize::from(track.height))
        .min(u16::MAX as usize);
    // Keep the entire task visible when it wraps at the bottom.
    let follow = next_rows
        .as_ref()
        .filter(|(_, range)| range.end > usize::from(track.height))
        .map_or(0, |(_, range)| range.start);
    TaskScroll {
        next_rows,
        track,
        max: max as u16,
        follow: follow.min(max) as u16,
    }
}

/// Pin session facts below the scrolling checklist. Keep at least
/// half the viewport for tasks, and prefer counts to paths on short screens.
fn checklist_facts(app: &AppState, area: Rect) -> Vec<Fact> {
    let limit = if sidebar_todo_items(app).is_empty() {
        todo_viewport_height(area)
    } else {
        todo_viewport_height(area) / 2
    };
    // Frame and padding use four columns. Reserve two for the arrow so
    // keyboard focus never shifts the file names or covers change counts.
    session_fact_lines(app, area.width.saturating_sub(6) as usize, limit)
}

fn todo_viewport_height(area: Rect) -> usize {
    area.height.saturating_sub(2) as usize
}

/// Panel title for the TODO card. Any multi-phase plan carries its phase
/// position on the label (e.g. `TODO · Phase 2/4`), including when idle before
/// `/start`, so a freshly loaded plan reads `TODO · Phase 1/5`. While the user
/// browses a phase other than the active running one, a `(viewing)` marker
/// flags that the card is off the live phase. Flat and single-phase plans just
/// show `TODO`.
fn todo_panel_title(app: &AppState) -> String {
    let total = if work_finished_earlier(app) {
        0
    } else {
        app.plan.phases.len()
    };
    if total <= 1 && has_facts(app) && sidebar_todo_items(app).is_empty() {
        return "This session".to_owned();
    }
    if total <= 1 {
        return "TODO".to_string();
    }
    let viewed = app.resolved_todo_phase().unwrap_or(0);
    let active = app
        .plan_run
        .plan_execution
        .map(|execution| execution.phase_index);
    if active.is_some() && Some(viewed) != active {
        format!("TODO · Phase {}/{total} (viewing)", viewed + 1)
    } else {
        format!("TODO · Phase {}/{total}", viewed + 1)
    }
}

/// Todo items the card should show: the live `app.todo` for the active phase (or
/// a flat plan), else the viewed phase's checklist derived from the plan canvas.
/// The common path stays a borrow — only browsing a non-active phase clones.
pub(crate) fn viewed_todo_items(app: &AppState) -> Cow<'_, [TodoItem]> {
    match app.resolved_todo_phase() {
        Some(phase) if Some(phase) != app.plan_run.plan_execution.map(|e| e.phase_index) => {
            Cow::Owned(app.plan.phase_todo_items(phase))
        }
        _ => Cow::Borrowed(app.todo.as_slice()),
    }
}

/// What the sidebar lists. Tasks finished before the latest request would make
/// that request look done, so they are left to the chat and `/work`.
fn sidebar_todo_items(app: &AppState) -> Cow<'_, [TodoItem]> {
    if work_finished_earlier(app) {
        return Cow::Borrowed(&[]);
    }
    viewed_todo_items(app)
}

/// Whether everything listed, in every phase, was done before the latest
/// request. A plan with open phases stays in view.
fn work_finished_earlier(app: &AppState) -> bool {
    app.plan_run.todo_finished_earlier
        && crate::todo::all_finished(&viewed_todo_items(app))
        && (0..app.plan.phases.len()).all(|phase| {
            let items = app.plan.phase_todo_items(phase);
            items.is_empty() || crate::todo::all_finished(&items)
        })
}

fn todo_lines(app: &AppState, width: usize) -> Vec<Line<'static>> {
    let items = sidebar_todo_items(app);
    if items.is_empty() && has_facts(app) {
        return Vec::new();
    }
    if items.is_empty() {
        return vec![Line::from(Span::styled(
            "  none",
            Style::default().fg(theme::palette().dim),
        ))];
    }

    let mut lines = Vec::new();
    for todo in items.iter() {
        lines.extend(todo_item(todo, width));
    }
    lines
}

pub(super) fn todo_item(todo: &TodoItem, width: usize) -> Vec<Line<'static>> {
    let (glyph, color, text_style) = todo_status_style(todo.status);
    let text_width = width.saturating_sub(4).max(1);
    let mut lines = Vec::new();

    for (idx, line) in todo
        .content
        .split('\n')
        .flat_map(|line| wrap_text(line, text_width))
        .enumerate()
    {
        if idx == 0 {
            lines.push(Line::from(vec![
                Span::styled(format!("  {} ", glyph), Style::default().fg(color)),
                Span::styled(line, text_style),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::raw("    "),
                Span::styled(line, text_style),
            ]));
        }
    }

    lines
}

/// When the todo card shows the bonsai instead of a checklist: whenever the
/// viewed list is empty and there is no work to show.
/// Screen readers always get the textual card — colored half-blocks are noise
/// to them.
pub(crate) fn sidebar_bonsai_active(app: &AppState) -> bool {
    if app.modes.screen_reader_mode {
        return false;
    }
    app.transcript.is_empty()
        && app.modal.is_none()
        && app.modal_ui.hidden_questions.is_empty()
        && app.plan.phases.is_empty()
        && app.todo.is_empty()
        && !has_facts(app)
}

/// The original procedural tree and replant hint on the empty welcome screen.
fn render_bonsai_todo(f: &mut Frame, area: Rect, app: &AppState) {
    let focused = matches!(app.focus, Focus::Todo);
    let paragraph = Paragraph::new("")
        .block(theme::frame("Bonsai", focused))
        .style(if focused {
            theme::input()
        } else {
            theme::panel()
        });
    f.render_widget(paragraph, area);

    let inner = area.inner(Margin {
        vertical: 1,
        horizontal: 1,
    });
    if inner.height < 2 {
        return;
    }
    // The original growth animation only owns an empty welcome panel.
    let tree_area = Rect {
        height: inner.height - 1,
        ..inner
    };
    let progress = app.bonsai_progress(&app.sidebar_bonsai);
    app.sidebar_bonsai
        .render(tree_area, f.buffer_mut(), progress);

    if progress >= 1.0 {
        let hint = "[ /bonsai ]";
        let width = (hint.len() as u16).min(inner.width);
        let hint_area = Rect {
            x: inner.x + inner.width.saturating_sub(width) / 2,
            y: inner.y + inner.height - 1,
            width,
            height: 1,
        };
        let hint = Paragraph::new(Line::from(Span::styled(
            hint,
            Style::default().fg(theme::palette().dim),
        )));
        f.render_widget(hint, hint_area);
    }
}

/// Compact "what happened here" lines for the sidebar: files touched by
/// this session's tool calls, running background tasks, and queued messages.
fn session_fact_lines(app: &AppState, width: usize, limit: usize) -> Vec<Fact> {
    let changed = app.transcript.changed_files();
    let running = app
        .background_tasks
        .iter()
        .filter(|task| !task.status.is_finished())
        .count();
    let queued = app.queue.queued_inputs.len();
    let check = reported_check(app);
    let offer_draft = !app.scroll.composer_hidden
        && !app.task_state.is_busy()
        && next_item(&sidebar_todo_items(app)).is_some();
    if changed.is_empty() && running == 0 && queued == 0 && check.is_none() && !offer_draft {
        return Vec::new();
    }

    let heading = |text: &str| {
        Line::from(Span::styled(
            text.to_string(),
            Style::default()
                .fg(theme::palette().tool)
                .add_modifier(ratatui::style::Modifier::BOLD),
        ))
    };
    let body = |text: String| {
        Line::from(Span::styled(
            text,
            Style::default().fg(theme::palette().text),
        ))
    };
    let mut lines = Vec::new();
    if running > 0 {
        lines.push((
            heading(&format!("Background · {running}")),
            Open(Start::Section(Section::Background)),
        ));
    }
    if queued > 0 {
        lines.push((
            heading(&format!("Queued · {queued}")),
            Open(Start::Section(Section::Queue)),
        ));
    }
    if let Some(summary) = check {
        lines.extend(
            wrap_text(&format!("Last run · {summary}"), width)
                .into_iter()
                .map(|text| (body(text), Open(Start::Section(Section::Checks)))),
        );
    }
    let keys = &app.resources.keys;
    let shortcut = |key: String, action: &'static str| {
        Line::from(vec![
            Span::styled(key, theme::body(theme::palette().command)),
            Span::styled(action, theme::muted()),
        ])
    };
    if offer_draft {
        lines.push((
            shortcut(keys.label(KeyAction::NextStep), " · Draft next step"),
            Link::DraftNextStep,
        ));
    }
    lines.push((
        shortcut(keys.label(KeyAction::Work), " · Work"),
        Open(Start::Work),
    ));
    if !changed.is_empty() {
        // Budget the file list after the live status and Work link. A short
        // panel may drop this shortcut if that fits the entire file list.
        const PREVIEW_FILES: usize = 3;
        let room = limit.saturating_sub(lines.len() + 1);
        let fits_exactly = room == changed.len() && room <= PREVIEW_FILES;
        let show_changes = room > 0 && !fits_exactly;
        let slots = room.saturating_sub(usize::from(show_changes));
        let visible = changed.len().min(PREVIEW_FILES).min(slots);
        let total = crate::diff::DiffStats::total(changed.values().copied());
        let mut files = vec![(
            change_row(&format!("Changed · {}", changed.len()), total, width, None),
            Open(Start::Section(Section::Files)),
        )];
        let previews = changed.iter().take(visible).map(|(path, stats)| {
            (
                super::text::project_path(path, &app.workspace.project_root),
                stats,
            )
        });
        let labels = FileLabels::new(previews.clone().map(|(path, _)| path));
        for (i, (shown, stats)) in previews.enumerate() {
            files.push((
                change_row(shown, *stats, width, Some(&labels)),
                Open(Start::File(i)),
            ));
        }
        let hidden = changed.len() - visible;
        if hidden > 0 && slots > visible {
            let noun = if hidden == 1 { "file" } else { "files" };
            files.push((
                Line::styled(format!("{hidden} more {noun}"), theme::muted()),
                Open(Start::Section(Section::Files)),
            ));
        }
        files.append(&mut lines);
        if show_changes {
            files.push((
                shortcut("/changes".to_string(), " · Review edits"),
                Open(Start::Changes),
            ));
        }
        lines = files;
    }
    lines.truncate(limit);
    lines
}

fn change_row(
    name: &str,
    stats: Option<crate::diff::DiffStats>,
    width: usize,
    files: Option<&FileLabels>,
) -> Line<'static> {
    let heading = files.is_none();
    let palette = theme::palette();
    let (plus, minus) = match stats {
        Some(stats) => (format!(" +{}", stats.added), format!(" -{}", stats.removed)),
        None => (" net n/a".to_string(), String::new()),
    };
    let room = width.saturating_sub(plus.len() + minus.len());
    let style = if heading {
        theme::label(palette.tool)
    } else {
        theme::body(palette.path)
    };
    // Never truncate the count or leave a misleading partial line total.
    let min_label = if heading { name.width() } else { 6 };
    let label = |width| files.map_or_else(|| name.to_owned(), |files| files.label(name, width));
    if room < min_label {
        return Line::styled(label(width), style);
    }
    let label = label(room);
    let padding = " ".repeat(room.saturating_sub(label.width()));
    Line::from(vec![
        Span::styled(label, style),
        Span::raw(padding),
        Span::styled(
            plus,
            if stats.is_some() {
                theme::body(palette.added)
            } else {
                theme::muted()
            },
        ),
        Span::styled(minus, theme::body(palette.removed)),
    ])
}

fn todo_status_style(status: TodoStatus) -> (&'static str, Color, Style) {
    match status {
        TodoStatus::Pending => (
            "○",
            theme::palette().muted,
            Style::default().fg(theme::palette().text),
        ),
        TodoStatus::InProgress => (
            "•",
            theme::palette().todo,
            Style::default().fg(theme::palette().text),
        ),
        TodoStatus::Completed => (
            "✓",
            theme::palette().success,
            Style::default().fg(theme::palette().muted),
        ),
        TodoStatus::Cancelled => (
            "×",
            theme::palette().dim,
            Style::default().fg(theme::palette().dim),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::todo::TodoItem;
    use crate::tui::app::AppState;

    #[test]
    fn sidebar_and_resume_only_use_visible_session_work() {
        use crate::tui::event::{AppAction, CommandOutputKind, InputAction};
        use crate::tui::transcript::TranscriptItem;
        let mut app = AppState::new("codex", "m".into(), ".".into(), None);
        let area = Rect::new(0, 0, 104, 26);
        app.transcript.push(TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text: "No open work".into(),
        });
        assert!(crate::tui::layout::for_app(area, &app).sidebar.is_none());
        app.todo = vec![TodoItem {
            content: "Run the parser test".into(),
            status: TodoStatus::InProgress,
        }];
        assert!(crate::tui::layout::for_app(area, &app).sidebar.is_some());
        assert!(
            crate::tui::layout::for_app(Rect::new(0, 0, 103, 26), &app)
                .sidebar
                .is_none()
        );
        app.scroll.composer_hidden = true;
        app.reduce(AppAction::Input(InputAction::DraftNextStep));
        assert!(app.input().is_empty());
        app.scroll.composer_hidden = false;
        app.reduce(AppAction::Input(InputAction::DraftNextStep));
        assert!(app.input().contains("Run the parser test"));
        let before = app.input().to_owned();
        app.reduce(AppAction::Input(InputAction::DraftNextStep));
        assert!(app.modal.is_some());
        assert_eq!(app.input(), before);
        assert!(app.queue.queued_inputs.is_empty() && !app.task_state.is_busy());
        app.activity.reported_check =
            Some((app.session.id, app.transcript.revision(), "Checks passed"));
        assert!(reported_check(&app).is_some());
        app.transcript.push(TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text: "More work".into(),
        });
        assert!(reported_check(&app).is_none());
    }

    #[test]
    fn finished_tasks_leave_the_sidebar_when_the_next_request_starts() {
        use crate::tui::event::SubmissionSource::Queue;
        let task = |content: &str, status| TodoItem {
            content: content.into(),
            status,
        };
        let mut app = AppState::new("codex", "test-model".into(), ".".into(), None);
        app.record_submission(Queue, "first".into());
        app.todo = vec![
            task("Old task", TodoStatus::Completed),
            task("Dropped task", TodoStatus::Cancelled),
        ];
        assert_eq!(sidebar_todo_items(&app).len(), 2, "still the current list");

        app.record_submission(Queue, "second".into());
        assert!(sidebar_todo_items(&app).is_empty());
        assert!(!has_content(&app));
        assert_eq!(viewed_todo_items(&app).len(), 2, "/work keeps the list");

        app.todo.push(task("Open task", TodoStatus::Pending));
        app.record_submission(Queue, "third".into());
        assert_eq!(sidebar_todo_items(&app).len(), 3, "unfinished work stays");
    }

    #[test]
    fn a_plan_with_open_phases_stays_after_its_current_list_is_done() {
        use crate::plan::PlanTaskStatus;

        let phase = |status| crate::plan::PlanPhase {
            name: "Phase".into(),
            tasks: vec![crate::plan::PlanTask {
                text: "Task".into(),
                status,
                ..Default::default()
            }],
        };
        let mut app = AppState::new("codex", "test-model".into(), ".".into(), None);
        app.plan.phases = vec![phase(PlanTaskStatus::Done), phase(PlanTaskStatus::Todo)];
        app.todo = app.plan.phase_todo_items(0);
        app.record_submission(crate::tui::event::SubmissionSource::Queue, "go on".into());
        assert!(!work_finished_earlier(&app));
        assert!(has_content(&app));

        app.plan.phases[1] = phase(PlanTaskStatus::Done);
        assert!(work_finished_earlier(&app));
    }

    #[test]
    fn todo_frame_highlights_when_focused() {
        // The sidebar is todo-only now — the whole column is the todo card, so
        // its frame lights up at the sidebar's top-left when focus is on it.
        let area = Rect::new(0, 0, 34, 20);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.focus = Focus::Todo;
        app.todo = vec![TodoItem {
            content: "Scroll this task".to_string(),
            status: TodoStatus::InProgress,
        }];

        terminal
            .draw(|frame| render(frame, area, &app))
            .expect("sidebar should render");

        let buffer = terminal.backend().buffer();
        let palette = theme::palette();
        assert_eq!(buffer[(area.x, area.y)].fg, palette.border_active);
    }

    #[test]
    fn sidebar_selection_tracks_the_path_and_drops_hidden_links() {
        use crate::tui::app::{ToolActivity, ToolStatus, TranscriptItem};
        let mut app = AppState::new("codex", "m".into(), ".".into(), None);
        let edit = |path: &str| {
            let mut tool = ToolActivity::new(
                path.into(),
                "edit".into(),
                "{}".into(),
                std::time::Instant::now(),
            );
            tool.status = ToolStatus::Succeeded;
            tool.diff = Some(Box::new(crate::diff::build_file_diff(
                path.to_owned(),
                Some("old\n"),
                "new\n",
            )));
            TranscriptItem::ToolActivity(tool)
        };
        app.focus = Focus::Todo;
        app.transcript.push(edit("src/b.rs"));
        let area = Rect::new(0, 0, 40, 18);
        sync_navigation(&mut app, area);
        step_link(&mut app, true);
        step_link(&mut app, true);
        assert_eq!(selected_link(&app), Some(Open(Start::File(0))));
        app.transcript.push(edit("src/a.rs"));
        // Even before the next draw, Enter follows b.rs, never a.rs.
        assert_eq!(selected_link(&app), Some(Open(Start::File(1))));
        sync_navigation(&mut app, area);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal.draw(|frame| render(frame, area, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(2, 3)].symbol(), ">");
        assert_eq!(buffer[(2, 2)].symbol(), " ");
        assert_eq!(selected_link(&app), work_hit(&app, area, 3));
        sync_navigation(&mut app, Rect { height: 4, ..area });
        assert_eq!(selected_link(&app), None);
        sync_navigation(&mut app, area);
        assert_eq!(selected_link(&app), None);
    }

    #[test]
    fn short_session_panel_keeps_review_links_and_counts_visible_previews() {
        use crate::tui::app::{ToolActivity, ToolStatus, TranscriptItem};
        let mut app = AppState::new("codex", "m".into(), ".".into(), None);
        for id in 0..6 {
            let mut edit = ToolActivity::new(
                id.to_string(),
                "edit".into(),
                "{}".into(),
                std::time::Instant::now(),
            );
            edit.status = ToolStatus::Succeeded;
            edit.diff = Some(Box::new(crate::diff::build_file_diff(
                format!("src/界-{id}.rs"),
                Some("old\n"),
                "new\n",
            )));
            app.transcript.push(TranscriptItem::ToolActivity(edit));
        }
        let area = Rect::new(0, 0, 40, 6);
        let rows = checklist_facts(&app, area);
        assert!(rows[0].0.to_string().contains("Changed · 6"));
        assert!(rows[1].0.to_string().contains("界-0.rs"));
        assert_eq!(rows[0].0.width(), rows[1].0.width());
        assert_eq!(work_hit(&app, area, 2), Some(Open(Start::File(0))));
        assert_eq!(work_hit(&app, area, 3), Some(Open(Start::Work)));
        assert_eq!(work_hit(&app, area, 4), Some(Open(Start::Changes)));
        let tall = Rect { height: 24, ..area };
        let rows = checklist_facts(&app, tall);
        assert_eq!(rows[4].0.to_string(), "3 more files");
        assert_eq!(
            work_hit(&app, tall, 5),
            Some(Open(Start::Section(Section::Files)))
        );
        for height in 3..24 {
            let rows = checklist_facts(&app, Rect { height, ..area });
            assert!(rows.len() <= usize::from(height - 2));
            if rows
                .iter()
                .any(|(line, _)| line.to_string().contains("more files"))
            {
                assert_eq!(
                    rows.iter()
                        .filter(|(_, target)| matches!(target, Open(Start::File(_))))
                        .count(),
                    3
                );
            }
        }
    }

    #[test]
    fn session_tree_uses_spare_space_without_moving_work_links() {
        let mut app = AppState::new("codex", "m".into(), ".".into(), None);
        app.activity.reported_check =
            Some((app.session.id, app.transcript.revision(), "Checks passed"));
        for (height, reader, tree) in [(24, false, true), (12, false, false), (24, true, false)] {
            app.modes.screen_reader_mode = reader;
            let area = Rect::new(0, 0, 40, height);
            let mut term = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
            term.draw(|frame| render(frame, area, &app)).unwrap();
            let text = term
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(text.contains("This session") && text.contains("Checks passed"));
            assert_eq!(text.contains(['▀', '▄']), tree);
            assert_eq!(work_hit(&app, area, 2), Some(Open(Start::Work)));
            assert_eq!(work_hit(&app, area, 5), None);
        }
    }

    #[test]
    fn checklist_tree_yields_to_wrapped_tasks_and_keeps_shortcuts_clickable() {
        let mut app = AppState::new("codex", "m".into(), ".".into(), None);
        let area = Rect::new(0, 0, 40, 28);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        for (reader, rows, tree) in [
            (false, 1, true),
            (true, 1, false),
            (false, 12, false),
            (false, 40, false),
        ] {
            app.modes.screen_reader_mode = reader;
            app.todo = vec![TodoItem {
                content: format!("Run checks{}", "\nmore detail".repeat(rows - 1)),
                status: TodoStatus::InProgress,
            }];
            terminal.draw(|frame| render(frame, area, &app)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("Run checks") && text.contains("Draft next step"));
            assert_eq!(text.contains(['▀', '▄']), tree);
            assert!(!text.contains("[ /bonsai ]"));
            assert_eq!(work_hit(&app, area, 25), Some(Link::DraftNextStep));
            assert_eq!(work_hit(&app, area, 26), Some(Open(Start::Work)));
            assert_eq!(work_hit(&app, area, 20), None);
            assert_eq!(
                task_scroll(&app, area).max,
                (rows as u16).saturating_sub(24)
            );
        }
    }

    #[test]
    fn empty_todo_shows_bonsai_tree_with_replant_hint() {
        let area = Rect::new(0, 0, 34, 24);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test backend should initialize");
        // Fresh app: no todos, sidebar bonsai grows on startup.
        // Fast-forward to fully grown so we can assert the replant hint.
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.sidebar_bonsai = crate::tui::widgets::bonsai::BonsaiGrowth::grown();

        terminal
            .draw(|frame| render(frame, area, &app))
            .expect("sidebar should render");

        let buffer = terminal.backend().buffer();
        let mut half_blocks = 0;
        let mut text = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                let symbol = buffer[(x, y)].symbol();
                if matches!(symbol, "▀" | "▄") {
                    half_blocks += 1;
                }
                text.push_str(symbol);
            }
            text.push('\n');
        }
        assert!(
            half_blocks > 50,
            "a grown tree should paint substantial pixel art, got {half_blocks}"
        );
        assert!(
            text.contains("[ /bonsai ]"),
            "grown tree should advertise the replant command, got {text:?}"
        );
    }

    #[test]
    fn screen_reader_mode_keeps_textual_todo_card() {
        let area = Rect::new(0, 0, 34, 24);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test backend should initialize");
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.modes.screen_reader_mode = true;

        terminal
            .draw(|frame| render(frame, area, &app))
            .expect("sidebar should render");

        let buffer = terminal.backend().buffer();
        for y in 0..area.height {
            for x in 0..area.width {
                let symbol = buffer[(x, y)].symbol();
                assert!(
                    !matches!(symbol, "▀" | "▄"),
                    "screen readers should never get pixel art, found {symbol} at ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn queued_count_stays_above_scrolling_tasks_in_both_modes() {
        let area = Rect::new(0, 0, 34, 12);
        let mut app = AppState::new("codex", "m".into(), ".".into(), None);
        app.sidebar_bonsai = crate::tui::widgets::bonsai::BonsaiGrowth::grown();
        app.todo = (0..30)
            .map(|id| TodoItem {
                content: format!("Item {id}"),
                status: TodoStatus::Pending,
            })
            .collect();
        app.queue.queued_inputs.push(crate::tui::app::QueuedInput {
            id: 1,
            text: "later".into(),
            content: Default::default(),
            mode: crate::agent::AgentMode::Coding,
            delivery: crate::tui::app::FollowUpDelivery::Queue,
        });
        for reader in [false, true] {
            app.modes.screen_reader_mode = reader;
            app.scroll.sidebar_scroll = task_scroll(&app, area).max;
            let mut term = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
            term.draw(|frame| render(frame, area, &app)).unwrap();
            let text = term
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(
                text.contains("Queued · 1") && text.contains("Item 29"),
                "{text}"
            );
        }
    }

    #[test]
    fn todo_panel_title_shows_phase_for_multi_phase_plan() {
        use crate::plan::{PlanDoc, PlanPhase};
        use crate::tui::app::PlanExecution;

        let phase = |name: &str| PlanPhase {
            name: name.to_string(),
            tasks: Vec::new(),
        };
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );

        // Flat / no-plan: plain label.
        assert_eq!(todo_panel_title(&app), "TODO");

        // Idle multi-phase plan (before /start): the phase position is always
        // shown, defaulting to phase 1.
        app.plan = PlanDoc {
            phases: vec![phase("a"), phase("b"), phase("c"), phase("d")],
            ..Default::default()
        };
        assert_eq!(todo_panel_title(&app), "TODO · Phase 1/4");

        // Phased run, phase 2 of 4 (1-based), not browsing.
        app.plan_run.plan_execution = Some(PlanExecution { phase_index: 1 });
        assert_eq!(todo_panel_title(&app), "TODO · Phase 2/4");

        // Browsing a non-active phase while running: marked `(viewing)`.
        app.plan_run.todo_phase_view = Some(3);
        assert_eq!(todo_panel_title(&app), "TODO · Phase 4/4 (viewing)");

        // Browsing back to the active phase drops the marker.
        app.plan_run.todo_phase_view = Some(1);
        assert_eq!(todo_panel_title(&app), "TODO · Phase 2/4");

        // A single-phase plan is not "multiple phases" — stays plain.
        app.plan = PlanDoc {
            phases: vec![phase("only")],
            ..Default::default()
        };
        app.plan_run.plan_execution = Some(PlanExecution { phase_index: 0 });
        app.plan_run.todo_phase_view = None;
        assert_eq!(todo_panel_title(&app), "TODO");
    }

    #[test]
    fn viewed_phase_renders_plan_checklist_not_live_todo() {
        use crate::plan::{PlanDoc, PlanPhase, PlanTask};
        use crate::tui::app::PlanExecution;

        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        app.plan = PlanDoc {
            phases: vec![
                PlanPhase {
                    name: "one".to_string(),
                    tasks: vec![PlanTask::new("phase one task".to_string())],
                },
                PlanPhase {
                    name: "two".to_string(),
                    tasks: vec![PlanTask::new("phase two task".to_string())],
                },
            ],
            ..Default::default()
        };
        // Active phase 0 with a distinct live runtime list.
        app.plan_run.plan_execution = Some(PlanExecution { phase_index: 0 });
        app.todo = vec![TodoItem {
            content: "LIVE active item".to_string(),
            status: TodoStatus::InProgress,
        }];
        // Browsing phase 1 shows that phase's plan checklist, not `app.todo`.
        app.plan_run.todo_phase_view = Some(1);

        let text = lines_text(&todo_lines(&app, 40));
        assert!(text.contains("phase two task"), "{text}");
        assert!(!text.contains("LIVE active item"), "{text}");

        // Jump back to the live phase even when the checklist fits.
        let area = Rect::new(0, 0, 40, 20);
        app.focus = Focus::Todo;
        sync_navigation(&mut app, area);
        assert_eq!(
            task_jump(&app, area).unwrap().1.trim(),
            "Enter Live phase 1"
        );
        app.reduce(enter_action(&app).unwrap());
        sync_navigation(&mut app, area);
        assert!(task_jump(&app, area).is_none());
        assert_eq!(app.plan_run.todo_phase_view, None);
        let text = lines_text(&todo_lines(&app, 40));
        assert!(text.contains("LIVE active item"), "{text}");
    }

    #[test]
    fn todo_in_progress_scroll_brings_late_item_into_view() {
        let area = Rect::new(0, 0, 34, 10);
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        // 30 one-line items; the in-progress one sits well below the viewport.
        app.todo = (0..30)
            .map(|idx| TodoItem {
                content: format!("Task {idx}"),
                status: if idx == 20 {
                    TodoStatus::InProgress
                } else {
                    TodoStatus::Pending
                },
            })
            .collect();

        let scroll = task_scroll(&app, area);
        let max = scroll.max;
        let offset = scroll.follow;
        let viewport = scroll.track.height;
        assert!(offset > 0, "should scroll down to reach a late item");
        assert!(offset <= max, "offset {offset} must stay within max {max}");
        // The in-progress item (line 20) ends up inside the viewport.
        assert!(offset <= 20 && 20 < offset + viewport, "offset {offset}");
    }

    /// Flatten rendered todo lines back to text for content assertions.
    fn lines_text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn wrapped_wide_and_long_todos_leave_the_last_item_reachable() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        for content in ["界".repeat(26), "unbroken_path/".repeat(15)] {
            let mut app = AppState::new("codex", "test".to_string(), "workspace".to_string(), None);
            app.sidebar_bonsai = crate::tui::widgets::bonsai::BonsaiGrowth::grown();
            app.todo = vec![
                TodoItem {
                    content,
                    status: TodoStatus::Pending,
                },
                TodoItem {
                    content: "ACTIVE".to_string(),
                    status: TodoStatus::InProgress,
                },
            ];
            let area = Rect::new(0, 0, 24, 4);
            let scroll = task_scroll(&app, area);
            assert!(scroll.max > 0);
            app.scroll.sidebar_scroll = scroll.follow;
            let mut terminal =
                Terminal::new(TestBackend::new(area.width, area.height)).expect("terminal");
            terminal
                .draw(|frame| render(frame, area, &app))
                .expect("draw");
            let screen = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(screen.contains("ACTIVE"), "{screen}");
        }
    }

    #[test]
    fn todo_scroll_clamps_to_max_in_short_sidebar() {
        // The todo card owns the whole sidebar column now; a tall list in a
        // short column is where off-by-one scroll bugs surface.
        let area = Rect::new(0, 0, 34, 10);
        let mut app = AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        );
        // 30 one-line items — far more than the todo viewport.
        app.todo = (0..30)
            .map(|idx| TodoItem {
                content: format!("Task {idx}"),
                status: TodoStatus::Pending,
            })
            .collect();

        app.scroll.sidebar_scroll = u16::MAX;
        let todo_area = area;
        let max = task_scroll(&app, todo_area).max;
        app.clamp_sidebar_scroll(max);
        assert!(
            app.scroll.sidebar_scroll <= max,
            "sidebar_scroll {} should not exceed max_scroll {}",
            app.scroll.sidebar_scroll,
            max
        );
        assert!(
            max > 0,
            "a 30-item list in a small viewport should have a positive max_scroll"
        );
        // Both the border and the pinned next-step action sit outside
        // the checklist viewport. Check both the offset and its actual paint.
        let viewport = todo_viewport_height(todo_area) - checklist_facts(&app, todo_area).len();
        assert_eq!(viewport, 6);
        assert_eq!(max as usize + viewport, 30);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal.draw(|frame| render(frame, area, &app)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(
            screen.contains("F8") && screen.contains("Task 29"),
            "{screen}"
        );
    }
}

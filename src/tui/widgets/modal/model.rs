use super::picker_common::*;
use super::*;
use crate::tui::app::{ModelPickerState, ModelPickerView};

pub(super) fn render_model_picker(
    f: &mut Frame,
    area: Rect,
    picker: &ModelPickerState,
    entries: &[ModelOption],
) {
    let panel = theme::frame("Models", true).style(theme::panel());
    f.render_widget(panel, area);
    let layout = model_picker_layout(area, picker);

    // Shape the whole picker once; the panes read from this view instead
    // of re-deriving provider rows and the filtered list per pane.
    let view = picker.view(entries);
    if compact_picker(area) {
        render_compact_picker(f, &layout, picker, &view);
        return;
    }
    f.render_widget(
        Paragraph::new(model_picker_filter_line(
            &picker.filter,
            layout.filter.width as usize,
        )),
        layout.filter,
    );

    render_provider_pane(f, layout.panes[MODEL_PICKER_PANE_PROVIDER], picker, &view);
    render_model_pane(f, layout.panes[MODEL_PICKER_PANE_MODEL], picker, &view);
    // A short popup has room for one of these two; the other is one key away.
    if !layout.panes[MODEL_PICKER_PANE_REASONING].is_empty() {
        render_reasoning_pane(f, layout.panes[MODEL_PICKER_PANE_REASONING], picker, &view);
    }
    if !layout.panes[MODEL_PICKER_PANE_SIZE].is_empty() {
        render_size_pane(f, layout.panes[MODEL_PICKER_PANE_SIZE], picker, &view);
    }
    render_model_footer(f, &layout, picker, &view);
}

// Below this point a 28% provider column cannot fit a 19-cell label,
// both borders, padding and the cursor. Keep one logical state across sizes.
fn compact_picker(area: Rect) -> bool {
    area.width < 96
}

fn render_compact_picker(
    f: &mut Frame,
    layout: &ModelPickerLayout,
    picker: &ModelPickerState,
    view: &ModelPickerView<'_>,
) {
    let provider = view
        .provider_rows
        .get(picker.provider_cursor)
        .map_or("Provider", |e| e.provider_label.as_str());
    let selected = view.selected_model;
    let model = selected.map_or("Model", |e| e.picker_model_label());
    let effort = selected.map_or_else(
        || "Reasoning".to_owned(),
        |e| picker.selected_reasoning(e).to_string(),
    );
    let size = selected
        .filter(|_| picker.target == crate::tui::app::ModelPickerTarget::Session)
        .map(|entry| format!(" / {}", size_name(picker, entry)))
        .unwrap_or_default();
    let steps = picker.target.panes().len();
    let pane = layout.panes[0];
    let mut shown = ModelDetails::NameOnly;
    let (step, trail) = match picker.active_pane {
        ModelPickerPane::Provider => {
            render_provider_pane(f, pane, picker, view);
            (1, format!("Provider / {model} / {effort}{size}"))
        }
        ModelPickerPane::Model => {
            shown = render_model_pane(f, pane, picker, view);
            (2, format!("{provider} / Model / {effort}{size}"))
        }
        ModelPickerPane::Reasoning => {
            render_reasoning_pane(f, pane, picker, view);
            (3, format!("{provider} / {model} / Reasoning{size}"))
        }
        ModelPickerPane::Size => {
            render_size_pane(f, pane, picker, view);
            (4, format!("{model} / {effort} / Context size"))
        }
    };
    let width = usize::from(layout.filter.width);
    let mut trail = format!("{step}/{steps}   {trail}");
    if unicode_width::UnicodeWidthStr::width(trail.as_str()) > width {
        // Keep the related selection intact rather than cutting a breadcrumb
        // in the middle of a model or effort name. The pane names the step.
        let other = if picker.active_pane == ModelPickerPane::Model {
            provider
        } else {
            model
        };
        trail = format!("{step}/{steps}   {other}");
    }
    let mut head = vec![modal_heading(compact_identifier(&trail, width))];
    if layout.filter.height > 1 {
        head.push(model_picker_filter_line(&picker.filter, width));
    } else if !picker.filter.is_empty() {
        head[0] = model_picker_filter_line(&picker.filter, width);
    }
    f.render_widget(Paragraph::new(head).style(theme::panel()), layout.filter);
    let mut extra_price = None;
    let info = if view.reset_selected {
        "Clear this model override".into()
    } else if let Some(entry) = selected.filter(|_| picker.active_pane == ModelPickerPane::Size) {
        size_note(picker, entry)
    } else if let Some(entry) = selected {
        let (info, price) = compact_model_info(entry, shown, width);
        extra_price = price;
        info
    } else if picker.filter.is_empty() {
        "No model · /authorize".into()
    } else {
        "Backspace to edit the filter".into()
    };
    let tip = if picker.active_pane == ModelPickerPane::Size {
        "Type a size, like 200k"
    } else if picker.active_pane == ModelPickerPane::Reasoning {
        if width < 49 {
            "Letter assigns key"
        } else {
            "Letter assigns shortcut"
        }
    } else {
        "Type to filter"
    };
    let navigation = if extra_price.is_some() && (34..49).contains(&width) {
        footer_hint_line(&[
            ("Tab", "pane"),
            ("↑↓", "move"),
            ("Enter", "pick"),
            ("Esc", ""),
        ])
    } else if width >= 49 {
        footer_hint_line(&[
            ("←→/Tab", "pane"),
            ("↑↓", "move"),
            ("Enter", "select"),
            ("Esc", "cancel"),
        ])
    } else {
        footer_hint_line(&[("Tab", "pane"), ("↑↓", "move"), ("Esc", "cancel")])
    };
    let mut lines = Vec::new();
    if layout.footer.height >= 3 {
        lines.push(modal_subtitle(truncate_ascii(&info, width)));
    }
    if layout.footer.height >= 2 {
        lines.push(if let Some(price) = extra_price {
            footer_hint_line(&[(&price, ""), (tip, "")])
        } else if width < 49 {
            footer_hint_line(&[(tip, ""), ("Enter", "select")])
        } else {
            footer_hint_line(&[(tip, "")])
        });
    }
    lines.push(navigation);
    f.render_widget(Paragraph::new(lines).style(theme::panel()), layout.footer);
}

/// Keep the limits and warnings intact even when a long revision needs a
/// whole row. Put compact prices beside the hint only when they cannot fit.
fn compact_model_info(
    entry: &ModelOption,
    shown: ModelDetails,
    width: usize,
) -> (String, Option<String>) {
    use unicode_width::UnicodeWidthStr;

    let mut fields = Vec::new();
    if entry.unverified && shown != ModelDetails::ContextWithWarning {
        fields.push("⚠ unverified".to_string());
    }
    if !entry.catalog_drift.is_empty() {
        fields.push("⚠ catalog drift".to_string());
    }
    if shown == ModelDetails::NameOnly {
        fields.push(entry.context_window_label());
    }
    let price = entry.pricing_label();
    let mut info = fields.join(" · ");
    if info.is_empty() && price.width() <= width {
        return (price, None);
    }
    if info.width() + 3 + price.width() <= width {
        return (format!("{info} · {price}"), None);
    }
    let compact = if price.width() <= 18 {
        price
    } else {
        entry.pricing_compact()
    };
    if info.is_empty() {
        return (compact, None);
    }
    if info.width() + 3 + compact.width() <= width {
        info.push_str(" · ");
        info.push_str(&compact);
        return (info, None);
    }
    (info, Some(compact))
}

fn render_provider_pane(
    f: &mut Frame,
    area: Rect,
    picker: &ModelPickerState,
    view: &ModelPickerView<'_>,
) {
    let provider_capacity = pane_line_budget(area);
    let provider_rows = &view.provider_rows;
    let provider_cursor = picker
        .provider_cursor
        .min(provider_rows.len().saturating_sub(1));
    render_picker_column(
        f,
        area,
        "Provider",
        picker.active_pane == ModelPickerPane::Provider,
        picker_viewport_rows(
            provider_rows.len(),
            provider_cursor,
            picker.provider_offset,
            provider_capacity,
        )
        .map(|idx| {
            let entry = &provider_rows[idx];
            row_line(
                picker.active_pane == ModelPickerPane::Provider && idx == provider_cursor,
                compact_identifier(
                    &entry.provider_label,
                    usize::from(pane_body(area).width.saturating_sub(2)),
                ),
                None,
                true,
            )
        })
        .collect(),
    );
}

fn render_model_pane(
    f: &mut Frame,
    area: Rect,
    picker: &ModelPickerState,
    view: &ModelPickerView<'_>,
) -> ModelDetails {
    use unicode_width::UnicodeWidthStr;

    let mut shown = ModelDetails::NameOnly;
    let model_capacity = pane_line_budget(area);
    let model_rows = &view.filtered_models;
    let model_row_count = model_rows.len() + usize::from(view.reset_label.is_some());
    let model_cursor = picker.cursor.min(model_row_count.saturating_sub(1));
    let model_lines = if model_rows.is_empty() {
        let mut lines = view
            .reset_label
            .map(|reset_label| {
                row_line(
                    true,
                    reset_label.to_string(),
                    Some("clear this composer slot".to_string()),
                    true,
                )
            })
            .into_iter()
            .collect::<Vec<_>>();
        let empty_message = if view.provider_rows.is_empty() && picker.filter.is_empty() {
            "Run /authorize <provider>"
        } else {
            "No matching models"
        };
        lines.push(Line::from(Span::styled(empty_message, theme::dim())));
        lines
    } else {
        let inner_width = usize::from(pane_body(area).width);
        let visible = picker_viewport_rows(
            model_row_count,
            model_cursor,
            picker.model_offset,
            model_capacity,
        );
        // Pick a common column from visible names that leave space for
        // their context. A single long revision must not displace the rest.
        let reset = usize::from(view.reset_label.is_some());
        let column = visible
            .clone()
            .filter_map(|i| i.checked_sub(reset))
            .filter_map(|i| {
                let model = model_rows[i];
                let name = model.picker_model_label().width();
                (name + 4 + model.context_window_label().width() <= inner_width).then_some(name)
            })
            .max()
            .unwrap_or_default();
        visible
            .map(|idx| {
                if let Some(reset_label) = view.reset_label
                    && idx == 0
                {
                    return row_line(
                        idx == model_cursor,
                        reset_label.to_string(),
                        Some("clear this composer slot".to_string()),
                        true,
                    );
                }
                let selected = picker.active_pane == ModelPickerPane::Model && idx == model_cursor;
                let (line, details) =
                    model_row_line(selected, model_rows[idx - reset], inner_width, column);
                if selected {
                    shown = details;
                }
                line
            })
            .collect()
    };
    render_picker_column(
        f,
        area,
        "Model",
        picker.active_pane == ModelPickerPane::Model,
        model_lines,
    );
    shown
}

fn render_reasoning_pane(
    f: &mut Frame,
    area: Rect,
    picker: &ModelPickerState,
    view: &ModelPickerView<'_>,
) {
    let reasoning_capacity = pane_line_budget(area);
    let selected_model = view.selected_model;
    let reasoning_choices = selected_model
        .map(AppState::model_picker_reasoning_choices)
        .unwrap_or_default();
    let effort_lines = selected_model
        .map(|entry| {
            picker_viewport_rows(
                reasoning_choices.len(),
                picker.reasoning_cursor,
                picker.reasoning_offset,
                reasoning_capacity,
            )
            .map(|idx| {
                let reasoning = reasoning_choices[idx];
                let width = usize::from(pane_body(area).width.saturating_sub(2));
                let label = compact_identifier(&reasoning.to_string(), width);
                let remaining =
                    width.saturating_sub(unicode_width::UnicodeWidthStr::width(label.as_str()) + 2);
                let detail = reasoning_picker_detail(entry, reasoning)
                    .map(|text| truncate_ascii(&text, remaining))
                    .filter(|text| !text.is_empty());
                row_line(
                    picker.active_pane == ModelPickerPane::Reasoning
                        && idx == picker.reasoning_cursor,
                    label,
                    detail,
                    true,
                )
            })
            .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| vec![Line::from(Span::styled("default", theme::dim()))]);
    render_picker_column(
        f,
        area,
        "Reasoning",
        picker.active_pane == ModelPickerPane::Reasoning,
        effort_lines,
    );
}

/// The size the picker would use, as a short name.
fn size_name(picker: &ModelPickerState, entry: &ModelOption) -> String {
    match picker.size_choices(entry).get(picker.size_cursor) {
        Some(choice) => choice.label.clone(),
        None if picker.typed_size.is_empty() => "Custom".to_string(),
        None => picker.typed_size.clone(),
    }
}

/// What the size under the cursor means, or what is wrong with a typed one.
fn size_note(picker: &ModelPickerState, entry: &ModelOption) -> String {
    if let Some(choice) = picker.size_choices(entry).get(picker.size_cursor) {
        let mark = if choice.caution { "⚠ " } else { "" };
        return format!("{mark}{}: {}", choice.label, choice.note);
    }
    if picker.typed_size.is_empty() {
        return format!("Type a size: {}", entry.sizes.range_label());
    }
    match entry.sizes.parse(&picker.typed_size) {
        Ok(size) => {
            let choice = entry.sizes.choice(size, picker.used);
            let mark = if choice.caution { "⚠ " } else { "" };
            format!("{mark}{}: {}", choice.label, choice.note)
        }
        Err(problem) => problem.to_string(),
    }
}

fn render_size_pane(
    f: &mut Frame,
    area: Rect,
    picker: &ModelPickerState,
    view: &ModelPickerView<'_>,
) {
    let active = picker.active_pane == ModelPickerPane::Size;
    let lines = view.selected_model.map_or_else(Vec::new, |entry| {
        let choices = picker.size_choices(entry);
        let width = usize::from(pane_body(area).width.saturating_sub(2));
        picker_viewport_rows(
            choices.len() + 1,
            picker.size_cursor,
            picker.size_offset,
            pane_line_budget(area),
        )
        .map(|idx| {
            let (label, detail) = match choices.get(idx) {
                Some(choice) => (
                    choice.label.clone(),
                    if choice.caution {
                        Some(format!("⚠ {}", choice.note))
                    } else {
                        choice.chosen.then(|| "in use".to_string())
                    },
                ),
                None if picker.typed_size.is_empty() => ("Custom…".to_string(), None),
                None => (format!("Custom: {}", picker.typed_size), None),
            };
            let room =
                width.saturating_sub(unicode_width::UnicodeWidthStr::width(label.as_str()) + 2);
            let detail = detail
                .map(|text| truncate_ascii(&text, room))
                .filter(|text| !text.is_empty());
            row_line(active && idx == picker.size_cursor, label, detail, true)
        })
        .collect()
    });
    render_picker_column(f, area, "Context size", active, lines);
}

fn render_model_footer(
    f: &mut Frame,
    layout: &ModelPickerLayout,
    picker: &ModelPickerState,
    view: &ModelPickerView<'_>,
) {
    let selected_model = view.selected_model;
    let footer_width = layout.footer.width as usize;
    let summary = view
        .reset_label
        .filter(|_| view.reset_selected)
        .map(|label| format!("{label} · omit this model-chain override"))
        .or_else(|| {
            selected_model.map(|entry| match picker.active_pane {
                ModelPickerPane::Size => size_note(picker, entry),
                _ => selected_model_summary(entry, picker.selected_reasoning(entry)),
            })
        })
        .unwrap_or_else(|| {
            if view.provider_rows.is_empty() && picker.filter.is_empty() {
                "No authorized models — run /authorize <provider>; reset remains available"
            } else {
                "No models match the current filter"
            }
            .to_string()
        });
    // The footer band explains the picker before it reports on it: orientation, then
    // the selected model's summary and price, then the keys. No pane spends a body
    // row on text of its own.
    let price = selected_model
        .map(selected_model_price_text)
        .unwrap_or_default();
    // Only the active pane assigns shortcuts with a bare letter, so the cue belongs to
    // that pane rather than to a row the Reasoning list has to reserve.
    let mut hints = footer_hint_line(model_picker_hints(picker.active_pane));
    // The hint row never wraps, so the Reasoning-only cue is what yields when it would
    // push `Esc` past the footer's edge.
    if hints.width() > footer_width {
        hints = footer_hint_line(&[
            ("←→/Tab", "pane"),
            ("↑↓", "move"),
            ("Enter", "select"),
            (
                "letter",
                match picker.active_pane {
                    ModelPickerPane::Reasoning => "assign shortcut",
                    ModelPickerPane::Size => "your own size",
                    ModelPickerPane::Provider | ModelPickerPane::Model => "filter",
                },
            ),
            ("Esc", "cancel"),
        ]);
    }
    let mut footer_lines = if layout.help {
        model_picker_help_lines()
    } else {
        Vec::new()
    };
    if layout.help {
        footer_lines.extend(model_picker_summary_rows(&summary, &price, footer_width));
    } else {
        footer_lines.push(model_picker_summary_line(&summary, &price, footer_width));
    }
    footer_lines.push(hints_with_shortcut_usage(
        hints,
        selected_model,
        footer_width,
    ));
    f.render_widget(
        Paragraph::new(footer_lines)
            .style(theme::panel())
            .wrap(Wrap { trim: false }),
        layout.footer,
    );
}

/// The orientation lines are a luxury: they show only while the panes still get a
/// readable body, so a short terminal keeps its rows for models.
pub(super) const MODEL_PICKER_HELP_MIN_BODY_ROWS: u16 = 8;

fn model_picker_help_rows(width: u16) -> u16 {
    wrapped_lines_height(&model_picker_help_lines(), width.max(1) as usize) as u16
}

/// Rows the footer band takes, and whether it carries the orientation lines.
/// `body_rows` is the height the panes get while the band includes them; the layout
/// and `model_picker_rows` both pass that, so the measured popup and the drawn one
/// agree.
pub(super) fn model_picker_footer_rows(body_rows: u16, width: u16) -> (u16, bool) {
    // Two summary rows and the keys.
    let with_help = model_picker_help_rows(width).saturating_add(3);
    if body_rows >= MODEL_PICKER_HELP_MIN_BODY_ROWS {
        (with_help, true)
    } else {
        (2, false)
    }
}

/// Orientation above the summary: what a bare letter does where it is pressed.
/// The hint row below already names the keys that move and select.
fn model_picker_help_lines() -> Vec<Line<'static>> {
    let key = |text: &'static str| Span::styled(text, theme::body(theme::palette().text));
    let dim = |text: &'static str| Span::styled(text, theme::dim());
    vec![Line::from(vec![
        dim("Type to filter  ·  in Reasoning a letter binds "),
        key("/<key>"),
        dim(" to model + effort"),
    ])]
}

/// Provider, model, reasoning and size pane indices, in the order [`ModelPickerLayout`]
/// stores them.
pub(super) const MODEL_PICKER_PANE_PROVIDER: usize = 0;
pub(super) const MODEL_PICKER_PANE_MODEL: usize = 1;
pub(super) const MODEL_PICKER_PANE_REASONING: usize = 2;
pub(super) const MODEL_PICKER_PANE_SIZE: usize = 3;

/// Reasoning and size share the last column from this height on: two borders
/// and four rows each.
const MODEL_PICKER_SPLIT_MIN_ROWS: u16 = 12;
/// What the popup asks for on a tall terminal, so that both show.
pub(super) const MODEL_PICKER_SPLIT_ROWS: u16 = 16;

/// The picker's geometry. The renderer and [`model_picker_capacities`] both read
/// it, so the panes a list is windowed against are the panes that get drawn — a
/// split change can no longer leave the offset clamps on a stale height.
#[derive(Debug, Clone, Copy)]
pub(super) struct ModelPickerLayout {
    /// The filter row above the panes.
    pub filter: Rect,
    /// Provider and model panes, then the last column with reasoning above the
    /// context size. A pane without room is empty.
    pub panes: [Rect; 4],
    /// The footer band: the orientation lines, the selected-model summary and the
    /// hint row.
    pub footer: Rect,
    /// Whether the band carries the orientation lines.
    pub help: bool,
}

pub(super) fn model_picker_layout(area: Rect, picker: &ModelPickerState) -> ModelPickerLayout {
    let inner = theme::frame("Models", true).inner(area);
    if compact_picker(area) {
        let chunks = Layout::vertical([
            Constraint::Length(if inner.height >= 10 { 2 } else { 1 }),
            Constraint::Min(3),
            Constraint::Length(3),
        ])
        .split(inner);
        return ModelPickerLayout {
            filter: chunks[0],
            panes: [chunks[1]; 4],
            footer: chunks[2],
            help: false,
        };
    }
    let help_rows = model_picker_help_rows(inner.width);
    let body_with_help = inner
        .height
        .saturating_sub(1)
        .saturating_sub(help_rows.saturating_add(2));
    let (footer_rows, help) = model_picker_footer_rows(body_with_help, inner.width);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(footer_rows),
        ])
        .split(inner);
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(28),
            Constraint::Percentage(48),
            Constraint::Percentage(24),
        ])
        .split(chunks[1]);
    let settings = columns[2];
    let (reasoning, size) = if !picker.target.panes().contains(&ModelPickerPane::Size) {
        (settings, Rect::default())
    } else if settings.height >= MODEL_PICKER_SPLIT_MIN_ROWS {
        let halves = Layout::vertical([Constraint::Fill(1); 2]).split(settings);
        (halves[0], halves[1])
    } else if picker.active_pane == ModelPickerPane::Size {
        (Rect::default(), settings)
    } else {
        (settings, Rect::default())
    };
    ModelPickerLayout {
        filter: chunks[0],
        panes: [columns[0], columns[1], reasoning, size],
        footer: chunks[2],
        help,
    }
}

/// `(provider, model, reasoning, size)` rows each pane can show: its framed inner height,
/// measured by the same layout the renderer uses.
pub(crate) fn model_picker_capacities(area: Rect, picker: &ModelPickerState) -> [usize; 4] {
    model_picker_layout(area, picker)
        .panes
        .map(pane_line_budget)
}

fn picker_viewport_rows(
    len: usize,
    cursor: usize,
    offset: usize,
    capacity: usize,
) -> std::ops::Range<usize> {
    if len == 0 {
        return 0..0;
    }
    let capacity = capacity.max(1).min(len);
    let cursor = cursor.min(len.saturating_sub(1));
    let offset = offset.min(len.saturating_sub(capacity));
    let start = if cursor < offset {
        cursor
    } else if cursor >= offset.saturating_add(capacity) {
        cursor.saturating_add(1).saturating_sub(capacity)
    } else {
        offset
    };
    start..start.saturating_add(capacity)
}

fn model_picker_filter_line(filter: &str, width: usize) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;

    let prefix = "Filter models: ";
    let legend = "icons: ⚒︎ tools  ◉ vision  ∴ thinking";
    let prefix_width = UnicodeWidthStr::width(prefix);
    let legend_width = UnicodeWidthStr::width(legend);
    let minimum_filter_width = 8.max(filter.width());

    if width >= prefix_width + minimum_filter_width + legend_width + 2 {
        let used_width = prefix_width + filter.width() + legend_width;
        let gap = width.saturating_sub(used_width).max(2);
        return Line::from(vec![
            Span::styled(prefix, theme::muted()),
            Span::styled(filter.to_owned(), theme::body(theme::palette().text)),
            Span::styled(" ".repeat(gap), theme::dim()),
            Span::styled(legend, theme::dim()),
        ]);
    }

    let filter_width = width.saturating_sub(prefix_width);
    Line::from(vec![
        Span::styled(prefix, theme::muted()),
        Span::styled(
            crate::tui::widgets::text::path_suffix(filter, filter_width),
            theme::body(theme::palette().text),
        ),
    ])
}

/// Long model IDs often differ only in their revision suffix. Preserve
/// both ends, counting terminal cells and keeping graphemes intact.
fn compact_identifier(label: &str, width: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    let label = label.replace(['\n', '\r', '\t'], " ");
    if label.width() <= width {
        return label;
    }
    if width < 3 {
        return truncate_ascii(&label, width);
    }
    let mut tail = label.len();
    let mut remaining = width - 1;
    let suffix_budget = remaining / 2;
    for (offset, g) in label.grapheme_indices(true).rev() {
        if width - 1 - remaining + g.width() > suffix_budget {
            break;
        }
        remaining -= g.width();
        tail = offset;
    }
    let mut head = 0;
    for g in label[..tail].graphemes(true) {
        if g.width() > remaining {
            break;
        }
        remaining -= g.width();
        head += g.len();
    }
    format!("{}…{}", &label[..head], &label[tail..])
}

/// Details shown in full on this row. The compact footer supplies the rest.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ModelDetails {
    #[default]
    NameOnly,
    Context,
    ContextWithWarning,
}

fn model_row_line(
    selected: bool,
    entry: &ModelOption,
    width: usize,
    column: usize,
) -> (Line<'static>, ModelDetails) {
    use unicode_width::UnicodeWidthStr;

    let marker = if selected { "> " } else { "  " };
    let badges = shortcut_badges_for_model(entry).filter(|s| s.width() + 6 <= width);
    let reserved = badges.as_ref().map_or(0, |s| s.width() + 2);
    let available = width.saturating_sub(marker.width() + reserved);
    let label = entry.picker_model_label();
    let mut spans = vec![
        Span::styled(marker, theme::muted()),
        Span::styled(
            compact_identifier(label, available),
            theme::body(theme::palette().text),
        ),
    ];
    let mut shown = ModelDetails::NameOnly;
    let context = entry.context_window_label();
    // A long revision gets the whole row. Never present an estimate with its
    // uncertainty clipped, or split a capability icon across the pane edge.
    if label.width() <= column && column + 2 + context.width() <= available {
        let mut room = available - column - 2 - context.width();
        spans.push(Span::raw(" ".repeat(column - label.width() + 2)));
        spans.push(Span::styled(context, theme::dim()));
        shown = ModelDetails::Context;
        let icons = entry.feature_icons();
        if !icons.is_empty() && icons.width() + 2 <= room {
            room -= icons.width() + 2;
            spans.push(Span::styled(format!("  {icons}"), theme::dim()));
        }
        let warning = "  unverified";
        if entry.unverified && warning.width() <= room {
            spans.push(Span::styled(warning, theme::dim()));
            shown = ModelDetails::ContextWithWarning;
        }
    }
    if let Some(badges) = badges {
        spans.push(Span::styled(
            format!("  {badges}"),
            theme::label(theme::palette().tool),
        ));
    }
    (Line::from(spans), shown)
}

fn selected_model_summary(
    entry: &ModelOption,
    reasoning: crate::provider::ReasoningSelection,
) -> String {
    let mut parts = vec![
        entry.provider_label.clone(),
        entry.picker_model_label().to_string(),
        entry.context_window_label(),
    ];
    let icons = entry.feature_icons();
    if !icons.is_empty() {
        parts.push(icons);
    }
    parts.push(format!("reasoning: {reasoning}"));
    if !entry.parameter_preview.is_empty() {
        parts.push(entry.parameter_preview.clone());
    }
    parts.join(" · ")
}

/// The selected model's price and provenance, as one line of metadata. It joins
/// the summary in the picker footer instead of sitting under the model list, so
/// no pane spends a body row on text.
fn selected_model_price_text(entry: &ModelOption) -> String {
    let mut parts = vec![format!("price: {}", entry.pricing_label())];
    if !entry.catalog_drift.is_empty() {
        parts.push("⚠ catalog drift".to_string());
    }
    if entry.unverified {
        parts.push("⚠ unverified live model".to_string());
    }
    // Where the model's metadata came from is diagnostic noise when everything agrees;
    // the footer keeps that line about the model, not about the catalog.
    let sources = entry.metadata_sources.compact_label();
    if (!entry.catalog_drift.is_empty() || entry.unverified) && !sources.is_empty() {
        parts.push(format!("sources: {sources}"));
    }
    parts.join(" · ")
}

/// The selected model's summary and price, wrapped over the two rows a tall
/// popup keeps for them. It is always two rows, so the panes do not move with
/// the cursor.
fn model_picker_summary_rows(summary: &str, price: &str, width: usize) -> Vec<Line<'static>> {
    let summary_line = Line::from(Span::styled(summary.to_string(), theme::dim()));
    let price_line = Line::from(Span::styled(truncate_ascii(price, width), theme::muted()));
    let mut both = summary_line.clone();
    if !price.is_empty() {
        both.push_span(Span::styled(" · ", theme::muted()));
        both.push_span(Span::styled(price.to_string(), theme::muted()));
    }
    let summary_fits = summary_line.width() <= width;
    let mut rows = if both.width() > width && summary_fits {
        // The price keeps its own row before its words split over two.
        vec![summary_line, price_line]
    } else {
        let wrapped = wrap_line(&both, width);
        if wrapped.len() <= 2 {
            wrapped
        } else {
            let summary = truncate_ascii(summary, width);
            vec![Line::from(Span::styled(summary, theme::dim())), price_line]
        }
    };
    rows.resize(2, Line::default());
    rows
}

/// The one summary row a short popup has: the selected model's summary, then its price when the
/// row can hold both. When it cannot, the price drops rather than pushing the
/// footer onto a third row. Both halves are clipped on purpose: this is
/// single-row chrome, not a table cell.
fn model_picker_summary_line(summary: &str, price: &str, width: usize) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;

    // Cells the summary keeps when the price shares the row.
    const MIN_SUMMARY_WIDTH: usize = 12;
    const SEPARATOR: &str = " · ";

    let price = truncate_ascii(
        price,
        width.saturating_sub(MIN_SUMMARY_WIDTH + SEPARATOR.len()),
    );
    let price_width = UnicodeWidthStr::width(price.as_str());
    if price.is_empty() || price_width + MIN_SUMMARY_WIDTH + SEPARATOR.len() > width {
        return Line::from(Span::styled(truncate_ascii(summary, width), theme::dim()));
    }
    Line::from(vec![
        Span::styled(
            truncate_ascii(summary, width - price_width - SEPARATOR.len()),
            theme::dim(),
        ),
        Span::styled(SEPARATOR, theme::muted()),
        Span::styled(price, theme::muted()),
    ])
}

/// Append the shortcut *invocation* hint to the button row, right-aligned so
/// it reads as a trailing legend rather than another key hint. Pairs with the
/// Reasoning pane's "press letter → shortcut" assignment cue: shows the
/// selected model's own bindings (`/g /h`) when it has them, otherwise the
/// `/[letter]` template so the mechanism is discoverable before anything is
/// assigned. Dropped entirely when the row is too narrow to hold both.
fn hints_with_shortcut_usage(
    mut hints: Line<'static>,
    entry: Option<&ModelOption>,
    width: usize,
) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;

    let label = "shortcut usage: ";
    let usage = entry
        .map(|entry| {
            let mut keys = Vec::new();
            for (key, _reasoning) in &entry.shortcut_bindings {
                let key = key.as_char();
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            if keys.is_empty() {
                "/[letter]".to_string()
            } else {
                keys.iter()
                    .map(|key| format!("/{key}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        })
        .unwrap_or_else(|| "/[letter]".to_string());

    let hints_width: usize = hints
        .spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum();
    let usage_width = label.len() + UnicodeWidthStr::width(usage.as_str());
    // Only attach the legend when it fits with at least two cells of breathing
    // room after the key hints; otherwise the button row stands alone.
    if width > hints_width + usage_width + 2 {
        let gap = width - hints_width - usage_width;
        hints
            .spans
            .push(Span::styled(" ".repeat(gap), theme::dim()));
        hints.spans.push(Span::styled(label, theme::muted()));
        hints.spans.push(Span::styled(usage, theme::dim()));
    }
    hints
}

fn shortcut_badges_for_model(entry: &ModelOption) -> Option<String> {
    shortcut_badges(
        entry
            .shortcut_bindings
            .iter()
            .map(|(key, _reasoning)| key.as_char()),
    )
}

fn shortcut_badges_for_reasoning(
    entry: &ModelOption,
    reasoning: crate::provider::ReasoningSelection,
) -> Option<String> {
    shortcut_badges(
        entry
            .shortcut_bindings
            .iter()
            .filter(move |(_key, bound_reasoning)| *bound_reasoning == reasoning)
            .map(|(key, _reasoning)| key.as_char()),
    )
}

fn reasoning_picker_detail(
    entry: &ModelOption,
    reasoning: crate::provider::ReasoningSelection,
) -> Option<String> {
    let mut details = Vec::new();
    if entry.recommended_reasoning == Some(reasoning) {
        details.push("recommended".to_string());
    }
    if entry.discouraged_reasoning.contains(&reasoning) {
        details.push("long reasoning risk".to_string());
    }
    if let Some(shortcuts) = shortcut_badges_for_reasoning(entry, reasoning) {
        details.push(shortcuts);
    }
    (!details.is_empty()).then(|| details.join(" · "))
}

fn shortcut_badges(keys: impl Iterator<Item = char>) -> Option<String> {
    let keys = keys.map(|key| key.to_string()).collect::<Vec<_>>();
    (!keys.is_empty()).then_some(keys.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ReasoningSelection;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn reasoning_detail_labels_recommendation_and_risk() {
        let mut entry = crate::tui::test_utils::model_option("opencode", "OpenCode Go", "glm-5.2");
        entry.recommended_reasoning = Some(ReasoningSelection::Default);
        entry.discouraged_reasoning = vec![ReasoningSelection::High, ReasoningSelection::Max];

        assert_eq!(
            reasoning_picker_detail(&entry, ReasoningSelection::Default).as_deref(),
            Some("recommended")
        );
        assert_eq!(
            reasoning_picker_detail(&entry, ReasoningSelection::Max).as_deref(),
            Some("long reasoning risk")
        );
        assert_eq!(
            reasoning_picker_detail(&entry, ReasoningSelection::Medium),
            None
        );
    }

    #[test]
    fn composer_reset_and_authorization_guidance_render_without_models() {
        let area = Rect::new(0, 0, 90, 18);
        let picker = crate::tui::app::ModelPickerState {
            target: crate::tui::app::ModelPickerTarget::ComposerPrimary(Box::new(
                crate::tui::agent_composer::AgentComposerState::new(),
            )),
            ..Default::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test backend should initialize");

        terminal
            .draw(|frame| render_model_picker(frame, area, &picker, &[]))
            .expect("picker should render");
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();

        assert!(text.contains("> Parent default"));
        assert!(text.contains("/authorize <provider>"));
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, width: u16, row: u16) -> String {
        buffer
            .content()
            .iter()
            .skip(row as usize * width as usize)
            .take(width as usize)
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn the_model_summary_wraps_to_its_two_rows_instead_of_losing_the_end() {
        let text = |summary: &str, price: &str| {
            model_picker_summary_rows(summary, price, 40)
                .iter()
                .map(Line::to_string)
                .collect::<Vec<_>>()
        };
        let summary = "Model · 200k context · reasoning: medium";
        let rows = text(summary, "$3 in · $15 out");
        assert_eq!(rows.len(), 2);
        assert!(rows.join(" ").contains("reasoning: medium"), "{rows:?}");
        assert!(rows[1].contains("$15 out"), "{rows:?}");
        assert_eq!(text("Short", "").len(), 2, "the panes never move");

        let long = "word ".repeat(30);
        let rows = text(&long, "$3 in");
        assert_eq!((rows.len(), rows[1].as_str()), (2, "$3 in"));
    }

    #[test]
    fn panes_share_one_border_row_and_the_footer_holds_price_and_hints() {
        let area = Rect::new(0, 0, 100, 30);
        let layout = model_picker_layout(area, &ModelPickerState::default());
        let pane_bottom = layout.panes[MODEL_PICKER_PANE_PROVIDER].bottom();
        for pane in layout.panes[..3].iter() {
            assert_eq!(pane.y, layout.panes[0].y, "every column starts on one row");
        }
        let size = layout.panes[MODEL_PICKER_PANE_SIZE];
        assert_eq!(
            size.y,
            layout.panes[MODEL_PICKER_PANE_REASONING].bottom(),
            "the context size sits under reasoning"
        );
        for pane in [layout.panes[MODEL_PICKER_PANE_MODEL], size] {
            assert_eq!(pane.bottom(), pane_bottom, "every column ends on one row");
        }
        // The band carries the orientation line here, because 30 rows leave the panes
        // plenty: one help row, two summary rows and the hint row.
        assert!(layout.help, "a roomy terminal shows the orientation line");
        assert_eq!(layout.footer.height, 4, "help, summary and hints");
        assert!(
            layout.footer.y >= pane_bottom,
            "the footer starts below the panes"
        );

        let cramped = model_picker_layout(Rect::new(0, 0, 60, 12), &ModelPickerState::default());
        assert!(
            !cramped.help,
            "a short terminal gives its rows to the panes instead"
        );

        let entries = vec![
            crate::tui::test_utils::model_option("opencode", "OpenCode Go", "glm-5.2"),
            crate::tui::test_utils::model_option("opencode", "OpenCode Go", "kimi-k2"),
        ];
        let picker = crate::tui::app::ModelPickerState::default();
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height))
            .expect("test backend should initialize");
        terminal
            .draw(|frame| render_model_picker(frame, area, &picker, &entries))
            .expect("picker should render");
        let buffer = terminal.backend().buffer();
        let text = buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();

        assert!(text.contains("reasoning"), "the summary renders: {text}");
        assert!(
            text.contains("price:"),
            "the price joins the summary: {text}"
        );
        assert!(text.contains("select"), "the key hints render: {text}");

        // The regression this layout fixes: the price used to be drawn on the
        // panes' bottom border row.
        let border_row = row_text(buffer, area.width, pane_bottom - 1);
        assert!(
            !border_row.contains("price:") && !border_row.contains("reasoning"),
            "the shared border row stays a border: {border_row:?}"
        );
        // The band reads top-down: orientation, then the selected model, then the keys.
        let help_row = row_text(buffer, area.width, layout.footer.y);
        assert!(
            help_row.contains("binds") && help_row.contains("/<key>"),
            "the first line explains the letter shortcut: {help_row:?}"
        );
        let hint_row = row_text(buffer, area.width, layout.footer.y + 3);
        assert!(
            hint_row.contains("pane") && hint_row.contains("move"),
            "the hint row names the keys the first line leaves out: {hint_row:?}"
        );
        let price_row = row_text(buffer, area.width, layout.footer.y + 2);
        assert!(
            price_row.contains("price: unpriced"),
            "the price stays in one piece under the summary: {price_row:?}"
        );
    }
}

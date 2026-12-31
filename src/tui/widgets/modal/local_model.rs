use super::picker_common::*;
use super::*;
use crate::tui::local_model_wizard::{
    LocalModelMetadataField, LocalModelSetupField, LocalModelWizardState, LocalModelWizardStep,
};

const METADATA_TABLE_WIDTH: u16 = 68;
const METADATA_MODEL_WIDTH: usize = 26;
const METADATA_VALUE_WIDTH: usize = 8;
const METADATA_MARKER_WIDTH: usize = 2;
const METADATA_CONTEXT_LABEL: &str = "  ctx ";
const METADATA_OUTPUT_LABEL: &str = " out ";
const METADATA_TOOLS_LABEL: &str = " tools ";
/// Label-column pad for the Setup-step form fields.
const WIZARD_LABEL_PAD: usize = 13;

pub(super) fn render_local_model_wizard(
    f: &mut Frame,
    area: Rect,
    state: &LocalModelWizardState,
    scroll: u16,
) {
    let index = match state.step {
        LocalModelWizardStep::Setup => 1,
        LocalModelWizardStep::SelectModels => 2,
        LocalModelWizardStep::Metadata => 3,
        LocalModelWizardStep::Review => 4,
    };
    let title = format!("Local Model Wizard - {} · {index}/4", state.step.title());
    let footer = wizard_footer_lines(state);
    let body = render_wizard_chrome(f, area, &title, &footer);
    if body.height == 0 || body.width == 0 {
        return;
    }
    let (header_area, step_area) = step_bands(body);

    render_wizard_header(f, header_area, state);
    match state.step {
        LocalModelWizardStep::Setup => render_setup_step(f, step_area, state),
        LocalModelWizardStep::SelectModels => render_select_step(f, step_area, state),
        LocalModelWizardStep::Metadata => render_metadata_step(f, step_area, state),
        LocalModelWizardStep::Review => {
            render_scroll_body(f, step_area, &review_lines(state), None, scroll);
        }
    }
    if step_area.width >= METADATA_TABLE_WIDTH {
        set_wizard_cursor(f, area, state);
    }
}

/// The header band and the step band inside a wizard body, shared by the renderer
/// and the cursor placement so the two cannot drift.
fn step_bands(body: Rect) -> (Rect, Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(4)])
        .split(body);
    (chunks[0], chunks[1])
}

/// Where the chrome puts the wizard body: the frame inner minus the pinned hint
/// band. Pure, so the cursor math and the renderer cannot disagree.
fn wizard_body_area(area: Rect, state: &LocalModelWizardState) -> Rect {
    let inner = theme::frame(String::new(), true).inner(area);
    wizard_body_regions(inner, &wizard_footer_lines(state)).0
}

fn render_wizard_header(f: &mut Frame, area: Rect, state: &LocalModelWizardState) {
    let mut lines = vec![Line::from(vec![
        Span::styled("Provider ", theme::muted()),
        Span::styled(
            if state.provider_id.is_empty() {
                "<unset>".to_string()
            } else {
                state.provider_id.clone()
            },
            theme::body(theme::palette().text),
        ),
        Span::styled("  Server ", theme::muted()),
        Span::styled(state.preset.label(), theme::body(theme::palette().text)),
        Span::styled("  Models ", theme::muted()),
        Span::styled(
            state.selected_model_count().to_string(),
            theme::body(theme::palette().text),
        ),
    ])];
    if let Some(error) = &state.error {
        lines.push(Line::from(Span::styled(
            error.clone(),
            theme::body(theme::palette().error),
        )));
    } else if let Some(status) = &state.status {
        lines.push(Line::from(Span::styled(status.clone(), theme::dim())));
    } else {
        lines.push(Line::from(""));
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn render_setup_step(f: &mut Frame, area: Rect, state: &LocalModelWizardState) {
    let api_key_display = if state.api_key.is_empty() {
        String::new()
    } else {
        "*".repeat(
            unicode_segmentation::UnicodeSegmentation::graphemes(state.api_key.as_str(), true)
                .count(),
        )
    };
    let preset = state.preset.label();
    let credential_storage = state.credential_persistence.label();

    // (label, value, field, editable). The server preset is a toggle, not a
    // text input, so it gets no cursor.
    let fields: [(&str, &str, LocalModelSetupField, bool); 6] = [
        ("Server", preset, LocalModelSetupField::Preset, false),
        (
            "Name",
            state.display_name.as_str(),
            LocalModelSetupField::DisplayName,
            true,
        ),
        (
            "Provider ID",
            state.provider_id.as_str(),
            LocalModelSetupField::ProviderId,
            true,
        ),
        (
            "Base URL",
            state.base_url.as_str(),
            LocalModelSetupField::BaseUrl,
            true,
        ),
        (
            "API key",
            api_key_display.as_str(),
            LocalModelSetupField::ApiKey,
            true,
        ),
        (
            "Store key",
            credential_storage,
            LocalModelSetupField::CredentialStorage,
            false,
        ),
    ];

    let form_fields = fields
        .iter()
        .map(|&(label, value, field, editable)| FormField {
            label,
            value,
            active: state.setup_field == field,
            caret: if editable {
                state.text_cursor.map_or(FieldCaret::End, FieldCaret::At)
            } else {
                FieldCaret::None
            },
            value_style: theme::body(theme::palette().text),
        })
        .collect::<Vec<_>>();
    let (lines, cursor) = form_field_lines(&form_fields, WIZARD_LABEL_PAD, area.width);

    // Pre-wrapped to `area.width`; no ratatui word-wrap so the cursor below stays
    // in step with the rendered rows.
    let selected = lines
        .iter()
        .position(|line| line.spans.first().is_some_and(|s| s.content == "> "))
        .unwrap_or(0) as u16;
    let offset = cursor
        .map_or(selected, |(row, _)| row)
        .saturating_add(1)
        .saturating_sub(area.height);
    f.render_widget(
        Paragraph::new(lines)
            .style(theme::panel())
            .scroll((offset, 0)),
        area,
    );

    if !state.loading
        && let Some((row, col)) = cursor
    {
        f.set_cursor_position(clamp_cursor(
            area,
            area.x + col,
            area.y + row.saturating_sub(offset),
        ));
    }
}

fn render_select_step(f: &mut Frame, area: Rect, state: &LocalModelWizardState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(3)])
        .split(area);
    let (field_lines, (crow, ccol)) = wrapped_input_field(
        vec![Span::styled("Manual model: ", theme::muted())],
        &state.manual_model_input,
        theme::body(theme::palette().text),
        chunks[0].width,
    );
    f.render_widget(
        Paragraph::new(field_lines)
            .style(theme::panel())
            .scroll((crow, 0)),
        chunks[0],
    );
    if !state.loading {
        f.set_cursor_position(clamp_cursor(chunks[0], chunks[0].x + ccol, chunks[0].y));
    }

    let lines = if state.models.is_empty() {
        ListView::from(vec![Line::from(Span::styled(
            "No fetched models",
            theme::dim(),
        ))])
    } else {
        let rows = state
            .models
            .iter()
            .enumerate()
            .map(|(idx, model)| {
                let checkbox = if model.selected { "[x] " } else { "[ ] " };
                row_line(
                    idx == state.model_cursor,
                    format!("{checkbox}{}", model.remote_model),
                    None,
                    true,
                )
            })
            .collect::<Vec<_>>();
        let heights = rows
            .iter()
            .map(|line| row_line_height(line, pane_body(chunks[1]).width, TABLE_MARKER_WIDTH))
            .collect::<Vec<_>>();
        let shown = visible_rows(pane_body(chunks[1]), &heights, state.model_cursor);
        ListView::new(rows[shown.clone()].to_vec(), shown, rows.len())
    };
    render_picker_column(f, chunks[1], "Fetched Models", true, lines);
}

fn render_metadata_step(f: &mut Frame, area: Rect, state: &LocalModelWizardState) {
    let indices = state.visible_model_indices();
    if area.width < METADATA_TABLE_WIDTH
        && let Some(model) = state.active_model()
    {
        let header = format!(
            "{}/{}  {}",
            state.model_cursor + 1,
            indices.len(),
            model.remote_model
        );
        let fields = [
            (
                "ctx",
                model.context_window.as_str(),
                LocalModelMetadataField::ContextWindow,
            ),
            (
                "out",
                model.output_limit.as_str(),
                LocalModelMetadataField::OutputLimit,
            ),
            (
                "tools",
                if model.tool_call { "yes" } else { "no" },
                LocalModelMetadataField::ToolCalls,
            ),
        ]
        .map(|(label, value, field)| FormField {
            label,
            value,
            active: state.metadata_field == field,
            caret: if field == LocalModelMetadataField::ToolCalls {
                FieldCaret::None
            } else {
                FieldCaret::End
            },
            value_style: theme::body(theme::palette().text),
        });
        let (mut lines, cursor) = form_field_lines(&fields, 5, area.width);
        lines.insert(
            0,
            modal_heading(truncate_ascii(&header, area.width as usize)),
        );
        let active = cursor.map_or(lines.len() as u16, |(row, _)| row + 2);
        let offset = active.saturating_sub(area.height);
        f.render_widget(
            Paragraph::new(lines)
                .style(theme::panel())
                .scroll((offset, 0)),
            area,
        );
        if !state.loading
            && let Some((row, col)) = cursor
        {
            f.set_cursor_position(clamp_cursor(
                area,
                area.x + col,
                area.y + (row + 1).saturating_sub(offset),
            ));
        }
        return;
    }
    let visible = visible_picker_rows(indices.len(), state.model_cursor, area.height as usize);
    let lines = if indices.is_empty() {
        vec![Line::from(Span::styled("No selected models", theme::dim()))]
    } else {
        visible
            .filter_map(|row| {
                let idx = *indices.get(row)?;
                let model = state.models.get(idx)?;
                let selected = row == state.model_cursor;
                let tool = if model.tool_call { "yes" } else { "no" };
                let marker = if selected { "> " } else { "  " };
                Some(Line::from(vec![
                    Span::styled(marker, theme::body(theme::palette().agent_accent)),
                    Span::styled(
                        pad_ascii(&model.remote_model, METADATA_MODEL_WIDTH),
                        theme::body(theme::palette().text),
                    ),
                    Span::styled(METADATA_CONTEXT_LABEL, theme::muted()),
                    Span::styled(
                        pad_ascii(&model.context_window, METADATA_VALUE_WIDTH),
                        metadata_style(
                            selected,
                            state.metadata_field == LocalModelMetadataField::ContextWindow,
                        ),
                    ),
                    Span::styled(METADATA_OUTPUT_LABEL, theme::muted()),
                    Span::styled(
                        pad_ascii(
                            if model.output_limit.is_empty() {
                                "-"
                            } else {
                                &model.output_limit
                            },
                            METADATA_VALUE_WIDTH,
                        ),
                        metadata_style(
                            selected,
                            state.metadata_field == LocalModelMetadataField::OutputLimit,
                        ),
                    ),
                    Span::styled(METADATA_TOOLS_LABEL, theme::muted()),
                    Span::styled(
                        tool.to_string(),
                        metadata_style(
                            selected,
                            state.metadata_field == LocalModelMetadataField::ToolCalls,
                        ),
                    ),
                ]))
            })
            .collect()
    };
    f.render_widget(
        Paragraph::new(lines)
            .style(theme::panel())
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn metadata_style(selected: bool, active: bool) -> Style {
    if selected && active {
        theme::body(theme::palette().agent_accent)
    } else {
        theme::body(theme::palette().text)
    }
}

pub(super) fn local_review_scroll(area: Rect, state: &LocalModelWizardState) -> u16 {
    if state.step != LocalModelWizardStep::Review {
        return 0;
    }
    let step = step_bands(wizard_body_area(area, state)).1;
    detail_max_scroll(step, &review_lines(state))
}
fn review_lines(state: &LocalModelWizardState) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(vec![
            Span::styled("Name: ", theme::muted()),
            Span::styled(
                state.display_name.clone(),
                theme::body(theme::palette().text),
            ),
        ]),
        Line::from(vec![
            Span::styled("Provider ID: ", theme::muted()),
            Span::styled(
                state.provider_id.clone(),
                theme::body(theme::palette().text),
            ),
        ]),
        Line::from(vec![
            Span::styled("Server: ", theme::muted()),
            Span::styled(state.preset.label(), theme::body(theme::palette().text)),
        ]),
        Line::from(vec![
            Span::styled("Base URL: ", theme::muted()),
            Span::styled(state.base_url.clone(), theme::body(theme::palette().text)),
        ]),
        Line::from(vec![
            Span::styled("Store key: ", theme::muted()),
            Span::styled(
                state.credential_persistence.label(),
                theme::body(theme::palette().text),
            ),
        ]),
        Line::from(vec![
            Span::styled("Files: ", theme::muted()),
            Span::styled(
                format!(
                    "providers/{}.toml and models/{}.toml",
                    state.provider_id, state.provider_id
                ),
                theme::body(theme::palette().text),
            ),
        ]),
        Line::from(""),
    ];
    for model in state.models.iter().filter(|model| model.selected) {
        let output = if model.output_limit.trim().is_empty() {
            "default"
        } else {
            model.output_limit.trim()
        };
        let tools = if model.tool_call { "tools" } else { "no tools" };
        let context = if model.context_window.trim().is_empty() {
            "unknown"
        } else {
            model.context_window.trim()
        };
        lines.push(Line::from(vec![
            Span::styled("- ", theme::muted()),
            Span::styled(
                model.remote_model.clone(),
                theme::body(theme::palette().text),
            ),
            Span::styled(
                format!("  ctx {context}  out {output}  {tools}"),
                theme::dim(),
            ),
        ]));
    }
    lines
}

/// The wizard's hint rows, pinned to the bottom edge of its chrome.
fn wizard_footer_lines(state: &LocalModelWizardState) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let second = footer_hint_line(local_model_step_hints(state.step));
    if state.loading {
        lines.push(Line::from(Span::styled("Working...", theme::dim())));
    } else {
        if state.step != LocalModelWizardStep::Review {
            lines.push(second);
        }
    }
    if let Some(hint) = wizard_hint(state) {
        lines.push(Line::from(Span::styled(hint, theme::dim())));
    }
    if state.loading {
        lines.push(footer_hint_line(&[("Esc", "cancel")]))
    } else {
        lines.push(footer_hint_line(local_model_base_hints(state.step)));
    }
    lines
}

/// Step-specific guidance for the field being edited. The metadata step is
/// where users get stuck: both numeric fields accept blank, and blank means
/// something different for each one.
fn wizard_hint(state: &LocalModelWizardState) -> Option<&'static str> {
    match state.step {
        LocalModelWizardStep::SelectModels
            if state.editing_existing || state.models.iter().any(|model| !model.selected) =>
        {
            Some("New models start unchecked; Space toggles, Enter advances.")
        }
        LocalModelWizardStep::Metadata => Some(match state.metadata_field {
            LocalModelMetadataField::ContextWindow => {
                "ctx: window the server serves (--ctx-size / num_ctx); blank = unknown"
            }
            LocalModelMetadataField::OutputLimit => {
                "out: max output tokens per reply; blank = server default"
            }
            LocalModelMetadataField::ToolCalls => "Space toggles tool calling for this model",
        }),
        LocalModelWizardStep::Setup
        | LocalModelWizardStep::SelectModels
        | LocalModelWizardStep::Review => None,
    }
}

fn set_wizard_cursor(f: &mut Frame, area: Rect, state: &LocalModelWizardState) {
    if state.loading {
        return;
    }
    // Setup and SelectModels place their own wrap-aware cursors inside their
    // render fns; only the Metadata table cursor is positioned here.
    let LocalModelWizardStep::Metadata = state.step else {
        return;
    };
    let indices = state.visible_model_indices();
    if indices.is_empty() || state.active_model().is_none() {
        return;
    }
    let column = match state.metadata_field {
        LocalModelMetadataField::ContextWindow => metadata_context_value_column(),
        LocalModelMetadataField::OutputLimit => metadata_output_value_column(),
        LocalModelMetadataField::ToolCalls => return,
    };
    let len = match state.metadata_field {
        LocalModelMetadataField::ContextWindow => state
            .active_model()
            .map(|model| unicode_width::UnicodeWidthStr::width(model.context_window.as_str()))
            .unwrap_or(0),
        LocalModelMetadataField::OutputLimit => state
            .active_model()
            .map(|model| unicode_width::UnicodeWidthStr::width(model.output_limit.as_str()))
            .unwrap_or(0),
        LocalModelMetadataField::ToolCalls => 0,
    };
    // The same two splits the renderer makes: the chrome's body, then the step band
    // under the header row pair.
    let body = wizard_body_area(area, state);
    let (_, body_area) = step_bands(body);
    let body_height = body_area.height as usize;
    let visible = visible_picker_rows(indices.len(), state.model_cursor, body_height);
    let row = state.model_cursor.saturating_sub(visible.start);
    // Metadata values are short numbers, but clamp anyway so the cursor can
    // never leave the modal box.
    let inner = theme::frame(String::new(), true).inner(area);
    f.set_cursor_position(clamp_cursor(
        inner,
        body_area.x + column + len as u16,
        body_area.y + row as u16,
    ));
}

fn metadata_context_value_column() -> u16 {
    (METADATA_MARKER_WIDTH + METADATA_MODEL_WIDTH + METADATA_CONTEXT_LABEL.len()) as u16
}

fn metadata_output_value_column() -> u16 {
    (METADATA_MARKER_WIDTH
        + METADATA_MODEL_WIDTH
        + METADATA_CONTEXT_LABEL.len()
        + METADATA_VALUE_WIDTH
        + METADATA_OUTPUT_LABEL.len()) as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::local_model_wizard::LocalModelWizardModel;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn metadata_context_cursor_lands_at_value_end() {
        let mut state = LocalModelWizardState {
            step: LocalModelWizardStep::Metadata,
            metadata_field: LocalModelMetadataField::ContextWindow,
            models: vec![LocalModelWizardModel {
                remote_model: "qwen/qwen3.6-35b-a3b".to_string(),
                display_name: None,
                selected: true,
                context_window: "30000".to_string(),
                output_limit: String::new(),
                tool_call: true,
            }],
            ..LocalModelWizardState::default()
        };
        state.model_cursor = 0;

        let mut terminal =
            Terminal::new(TestBackend::new(120, 12)).expect("test backend should initialize");
        terminal
            .draw(|f| render_local_model_wizard(f, Rect::new(0, 0, 120, 12), &state, 0))
            .expect("wizard should render");

        let cursor = terminal
            .get_cursor_position()
            .expect("cursor should be visible");
        // Anchored to the padded body rect (Padding::horizontal(1)), matching
        // where the value text actually renders.
        assert_eq!(cursor, Position { x: 41, y: 3 });
    }

    #[test]
    fn metadata_cursor_uses_display_width() {
        let mut state = LocalModelWizardState {
            step: LocalModelWizardStep::Metadata,
            metadata_field: LocalModelMetadataField::ContextWindow,
            models: vec![LocalModelWizardModel {
                remote_model: "qwen/qwen3.6-35b-a3b".to_string(),
                display_name: None,
                selected: true,
                context_window: "界界".to_string(),
                output_limit: String::new(),
                tool_call: true,
            }],
            ..LocalModelWizardState::default()
        };
        state.model_cursor = 0;

        let mut terminal =
            Terminal::new(TestBackend::new(120, 12)).expect("test backend should initialize");
        terminal
            .draw(|f| render_local_model_wizard(f, Rect::new(0, 0, 120, 12), &state, 0))
            .expect("wizard should render");

        let cursor = terminal
            .get_cursor_position()
            .expect("cursor should be visible");
        assert_eq!(cursor, Position { x: 40, y: 3 });
    }

    #[test]
    fn metadata_and_select_steps_render_their_guidance() {
        let area = Rect::new(0, 0, 100, 24);
        let mut state = LocalModelWizardState {
            step: LocalModelWizardStep::Metadata,
            models: vec![LocalModelWizardModel {
                remote_model: "qwen3:8b".to_string(),
                display_name: None,
                selected: true,
                context_window: String::new(),
                output_limit: String::new(),
                tool_call: true,
            }],
            ..LocalModelWizardState::default()
        };
        let mut terminal =
            Terminal::new(TestBackend::new(area.width, area.height)).expect("test backend");

        let screen = |terminal: &Terminal<TestBackend>| -> String {
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect()
        };

        terminal
            .draw(|frame| render_local_model_wizard(frame, area, &state, 0))
            .expect("metadata step should render");
        assert!(
            screen(&terminal).contains("blank = unknown"),
            "the context field must explain what a blank window means"
        );

        state.metadata_field = LocalModelMetadataField::OutputLimit;
        terminal
            .draw(|frame| render_local_model_wizard(frame, area, &state, 0))
            .expect("output field should render");
        assert!(screen(&terminal).contains("blank = server default"));

        state.metadata_field = LocalModelMetadataField::ToolCalls;
        terminal
            .draw(|frame| render_local_model_wizard(frame, area, &state, 0))
            .expect("tools field should render");
        assert!(screen(&terminal).contains("toggles tool calling"));

        state.step = LocalModelWizardStep::SelectModels;
        state.editing_existing = true;
        terminal
            .draw(|frame| render_local_model_wizard(frame, area, &state, 0))
            .expect("select step should render");
        assert!(
            screen(&terminal).contains("New models start unchecked"),
            "an edit must say that newly discovered models stay unticked"
        );
    }

    #[test]
    fn setup_and_review_steps_render_their_content() {
        let area = Rect::new(0, 0, 100, 18);
        let mut state = LocalModelWizardState {
            display_name: "Local Test".to_string(),
            provider_id: "local-test".to_string(),
            base_url: "http://localhost:1234/v1".to_string(),
            ..LocalModelWizardState::default()
        };
        let backend = TestBackend::new(area.width, area.height);
        let mut terminal = Terminal::new(backend).expect("test backend should initialize");
        terminal
            .draw(|frame| render_local_model_wizard(frame, area, &state, 0))
            .expect("setup step should render");
        let setup: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(setup.contains("Local Model Wizard - Setup"));
        assert!(setup.contains("http://localhost:1234/v1"));
        assert!(setup.contains("protected file"));

        state.step = LocalModelWizardStep::Review;
        terminal
            .draw(|frame| render_local_model_wizard(frame, area, &state, 0))
            .expect("review step should render");
        let review: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(review.contains("Local Model Wizard - Review"));
        assert!(review.contains("providers/local-test.toml"));
        assert!(review.contains("protected file"));
    }
}

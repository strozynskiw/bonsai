use super::*;
use crate::tui::event::{ModeAxisId, ModeRow, SettingId, SettingsRow};
use crate::tui::widgets::modal::picker_common::{visible_picker_rows, visible_weighted_rows};

#[test]
fn model_picker_visible_rows_keep_cursor_in_view() {
    // The cursor is centred in the viewport, so early rows keep it near the
    // top, mid-list rows stay roughly centred, and the last page pins to
    // the bottom edge of the list.
    assert_eq!(visible_picker_rows(20, 0, 5), 0..5);
    assert_eq!(visible_picker_rows(20, 4, 5), 2..7);
    assert_eq!(visible_picker_rows(20, 5, 5), 3..8);
    assert_eq!(visible_picker_rows(20, 19, 5), 15..20);
    assert_eq!(visible_picker_rows(3, 2, 12), 0..3);
}

fn provider_manager_row(index: usize) -> crate::commands::inventory::ProviderEntry {
    crate::commands::inventory::ProviderEntry {
        connection_id: format!("prov-{index}"),
        display_name: format!("Provider {index:02}"),
        origin: crate::commands::inventory::ProviderOrigin::BuiltIn,
        enabled: true,
        authorized: false,
        current: false,
        model_count: 0,
        discovery: crate::model_catalog::DiscoveryKind::Generic,
        base_url: String::new(),
        credential_label: None,
        auth_hint: None,
    }
}

fn render_provider_manager_lines(
    offset: &std::cell::Cell<usize>,
    area: Rect,
    cursor: usize,
) -> String {
    let rows: Vec<_> = (0..12).map(provider_manager_row).collect();
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("test backend should initialize");
    terminal
        .draw(|frame| render_provider_manager(frame, area, offset, &rows, "", false, cursor))
        .expect("provider manager should render");
    buffer_text(terminal.backend().buffer())
}

#[test]
fn provider_manager_scrolls_only_at_window_edges() {
    // A body that shows fewer rows than the list; the cursor should travel
    // inside the window without shifting it (model-picker semantics), and the
    // window advances only when the cursor crosses the bottom edge.
    let offset = std::cell::Cell::new(0);
    let area = Rect::new(0, 0, 80, 10);

    let top = render_provider_manager_lines(&offset, area, 0);
    assert!(top.contains("> Provider 00"));

    // Move the cursor within the first window: the top row must stay visible
    // (the old behavior pinned the cursor to the bottom and scrolled here).
    let mid = render_provider_manager_lines(&offset, area, 1);
    assert!(
        mid.contains("Provider 00"),
        "window must not shift while the cursor moves inside it"
    );
    assert!(mid.contains("> Provider 01"));

    // Walk the cursor past the bottom edge: the window advances and the top
    // row scrolls out.
    let mut past_edge = String::new();
    for cursor in 0..=8 {
        past_edge = render_provider_manager_lines(&offset, area, cursor);
    }
    assert!(past_edge.contains("> Provider 08"));
    assert!(
        !past_edge.contains("Provider 00"),
        "window must advance once the cursor crosses the bottom edge"
    );

    // Walking back up: the window stays until the cursor crosses the top edge.
    let back_inside = render_provider_manager_lines(&offset, area, 7);
    assert!(
        back_inside.contains("Provider 08"),
        "window must not shift while moving up inside it"
    );
    let mut back_top = String::new();
    for cursor in (0..=7).rev() {
        back_top = render_provider_manager_lines(&offset, area, cursor);
    }
    assert!(back_top.contains("> Provider 00"));
}

#[test]
fn compact_model_rows_show_each_warning_once_and_keep_assumptions_visible() {
    let mut entry = model_picker_entry("local", "Local", "base");
    entry.context_window = None;
    entry.unverified = true;
    for width in [40, 49, 64, 75, 80] {
        let buffer = render_model_picker_pane_to_buffer(
            Rect::new(0, 0, width, 16),
            std::slice::from_ref(&entry),
            0,
            ModelPickerPane::Model,
        );
        let text = buffer_text(&buffer);
        assert!(text.contains("> base"), "{text}");
        assert_eq!(text.matches("unverified").count(), 1, "{text}");
        assert_eq!(text.matches("~120k ctx (assumed)").count(), 1, "{text}");
        assert!(text.contains("unpriced"), "{text}");
    }
}

#[test]
fn compact_model_rows_align_context_for_different_name_lengths() {
    let entries = [
        model_picker_entry("local", "Local", "base"),
        model_picker_entry("local", "Local", "longer-model"),
    ];
    for width in [49, 64, 75, 80, 160] {
        let buffer = render_model_picker_pane_to_buffer(
            Rect::new(0, 0, width, 18),
            &entries,
            0,
            ModelPickerPane::Model,
        );
        let text = buffer_text(&buffer);
        let offsets: Vec<_> = text
            .lines()
            .filter(|s| s.contains("> base") || s.contains("  longer-model"))
            .filter_map(|s| s.find(" ctx"))
            .collect();
        assert_eq!(offsets.len(), 2, "{text}");
        assert_eq!(offsets[0], offsets[1], "{text}");
    }
}

#[test]
fn compact_model_rows_keep_uncertainty_and_price_for_a_long_revision() {
    let mut entry = model_picker_entry(
        "local",
        "Local",
        "project-planner-extended-context-latest-2026-12-17",
    );
    entry.context_window = None;
    entry.unverified = true;
    entry.pricing = Some(
        crate::provider::ModelPricing::new(3_000_000, 15_000_000)
            .with_cache_rates(Some(300_000), None),
    );
    for width in [40, 49, 64, 80] {
        let buffer = render_model_picker_pane_to_buffer(
            Rect::new(0, 0, width, 12),
            std::slice::from_ref(&entry),
            0,
            ModelPickerPane::Model,
        );
        let text = buffer_text(&buffer);
        for part in ["12-17", "unverified", "~120k ctx (assumed)", "Enter", "Esc"] {
            assert!(text.contains(part), "missing {part}\n{text}");
        }
        assert!(
            text.contains("3$/0.3$/15$") || text.contains("out $15/M"),
            "{text}"
        );
    }
}

#[test]
fn compact_model_rows_keep_the_unknown_maximum_visible() {
    let entry = model_picker_entry("local", "Local", "mock-model");
    for width in [40, 49] {
        let buffer = render_model_picker_pane_to_buffer(
            Rect::new(0, 0, width, 12),
            std::slice::from_ref(&entry),
            0,
            ModelPickerPane::Size,
        );
        let text = buffer_text(&buffer);
        for part in [
            "Automatic",
            "120k",
            "unknown",
            "Type a size",
            "Enter",
            "Esc",
        ] {
            assert!(text.contains(part), "missing {part}\n{text}");
        }
    }
}

#[test]
fn long_model_ids_keep_the_last_selected_revision_visible() {
    let entries = (1..=90)
        .map(|id| {
            model_picker_entry(
                "local",
                "Local",
                &format!("project-planner-extended-context-latest-qwen-instruct-2026-12-{id:02}"),
            )
        })
        .collect::<Vec<_>>();
    for (width, height) in [(140, 40), (180, 55), (220, 65)] {
        let area = Rect::new(0, 0, width, height);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let picker = crate::tui::app::ModelPickerState {
            active_pane: ModelPickerPane::Model,
            cursor: entries.len() - 1,
            ..Default::default()
        };
        terminal
            .draw(|frame| render_model_picker(frame, area, &picker, &entries))
            .unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.lines()
                .any(|line| line.contains("> project") && line.contains("-90")),
            "{width} {text}"
        );
        assert!(text.contains("-89"), "{width} {text}");
    }
}

#[test]
fn model_picker_provider_column_uses_names_and_scrolls_rows() {
    let area = Rect::new(0, 0, 82, 11);
    let entries = vec![
        model_picker_entry("provider-one-id", "Provider One", "model-one"),
        model_picker_entry("provider-two-id", "Provider Two", "model-two"),
        model_picker_entry("provider-three-id", "Provider Three", "model-three"),
        model_picker_entry("provider-four-id", "Provider Four", "model-four"),
        model_picker_entry("provider-five-id", "Provider Five", "model-five"),
    ];
    let top = render_model_picker_to_buffer(area, &entries, 0);
    let scrolled = render_model_picker_to_buffer(area, &entries, 4);
    let top_text = buffer_text(&top);
    let scrolled_text = buffer_text(&scrolled);

    assert!(top_text.contains("> Provider One"));
    assert!(top_text.contains("Provider Three"));
    assert!(!top_text.contains("provider-one-id"));
    assert!(!top_text.contains("provider-two-id"));
    assert!(scrolled_text.contains("> Provider Five"));
    assert!(!scrolled_text.contains("Provider One"));
    assert!(!scrolled_text.contains("provider-five-id"));
}

#[test]
fn model_picker_uses_short_model_names_when_canonical_id_is_available() {
    let area = Rect::new(0, 0, 100, 12);
    let mut entry = model_picker_entry("codex", "Codex", "gpt-5.5");
    entry.connection_id = "codex".to_string();
    entry.model_id = Some("openai/gpt-5.5".to_string());

    let buffer = render_model_picker_to_buffer(area, &[entry], 0);
    let text = buffer_text(&buffer);

    assert!(text.contains("gpt-5.5"));
    assert!(!text.contains("openai/gpt-5.5"));
    assert!(!text.contains("remote: gpt-5.5"));
}

#[test]
fn model_picker_shows_input_cached_and_output_pricing() {
    let area = Rect::new(0, 0, 160, 12);
    let mut entry = model_picker_entry("anthropic", "Anthropic", "claude-sonnet-4-5");
    entry.pricing = Some(
        crate::provider::ModelPricing::new(3_000_000, 15_000_000)
            .with_cache_rates(Some(300_000), None),
    );

    let buffer = render_model_picker_to_buffer(area, &[entry], 0);
    let rows = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>();
    let text = rows.join("\n");
    let model_row = rows
        .iter()
        .find(|row| row.contains("claude-sonnet-4-5"))
        .expect("model row should render");
    let price_row = rows
        .iter()
        .find(|row| row.contains("price:"))
        .expect("price footer row should render");

    assert!(
        !model_row.contains("$3/M"),
        "price moved out of model row: {model_row}"
    );
    assert!(price_row.contains("in $3/M"));
    assert!(price_row.contains("cached $0.30/M"));
    assert!(price_row.contains("out $15/M"));
    // The compact model row still carries the context window.
    assert!(text.contains("131k ctx"), "{text}");
}

#[test]
fn model_picker_shows_refreshed_metadata_source_and_catalog_drift() {
    let area = Rect::new(0, 0, 180, 12);
    let mut entry = model_picker_entry("opencode", "OpenCode Go", "qwen3.7-max");
    entry.metadata_sources.pricing = Some(crate::model_catalog::ModelMetadataSource::ModelsDev);
    entry.catalog_drift = vec!["pricing differs from models.dev".to_string()];

    let buffer = render_model_picker_to_buffer(area, &[entry], 0);
    let text = buffer_text(&buffer);

    assert!(text.contains("price: unpriced"), "{text}");
    assert!(text.contains("sources: price:models.dev"), "{text}");
    assert!(text.contains("⚠ catalog drift"), "{text}");
}

#[test]
fn model_picker_shows_capability_icons_and_assumed_context() {
    let area = Rect::new(0, 0, 160, 12);
    let mut entry = model_picker_entry("lm-local", "LM Studio", "qwen3-coder");
    entry.context_window = None;
    entry.unverified = true;
    entry.features = vec![
        crate::model_catalog::ModelFeature::ToolCall,
        crate::model_catalog::ModelFeature::Attachment,
        crate::model_catalog::ModelFeature::Reasoning,
    ];

    let buffer = render_model_picker_to_buffer(area, &[entry], 0);
    let text = buffer_text(&buffer);

    assert!(text.contains("~120k ctx (assumed)"), "{text}");
    assert!(text.contains("unverified"), "{text}");
    assert!(text.contains("⚒︎"), "{text}");
    assert!(text.contains("◉"), "{text}");
    assert!(text.contains("∴"), "{text}");
    assert!(text.contains("icons:"), "{text}");
    assert!(text.contains("⚒︎ tools"), "{text}");
    assert!(text.contains("◉ vision"), "{text}");
    assert!(text.contains("∴ thinking"), "{text}");
    assert!(!text.contains("🔨"), "{text}");
    assert!(!text.contains("👁"), "{text}");
    assert!(!text.contains("🧠"), "{text}");
    assert!(!text.contains("tools · vision"), "{text}");
}

#[test]
fn model_picker_shows_shortcut_badges_for_assigned_letters() {
    let area = Rect::new(0, 0, 160, 12);
    let mut entry = model_picker_entry("codex", "Codex", "gpt-5.5");
    entry.shortcut_bindings = vec![
        (
            crate::model_role::ModelShortcutKey::new('a').unwrap(),
            crate::provider::ReasoningSelection::Default,
        ),
        (
            crate::model_role::ModelShortcutKey::new('m').unwrap(),
            crate::provider::ReasoningSelection::Default,
        ),
        (
            crate::model_role::ModelShortcutKey::new('z').unwrap(),
            crate::provider::ReasoningSelection::Default,
        ),
    ];

    let entries = vec![entry];
    let buffer = render_model_picker_to_buffer(area, &entries, 0);
    let text = buffer_text(&buffer);

    assert!(text.contains("a/m/z"), "{text}");
    assert!(text.contains("shortcut usage: /a /m /z"), "{text}");
    // The assignment cue moved out of the Reasoning pane's bottom row and into
    // the footer, where it shows only while that pane is the active one.
    // The picker states what a bare letter does in the focused pane: it filters here,
    // and assigns a shortcut once the Reasoning pane is active.
    assert!(text.contains("letter filter"), "{text}");

    let reasoning = super::support::render_model_picker_pane_to_buffer(
        area,
        &entries,
        0,
        crate::tui::app::ModelPickerPane::Reasoning,
    );
    let reasoning_text = buffer_text(&reasoning);
    assert!(
        reasoning_text.contains("letter assign shortcut"),
        "the active Reasoning pane advertises letter assignment: {reasoning_text}"
    );
}

#[test]
fn the_context_size_pane_says_what_a_size_means() {
    let mut entry = super::support::model_picker_entry("codex", "Codex", "big");
    entry.sizes.maximum = Some(500_000);
    entry.sizes.price_rise = Some(crate::context_size::PriceRise {
        above: 272_000,
        percent: 200,
    });
    // Wide shows it under reasoning, a short popup in its place, and a narrow
    // one as the fourth step.
    for (width, height, step) in [(120, 34, ""), (100, 16, ""), (78, 20, "4/4")] {
        let text = buffer_text(&super::support::render_model_picker_pane_to_buffer(
            Rect::new(0, 0, width, height),
            std::slice::from_ref(&entry),
            0,
            crate::tui::app::ModelPickerPane::Size,
        ));
        for part in ["Context size", "> Automatic", "128k", step] {
            assert!(text.contains(part), "{part} at {width}x{height}: {text}");
        }
        assert!(text.contains("the model's maximum, 500k"), "{text}");
    }
}

#[test]
fn compact_permission_shows_both_commands_and_the_decision_keys() {
    let area = Rect::new(0, 0, 40, 10);
    let text = buffer_text(&render_to_buffer(
        area,
        "echo EXACT_APPROVAL_A && echo EXACT_APPROVAL_B",
        0,
    ));
    for part in [
        "EXACT_APPROVAL_A",
        "EXACT_APPROVAL_B",
        "this directory.",
        "D/Esc deny",
        "N never",
    ] {
        assert!(text.contains(part), "missing {part}: {text}");
    }
}

#[test]
fn compact_help_keeps_filter_tail_and_complete_key_hints() {
    let area = Rect::new(0, 0, 40, 10);
    let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
    app.modal = Some(ModalKind::Detail(
        crate::tui::event::DetailModal::CommandHelp,
    ));
    let text = buffer_text(&render_app_to_buffer(area, &app));
    for part in [
        "Slash commands",
        "results",
        "Enter insert",
        "Esc close",
        "/keys shortcuts",
    ] {
        assert!(text.contains(part), "missing {part}: {text}");
    }
    app.modal_ui
        .help_filter
        .insert(&format!("{}tail", "界".repeat(40)));
    let text = buffer_text(&render_app_to_buffer(area, &app));
    for part in ["tail▏", "0 results", "No matches", "Esc close"] {
        assert!(text.contains(part), "missing {part}: {text}");
    }
}

#[test]
fn compact_search_keeps_the_caret_in_one_row() {
    let area = Rect::new(0, 0, 40, 10);
    let line = modal_search_header(area, &format!("{}tail", "界".repeat(40)), true);
    assert!(line.width() <= 36);
    assert!(line.to_string().ends_with("tail▏"));
}

#[test]
fn command_help_renders_command_board_with_provider_manager() {
    // Keep the entire command board visible in the test viewport.
    let area = Rect::new(0, 0, 160, 130);
    let buffer = render_command_help_to_buffer(area);
    let text = buffer_text(&buffer);

    assert!(text.contains("Commands"));
    assert!(text.contains("/authorize [provider]"));
    assert!(text.contains("Choose a provider to authorize"));
    assert!(text.contains("/model <number|"));
    // `/providers` (the manager) is registered; the old singular `/provider`
    // command stays removed.
    assert!(text.contains("/providers"));
    assert!(!text.contains("/provider "));
}

#[test]
fn command_help_never_cuts_a_command() {
    for width in [40, 80, 120, 140, 200] {
        let buffer = render_command_help_to_buffer(Rect::new(0, 0, width, 400));
        // Usage lines may break, so compare the text without its layout.
        let text: String = buffer_text(&buffer)
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '│')
            .collect();
        for command in crate::commands::COMMANDS
            .iter()
            .filter(|command| !matches!(command.menu, crate::commands::CommandMenu::SameAs(_)))
        {
            let label = command_help_label(command).replace(' ', "");
            assert!(text.contains(&label), "{width} columns cut {label}");
        }
    }
}

#[test]
fn command_help_is_one_column_on_a_wide_terminal() {
    let buffer = render_command_help_to_buffer(Rect::new(0, 0, 200, 130));
    let text = buffer_text(&buffer);
    assert_eq!(text.matches("Action").count(), 1, "{text}");
    for command in crate::commands::COMMANDS {
        if matches!(command.menu, crate::commands::CommandMenu::SameAs(_)) {
            continue;
        }
        assert!(
            text.contains(command.description),
            "{} wraps at 200 columns",
            command.name
        );
    }
}

#[test]
fn keys_lists_each_function_key_once_in_order() {
    let listed = |bindings: &crate::tui::keymap::bindings::KeyBindings| {
        shortcuts_text(bindings)
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|key| key.len() == 2 && key.starts_with('F'))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        listed(&Default::default()),
        ["F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9"]
    );
    let text = shortcuts_text(&Default::default());
    assert!(text.contains("after a rejected prompt: choose a model"));
    assert!(text.contains("Work and Find: refresh"));
    // Frame, padding and scrollbar take six of the 80 columns.
    for line in text.lines() {
        assert!(line.chars().count() <= 74, "wraps at 80 columns: {line}");
    }
}

#[test]
fn command_help_scrolls_to_the_last_command_on_a_short_terminal() {
    let _guard = crate::tui::theme::TEST_LOCK.blocking_lock();
    let last = crate::commands::COMMANDS
        .last()
        .map(command_help_label)
        .expect("the built-in roster is not empty");
    for area in [Rect::new(0, 0, 100, 24), Rect::new(0, 0, 160, 24)] {
        let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::CommandHelp,
        ));
        let draw = |app: &AppState| {
            let mut terminal =
                Terminal::new(TestBackend::new(area.width, area.height)).expect("test backend");
            terminal
                .draw(|frame| render(frame, area, app))
                .expect("command help renders");
            buffer_text(terminal.backend().buffer())
        };

        let top = draw(&app);
        assert!(
            !top.contains(&last),
            "{area:?}: the roster overflows: {top}"
        );
        assert!(top.contains("Up/Down move"), "{area:?}: {top}");

        let max = max_modal_scroll(&app, area).expect("the board reports its clamp");
        assert!(max > 0, "{area:?}");
        app.modal_ui.modal_scroll = max;
        let bottom = draw(&app);
        assert!(
            bottom.contains(&last),
            "{area:?}: last command reachable: {bottom}"
        );
        // The chrome stays put while the body scrolls.
        assert!(bottom.contains("Slash commands"), "{area:?}");
        assert!(bottom.contains("Esc close"), "{area:?}");
    }
}

#[test]
fn command_help_lists_custom_commands_and_skipped_files() {
    let root = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let commands = root.path().join(".bonsai/commands");
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(
        commands.join("review-pr.md"),
        "---\ndescription: Review a pull request\nargument-hint: <number>\n---\nReview $ARGUMENTS",
    )
    .unwrap();
    std::fs::write(commands.join("help.md"), "shadow").unwrap();
    let registry = crate::resource::command::CommandRegistry::load_from(
        root.path(),
        home.path(),
        true,
        crate::commands::is_builtin_command,
    );

    let rows = command_help_rows(&registry);
    assert!(rows.iter().any(|row| row.label == "/review-pr <number>"
        && row.description == "Review a pull request (custom)"));
    assert!(
        rows.iter()
            .any(|row| row.label == "! help.md" && row.description.contains("built-in /help"))
    );
    // Custom rows lead so they stay visible on a board the built-ins fill.
    assert_eq!(rows[0].label, "/review-pr <number>");
    assert_eq!(rows[1].label, "! help.md");
    assert_eq!(
        rows[2].label,
        command_help_label(&crate::commands::COMMANDS[0])
    );
}

#[test]
fn picker_selection_is_arrow_only_without_row_highlight() {
    // Selection is signalled by the `> ` marker alone; the label carries no
    // reversed-row highlight and its style is identical whether selected or not.
    let selected = row_line(true, "row".to_string(), None, true);
    let unselected = row_line(false, "row".to_string(), None, true);
    assert_eq!(selected.spans[0].content.as_ref(), "> ");
    assert_eq!(unselected.spans[0].content.as_ref(), "  ");
    assert_eq!(selected.spans[1].style, unselected.spans[1].style);
    assert!(
        !selected.spans[1]
            .style
            .add_modifier
            .contains(Modifier::REVERSED)
    );
}

#[test]
fn theme_picker_renders_themes_with_arrow_selection() {
    let _guard = theme::TEST_LOCK.blocking_lock();
    theme::reset_registry_for_tests();
    // Moving the cursor shows a preview; the chosen theme stays marked.
    theme::auto::preview(2);
    let area = Rect::new(0, 0, 96, 14);
    let buffer = render_theme_picker_to_buffer(area, 2);
    let text = buffer_text(&buffer);

    assert!(text.contains("Themes"));
    assert!(text.contains("forest"));
    assert!(
        text.contains("warm mossy dark (default) · current"),
        "{text}"
    );
    assert!(text.contains("match the terminal: forest when dark, paper when light"));
    assert!(text.contains("L/D use when light/dark"));
    assert!(text.contains("> ocean"));
    assert!(text.contains("paper"));
    assert!(text.contains("Enter save"));
    assert!(text.contains("Esc cancel"));
    assert!(!text.contains(">>"));
    theme::reset_registry_for_tests();
}

#[test]
fn theme_picker_labels_custom_theme_provenance() {
    let _guard = theme::TEST_LOCK.blocking_lock();
    theme::reset_registry_for_tests();
    theme::install_custom_theme_for_tests("mytheme", theme::ThemeSource::Project);
    // The custom theme is appended last; put the cursor on it so it scrolls into
    // the visible window (there are more built-ins than fit at once).
    let cursor = theme::theme_count();
    let area = Rect::new(0, 0, 96, 22);
    let buffer = render_theme_picker_to_buffer(area, cursor);
    let text = buffer_text(&buffer);

    assert!(text.contains("mytheme"), "custom theme listed: {text}");
    assert!(
        text.contains("project theme"),
        "provenance tag shown: {text}"
    );
    theme::reset_registry_for_tests();
}

#[test]
fn authorize_provider_picker_authorized_name_is_green() {
    let provider = ProviderOption {
        provider_id: "opencode".to_string(),
        provider_label: "OpenCode Go".to_string(),
        authorized: true,
        current: false,
        uses_endpoint_auth_form: false,
    };
    let columns = AuthorizeProviderColumns {
        provider: 16,
        details: 40,
    };
    let line = authorize_provider_line(&provider, &columns, false);

    let name = line
        .spans
        .iter()
        .find(|span| span.content.as_ref().contains("OpenCode Go"))
        .expect("provider name should render");
    assert_eq!(name.style.fg, Some(theme::palette().success));
}

#[test]
fn authorize_provider_picker_keeps_auth_text_out_of_rows() {
    let provider = ProviderOption {
        provider_id: "opencode".to_string(),
        provider_label: "OpenCode Go".to_string(),
        authorized: true,
        current: false,
        uses_endpoint_auth_form: false,
    };
    let columns = AuthorizeProviderColumns {
        provider: 16,
        details: 40,
    };
    let line = authorize_provider_line(&provider, &columns, false);
    let row = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();

    assert!(row.contains("opencode"));
    assert!(!row.contains("authorized"));
}

#[test]
fn authorize_provider_picker_renders_supported_providers() {
    let area = Rect::new(0, 0, 50, 12);
    let buffer = render_authorize_providers_to_buffer(area);
    let text = buffer_text(&buffer);

    assert!(text.contains("Authorize Provider"));
    assert!(text.contains("✓ OpenCode Go"));
    assert!(text.contains("> ○ Codex"));
    assert!(text.contains("opencode"));
    assert!(text.contains("✓ authorized / ○ not authorized"));
    assert!(text.contains("authorize"));
}

#[test]
fn session_picker_renders_dense_header_and_single_row_sessions() {
    let area = Rect::new(0, 0, 100, 18);
    let mut sessions = vec![
        session_summary(
            1,
            "Inspect startup crash",
            "codex",
            "gpt-5.5",
            "completed",
            14,
        ),
        session_summary(
            2,
            "Polish sessions",
            "anthropic",
            "claude-sonnet-4",
            "active",
            9,
        ),
    ];
    let first_session_id = sessions[0].id;
    sessions[0].latest_task = Some(Box::new(crate::storage::TaskRun {
        id: crate::storage::TaskRunId::from_raw(10),
        session_id: first_session_id,
        episode_seq: Some(1),
        goal_id: "goal-1".to_string(),
        goal: "Inspect startup crash".to_string(),
        outcome: Some(crate::storage::TaskOutcome::Blocked),
        terminal_reason: Some(crate::storage::TaskTerminalReason::new(
            crate::storage::TaskTerminalReasonCode::BudgetExhausted,
            "Run budget exhausted.",
        )),
        started_at_ms: 1,
        ended_at_ms: Some(2),
    }));
    let buffer = render_sessions_to_buffer(area, &sessions, 1);
    let rows = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>();
    let text = rows.join("\n");

    assert!(text.contains("ID"));
    assert!(text.contains("Session"));
    assert!(text.contains("Updated"));
    assert!(text.contains("Lifecycle"));
    assert!(text.contains("Task"));
    assert!(text.contains("Msgs"));

    let first = rows
        .iter()
        .find(|row| row.contains("Inspect startup crash"))
        .expect("first session should render");
    assert!(first.contains("completed"));
    assert!(first.contains("blocked"));
    assert!(first.contains("14"));

    let selected = rows
        .iter()
        .find(|row| row.contains("Polish sessions"))
        .expect("selected session should render");
    assert!(selected.contains(">"));
    assert!(selected.contains("active"));
    assert!(selected.contains("9"));
}

#[test]
fn session_picker_wraps_a_long_title_instead_of_clipping_it() {
    let area = Rect::new(0, 0, 60, 16);
    let sessions = vec![session_summary(
        42,
        "This session title is intentionally long enough to wrap onto another row",
        "minimax-coding-plan",
        "a-very-long-model-name-that-will-not-fit",
        "completed",
        123,
    )];
    let buffer = render_sessions_to_buffer(area, &sessions, 0);
    let text = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>()
        .join("\n");

    // Prose wraps: the tail of the title survives onto continuation rows instead
    // of being elided at the column edge.
    let rows = text.lines().collect::<Vec<_>>();
    let first = rows
        .iter()
        .position(|row| row.contains("This session"))
        .expect("the title's first fragment renders");
    assert!(
        rows[first + 1..]
            .iter()
            .any(|row| row.contains("wrap onto another")),
        "the end of a long title stays readable: {text}"
    );
    for row in text.lines() {
        assert!(
            row.chars().count() <= area.width as usize,
            "a wrapped row never runs past the frame: {row:?}"
        );
    }
}

#[test]
fn oversized_titles_keep_neighbors_and_metadata_in_both_pickers() {
    let title = format!("{}END-42", "Release notes ".repeat(35));
    let titles = ["Earlier", &title, "Later"];
    let sessions: Vec<_> = titles
        .iter()
        .enumerate()
        .map(|(i, name)| session_summary(41 + i as i64, name, "test", "mock-model", "completed", 2))
        .collect();
    let plans: Vec<_> = titles
        .iter()
        .enumerate()
        .map(|(i, name)| saved_plan(41 + i as i64, name, Some("main"), "draft"))
        .collect();
    for (width, height) in [(45, 12), (80, 20), (106, 14), (144, 25)] {
        let area = Rect::new(0, 0, width, height);
        let sessions = buffer_text(&render_sessions_to_buffer(area, &sessions, 1));
        let plans = buffer_text(&render_plans_to_buffer(area, &plans, "", 1));
        for text in [&sessions, &plans] {
            for part in ["Earlier", "Release notes", "…", "END-42", "Later", "Esc"] {
                assert!(
                    text.contains(part),
                    "missing {part} at {width}x{height}: {text}"
                );
            }
        }
        assert!(sessions.contains("completed"), "{sessions}");
        assert!(plans.contains("draft") && plans.contains("main"), "{plans}");
    }
}

#[test]
fn single_row_plan_picker_shows_selected_record_instead_of_headers() {
    let area = Rect::new(0, 0, 112, 6);
    let plans = [saved_plan(42, "Selected plan", Some("main"), "draft")];
    let text = buffer_text(&render_plans_to_buffer(area, &plans, "", 0));
    assert!(
        text.contains("> 42") && text.contains("Selected plan"),
        "{text}"
    );
    assert!(text.contains("Esc"), "{text}");
}

#[test]
fn session_picker_uses_project_name_when_summary_is_empty() {
    let area = Rect::new(0, 0, 100, 12);
    let sessions = vec![session_summary(77, "", "codex", "gpt-5.5", "completed", 9)];
    let buffer = render_sessions_to_buffer(area, &sessions, 0);
    let text = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(text.contains("/tmp/project"));
    assert!(!text.contains("No prior sessions"));
}

#[test]
fn session_picker_empty_state_keeps_table_header() {
    let area = Rect::new(0, 0, 80, 12);
    let buffer = render_sessions_to_buffer(area, &[], 0);
    let text = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(text.contains("No prior sessions"));
}

#[test]
fn plan_picker_renders_search_columns_and_selected_marker() {
    let area = Rect::new(0, 0, 100, 18);
    let plans = vec![
        saved_plan(1, "Parser cleanup", Some("main"), "draft"),
        saved_plan(2, "Plan library", Some("feature/plans"), "started"),
    ];
    let buffer = render_plans_to_buffer(area, &plans, "plan", 0);
    let rows = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>();
    let text = rows.join("\n");

    assert!(text.contains("Search: plan"));
    assert!(text.contains("Plan"));
    assert!(text.contains("Branch"));
    assert!(text.contains("Updated"));
    assert!(text.contains("Status"));
    assert!(text.contains("Items"));
    assert!(!text.contains("Parser cleanup"));

    let selected = rows
        .iter()
        .find(|row| row.contains("Plan library"))
        .expect("filtered plan should render");
    assert!(selected.contains(">"));
    assert!(selected.contains("feature/plans"));
    assert!(selected.contains("started"));
    assert!(selected.contains("2s/3t"));
}

#[test]
fn plan_picker_without_plans_says_how_to_save_one() {
    let area = Rect::new(0, 0, 80, 12);
    let buffer = render_plans_to_buffer(area, &[], "", 0);
    let text = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(!text.contains("Branch"), "no header without rows: {text}");
    assert!(text.contains("No saved plans"));
    assert!(text.contains("/save"), "{text}");
}

#[test]
fn plan_picker_updated_column_uses_latest_update_time() {
    let area = Rect::new(0, 0, 100, 12);
    let now = current_time_ms();
    let three_days_ms = 3 * 24 * 60 * 60 * 1000;
    let plans = vec![saved_plan_with_times(
        9,
        "Started plan",
        now - three_days_ms,
        now,
    )];

    let buffer = render_plans_to_buffer(area, &plans, "", 0);
    let text = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(text.contains("<1m ago"));
    assert!(!text.contains("3d ago"));
}

#[test]
fn task_list_preserves_full_task_ids() {
    let area = Rect::new(0, 0, 100, 24);
    let tasks = vec![task_snapshot(
        "bg-1",
        "printf task-output",
        BackgroundTaskStatus::Succeeded,
    )];
    let buffer = render_tasks_to_buffer(area, &tasks, 0);
    let text = buffer_text(&buffer);

    assert!(text.contains("bg-1"));
    assert!(text.contains("Background Tasks"));
    assert!(text.contains("Selected Task"));
}

#[test]
fn task_list_wraps_a_long_command_instead_of_clipping_it() {
    let area = Rect::new(0, 0, 70, 20);
    let long_command = format!("printf {}", "very-long-command ".repeat(6));
    let tasks = vec![task_snapshot(
        "bg-1",
        &long_command,
        BackgroundTaskStatus::Running,
    )];
    let buffer = render_tasks_to_buffer(area, &tasks, 0);
    let rows = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>();
    let text = rows.join("\n");

    // Prose wraps: the command's own characters continue across rows rather than
    // being elided at the column edge, so the text survives even mid-word.
    let squashed = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();
    assert!(
        squashed.matches("verylongcommand").count() >= 3,
        "the command's text is carried across rows, not clipped: {text}"
    );
    for row in &rows {
        assert!(row.chars().count() <= area.width as usize);
    }
}

#[test]
fn task_list_detail_shows_command_cwd_status_exit_and_tail() {
    let area = Rect::new(0, 0, 110, 50);
    let tasks = vec![task_snapshot(
        "bg-1",
        "printf task-output",
        BackgroundTaskStatus::Succeeded,
    )];
    let buffer = render_tasks_to_buffer(area, &tasks, 0);
    let text = buffer_text(&buffer);

    assert!(text.contains("Status"));
    assert!(text.contains("succeeded"));
    assert!(text.contains("Exit/timeout"));
    assert!(text.contains("exit 0"));
    assert!(text.contains("Command"));
    assert!(text.contains("printf task-output"));
    assert!(text.contains("Cwd"));
    assert!(text.contains("/tmp/project"));
    assert!(text.contains("Output tail"));
    assert!(text.contains("first line"));
}

#[test]
fn permission_prompt_footer_is_always_visible() {
    let area = Rect::new(0, 0, 60, 12);
    let buffer = render_to_buffer(area, "ls -la", 0);

    // Find the bottom row that contains the footer hint.
    let mut found_footer = false;
    for y in 0..area.height {
        let text = row_text(&buffer, y);
        if text.contains("once")
            && text.contains("deny")
            && y > 0
            && row_text(&buffer, y - 1).contains("project")
        {
            found_footer = true;
            assert!(
                y >= area.height.saturating_sub(3),
                "footer should be near the bottom of the modal, got y={y}"
            );
        }
    }
    assert!(
        found_footer,
        "permission prompt must always show the action hints"
    );
}

#[test]
fn permission_prompt_long_command_still_shows_footer() {
    let area = Rect::new(0, 0, 60, 12);
    let long_command = "echo this is a very long command that should wrap across many \
            lines and push any non-scrolling content off the bottom of the modal \
            unless the footer is pinned into its own row like it should be \
            because we do not want to lose the approve/deny hints";
    let buffer = render_to_buffer(area, long_command, 0);

    let mut found_footer = false;
    for y in 0..area.height {
        let text = row_text(&buffer, y);
        if text.contains("once")
            && text.contains("deny")
            && y > 0
            && row_text(&buffer, y - 1).contains("project")
        {
            found_footer = true;
        }
    }
    assert!(
        found_footer,
        "footer hints must remain visible even when the command wraps many lines"
    );
}

#[test]
fn combined_command_and_sandbox_prompt_shows_one_explicit_warning() {
    let area = Rect::new(0, 0, 70, 14);
    let backend = TestBackend::new(area.width, area.height);
    let mut terminal = Terminal::new(backend).expect("test backend should initialize");
    let app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
    terminal
        .draw(|frame| {
            render_confirm_prompt(
                frame,
                area,
                &app,
                &sandbox_escalation_prompt(
                    "cargo test",
                    None,
                    crate::interaction::SandboxEscalationKind::CommandAndSandbox,
                ),
                0,
            );
        })
        .expect("combined prompt should render");
    let text = buffer_text(terminal.backend().buffer());

    assert!(text.contains("Allow this command to run OUTSIDE the sandbox?"));
    assert!(text.contains("single decision approves both the command"));
    assert!(text.contains("once"));
    assert!(text.contains("session"));
    assert!(text.contains("deny"));
    assert!(
        !text.contains("project"),
        "combined sandbox approval must never become a persistent project rule"
    );
}

#[test]
fn help_modal_advertises_start_and_save() {
    // Tall enough for the whole reference: the modal scrolls on shorter screens.
    let area = Rect::new(0, 0, 100, 90);
    let buffer = render_help_to_buffer(area);
    let text = (0..area.height)
        .map(|y| row_text(&buffer, y))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(text.contains("/start"));
    assert!(text.contains("/save"));
    assert!(text.contains("/export"));
    assert!(text.contains("/mode"));
    for chord in crate::tui::keymap::GLOBAL_CHORDS {
        assert!(text.contains(chord.label), "/keys omits {}", chord.label);
    }
    assert!(text.contains("Ctrl+P / Ctrl+N"));
    assert!(text.contains("Alt+Enter / Shift+Enter"));
    assert!(!text.contains("Ctrl+O"));
}

#[test]
fn mode_picker_renders_axes_with_headers_and_value_rows() {
    let area = Rect::new(0, 0, 60, 16);
    let rows = vec![
        ModeRow::Header("Autonomy"),
        ModeRow::Value {
            axis: ModeAxisId::Autonomy,
            key: "level",
            values: &["ask", "conservative", "balanced", "auto-accept", "yolo"],
            current: 2,
            note: None,
        },
        ModeRow::Header("Self-review"),
        ModeRow::Value {
            axis: ModeAxisId::SelfReview,
            key: "mode",
            values: &["auto", "off", "ask", "on"],
            current: 0,
            note: Some("off at current autonomy"),
        },
        ModeRow::Header("Sandbox"),
        ModeRow::Value {
            axis: ModeAxisId::SandboxConfinement,
            key: "confinement",
            values: &["off", "on"],
            current: 0,
            note: None,
        },
        ModeRow::Value {
            axis: ModeAxisId::SandboxNetwork,
            key: "network",
            values: &["allow", "deny"],
            current: 1,
            note: None,
        },
    ];
    let buffer = render_mode_picker_to_buffer(area, &rows, 1);
    let text = buffer_text(&buffer);
    assert!(text.contains("Mode"), "missing title: {text}");
    assert!(text.contains("Autonomy"), "missing header: {text}");
    assert!(
        text.contains("Self-review"),
        "missing self-review header: {text}"
    );
    assert!(text.contains("Sandbox"), "missing sandbox header: {text}");
    assert!(text.contains("level"), "missing key: {text}");
    assert!(text.contains("mode"), "missing self-review key: {text}");
    assert!(text.contains("balanced"), "missing current value: {text}");
    assert!(text.contains("auto"), "missing self-review value: {text}");
    assert!(text.contains("deny"), "missing network value: {text}");
    assert!(text.contains("cycle"), "missing cycle hint: {text}");
    assert!(text.contains("move"), "missing move hint: {text}");
}

#[test]
fn short_mode_picker_keeps_focused_sandbox_row_and_header_visible() {
    let rows = vec![
        ModeRow::Header("Autonomy"),
        ModeRow::Value {
            axis: ModeAxisId::Autonomy,
            key: "level",
            values: &["ask", "balanced"],
            current: 0,
            note: None,
        },
        ModeRow::Header("Self-review"),
        ModeRow::Value {
            axis: ModeAxisId::SelfReview,
            key: "mode",
            values: &["auto", "off"],
            current: 0,
            note: Some("currently off"),
        },
        ModeRow::Header("Sandbox"),
        ModeRow::Value {
            axis: ModeAxisId::SandboxConfinement,
            key: "confinement",
            values: &["off", "on"],
            current: 0,
            note: None,
        },
        ModeRow::Value {
            axis: ModeAxisId::SandboxNetwork,
            key: "network",
            values: &["allow", "deny"],
            current: 1,
            note: None,
        },
    ];
    for (width, height) in [(40, 10), (42, 10), (60, 9)] {
        for (cursor, key) in [
            (1, "level"),
            (3, "mode"),
            (5, "confinement"),
            (6, "network"),
        ] {
            let area = Rect::new(0, 0, width, height);
            let text = buffer_text(&render_mode_picker_to_buffer(area, &rows, cursor));
            assert!(
                text.lines()
                    .any(|line| line.contains('>') && line.contains(key)),
                "{text}"
            );
            if cursor >= 5 {
                assert!(text.contains("Sandbox"), "{text}");
            }
        }
    }
}

#[test]
fn mode_picker_marks_focused_value_with_arrow_and_keeps_header_dim() {
    let area = Rect::new(0, 0, 60, 12);
    let rows = vec![
        ModeRow::Header("Autonomy"),
        ModeRow::Value {
            axis: ModeAxisId::Autonomy,
            key: "level",
            values: &["ask", "conservative", "balanced"],
            current: 1,
            note: None,
        },
    ];
    let buffer = render_mode_picker_to_buffer(area, &rows, 1);
    let text = buffer_text(&buffer);
    // The focused value row carries a leading ">"; the header still has a
    // blank marker. We can't read the styles directly without a buffer
    // scanner, so we assert the marker is present on the row that includes
    // the current value.
    let lines: Vec<&str> = text.lines().collect();
    let value_line = lines
        .iter()
        .find(|line| line.contains("conservative"))
        .expect("value line missing");
    assert!(
        value_line.contains(">"),
        "focused row missing marker: {value_line}"
    );
}

#[test]
fn mode_picker_shows_every_option_with_selected_highlighted() {
    let area = Rect::new(0, 0, 80, 12);
    let rows = vec![
        ModeRow::Header("Autonomy"),
        ModeRow::Value {
            axis: ModeAxisId::Autonomy,
            key: "level",
            values: &["ask", "conservative", "balanced", "auto-accept", "yolo"],
            current: 2,
            note: None,
        },
    ];
    let buffer = render_mode_picker_to_buffer(area, &rows, 1);
    let text = buffer_text(&buffer);

    // A wide panel shows the full option set, not just the current value.
    for option in ["ask", "conservative", "balanced", "auto-accept", "yolo"] {
        assert!(text.contains(option), "missing option {option}: {text}");
    }

    // The current value is painted with the active accent; a neighbor is not.
    let (sx, sy) = find_cell(&buffer, "balanced").expect("selected option missing");
    let selected_fg = buffer[(sx, sy)].fg;
    assert!(
        (0..theme::theme_count())
            .filter_map(theme::theme_at)
            .any(|palette| palette.border_active == selected_fg),
        "selected option should use the active accent color"
    );
    let (ux, uy) = find_cell(&buffer, "yolo").expect("unselected option missing");
    assert_ne!(
        buffer[(ux, uy)].fg,
        selected_fg,
        "unselected option should not use the active accent color"
    );
}

#[test]
fn mode_picker_collapses_to_selected_value_when_too_narrow() {
    // Too little width for the full option set: the row falls back to just the
    // selected value rather than wrapping mid-row.
    let area = Rect::new(0, 0, 30, 10);
    let rows = vec![
        ModeRow::Header("Autonomy"),
        ModeRow::Value {
            axis: ModeAxisId::Autonomy,
            key: "level",
            values: &["ask", "conservative", "balanced", "auto-accept", "yolo"],
            current: 2,
            note: None,
        },
    ];
    let buffer = render_mode_picker_to_buffer(area, &rows, 1);
    let text = buffer_text(&buffer);

    assert!(text.contains("balanced"), "selected value missing: {text}");
    for hidden in ["conservative", "auto-accept", "yolo"] {
        assert!(
            !text.contains(hidden),
            "narrow row should hide non-selected option {hidden}: {text}"
        );
    }
}

#[test]
fn settings_wide_layout_shows_every_section_in_two_columns() {
    let rows = expanded_settings_rows();
    let area = Rect::new(0, 0, 240, 24);
    let buffer = render_settings_to_buffer(area, &rows, 1);
    let text = buffer_text(&buffer);
    let (model_x, _) = find_cell(&buffer, "Model").expect("model section should render");
    let (budgets_x, budgets_y) =
        find_cell(&buffer, "Budgets").expect("budgets section should render");
    let (_, model_y) = find_cell(&buffer, "Model").expect("model section should render");
    let (appearance_x, _) =
        find_cell(&buffer, "Appearance").expect("appearance section should render");

    assert!(
        model_x < area.width / 2,
        "model should be in the left column"
    );
    assert!(
        budgets_x > area.width / 2,
        "budgets should be in the right column"
    );
    assert_eq!(
        model_y, budgets_y,
        "balanced panes should start their first sections together"
    );
    assert!(
        appearance_x < area.width / 2,
        "the balanced split should keep Appearance in the left pane"
    );
    assert!(
        text.contains("Session alerts"),
        "bottom section should render: {text}"
    );
    assert!(
        text.contains("session output") && text.contains("session compute"),
        "all budget rows should render: {text}"
    );
}

#[test]
fn settings_wide_table_aligns_controls_and_descriptions() {
    let rows = expanded_settings_rows();
    let area = Rect::new(0, 0, 240, 20);
    let buffer = render_settings_to_buffer(area, &rows, 1);
    let text = buffer_text(&buffer);
    let (_, max_turns_y) = find_cell(&buffer, "max turns").expect("max turns should render");
    let (_, run_time_y) = find_cell(&buffer, "run time").expect("run time should render");
    // Both rows share their line with a setting of the left column.
    let from = |y, key: &str| {
        let row = row_text(&buffer, y);
        row[row.find(key).expect("key on its row")..].to_owned()
    };
    let max_turns = from(max_turns_y, "max turns");
    let run_time = from(run_time_y, "run time");

    assert!(
        max_turns.contains("[off]  25  50  100  250"),
        "wide rows should show the full option axis: {max_turns}"
    );
    assert_eq!(
        max_turns.find("off"),
        run_time.find("off"),
        "control columns should align"
    );
    assert_eq!(
        max_turns.find("per run"),
        run_time.find("per run"),
        "description columns should align"
    );
    assert!(
        text.contains("foreground, across resumes"),
        "wide layout should preserve notes: {text}"
    );
}

#[test]
fn settings_medium_table_collapses_options_but_keeps_notes() {
    let rows = expanded_settings_rows();
    let area = Rect::new(0, 0, 100, 38);
    let buffer = render_settings_to_buffer(area, &rows, 1);
    let text = buffer_text(&buffer);

    assert!(text.contains("balanced"), "selected value missing: {text}");
    assert!(
        !text.contains("auto-accept"),
        "medium rows should collapse unselected options: {text}"
    );
    assert!(
        text.contains("foreground, across resumes"),
        "medium rows should retain descriptions when they fit: {text}"
    );
}

#[test]
fn settings_narrow_table_prioritizes_key_and_selected_value() {
    let app = crate::tui::test_utils::app();
    let rows = crate::tui::settings::seed_settings_rows(&app);
    let area = Rect::new(0, 0, 38, 30);
    let buffer = render_settings_to_buffer(area, &rows, 1);
    let text = buffer_text(&buffer);

    assert!(text.contains("autonomy"), "setting key missing: {text}");
    assert!(text.contains("balanced"), "selected value missing: {text}");
    assert!(
        !text.contains("auto-accept") && !text.contains("foreground, across resumes"),
        "narrow rows should omit options and descriptions: {text}"
    );
}

#[test]
fn settings_two_pane_breakpoint_is_measured_and_monotonic() {
    let rows = expanded_settings_rows();
    let is_two_pane = |width| {
        let buffer = render_settings_to_buffer(Rect::new(0, 0, width, 30), &rows, 1);
        find_cell(&buffer, "Budgets").is_some_and(|(x, _)| x > width / 2)
    };
    let threshold = (100..=240)
        .find(|width| is_two_pane(*width))
        .expect("a wide terminal should activate two panes");

    assert!(
        threshold > 100,
        "test range should include the single-pane tier"
    );
    assert!(!is_two_pane(threshold - 1));
    assert!((threshold..=240).all(is_two_pane));

    let threshold_text = buffer_text(&render_settings_to_buffer(
        Rect::new(0, 0, threshold, 30),
        &rows,
        1,
    ));
    assert!(
        threshold_text.contains("auto-accept"),
        "two panes must retain full option axes: {threshold_text}"
    );
    assert!(
        threshold_text.contains("foreground, across resumes"),
        "two panes must retain descriptions: {threshold_text}"
    );
}

fn expanded_settings_rows() -> Vec<SettingsRow> {
    let app = crate::tui::test_utils::app();
    let mut rows = crate::tui::settings::seed_settings_rows(&app);
    for row in &mut rows {
        if let SettingsRow::Section { expanded, .. } = row {
            *expanded = true;
        }
    }
    rows
}

#[test]
fn settings_hides_budget_and_alert_controls_under_closed_headers() {
    let app = crate::tui::test_utils::app();
    let rows = crate::tui::settings::seed_settings_rows(&app);
    let text = buffer_text(&render_settings_to_buffer(
        Rect::new(0, 0, 90, 30),
        &rows,
        1,
    ));

    assert!(
        text.contains("[+] Budgets") && text.contains("[+] Session alerts"),
        "{text}"
    );
    assert!(
        !text.contains("max turns") && !text.contains("billed tokens"),
        "{text}"
    );
}

#[test]
fn settings_ultra_narrow_table_truncates_key_and_keeps_selected_value() {
    let rows = vec![
        SettingsRow::Header("Narrow"),
        SettingsRow::Choice {
            id: SettingId::Autonomy,
            key: "an exceptionally long setting key",
            values: &["disabled", "enabled"],
            current: 1,
            note: None,
        },
    ];
    let area = Rect::new(0, 0, 20, 8);
    let buffer = render_settings_to_buffer(area, &rows, 1);
    let text = buffer_text(&buffer);
    let (_, value_y) = find_cell(&buffer, "enabled").expect("selected value should be reserved");
    let value_row = row_text(&buffer, value_y);

    assert!(value_row.contains('>'), "focus marker missing: {value_row}");
    assert!(
        value_row.contains("..."),
        "long key should truncate: {value_row}"
    );
    assert!(
        !text.contains("exceptionally"),
        "the full oversized key should not consume the row: {text}"
    );
}

#[test]
fn network_display_is_legible_in_narrow_settings_mode_and_sandbox() {
    use crate::tui::event::{AppAction, ModalAction};
    let mut app = crate::tui::test_utils::app();
    let sandbox = crate::sandbox::CommandSandbox::new(
        crate::sandbox::SandboxBackend::test_seatbelt(),
        std::path::Path::new("."),
    );
    sandbox.set_enabled(true);
    sandbox.set_network_mode(crate::sandbox::NetworkMode::Auto);
    app.sandbox = Some(sandbox);
    app.modes.self_review_mode = crate::self_review::SelfReviewMode::Auto;
    let area = Rect::new(0, 0, 40, 14);
    let rows = crate::tui::settings::seed_settings_rows(&app);
    let review = rows
        .iter()
        .position(|row| {
            matches!(
                row,
                SettingsRow::Choice {
                    id: SettingId::SelfReview,
                    ..
                }
            )
        })
        .unwrap();
    let text = buffer_text(&render_settings_to_buffer(area, &rows, review));
    assert!(text.contains("currently off"), "{text}");
    let network = rows
        .iter()
        .position(|row| {
            matches!(
                row,
                SettingsRow::Choice {
                    id: SettingId::SandboxNetwork,
                    ..
                }
            )
        })
        .unwrap();
    let settings = render_settings_to_buffer(area, &rows, network);
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        PickerModal::ModePicker {
            rows: Vec::new(),
            cursor: 0,
        },
    ))));
    let mode = render_app_to_buffer(area, &app);
    app.modal = Some(ModalKind::Manager(ManagerModal::SandboxStatus {
        cursor: 1,
    }));
    let status = render_app_to_buffer(area, &app);
    for frame in [settings, mode, status] {
        let text = buffer_text(&frame);
        for phrase in ["commands offline", "web tools blocked"] {
            assert!(text.contains(phrase), "missing {phrase} in {text}");
        }
    }
}

#[test]
fn settings_keep_every_heading_and_name_at_80x24() {
    let app = crate::tui::test_utils::app();
    let rows = crate::tui::settings::seed_settings_rows(&app);
    let review = rows
        .iter()
        .position(|row| {
            matches!(
                row,
                SettingsRow::Choice {
                    id: SettingId::SelfReview,
                    ..
                }
            )
        })
        .unwrap();
    for (width, height) in [(80, 24), (120, 36)] {
        let area = Rect::new(0, 0, width, height);
        let mut app = crate::tui::test_utils::app();
        app.modal = Some(ModalKind::Manager(ManagerModal::Settings {
            rows: rows.clone(),
            cursor: review,
        }));
        let text = buffer_text(&render_app_to_buffer(area, &app));
        for (_, row) in crate::tui::settings::visible_rows(&rows) {
            let name = match row {
                SettingsRow::Header(name) => name,
                SettingsRow::Section { label, .. } => label,
                SettingsRow::Choice { key, .. } | SettingsRow::Action { key, .. } => key,
            };
            assert!(text.contains(name), "{width}x{height} hides {name}: {text}");
        }
        assert!(text.contains("currently off"), "{width}x{height}: {text}");
    }
}

#[test]
fn settings_narrow_layout_keeps_last_selection_visible() {
    let rows = expanded_settings_rows();
    let cursor = rows.len() - 1;
    let area = Rect::new(0, 0, 72, 12);
    let buffer = render_settings_to_buffer(area, &rows, cursor);
    let text = buffer_text(&buffer);
    let (_, cost_y) = find_cell(&buffer, "exact cost").expect("last setting should render");
    let cost_row = row_text(&buffer, cost_y);

    assert!(
        cost_row.contains('>'),
        "last setting should retain the focus marker: {cost_row}"
    );
    assert!(
        text.contains("Session alerts"),
        "last section should render: {text}"
    );
    assert!(
        !text.contains("autonomy"),
        "narrow list should window away from the top: {text}"
    );
}

#[test]
fn weighted_rows_window_by_line_count_and_keep_cursor_visible() {
    // Uniform 3-line rows, 9-line budget: three rows fit, centred on the
    // cursor, pinning to the list edges at either end.
    assert_eq!(visible_weighted_rows(&[3, 3, 3, 3, 3, 3], 0, 9), 0..3);
    assert_eq!(visible_weighted_rows(&[3, 3, 3, 3, 3, 3], 2, 9), 1..4);
    assert_eq!(visible_weighted_rows(&[3, 3, 3, 3, 3, 3], 5, 9), 3..6);
    // Everything fits → no windowing.
    assert_eq!(visible_weighted_rows(&[1, 1, 1], 2, 9), 0..3);
    // A cursor row taller than the budget still renders alone (clipped).
    assert_eq!(visible_weighted_rows(&[2, 5, 2], 1, 3), 1..2);
    assert_eq!(visible_weighted_rows(&[], 0, 5), 0..0);
}

#[test]
fn subtask_modal_places_list_beside_selected_detail() {
    let area = Rect::new(0, 0, 110, 30);
    let subtasks = vec![subagent_snapshot("sub-1", "research", 3)];
    let buffer = render_subtasks_to_buffer(area, &subtasks, 0, 0, None);
    let (list_area, detail_area, footer_area) =
        list_detail_regions(area, ListDetailSplit::Horizontal);

    assert_eq!(
        list_area.y, detail_area.y,
        "list and detail panes should begin side-by-side"
    );
    let list_row = row_text(&buffer, list_area.y);
    let list_title = list_row.find("ID").expect("subtask list header");
    assert!(
        list_title >= list_area.x as usize && list_title < list_area.right() as usize,
        "list header should render in the left pane: {list_row}"
    );
    let detail_row = row_text(&buffer, detail_area.y);
    let detail_title = detail_row.find("Selected Subagent").expect("detail title");
    assert!(
        detail_title >= detail_area.x as usize,
        "detail title should render in the right pane: {detail_row}"
    );
    assert!(
        row_text(&buffer, footer_area.y).contains("Read-only subagents"),
        "footer should remain beneath both panes"
    );
}

#[test]
fn subtask_list_windows_compact_rows_to_keep_cursor_visible() {
    // The horizontal list reserves the prompt and activity for the selected
    // detail pane. Its compact rows must still window so the cursor reaches a
    // long tail without clipping the list body.
    let area = Rect::new(0, 0, 84, 24);
    let long_prompt = "I need a comprehensive understanding of all growth concepts \
                       across the entire codebase including every module"
        .to_string();
    let subtasks = (1..=24)
        .map(|index| {
            let mut snapshot = subagent_snapshot(&format!("sub-{index}"), "research", 1);
            snapshot.prompt = long_prompt.clone().into();
            snapshot
        })
        .collect::<Vec<_>>();

    let top = buffer_text(&render_subtasks_to_buffer(area, &subtasks, 0, 0, None));
    assert!(
        top.contains("sub-1"),
        "cursor at top shows the head:\n{top}"
    );
    assert!(
        !top.contains("sub-24"),
        "twenty-four compact rows cannot all fit; the tail should be windowed out:\n{top}"
    );

    let bottom = buffer_text(&render_subtasks_to_buffer(area, &subtasks, 23, 0, None));
    assert!(
        bottom.contains("sub-24"),
        "moving the cursor to the last row must scroll it into view:\n{bottom}"
    );
    assert!(
        !bottom.contains("sub-5"),
        "the head scrolls out once the cursor reaches the tail:\n{bottom}"
    );
}

#[test]
fn subtask_override_block_is_reachable_at_max_scroll() {
    // A subagent with a long activity overflows the short detail pane; the
    // pending override is appended below it. The scroll clamp must count the
    // override lines too, or scrolling to the bottom still can't reveal them.
    let area = Rect::new(0, 0, 60, 16);
    let subtasks = vec![subagent_snapshot("sub-1", "explorer", 40)];
    let over = crate::subagent::SubagentModelOverride::selector(
        "opus".to_string(),
        ReasoningSelection::default(),
    );
    // Scroll past the end; the render clamps to the real max.
    let buffer = render_subtasks_to_buffer(area, &subtasks, 0, u16::MAX, Some(("explorer", over)));
    let text = buffer_text(&buffer);
    assert!(
        text.contains("Override (all explorer") && text.contains("opus [default]"),
        "wrapped override should be reachable at max scroll:\n{text}"
    );
}

#[test]
fn confirmation_pages_keep_the_consequence_and_keys_visible() {
    use crate::tui::keymap::{KeyIntent, map_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = AppState::new("codex", "m".into(), ".".into(), None);
    let area = Rect::new(0, 0, 40, 10);
    let long = format!("{}LAST-TARGET", "wide 界 release ".repeat(48));
    for (item, impact) in [
        (
            ConfirmModal::SessionDelete {
                session: Box::new(session_summary(21, &long, "codex", "m", "completed", 2)),
            },
            "Permanently deletes",
        ),
        (
            ConfirmModal::PlanDelete {
                plan: saved_plan(22, &long, None, "draft"),
            },
            "transcripts stay",
        ),
        (
            ConfirmModal::ProviderRemove {
                connection_id: "custom".into(),
                display_name: long.clone(),
                disable_builtin: false,
            },
            "Deletes catalog files",
        ),
        (
            ConfirmModal::AgentDelete {
                name: "test".into(),
                path: long.clone().into(),
            },
            "deletes the agent file",
        ),
        (
            ConfirmModal::Unauthorize {
                provider_id: "custom".into(),
                display_name: long.clone(),
            },
            "Removes stored credentials",
        ),
    ] {
        app.modal = Some(ModalKind::Confirm(item));
        app.modal_ui.modal_scroll = 0;
        let first = buffer_text(&render_app_to_buffer(area, &app));
        let body = app.modal_ui.modal_body_rect.get().unwrap();
        let limit = max_modal_scroll(&app, area).unwrap();
        assert!(
            limit > body.height && !first.contains("LAST-TARGET"),
            "{first}"
        );
        for (code, expected) in [
            (KeyCode::PageDown, body.height - 1),
            (KeyCode::End, limit),
            (KeyCode::Home, 0),
        ] {
            let KeyIntent::Action(action) = map_key(KeyEvent::new(code, KeyModifiers::NONE), &app)
            else {
                panic!("missing {code:?}")
            };
            app.reduce(action);
            app.modal_ui.modal_scroll = app.modal_ui.modal_scroll.min(limit);
            assert_eq!(app.modal_ui.modal_scroll, expected);
            let text = buffer_text(&render_app_to_buffer(area, &app));
            assert_eq!(text.contains("LAST-TARGET"), code == KeyCode::End, "{text}");
            for label in [impact, "Enter/Y confirm", "Esc/N cancel", "scroll"] {
                assert!(text.contains(label), "missing {label}: {text}");
            }
        }
        assert_eq!(max_modal_scroll(&app, Rect::new(0, 0, 180, 55)), Some(0));
    }
}

#[test]
fn history_distinguishes_projects_and_keeps_each_outcome_on_its_row() {
    use crate::tui::event::HistoryPicker;
    use crate::tui::session_picker::history_projects;

    let entry = |project, id, path: &str, status: &str| crate::storage::HistoryEntry {
        project,
        path: path.into(),
        agent: crate::storage::HistoryAgent {
            id,
            title: "整理 long session title ".repeat(9),
            model: "test-model".into(),
            working: id == 10,
            completion_status: Some(status.into()),
            task_ended_at_ms: None,
            checks_failed: id == 11,
            updated_at_ms: 0,
        },
    };
    let projects = history_projects(vec![
        entry(1, 10, "/one/src/grove", "completed"),
        entry(2, 20, "/two/src/grove", "failed"),
        entry(1, 11, "/one/src/grove", "failed"),
        entry(3, 30, "/one/orchard", "completed"),
        entry(1, 12, "/one/src/grove", "unverified"),
    ]);
    assert_eq!(
        projects
            .iter()
            .map(|p| p.label.as_str())
            .collect::<Vec<_>>(),
        ["one/src/grove", "two/src/grove", "orchard"]
    );
    let state = HistoryPicker {
        projects,
        project: Some(0),
        cursor: 1,
        ..Default::default()
    };
    assert_eq!(state.targets()[0].agent.id, 11);
    let mut app = AppState::new("codex", "m".into(), ".".into(), None);
    app.modal = Some(ModalKind::Picker(PickerModal::History(state)));
    for width in [44, 80, 144] {
        let area = Rect::new(0, 0, width, 36);
        assert!(modal_area(area, app.modal.as_ref().unwrap()).height < 16);
        let text = buffer_text(&render_app_to_buffer(area, &app));
        for (marker, outcome) in [
            ("#10 ", "Running"),
            ("> #11 ", "Checks failed"),
            ("#12 ", "Unverified"),
        ] {
            assert!(
                text.lines()
                    .any(|line| line.contains(marker) && line.contains(outcome)),
                "{text}"
            );
        }
        assert!(!text.contains("Completed"), "{text}");
    }
}

#[test]
fn history_return_reselects_the_same_session_after_changes() {
    use crate::tui::session_picker::SessionPicker;
    let row = |id| session_summary(id, "parser", "codex", "m", "completed", 1);
    let mut picker = SessionPicker::new(vec![row(10), row(11)]);
    picker.cursor = 1;
    let position = picker.position();
    let refreshed = SessionPicker::restore(vec![row(12), row(10), row(11)], position.clone());
    assert_eq!(refreshed.selected().unwrap().id.as_i64(), 11);
    let removed = SessionPicker::restore(vec![row(10)], position);
    assert_eq!(removed.selected().unwrap().id.as_i64(), 10);
}

#[test]
fn project_history_cannot_be_deleted_under_a_resize_message() {
    use crate::tui::event::{AppAction, HistoryAction, HistoryPicker, PickerAction};
    use crate::tui::keymap::{KeyIntent, map_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = AppState::new("codex", "m".into(), ".".into(), None);
    let entry = crate::storage::HistoryEntry {
        project: 1,
        path: format!("/work/{}/grove", "very-long-directory/".repeat(12)),
        agent: crate::storage::HistoryAgent {
            id: 12,
            title: "Test session".into(),
            model: "model".into(),
            working: false,
            completion_status: None,
            task_ended_at_ms: None,
            checks_failed: false,
            updated_at_ms: 0,
        },
    };
    for project in [None, Some(0)] {
        app.modal = Some(ModalKind::Picker(PickerModal::History(HistoryPicker {
            projects: crate::tui::session_picker::history_projects(vec![entry.clone()]),
            project,
            confirming: true,
            ..Default::default()
        })));
        let tiny = Rect::new(0, 0, 24, 4);
        app.modal_ui.decision_obscured = decision_obscured(&app, tiny);
        let text = buffer_text(&render_app_to_buffer(tiny, &app));
        assert!(text.contains("Esc cancel"), "{text}");
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(matches!(
            map_key(press(KeyCode::Char('y')), &app),
            KeyIntent::Noop
        ));
        assert!(matches!(
            map_key(press(KeyCode::Esc), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::History(
                HistoryAction::Back
            )))
        ));
        let area = Rect::new(0, 0, 40, 10);
        app.modal_ui.decision_obscured = decision_obscured(&app, area);
        let text = buffer_text(&render_app_to_buffer(area, &app));
        assert!(
            text.contains(if project.is_some() {
                "session #12"
            } else {
                "the only session"
            }),
            "{text}"
        );
        assert!(
            text.contains("Project files stay") && text.contains("delete permanently"),
            "{text}"
        );
        assert!(max_modal_scroll(&app, area).unwrap() > 0);
        assert!(matches!(
            map_key(press(KeyCode::Char('y')), &app),
            KeyIntent::Action(AppAction::Picker(PickerAction::History(
                HistoryAction::Confirm
            )))
        ));
    }
}

#[test]
fn a_list_that_continues_shows_a_scrollbar() {
    let _guard = crate::tui::theme::TEST_LOCK.blocking_lock();
    let providers = (0..24)
        .map(|index| ProviderOption {
            provider_id: format!("p{index}"),
            provider_label: format!("Provider {index}"),
            authorized: false,
            current: false,
            uses_endpoint_auth_form: false,
        })
        .collect::<Vec<_>>();
    let settings = expanded_settings_rows();
    let popups = [
        ModalKind::Picker(PickerModal::ThemePicker {
            cursor: 0,
            original_theme: "forest".to_string(),
        }),
        ModalKind::Picker(PickerModal::AuthorizeProviderPicker {
            offset: Default::default(),
            providers,
            query: String::new(),
            cursor: 0,
        }),
        ModalKind::Manager(ManagerModal::Settings {
            cursor: 1,
            rows: settings,
        }),
    ];
    for kind in popups {
        let has_bar = |height| {
            let area = Rect::new(0, 0, 80, height);
            let buffer = render_kind_to_buffer(area, kind.clone());
            let popup = modal_area(area, &kind);
            (popup.top()..popup.bottom()).any(|y| {
                (popup.right() - 3..popup.right() - 1).any(|x| buffer[(x, y)].symbol() == "┃")
            })
        };
        assert!(has_bar(24), "nothing shows that it continues: {kind:?}");
        assert!(!has_bar(60), "everything is visible: {kind:?}");
    }
}

#[test]
fn skills_keep_their_list_above_long_instructions() {
    use crate::tui::skill_manager::{SkillRow, SkillRowKind};
    let rows = ["first-skill", "second-skill", "third-skill"]
        .map(|name| SkillRow {
            name: name.to_string(),
            description: String::new(),
            source: "project".to_string(),
            kind: SkillRowKind::Project,
            activation_hint: String::new(),
            body: "One long instruction.\n".repeat(60),
            loaded: false,
            disabled: false,
            disablable: true,
        })
        .to_vec();
    let kind = ModalKind::Manager(ManagerModal::SkillManager { rows, cursor: 1 });
    for (width, height) in [(80, 24), (120, 36)] {
        let area = Rect::new(0, 0, width, height);
        let text = buffer_text(&render_kind_to_buffer(area, kind.clone()));
        for part in [
            "  first-skill",
            "> second-skill",
            "  third-skill",
            "One long instruction.",
        ] {
            assert!(text.contains(part), "{width}x{height} hides {part}: {text}");
        }
    }
}

#[test]
fn wrapped_rows_continue_under_their_own_column() {
    use crate::tui::widgets::modal::picker_common::hang_row;
    let lines = |label: &str, width| {
        let row = row_line(
            false,
            label.to_string(),
            Some("a detail that is too long for one line".to_string()),
            true,
        );
        hang_row(&row, width)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    let rows = lines("Name", 30);
    assert!(rows.len() > 1);
    for row in &rows[1..] {
        assert!(row.starts_with(&" ".repeat(8)), "{row:?}");
        assert!(row.chars().nth(8).is_some_and(|c| c != ' '), "{row:?}");
    }
    // A wide name column, as in /providers at 80 columns, keeps the detail beside it.
    for row in &lines("A provider name padded to fill its wide column", 76)[1..] {
        assert!(row.starts_with(&" ".repeat(50)), "{row:?}");
    }
    // A label that leaves the detail no room of its own wraps under the label.
    let rows = lines("A label that fills most of it", 40);
    for row in &rows[1..] {
        assert!(row.starts_with("  ") && !row.starts_with("   "), "{row:?}");
    }
}

#[test]
fn memory_shows_one_line_for_each_entry() {
    for width in [80, 100, 120, 140, 200] {
        let body = Rect::new(0, 0, width - 4, 30);
        let (list, detail) = crate::tui::widgets::modal::memory::memory_panes(body);
        assert!(list.width >= 76, "{width} columns leave {list:?}");
        assert!(!list.intersects(detail) && !detail.is_empty(), "{width}");
    }
}

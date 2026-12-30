use super::*;

#[test]
fn unquoted_commands_preserve_flags_quotes_and_ellipses() {
    let command = r#"cargo test --locked -- "a...b" 'literal' ---"#;
    assert_eq!(rendered_text(render_markdown(command, 80)), [command]);
}

#[test]
fn headings_have_a_visible_section_marker() {
    let lines = rendered_text(render_markdown("## Summary", 40));
    assert_eq!(lines, ["▎ Summary"]);
}

#[test]
fn empty_wikilink_labels_do_not_amplify_transcript_output() {
    // RUSTSEC-2026-0414: the old parser expanded this 112-byte input into
    // more than 327,000 events when wikilinks were enabled by Options::all().
    let body = "[[a|]] ".repeat(16);
    let events = Parser::new_ext(&body, Options::all()).count();
    assert!(
        events <= body.len(),
        "amplified parser output: {events} events"
    );
    let rendered = rendered_text(render_markdown(&body, 80));
    let rendered_bytes: usize = rendered.iter().map(String::len).sum();
    assert!(
        rendered_bytes <= body.len() * 4,
        "amplified transcript: {rendered_bytes} bytes"
    );
}

#[test]
fn preserves_fenced_code_blocks() {
    let lines = render_markdown("```rust\nfn main() {}\n```", 40);
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    assert!(!rendered.iter().any(|line| line.contains("code: rust")));
    assert!(rendered.iter().any(|line| line.contains("rust")));
    assert!(rendered.iter().any(|line| line.contains("fn main() {}")));
}

#[test]
fn preview_full_markdown_sample() {
    let body = "Some intro.\n\n```code\n```md\n## Blockquote\n> This is a quote.\n```\n\n- one\n- two\n1. numbered\n\n---\n\n| Name | Age |\n| --- | --- |\n| Alice | 30 |\n";
    let lines = render_markdown(body, 60);
    eprintln!("==== preview ====");
    for line in lines {
        let s: String = line.spans.iter().map(|sp| sp.content.as_ref()).collect();
        eprintln!("|{s}|");
    }
    eprintln!("==== end ====");
}

#[test]
fn horizontal_rule_renders_as_separator_line() {
    let lines = render_markdown("above\n\n---\n\nbelow", 40);
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    assert!(
        rendered.iter().any(|line| line.contains("─")),
        "horizontal rule should be drawn, got: {rendered:?}"
    );
}

#[test]
fn code_block_uses_full_top_and_bottom_borders() {
    let lines = render_markdown("```rust\nfn main() {}\n```", 40);
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    assert!(
        rendered
            .first()
            .is_some_and(|line| line.starts_with("┌─ rust ")),
        "top border should include the lang label, got: {rendered:?}"
    );
    assert!(
        rendered.last().is_some_and(|line| line.starts_with("└")),
        "bottom border should close the box, got: {rendered:?}"
    );
}

#[test]
fn transcript_width_reserves_wide_rows_for_code_and_tables() {
    let code = "x".repeat(132);
    let source = format!("```text\n{code}\n```");
    let table = format!("| Value |\n|---|\n| {code} |");
    for width in [140, 220] {
        let lines = rendered_text(render_markdown(&source, width));
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[1].contains(&code));
        let cells = rendered_text(render_markdown(&table, width));
        assert_eq!(cells.len(), 5);
        assert!(cells[3].contains(&code));
    }
}

#[test]
fn transcript_width_keeps_prose_readable_without_soft_breaks_in_copy() {
    let text = "read ".repeat(60) + "end";
    for item in [
        TranscriptItem::AssistantMessage { text: text.clone() },
        TranscriptItem::UserMessage { text: text.clone() },
    ] {
        let rows = match &item {
            TranscriptItem::UserMessage { .. } => user_text_lines(&text, 220)
                .into_iter()
                .map(|row| row.line)
                .collect(),
            _ => render_markdown(&text, 220),
        };
        assert!((100..=120).contains(&rows[0].width()));
        assert!(rows.iter().all(|row| row.width() <= 120));
        assert_eq!(selection_text_for(&item, 220), text);
    }
}

#[test]
fn transcript_width_copies_source_without_frame_padding_or_continuation_marks() {
    let code = format!("    {}  \n\nlet done = true;", "界e\u{301}👩‍💻".repeat(38));
    let text = format!("```rust\n{code}\n```");
    for width in [8, 40, 80, 140, 220] {
        for item in [
            TranscriptItem::AssistantMessage { text: text.clone() },
            TranscriptItem::UserMessage { text: text.clone() },
        ] {
            assert_eq!(selection_text_for(&item, width), code, "{width}");
        }
        let rows = rendered_text(render_markdown(&text, width));
        assert!(rows.iter().all(|row| row.width() == width), "{rows:?}");
        if width < 140 {
            assert!(rows.iter().any(|row| row.starts_with("│↪ ")), "{rows:?}");
        }
    }
}

#[test]
fn transcript_width_keeps_code_offsets_inside_quotes() {
    let code = "X".repeat(190);
    let text = format!("Intro\n\n> ```text\n> {code}\n> ```\n\nAfter");
    let item = TranscriptItem::AssistantMessage { text };
    for width in [40, 80, 140] {
        assert_eq!(
            selection_text_for(&item, width),
            format!("Intro\n\n│ {code}\n\nAfter")
        );
    }
}

#[test]
fn code_block_wraps_long_lines_inside_the_frame() {
    let long = format!(
        "```rust\nlet run_failed = result.is_err() || matches!(&result, Ok(AgentRunOutcome::Failed)); // {}\n```",
        "x".repeat(60)
    );
    let width = 100usize;
    let lines = render_markdown(&long, width);
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    let code_rows: Vec<&String> = rendered
        .iter()
        .filter(|line| line.starts_with('│'))
        .collect();
    assert!(
        code_rows.len() >= 2,
        "an over-wide line should wrap onto multiple rows, got: {rendered:?}"
    );
    for row in &code_rows {
        assert!(
            row.width() <= width,
            "code row must stay inside the frame ({width} cols): {row:?}"
        );
    }
    // Nothing was lost to truncation: the wrapped rows still carry the tail.
    assert!(
        code_rows.last().is_some_and(|row| row.contains("xxx")),
        "wrapped continuation should carry the line tail, got: {rendered:?}"
    );
}

#[test]
fn nested_code_block_with_md_fence_renders_inner_as_markdown() {
    let body = "```code\n```md\n## Blockquote\n> This is a quote.\n```\n```\n";
    let lines = render_markdown(body, 80);
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    assert!(
        rendered.iter().any(|line| line.contains("Blockquote")),
        "heading should be parsed, got: {rendered:?}"
    );
    assert!(
        rendered
            .iter()
            .any(|line| line.contains("│") && line.contains("This is a quote.")),
        "blockquote should use the rail, got: {rendered:?}"
    );
}

#[test]
fn code_block_uses_box_drawing_borders() {
    let lines = render_markdown("```rust\nfn main() {}\n```", 40);
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    assert!(rendered.iter().any(|line| line.contains("┌─")));
    assert!(rendered.iter().any(|line| line.contains("└")));
}

#[test]
fn renders_tables_with_box_borders() {
    let lines = render_markdown(
        "| Name | Age | Role |\n| --- | --- | --- |\n| Alice | 28 | Developer |\n| Bob | 34 | Designer |",
        80,
    );
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    assert!(rendered.iter().any(|line| line.contains("Name")));
    assert!(
        rendered
            .iter()
            .any(|line| line.contains("Name") && line.contains("Age") && line.contains("│"))
    );
    assert!(
        rendered
            .iter()
            .any(|line| line.contains("┌") && line.contains("┐"))
    );
    assert!(
        rendered
            .iter()
            .any(|line| line.contains("└") && line.contains("┘"))
    );
    assert!(!rendered.iter().any(|line| line.contains("NameAgeRole")));
}

const RENAME_TABLE: &str = "| ID | Change |\n| --- | --- |\n| 1 | **Renamed** `def total(lines)` to `def sum_amounts(lines)` |";

#[test]
fn table_short_columns_leave_room_for_the_entire_change() {
    let rows = rendered_text(render_markdown(RENAME_TABLE, 64));
    assert_eq!(rows.len(), 5);
    assert!(
        rows[3].contains("Renamed def total(lines) to def sum_amounts(lines)"),
        "{rows:?}"
    );
}

#[test]
fn table_wraps_styled_cells_inside_aligned_borders() {
    let lines = render_markdown(RENAME_TABLE, 26);
    let rows = rendered_text(lines.clone());
    assert!(rows.len() > 5, "{rows:?}");
    for row in &rows {
        assert_eq!(row.width(), 26, "{row:?}");
    }
    for row in &rows[3..rows.len() - 1] {
        assert_eq!(row.matches('│').count(), 3);
        assert_eq!(row.split('│').nth(1).unwrap().width(), 5);
    }
    let spans = || lines.iter().flat_map(|line| &line.spans);
    assert!(
        spans()
            .any(|span| span.content == "Renamed"
                && span.style.add_modifier.contains(Modifier::BOLD))
    );
    let code: String = spans()
        .filter(|span| span.style.fg == Some(theme::palette().command))
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(code, "def total(lines)def sum_amounts(lines)");
}

#[test]
fn table_keeps_unbroken_tokens_and_wide_graphemes_whole() {
    let token = "abcdefghijk👩‍💻界e\u{301}uvwxyz0123456789";
    let body = format!("| Key | Value |\n| --- | --- |\n| x | `{token}` |");
    for width in [16, 21, 28, 80] {
        let rows = rendered_text(render_markdown(&body, width));
        assert!(
            rows.iter()
                .all(|row| row.width() == rows[0].width() && row.width() <= width),
            "{rows:?}"
        );
        let parts: Vec<_> = rows[3..rows.len() - 1]
            .iter()
            .map(|row| row.split('│').nth(2).unwrap().trim())
            .collect();
        assert_eq!(parts.concat(), token);
        assert!(parts.iter().any(|part| part.contains("👩‍💻")));
        assert!(parts.iter().any(|part| part.contains("e\u{301}")));
    }
}

#[test]
fn table_many_columns_keep_every_heading_and_value_in_bounds() {
    let body = "| A1 | A2 | A3 | A4 | A5 | A6 | A7 |\n| --- | --- | --- | --- | --- | --- | --- |\n| B1 | B2 | B3 | B4 | B5 | B6 | B7 |";
    for width in [8, 16, 32, 80] {
        let rows = rendered_text(render_markdown(body, width));
        assert!(rows.iter().all(|row| row.width() <= width), "{rows:?}");
        let text = rows.join("\n");
        for column in 1..=7 {
            assert_eq!(text.matches(&format!("A{column}")).count(), 1);
            assert_eq!(text.matches(&format!("B{column}")).count(), 1);
        }
    }
}

#[test]
fn table_mouse_selection_copies_a_wrapped_cell_by_display_column() {
    let text = "| ID | Value |\n| --- | --- |\n| 1 | `abcdefghijklmnopqr界e\u{301}END` |";
    let area = Rect::new(0, 0, 32, 20);
    let target = "界e\u{301}END";
    for linear in [false, true] {
        let mut app = AppState::new("codex", "m".into(), ".".into(), None);
        app.modes.screen_reader_mode = linear;
        app.transcript
            .push(TranscriptItem::AssistantMessage { text: text.into() });
        let rows = rendered_text(transcript_lines(&app, usize::from(area.width - 4)));
        let (index, line) = rows
            .iter()
            .enumerate()
            .find(|(_, line)| line.contains(target))
            .unwrap_or_else(|| panic!("{rows:?}"));
        let row = index as u16 + 1;
        let column = 2 + line.split_once(target).unwrap().0.width() as u16;
        let anchor = position_at(&app, area, column, row).unwrap();
        let caret = position_at(&app, area, column + target.width() as u16, row).unwrap();
        let selected = app
            .transcript
            .selected_text(Some(TranscriptSelection { anchor, caret }));
        assert_eq!(selected.as_deref(), Some(target), "{rows:?}");
    }
}

#[test]
fn transcript_width_drag_across_code_wraps_skips_decoration() {
    let source = format!("Q{}界e\u{301}Z", "inside ".repeat(36));
    for width in [40, 80, 140, 220] {
        let area = Rect::new(0, 0, width, 36);
        for linear in [false, true] {
            let mut app = AppState::new("codex", "m".into(), ".".into(), None);
            app.modes.screen_reader_mode = linear;
            app.transcript.push(TranscriptItem::AssistantMessage {
                text: format!("```text\n{source}\n```"),
            });
            let rows = rendered_text(transcript_lines(&app, usize::from(width - 4)));
            let position = |letter, after| {
                let (index, line) = rows
                    .iter()
                    .enumerate()
                    .find(|(_, line)| line.contains(letter))
                    .unwrap();
                let column = line.split_once(letter).unwrap().0.width() as u16 + 2 + after;
                position_at(&app, area, column, index as u16 + 1).unwrap()
            };
            let selection = TranscriptSelection {
                anchor: position('Q', 0),
                caret: position('Z', 1),
            };
            assert_eq!(
                app.transcript.selected_text(Some(selection)).as_deref(),
                Some(source.as_str())
            );
        }
    }
}

#[test]
fn renders_markdown_fenced_as_markdown() {
    let lines = render_markdown("```markdown\n# Title\n\n- item\n```", 40);
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    assert!(!rendered.iter().any(|line| line.contains("code: markdown")));
    assert!(rendered.iter().any(|line| line.contains("Title")));
    assert!(rendered.iter().any(|line| line.contains("item")));
}

#[test]
fn renders_nested_markdown_fence_inside_plain_code_block() {
    let lines = render_markdown(
        "````\n```md\n| Name | Age |\n| --- | --- |\n| Alice | 30 |\n```\n````",
        80,
    );
    let rendered: Vec<String> = lines
        .into_iter()
        .map(|line| {
            line.spans
                .into_iter()
                .map(|span| span.content.into_owned())
                .collect::<String>()
        })
        .collect();

    assert!(!rendered.iter().any(|line| line.contains("```md")));
    assert!(rendered.iter().any(|line| line.contains("Name")));
    assert!(
        rendered
            .iter()
            .any(|line| line.contains("Alice") && line.contains("30") && line.contains("│"))
    );
}

#[test]
fn ordered_list_marker_appears_once_per_item() {
    let body = "1. **Title**\n\n   Continuation paragraph.\n\n   - nested bullet\n\n   > quoted line\n\n   ```rust\n   fn main() {}\n   ```\n\n2. Second item.\n";
    let rendered = rendered_text(render_markdown(body, 60));

    let numbered = rendered
        .iter()
        .filter(|line| line.contains("1. ") || line.contains("2. "))
        .count();
    assert_eq!(
        numbered, 2,
        "each ordered item should carry its number exactly once, got: {rendered:?}"
    );

    let title = rendered.iter().find(|l| l.contains("Title")).unwrap();
    assert!(
        title.contains("1. "),
        "first item marker on title: {rendered:?}"
    );
    assert!(
        rendered
            .iter()
            .find(|l| l.contains("Continuation"))
            .is_some_and(|l| !l.contains("1. ")),
        "continuation paragraph must not repeat the marker: {rendered:?}"
    );
    assert!(
        rendered
            .iter()
            .find(|l| l.contains("nested bullet"))
            .is_some_and(|l| l.contains("•") && !l.contains("1. ")),
        "nested bullet must use its own marker, not the parent number: {rendered:?}"
    );
    assert!(
        rendered
            .iter()
            .find(|l| l.contains("quoted line"))
            .is_some_and(|l| l.contains("│") && !l.contains("1. ")),
        "quote inside an item must not repeat the marker: {rendered:?}"
    );
    assert!(
        rendered
            .iter()
            .find(|l| l.contains("fn main() {}"))
            .is_some_and(|l| !l.contains("1. ")),
        "code inside an item must not repeat the marker: {rendered:?}"
    );
    assert!(
        rendered
            .iter()
            .find(|l| l.contains("Second item"))
            .is_some_and(|l| l.contains("2. ")),
        "second item advances the counter: {rendered:?}"
    );
}

#[test]
fn nested_ordered_list_keeps_parent_counter() {
    let body = "1. first\n   - a\n   - b\n2. second\n";
    let rendered = rendered_text(render_markdown(body, 40));

    assert_eq!(
        rendered.iter().filter(|l| l.contains("1. ")).count(),
        1,
        "parent '1.' marker exactly once: {rendered:?}"
    );
    assert_eq!(
        rendered.iter().filter(|l| l.contains("2. ")).count(),
        1,
        "parent '2.' marker exactly once: {rendered:?}"
    );
    assert_eq!(
        rendered
            .iter()
            .filter(|l| l.contains("•") && (l.contains("a") || l.contains("b")))
            .count(),
        2,
        "nested bullets keep their own markers: {rendered:?}"
    );
    assert!(
        rendered
            .iter()
            .find(|l| l.contains("a"))
            .is_some_and(|l| !l.contains("1.")),
        "nested content must not carry the parent number: {rendered:?}"
    );
}

#[test]
fn ordered_list_honors_explicit_start() {
    let body = "3. three\n4. four\n";
    let rendered = rendered_text(render_markdown(body, 40));

    assert!(
        rendered
            .iter()
            .find(|l| l.contains("three"))
            .is_some_and(|l| l.contains("3. ")),
        "explicit start value honored: {rendered:?}"
    );
    assert!(
        rendered
            .iter()
            .find(|l| l.contains("four"))
            .is_some_and(|l| l.contains("4. ")),
        "counter advances from start: {rendered:?}"
    );
}

#[test]
fn parses_tool_result_truncation_marker() {
    let preview = tool_result_preview("[Output truncated: 123 chars total]\nhello")
        .expect("truncation should be detected");

    assert!(preview.contains("[truncated] 123 chars total"));
    assert!(preview.contains("hello"));
}

#[test]
fn task_list_checkbox_replaces_the_bullet() {
    let lines = rendered_text(render_markdown(
        "- [x] tests pass\n- [ ] docs updated\n- plain item",
        40,
    ));
    assert_eq!(
        lines,
        ["[x] tests pass", "[ ] docs updated", "•   plain item"]
    );
}

#[test]
fn inline_code_is_distinct_from_bold_text() {
    let lines = render_markdown("**two** and `Err`", 40);
    let style_of = |needle: &str| {
        lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains(needle))
            .map(|span| span.style)
            .expect("span present")
    };
    assert_ne!(style_of("two"), style_of("Err"));
}

#[test]
fn hanging_indent_wraps_lists_and_quotes_without_changing_copied_text() {
    let repeated = "abcde ".repeat(45);
    for (markdown, first, continuation, copied) in [
        ("- ", "•   ", "    ", "•   "),
        ("109. ", "109. ", "     ", "109. "),
        ("> ", "│ ", "│ ", "│ "),
        ("> - ", "│ •   ", "│     ", "│ •   "),
        ("- Parent\n  - ", "    •   ", "        ", "•   Parent\n•   "),
        (
            "- Parent\n  - Child\n    - [x] ",
            "        [x] ",
            "            ",
            "•   Parent\n•   Child\n[x] ",
        ),
    ] {
        let text = format!("{markdown}**{repeated}last**");
        for width in [80, 120, 220] {
            let item = TranscriptItem::AssistantMessage { text: text.clone() };
            assert_eq!(
                selection_text_for(&item, width),
                format!("{copied}{repeated}last")
            );
            let rows = rendered_text(render_markdown(&text, width));
            let parts: Vec<_> = rows
                .iter()
                .filter(|row| row.contains("abcde") || row.contains("last"))
                .collect();
            assert!(parts.len() >= 2, "{width}: {parts:?}");
            assert!(parts[0].starts_with(&format!("{first}abcde")));
            for row in &parts[1..] {
                assert!(row.starts_with(continuation), "{width}: {row:?}");
                assert!(!row[continuation.len()..].starts_with(' '));
            }
            assert!(rows.iter().all(|row| row.width() <= width));
        }
    }
}

#[test]
fn hanging_indent_never_widens_a_narrow_card() {
    let body = "- first\n  - second\n    - third\n      - fourth 界界界界界界";
    for width in [8, 12, 16, 20] {
        let lines = render_markdown(body, width);
        assert!(lines.iter().all(|line| line.width() <= width));
    }
}

#[test]
fn hanging_indent_follows_the_parent_marker_width_and_resets() {
    let source = "109. Item\n\n     More\n\n     - Child\n110. End\n\nOutside";
    let rows = rendered_text(render_markdown(source, 40));
    let visible: Vec<_> = rows.into_iter().filter(|row| !row.is_empty()).collect();
    assert_eq!(
        visible,
        [
            "109. Item",
            "     More",
            "     •   Child",
            "110. End",
            "Outside"
        ]
    );
}

#[test]
fn hanging_indent_uses_markdown_structure_and_keeps_user_text_literal() {
    let text = "│ •   pretend this is a very long list\n> - this is a pasted command";
    let pasted = TranscriptItem::UserMessage { text: text.into() };
    assert_eq!(selection_text_for(&pasted, 16), text);
    let literal = "│ •   pretend this is a very long list";
    let rows = rendered_text(render_markdown(literal, 16));
    assert_eq!(rows.concat(), literal);
}

#[test]
fn hanging_indent_quotes_keep_the_rail_between_blocks() {
    let body = "> **First**\n>\n> | A | B |\n> |---|---|\n> | 1 | abcdefghijklmnop |\n>\n> ```rust\n> fn example() {}\n> ```";
    let rows = rendered_text(render_markdown(body, 19));
    assert!(
        rows.iter()
            .all(|row| row.starts_with("│ ") && row.width() <= 19),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("│ ┌")));
}

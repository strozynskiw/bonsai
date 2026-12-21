use super::common::*;
use super::picker_common::*;
use super::*;

use crate::context_view::EpisodeReport;

pub(super) fn render_episodes(
    f: &mut Frame,
    area: Rect,
    app: &AppState,
    episodes: &[EpisodeReport],
    cursor: usize,
) {
    let footer_lines = vec![
        Line::from(Span::styled(episode_summary(episodes), theme::dim())),
        footer_hint_line(super::hints::episode_hints(episodes, cursor)),
    ];
    render_list_detail_modal(
        f,
        area,
        app,
        ListDetailModal {
            title: "Episodes",
            detail_title: "Selected Episode",
            split: ListDetailSplit::Vertical,
            detail_focused: false,
            footer_lines,
            modal_scroll: app.modal_ui.modal_scroll,
        },
        |frame, table_area, _detail_area| {
            let columns = episode_columns();
            let widths = table_widths(table_area.width as usize, episodes, &columns);
            let mut lines = vec![table_header(&columns, &widths)];
            if episodes.is_empty() {
                lines.push(Line::from(Span::styled(empty_state(), theme::dim())));
            } else {
                let cursor = cursor.min(episodes.len().saturating_sub(1));
                let visible_count = table_area.height.saturating_sub(1).max(1) as usize;
                lines.extend(table_body_lines(
                    &episodes.iter().collect::<Vec<_>>(),
                    &columns,
                    &widths,
                    cursor,
                    visible_count,
                ));
            }
            frame.render_widget(
                Paragraph::new(lines)
                    .style(theme::panel())
                    .wrap(Wrap { trim: false }),
                table_area,
            );
            episodes
                .get(cursor.min(episodes.len().saturating_sub(1)))
                .map(episode_detail_lines)
                .unwrap_or_else(|| vec![Line::from(Span::styled(
                    "After a task is archived, select it here to see its outcome and how to recall the original messages.",
                    theme::muted(),
                ))])
        },
    );
}

fn empty_state() -> &'static str {
    if crate::episode::episodes_enabled() {
        "No episodes tracked yet — one opens on the next user turn."
    } else {
        "Episodes are disabled. Set BONSAI_EPISODES=1 to enable them."
    }
}

fn episode_summary(episodes: &[EpisodeReport]) -> String {
    if episodes.is_empty() {
        return String::new();
    }
    let active = episodes
        .iter()
        .filter(|episode| episode.status_label == "active")
        .count();
    let archived = episodes
        .iter()
        .map(|episode| episode.archived_messages)
        .sum::<usize>();
    let tokens = episodes
        .iter()
        .filter_map(|episode| episode.evicted_tokens)
        .sum::<usize>();
    format!(
        "{} episode{} · {active} active · {archived} archived messages · {tokens} tokens evicted",
        episodes.len(),
        if episodes.len() == 1 { "" } else { "s" },
    )
}

fn episode_columns() -> Vec<TableColumn<EpisodeReport>> {
    vec![
        TableColumn {
            header: "#",
            width: TableWidth::Fit { cap: 5 },
            render: CellRender::Value(|episode| episode.seq.to_string()),
            style: CellStyle::Meta,
        },
        TableColumn {
            header: "Status",
            width: TableWidth::Fit { cap: 9 },
            render: CellRender::Value(|episode| episode.status_label.clone()),
            style: CellStyle::Custom(|episode| {
                status_style(match episode.status_label.as_str() {
                    "active" => theme::palette().progress,
                    "evicted" => theme::palette().todo,
                    "restored" => theme::palette().success,
                    _ => theme::palette().muted,
                })
            }),
        },
        TableColumn {
            header: "Span / archive",
            width: TableWidth::Fit { cap: 16 },
            render: CellRender::Value(episode_span_label),
            style: CellStyle::Meta,
        },
        TableColumn {
            header: "Title / goal",
            width: TableWidth::Flex { min: 0 },
            // Prose: the full title matters, so it wraps instead of clipping.
            render: CellRender::Wrapped(episode_title_or_goal),
            style: CellStyle::Text,
        },
    ]
}

fn episode_title_or_goal(episode: &EpisodeReport) -> String {
    if episode.title.is_empty() {
        episode.goal.clone()
    } else {
        episode.title.clone()
    }
}

fn episode_span_label(episode: &EpisodeReport) -> String {
    if let Some(messages) = episode.live_span_messages {
        format!("{messages} live")
    } else if episode.archived_messages > 0 {
        format!("{} archived", episode.archived_messages)
    } else {
        "not in context".to_string()
    }
}

pub(super) fn episode_detail_lines(episode: &EpisodeReport) -> Vec<Line<'static>> {
    let mut fields = Vec::new();
    if !episode.goal.is_empty() {
        fields.push(("Goal", episode.goal.clone()));
    }
    if episode.archived_messages > 0 {
        fields.push((
            "Recall",
            format!(
                "Ask Bonsai to recall episode #{} for the original messages.",
                episode.seq
            ),
        ));
    }
    // The title and state are already visible in the selected table row.
    // Lead with the outcome and decisions, leaving counters below the work.
    for line in episode.card.lines() {
        let line = line.trim();
        let line = line.strip_prefix("- ").unwrap_or(line);
        if line.is_empty() || line == "## Episode card" || line.starts_with("Goal:") {
            continue;
        }
        let (label, value) = line
            .split_once(": ")
            .filter(|(label, _)| {
                matches!(
                    *label,
                    "Outcome" | "Decisions" | "Gotchas" | "Files touched" | "Completion signal"
                )
            })
            .unwrap_or(("Summary", line));
        if !matches!(value, "-" | "none recorded") {
            fields.push((label, value.chars().filter(|ch| !ch.is_control()).collect()));
        }
    }
    if !episode.paths.is_empty() && !fields.iter().any(|(label, _)| *label == "Files touched") {
        fields.push((
            "Related files",
            episode
                .paths
                .join(", ")
                .chars()
                .filter(|ch| !ch.is_control())
                .collect(),
        ));
    }
    fields.extend([
        (
            "Live span",
            episode
                .live_span_messages
                .map(|messages| format!("{messages} messages"))
                .unwrap_or_else(|| "not in live context".to_string()),
        ),
        (
            "Close reason",
            episode
                .close_reason_label
                .clone()
                .unwrap_or_else(|| "open".to_string()),
        ),
        (
            "Evicted tokens",
            episode
                .evicted_tokens
                .map(|tokens| tokens.to_string())
                .unwrap_or_else(|| "none".to_string()),
        ),
        ("Archived messages", episode.archived_messages.to_string()),
        ("Recall count", episode.recall_count.to_string()),
        (
            "Flags",
            match (episode.completable, episode.repaired) {
                (true, true) => "todos complete · repaired".to_string(),
                (true, false) => "todos complete".to_string(),
                (false, true) => "repaired after resume skew".to_string(),
                (false, false) => "none".to_string(),
            },
        ),
    ]);
    fields
        .into_iter()
        .map(|(label, value)| {
            Line::from(vec![
                Span::styled(format!("{label:<18}"), theme::muted()),
                Span::styled(value, theme::body(theme::palette().text)),
            ])
        })
        .collect()
}

pub(super) fn max_episode_detail_scroll(
    area: Rect,
    episodes: &[EpisodeReport],
    cursor: usize,
) -> u16 {
    let Some(episode) = episodes.get(cursor.min(episodes.len().saturating_sub(1))) else {
        return 0;
    };
    let (_, detail_area, _) = list_detail_regions(area, ListDetailSplit::Vertical);
    detail_max_scroll(
        detail_pane_inner(detail_area),
        &episode_detail_lines(episode),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn populated_detail_carries_lifecycle_metadata() {
        let episode = EpisodeReport {
            seq: 2,
            title: "Implement modal".to_string(),
            status_label: "evicted".to_string(),
            close_reason_label: Some("title_change".to_string()),
            goal: "Open a modal".to_string(),
            live_span_messages: None,
            evicted_tokens: Some(12_345),
            recall_count: 3,
            archived_messages: 5,
            completable: true,
            repaired: true,
            card: "## Episode card\n- Outcome: Added the picker\nDecisions: Kept the archive local"
                .into(),
            paths: vec!["src/picker.rs".into()],
        };
        let detail = episode_detail_lines(&episode)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(detail.contains("Added the picker"));
        assert!(detail.contains("Kept the archive local"));
        assert!(!detail.contains("Decisions: Kept"));
        assert!(detail.contains("src/picker.rs"));
        assert!(detail.contains("recall episode #2"));
        assert!(detail.contains("title_change"));
        assert!(detail.contains("12345"));
        assert!(detail.contains("Archived messages 5"));
        assert!(detail.contains("Recall count      3"));
        assert!(detail.contains("todos complete · repaired"));
    }
}

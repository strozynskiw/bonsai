//! Search only the active tool tab. Keep the query separate from the
//! composer and the hit separate from the mouse's copy selection.
use super::app::AppState;
use super::event::{AppAction, DetailModal, ModalKind, ToolTab, TranscriptAction};
use super::filter::{Edit, Filter};
use super::keymap::KeyIntent;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::text::Line;
use std::ops::Range;

#[derive(Debug, Clone)]
pub(crate) enum Action {
    Open,
    Edit(Edit),
    Step { backwards: bool },
    Close,
}

impl From<Action> for AppAction {
    fn from(value: Action) -> Self {
        Self::Transcript(TranscriptAction::ToolFind(value))
    }
}

pub(super) fn key(key: KeyEvent, app: &AppState) -> Option<KeyIntent> {
    use KeyCode::*;
    let action = if app.modal_ui.tool_find.is_none() {
        if !matches!(key.code, F(7) | Char('/')) || !key.modifiers.is_empty() {
            return None;
        }
        if key.kind != KeyEventKind::Press {
            return Some(KeyIntent::Noop);
        }
        Action::Open
    } else if let Some(edit) = Edit::from_key(key) {
        Action::Edit(edit)
    } else {
        match (key.code, key.modifiers) {
            (Esc | F(7), KeyModifiers::NONE) if key.kind == KeyEventKind::Press => Action::Close,
            (Enter | Down, KeyModifiers::NONE) => Action::Step { backwards: false },
            (Enter, KeyModifiers::SHIFT) | (Up, KeyModifiers::NONE) => {
                Action::Step { backwards: true }
            }
            (PageUp | PageDown | Home | End | Tab | BackTab, _) => return None,
            _ => return Some(KeyIntent::Noop),
        }
    };
    Some(KeyIntent::Action(action.into()))
}

#[derive(Default)]
pub(crate) struct ToolFind {
    pub filter: Filter,
    pattern: Option<regex::Regex>,
    index: usize,
    pub manual_scroll: bool,
}

#[derive(Default)]
pub(super) struct Matches {
    pub count: usize,
    pub current: usize,
    pub hit: Option<(usize, Range<usize>)>,
}

impl ToolFind {
    /// Byte offsets are local to the logical line, so a match can cross
    /// styled spans and soft wraps. Appending lines keeps its ordinal.
    pub(super) fn matches(&self, lines: &[Line<'_>]) -> Matches {
        let mut found = Matches::default();
        let Some(pattern) = &self.pattern else {
            return found;
        };
        for (i, line) in lines.iter().enumerate() {
            let joined;
            let text = if let [span] = line.spans.as_slice() {
                &*span.content
            } else {
                joined = line.to_string();
                &joined
            };
            for m in pattern.find_iter(text) {
                if found.count <= self.index {
                    found.hit = Some((i, m.range()));
                    found.current = found.count + 1;
                }
                found.count += 1;
            }
        }
        found
    }
}

pub(super) fn handle(app: &mut AppState, action: Action) {
    let Some(ModalKind::Detail(DetailModal::ToolDetail { tool_id })) = &app.modal else {
        return;
    };
    if !matches!(action, Action::Close) && app.tool_activity(tool_id).is_none() {
        return;
    }
    let ui = &mut app.modal_ui;
    match action {
        Action::Open => {
            ui.tool_find = Some(ToolFind::default());
            ui.modal_selection = None;
            return;
        }
        Action::Close => {
            ui.tool_find = None;
            return;
        }
        Action::Edit(edit) => {
            let Some(find) = &mut ui.tool_find else {
                return;
            };
            if !find.filter.edit(edit) {
                return;
            }
            find.index = 0;
            let text = &find.filter.text;
            find.pattern = if text.is_empty() {
                None
            } else {
                regex::RegexBuilder::new(&regex::escape(text))
                    .case_insensitive(true)
                    .build()
                    .ok()
            };
        }
        Action::Step { backwards } => {
            let Some(find) = &mut ui.tool_find else {
                return;
            };
            let hits = find.matches(&ui.modal_body_lines.borrow());
            if hits.count == 0 {
                return;
            }
            find.index = if backwards {
                (hits.current + hits.count - 2) % hits.count
            } else {
                hits.current % hits.count
            };
        }
    }
    if let Some(find) = &mut ui.tool_find {
        find.manual_scroll = false;
    }
    ui.modal_selection = None;
    if ui.tool_tab == ToolTab::Results {
        ui.tool_paused = true;
    }
}

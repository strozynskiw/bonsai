//! Vim editing in the composer, for people who turn it on.
//!
//! Positions are grapheme indexes, so a paste chip is one character to every
//! command. Edits go through the composer's own undo and chip handling.

use super::{
    ChipPayload, Composer, ComposerContent, PASTE_HARD_LIMIT, label_number, numbered_label,
};
use crate::tui::text_bounds;
use unicode_segmentation::UnicodeSegmentation;

/// Enough for any draft, and keeps a mistyped count from stalling the app.
const MAX_COUNT: usize = 999;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum VimMode {
    /// A new draft starts here, so typing always works.
    #[default]
    Insert,
    Normal,
    Visual,
}

impl VimMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Normal => "NORMAL",
            Self::Visual => "VISUAL",
        }
    }
}

/// A key the keymap hands to Vim instead of the usual editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VimKey {
    Escape,
    Char(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operator {
    Delete,
    Change,
    Yank,
}

impl Operator {
    fn from_key(key: char) -> Option<Self> {
        match key {
            'd' => Some(Self::Delete),
            'c' => Some(Self::Change),
            'y' => Some(Self::Yank),
            _ => None,
        }
    }
}

/// How much text an operator takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Up to the target.
    Exclusive,
    /// Including the character at the target.
    Inclusive,
    /// Every line from here to the target.
    Lines,
}

/// The part of a command typed so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Pending {
    operator: Option<Operator>,
    /// The count typed before the operator.
    operator_count: Option<usize>,
    count: Option<usize>,
    /// The first `g` of `gg`.
    g: bool,
}

impl Pending {
    fn count(&self) -> usize {
        (self.count.unwrap_or(1) * self.operator_count.unwrap_or(1)).min(MAX_COUNT)
    }

    fn counted(&self) -> Option<usize> {
        (self.count.is_some() || self.operator_count.is_some()).then(|| self.count())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Register {
    content: ComposerContent,
    lines: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct VimState {
    mode: VimMode,
    pending: Pending,
    register: Register,
    /// The current insertion already has its undo entry.
    insertion_recorded: bool,
}

impl VimState {
    /// Whether an edit belongs to the insertion that was recorded already.
    /// One insertion is one undo step.
    pub(super) fn joins_insertion(&mut self) -> bool {
        self.mode == VimMode::Insert && std::mem::replace(&mut self.insertion_recorded, true)
    }

    pub(super) fn split_insertion(&mut self) {
        self.insertion_recorded = false;
    }

    /// Ready for typing, as at the start of a draft.
    pub(super) fn start_draft(&mut self) {
        self.mode = VimMode::Insert;
        self.pending = Pending::default();
        self.insertion_recorded = false;
    }
}

impl Composer {
    pub(crate) fn set_vim(&mut self, on: bool) {
        if on != self.vim.is_some() {
            self.vim = on.then(VimState::default);
        }
    }

    /// `None` while Vim editing is off. A selection made with the mouse or
    /// `Shift` counts as visual mode.
    pub(crate) fn vim_mode(&self) -> Option<VimMode> {
        let mode = self.vim.as_ref()?.mode;
        Some(match mode {
            VimMode::Insert => VimMode::Insert,
            _ if self.has_selection() => VimMode::Visual,
            _ => VimMode::Normal,
        })
    }

    /// Whether the next key completes a command such as `d` or `3`.
    pub(crate) fn vim_command_started(&self) -> bool {
        self.vim
            .as_ref()
            .is_some_and(|vim| vim.pending != Pending::default())
    }

    pub(crate) fn cancel_vim_command(&mut self) {
        if let Some(vim) = &mut self.vim {
            vim.pending = Pending::default();
        }
    }

    /// Outside insert mode the cursor rests on a character, not after the line.
    /// Called after every edit or move, whatever made it.
    pub(crate) fn settle_vim(&mut self) {
        let Some(mode) = self.vim_mode() else {
            return;
        };
        if let Some(vim) = &mut self.vim {
            vim.mode = mode;
        }
        if mode == VimMode::Normal {
            let resting = Draft::new(&self.text).resting(self.cursor);
            if resting != self.cursor {
                self.move_to(resting);
            }
        }
    }

    /// Start typing at the cursor.
    pub(crate) fn enter_vim_insert(&mut self) {
        if let Some(vim) = &mut self.vim
            && vim.mode != VimMode::Insert
        {
            vim.start_draft();
            self.selection_anchor = None;
        }
    }

    pub(crate) fn vim_key(&mut self, key: VimKey) {
        self.settle_vim();
        match key {
            VimKey::Escape => self.vim_escape(),
            VimKey::Char(key) => self.vim_char(key),
        }
        self.settle_vim();
    }

    fn vim_escape(&mut self) {
        let line_start = Draft::new(&self.text).line_start(self.cursor);
        let unchanged = self
            .undo
            .last()
            .is_some_and(|before| before.content == self.content());
        let selection = self.vim_selection();
        self.cancel_vim_command();
        let Some(vim) = &mut self.vim else {
            return;
        };
        match std::mem::replace(&mut vim.mode, VimMode::Normal) {
            VimMode::Insert => {
                // Typing and deleting the same text leaves nothing to undo.
                if vim.insertion_recorded && unchanged {
                    self.undo.pop();
                }
                self.move_to(self.cursor.saturating_sub(1).max(line_start));
            }
            VimMode::Visual => {
                if let Some((_, head)) = selection {
                    self.move_to(head);
                }
            }
            VimMode::Normal => {}
        }
    }

    fn vim_char(&mut self, key: char) {
        let Some(vim) = &mut self.vim else {
            return;
        };
        let visual = match vim.mode {
            VimMode::Insert => return,
            VimMode::Normal => false,
            VimMode::Visual => true,
        };
        // A key that does not continue the command ends it.
        let mut pending = std::mem::take(&mut vim.pending);
        if !pending.g {
            // `0` is a motion unless a count was started.
            if let Some(digit) = key.to_digit(10)
                && (digit > 0 || pending.count.is_some())
            {
                let count = pending.count.unwrap_or(0) * 10 + digit as usize;
                pending.count = Some(count.min(MAX_COUNT));
                vim.pending = pending;
                return;
            }
            if key == 'g' {
                pending.g = true;
                vim.pending = pending;
                return;
            }
        } else if key != 'g' {
            return;
        }

        let selection = self.vim_selection();
        let at = selection.map_or(self.cursor, |(_, head)| head);
        let draft = Draft::new(&self.text);
        if let Some((target, reach)) = draft.motion(key, at, &pending) {
            match (pending.operator, selection) {
                (Some(operator), _) => {
                    if let Some((start, end)) = draft.reached(at, target, reach) {
                        self.vim_operate(operator, start, end, reach == Reach::Lines);
                    } else if operator == Operator::Change {
                        self.enter_vim_insert();
                    }
                }
                (None, Some((anchor, _))) => {
                    let head = draft.resting(target);
                    self.vim_select(anchor, head);
                }
                (None, None) => {
                    let target = draft.resting(target);
                    self.move_to(target);
                }
            }
            return;
        }

        let operator =
            Operator::from_key(key).or((visual && key == 'x').then_some(Operator::Delete));
        if let Some(operator) = operator {
            if let Some((anchor, head)) = selection {
                self.vim_operate(operator, anchor.min(head), anchor.max(head) + 1, false);
            } else if pending.operator == Some(operator) {
                let (start, end) = draft.lines(at, pending.count());
                self.vim_operate(operator, start, end, true);
            } else if pending.operator.is_none()
                && let Some(vim) = &mut self.vim
            {
                vim.pending = Pending {
                    operator: Some(operator),
                    operator_count: pending.count,
                    ..Pending::default()
                };
            }
            return;
        }
        if pending.operator.is_some() {
            return;
        }
        if visual {
            if key == 'v' {
                self.move_to(at);
            }
            return;
        }
        self.vim_command(key, pending.count());
    }

    /// Commands of normal mode that take no motion.
    fn vim_command(&mut self, key: char, count: usize) {
        let at = self.cursor;
        let draft = Draft::new(&self.text);
        let (start, end) = (draft.line_start(at), draft.line_end(at));
        let first = draft.first_text(at);
        let insert_at = match key {
            'i' => Some(at),
            'a' => Some((at + 1).min(end)),
            'I' => Some(first),
            'A' | 'o' => Some(end),
            'O' => Some(start),
            _ => None,
        };
        if let Some(insert_at) = insert_at {
            self.enter_vim_insert();
            self.move_to(insert_at);
            if matches!(key, 'o' | 'O') {
                self.insert_newline();
            }
            if key == 'O' {
                self.move_to(insert_at);
            }
            return;
        }
        match key {
            'x' => self.vim_operate(Operator::Delete, at, (at + count).min(end), false),
            'D' => self.vim_operate(Operator::Delete, at, end, false),
            'C' if at == end => self.enter_vim_insert(),
            'C' => self.vim_operate(Operator::Change, at, end, false),
            'p' | 'P' => self.vim_put(key == 'p', count),
            'u' => {
                for _ in 0..count {
                    self.undo();
                }
                self.selection_anchor = None;
            }
            'v' if at < draft_len(&self.text) => self.vim_select(at, at),
            _ => {}
        }
    }

    /// The fixed end and the moving end of the selection. Vim counts the
    /// character under the cursor, the composer's range ends before it.
    fn vim_selection(&self) -> Option<(usize, usize)> {
        let anchor = self.selection_anchor.filter(|_| self.has_selection())?;
        Some(if anchor < self.cursor {
            (anchor, self.cursor - 1)
        } else {
            (anchor - 1, self.cursor)
        })
    }

    fn vim_select(&mut self, anchor: usize, head: usize) {
        let (anchor, cursor) = if head >= anchor {
            (anchor, head + 1)
        } else {
            (anchor + 1, head)
        };
        self.selection_anchor = Some(anchor);
        self.cursor = cursor;
        if let Some(vim) = &mut self.vim {
            vim.mode = VimMode::Visual;
        }
    }

    /// Yank `start..end`, and delete it unless that was all. `lines` means the
    /// range is whole lines, without the last line break.
    fn vim_operate(&mut self, operator: Operator, start: usize, end: usize, lines: bool) {
        let total = draft_len(&self.text);
        let end = end.min(total);
        if start >= end && !lines {
            return;
        }
        let content = self.copy_range(start, end);
        let Some(vim) = &mut self.vim else {
            return;
        };
        vim.register = Register { content, lines };
        match operator {
            Operator::Yank => {
                if !lines {
                    self.move_to(start);
                }
            }
            Operator::Change => {
                self.enter_vim_insert();
                self.move_to(start);
                self.replace_range(start, end, "");
            }
            Operator::Delete => {
                self.move_to(start);
                // A deleted line takes one line break with it.
                let (start, end) = match (lines, end < total) {
                    (true, true) => (start, end + 1),
                    (true, false) => (start.saturating_sub(1), end),
                    (false, _) => (start, end),
                };
                self.replace_range(start, end, "");
                if lines {
                    let start = Draft::new(&self.text).first_text(self.cursor);
                    self.move_to(start);
                }
            }
        }
    }

    /// Put the register back, after or before the cursor or its line.
    fn vim_put(&mut self, after: bool, count: usize) {
        let Some(register) = self.vim.as_ref().map(|vim| vim.register.clone()) else {
            return;
        };
        let Register { mut content, lines } = register;
        if content.text.is_empty() && !lines {
            return;
        }
        // An attachment can be megabytes, so it is only ever put once.
        let count = if content.chips.is_empty() { count } else { 1 };
        let draft = Draft::new(&self.text);
        let (start, end) = (draft.line_start(self.cursor), draft.line_end(self.cursor));
        let (index, text) = match (lines, after) {
            (true, true) => (end, format!("\n{}", content.text)),
            (true, false) => (start, format!("{}\n", content.text)),
            (false, true) => ((self.cursor + 1).min(end), content.text),
            (false, false) => (self.cursor, content.text),
        };
        let added = draft_len(&text) * count;
        if draft_len(&self.text) + added > PASTE_HARD_LIMIT {
            return;
        }
        let before = self.edit_state();
        for chip in &mut content.chips {
            self.number_chip(chip);
        }
        let byte = self.byte_index_for_text_index(index);
        let chip_index = self.text[..byte].matches(super::CHIP_SENTINEL).count();
        self.text.insert_str(byte, &text.repeat(count));
        self.chips.splice(chip_index..chip_index, content.chips);
        self.move_to(if lines {
            Draft::new(&self.text).first_text(index + usize::from(after))
        } else {
            index + added - 1
        });
        self.record_edit(before);
    }

    /// Keep the chip's number unless the draft uses it for another one.
    fn number_chip(&mut self, chip: &mut super::ComposerChip) {
        let kind = std::mem::discriminant(&chip.payload);
        let number = label_number(&chip.label);
        let taken = self.chips.iter().any(|other| {
            std::mem::discriminant(&other.payload) == kind && label_number(&other.label) == number
        });
        let last = match chip.payload {
            ChipPayload::Text(_) => &mut self.next_text_seq,
            ChipPayload::Image { .. } => &mut self.next_image_seq,
            // Named by the issue's own number.
            ChipPayload::Reference { .. } => return,
        };
        if taken {
            *last += 1;
            chip.label = numbered_label(&chip.payload, *last);
        } else {
            *last = number.max(*last);
        }
    }

    fn copy_range(&self, start: usize, end: usize) -> ComposerContent {
        let start = self.byte_index_for_text_index(start);
        let end = self.byte_index_for_text_index(end);
        let count = |text: &str| text.matches(super::CHIP_SENTINEL).count();
        let first = count(&self.text[..start]);
        let text = self.text[start..end].to_owned();
        let chips = self.chips[first..first + count(&text)].to_vec();
        ComposerContent { text, chips }
    }
}

fn draft_len(text: &str) -> usize {
    text_bounds::grapheme_count(text)
}

/// What a word is made of. Every chip is a word of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Blank,
    Word,
    Punctuation,
    Chip,
}

/// The draft split into characters, for finding positions.
struct Draft<'a> {
    text: Vec<&'a str>,
}

impl<'a> Draft<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text: text.graphemes(true).collect(),
        }
    }

    fn is_break(&self, index: usize) -> bool {
        self.text.get(index) == Some(&"\n")
    }

    fn line_start(&self, at: usize) -> usize {
        let mut start = at.min(self.text.len());
        while start > 0 && !self.is_break(start - 1) {
            start -= 1;
        }
        start
    }

    fn line_end(&self, at: usize) -> usize {
        let mut end = at;
        while end < self.text.len() && !self.is_break(end) {
            end += 1;
        }
        end
    }

    /// The first character of the line that is not blank.
    fn first_text(&self, at: usize) -> usize {
        let start = self.line_start(at);
        let end = self.line_end(at);
        (start..end)
            .find(|index| self.class(*index) != Class::Blank)
            .unwrap_or(start)
    }

    /// `at`, moved onto the last character when it is past the line.
    fn resting(&self, at: usize) -> usize {
        let at = at.min(self.text.len());
        if at == self.line_end(at) {
            at.saturating_sub(1).max(self.line_start(at))
        } else {
            at
        }
    }

    /// The start of the line `count` lines away, or of the last one there is.
    fn line_away(&self, at: usize, count: usize, down: bool) -> usize {
        let mut start = self.line_start(at);
        for _ in 0..count {
            let next = if down {
                Some(self.line_end(start) + 1).filter(|next| *next <= self.text.len())
            } else {
                start.checked_sub(1).map(|end| self.line_start(end))
            };
            let Some(next) = next else {
                break;
            };
            start = next;
        }
        start
    }

    /// `count` whole lines, without the last line break.
    fn lines(&self, at: usize, count: usize) -> (usize, usize) {
        let last = self.line_away(at, count - 1, true);
        (self.line_start(at), self.line_end(last))
    }

    fn class(&self, index: usize) -> Class {
        let Some(first) = self.text.get(index).and_then(|text| text.chars().next()) else {
            return Class::Blank;
        };
        if first == super::CHIP_SENTINEL {
            Class::Chip
        } else if first.is_whitespace() {
            Class::Blank
        } else if first.is_alphanumeric() || first == '_' {
            Class::Word
        } else {
            Class::Punctuation
        }
    }

    /// Whether `index` and the next character are in one word.
    fn continues(&self, index: usize) -> bool {
        let class = self.class(index);
        index + 1 < self.text.len()
            && !matches!(class, Class::Blank | Class::Chip)
            && class == self.class(index + 1)
    }

    fn is_empty_line(&self, index: usize) -> bool {
        self.is_break(index) && (index == 0 || self.is_break(index - 1))
    }

    fn next_word(&self, at: usize) -> usize {
        let mut next = at;
        while self.continues(next) {
            next += 1;
        }
        next = (next + 1).min(self.text.len());
        while next < self.text.len()
            && self.class(next) == Class::Blank
            && !self.is_empty_line(next)
        {
            next += 1;
        }
        next
    }

    fn previous_word(&self, at: usize) -> usize {
        let Some(mut previous) = at.checked_sub(1) else {
            return 0;
        };
        while previous > 0 && self.class(previous) == Class::Blank && !self.is_empty_line(previous)
        {
            previous -= 1;
        }
        while previous > 0 && self.continues(previous - 1) {
            previous -= 1;
        }
        previous
    }

    fn word_end(&self, at: usize) -> usize {
        let mut end = at + 1;
        while end < self.text.len() && self.class(end) == Class::Blank {
            end += 1;
        }
        if end >= self.text.len() {
            return self.text.len().saturating_sub(1);
        }
        self.end_of_run(end)
    }

    fn end_of_run(&self, at: usize) -> usize {
        let mut end = at;
        while self.continues(end) {
            end += 1;
        }
        end
    }

    /// Where `key` leads, or `None` when it is not a motion.
    fn motion(&self, key: char, at: usize, pending: &Pending) -> Option<(usize, Reach)> {
        use Reach::{Exclusive, Inclusive, Lines};
        let count = pending.count();
        let repeat = |from: usize, times: usize, step: &dyn Fn(usize) -> usize| {
            let mut position = from;
            for _ in 0..times {
                let next = step(position);
                if next == position {
                    break;
                }
                position = next;
            }
            position
        };
        Some(match key {
            'h' => (at.saturating_sub(count).max(self.line_start(at)), Exclusive),
            'l' | ' ' => ((at + count).min(self.line_end(at)), Exclusive),
            '0' => (self.line_start(at), Exclusive),
            '$' => (
                self.line_end(self.line_away(at, count - 1, true)),
                Exclusive,
            ),
            'j' | 'k' => {
                let start = self.line_start(at);
                let line = self.line_away(at, count, key == 'j');
                if line == start {
                    // There is no such line, so an operator has nothing to do.
                    (at, Exclusive)
                } else {
                    let column = (line + at - start).min(self.line_end(line));
                    (column, Lines)
                }
            }
            'g' | 'G' => {
                let line = match (pending.counted(), key) {
                    (Some(line), _) => self.line_away(0, line - 1, true),
                    (None, 'g') => 0,
                    (None, _) => self.line_start(self.text.len()),
                };
                (self.first_text(line), Lines)
            }
            // `cw` keeps the space after the word.
            'w' if pending.operator == Some(Operator::Change) && self.class(at) != Class::Blank => {
                let end = repeat(self.end_of_run(at), count - 1, &|at| self.word_end(at));
                (end, Inclusive)
            }
            'w' => {
                let last = repeat(at, count - 1, &|at| self.next_word(at));
                let next = self.next_word(last);
                // An operator on the last word of a line leaves the line break.
                let end = self.line_end(last);
                if pending.operator.is_some() && next > end {
                    (end, Exclusive)
                } else {
                    (next, Exclusive)
                }
            }
            'b' => (repeat(at, count, &|at| self.previous_word(at)), Exclusive),
            'e' => (repeat(at, count, &|at| self.word_end(at)), Inclusive),
            _ => return None,
        })
    }

    /// The range an operator takes for a motion. `None` when it is empty.
    fn reached(&self, at: usize, target: usize, reach: Reach) -> Option<(usize, usize)> {
        let (start, end) = (at.min(target), at.max(target));
        let (start, end) = match reach {
            Reach::Exclusive => (start, end),
            Reach::Inclusive => (start, (end + 1).min(self.text.len())),
            Reach::Lines => return Some((self.line_start(start), self.line_end(end))),
        };
        (start < end).then_some((start, end))
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::tui::app::AppState;
    use crate::tui::event::{AppAction, Focus, InputAction, TaskState};
    use crate::tui::keymap::{KeyIntent, map_key};
    use crate::tui::test_utils::{app, input_app_with_text};

    fn press(app: &mut AppState, code: KeyCode, modifiers: KeyModifiers) -> KeyIntent {
        let intent = map_key(KeyEvent::new(code, modifiers), app);
        match &intent {
            KeyIntent::Action(action) => {
                app.reduce(action.clone());
            }
            KeyIntent::Insert(ch) => {
                app.focus = Focus::Input;
                app.reduce(AppAction::Input(InputAction::InputChar(*ch)));
            }
            _ => {}
        }
        intent
    }

    /// `<` is Esc, `>` is Ctrl+R and a line break is Alt+Enter.
    fn keys(app: &mut AppState, keys: &str) {
        for key in keys.chars() {
            let (code, modifiers) = match key {
                '<' => (KeyCode::Esc, KeyModifiers::NONE),
                '>' => (KeyCode::Char('r'), KeyModifiers::CONTROL),
                '\n' => (KeyCode::Enter, KeyModifiers::ALT),
                key if key.is_uppercase() => (KeyCode::Char(key), KeyModifiers::SHIFT),
                key => (KeyCode::Char(key), KeyModifiers::NONE),
            };
            press(app, code, modifiers);
        }
    }

    /// An app in normal mode, with the cursor where `|` is.
    fn normal(draft: &str) -> AppState {
        let mut app = input_app_with_text("");
        app.composer.set_vim(true);
        app.composer.set_text(draft.replace('|', ""));
        app.composer.vim_key(VimKey::Escape);
        let cursor = draft.split('|').next().map_or(0, draft_len);
        app.composer.move_to(cursor);
        app
    }

    fn shown(app: &AppState) -> String {
        let mut text: Vec<&str> = app.input().graphemes(true).collect();
        text.insert(app.composer.cursor, "|");
        text.concat()
    }

    #[test]
    fn commands_edit_like_vim() {
        for (draft, typed, expected) in [
            // Motions
            ("|one two", "l", "o|ne two"),
            ("one t|wo", "3h", "on|e two"),
            ("on|e", "lll", "on|e"),
            ("|a.b c", "w", "a|.b c"),
            ("|a.b c", "ww", "a.|b c"),
            ("|a.b c", "3w", "a.b |c"),
            ("|one\n\ntwo", "w", "one\n|\ntwo"),
            ("one two |three", "b", "one |two three"),
            ("one |two", "bb", "|one two"),
            ("|one two", "e", "on|e two"),
            ("|one two", "ee", "one tw|o"),
            ("  one t|wo", "0", "|  one two"),
            ("|one two", "$", "one tw|o"),
            ("one\ntwo\n  thr|ee", "gg", "|one\ntwo\n  three"),
            ("|one\ntwo\n  three", "G", "one\ntwo\n  |three"),
            ("|one\ntwo\nthree", "2G", "one\n|two\nthree"),
            ("on|e\ntwo", "j", "one\ntw|o"),
            ("one\nt|wo", "k", "o|ne\ntwo"),
            // Typing
            ("o|ne", "ix<", "o|xne"),
            ("o|ne", "ax<", "on|xe"),
            ("on|e", "ax<", "one|x"),
            ("  o|ne", "Ix<", "  |xone"),
            ("o|ne\ntwo", "Ax<", "one|x\ntwo"),
            ("o|ne\ntwo", "ox<", "one\n|x\ntwo"),
            ("one\nt|wo", "Ox<", "one\n|x\ntwo"),
            // Deleting
            ("|one", "x", "|ne"),
            ("on|e", "x", "o|n"),
            ("|one\ntwo", "9x", "|\ntwo"),
            ("|one two three", "dw", "|two three"),
            ("|one two three", "2dw", "|three"),
            ("|one two three", "d2w", "|three"),
            ("one |two\nthree", "dw", "one| \nthree"),
            ("|one two", "de", "| two"),
            ("one tw|o", "db", "one |o"),
            ("one t|wo", "d0", "|wo"),
            ("one |two", "d$", "one| "),
            ("one |two", "D", "one| "),
            ("on|e\ntwo\nthree", "dd", "|two\nthree"),
            ("one\ntwo\nthr|ee", "dd", "one\n|two"),
            ("|one\ntwo\nthree", "2dd", "|three"),
            ("|one\ntwo\nthree", "dj", "|three"),
            ("one\n|two\nthree", "dgg", "|three"),
            ("one\n|two\nthree", "dG", "|one"),
            ("|one", "dj", "|one"),
            ("|one", "dd", "|"),
            // Changing
            ("|one two", "cwsix<", "si|x two"),
            ("|a b", "cwx<", "|x b"),
            ("o|ne\ntwo", "ccx<", "|x\ntwo"),
            ("one |two", "Cx<", "one |x"),
            // Yanking and putting
            ("|one two", "ywP", "one| one two"),
            ("|one\ntwo", "yyjp", "one\ntwo\n|one"),
            ("|one\ntwo", "ddp", "two\n|one"),
            ("one\n|two", "yyP", "one\n|two\ntwo"),
            ("|ab", "x3p", "baa|a"),
            // Undo and redo
            ("|one two", "dwxu", "|two"),
            ("|one two", "dwx2u", "|one two"),
            ("|one two", "dwu>", "|two"),
            ("|one", "itwo <u", "|one"),
            ("|one two", "cwsix<u", "|one two"),
            ("|one", "ia\nb<u>", "a\n|bone"),
            // Visual mode
            ("|one two", "ved", "| two"),
            ("one |two", "vbd", "|wo"),
            ("|one two", "vlly$p", "one twoon|e"),
            ("|one", "vlcx<", "|xe"),
            ("|one two", "vw<", "one |two"),
            ("|one\ntwo", "vjx", "|wo"),
            ("|one", "vv", "|one"),
            // Unfinished and unknown commands change nothing
            ("|one two", "d<w", "one |two"),
            ("|one two", "dqw", "one |two"),
            ("|one", "zQ/", "|one"),
            ("|", "xdwjkvp$", "|"),
        ] {
            let mut app = normal(draft);
            keys(&mut app, typed);
            let shown = shown(&app);
            assert_eq!(
                shown.trim_end_matches('\u{0}'),
                expected,
                "{draft:?} {typed:?}"
            );
            assert_ne!(app.composer.vim_mode(), Some(VimMode::Visual), "{typed:?}");
        }
    }

    #[test]
    fn typing_works_from_the_start_and_after_a_message() {
        let mut app = input_app_with_text("");
        app.composer.set_vim(true);
        keys(&mut app, "dd jk");
        assert_eq!(app.input(), "dd jk");
        keys(&mut app, "<");
        assert_eq!(app.composer.vim_mode(), Some(VimMode::Normal));
        app.composer.clear_content();
        assert_eq!(app.composer.vim_mode(), Some(VimMode::Insert));
    }

    #[test]
    fn escape_leaves_insert_mode_before_it_touches_a_run() {
        for state in [TaskState::Running, TaskState::Shell] {
            let mut app = input_app_with_text("");
            app.composer.set_vim(true);
            app.reduce(AppAction::Input(InputAction::Queue(
                crate::tui::event::QueueAction::QueueNextInput {
                    id: 1,
                    text: "later".to_string(),
                    content: ComposerContent {
                        text: "later".to_string(),
                        chips: Vec::new(),
                    },
                    mode: crate::agent::AgentMode::Coding,
                },
            )));
            app.task_state = state;
            keys(&mut app, "draft");
            let first = press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            assert!(matches!(first, KeyIntent::Action(_)), "{first:?}");
            assert_eq!(app.composer.vim_mode(), Some(VimMode::Normal));
            // Normal mode keeps what Esc does today.
            let second = press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            assert!(
                matches!(second, KeyIntent::Steer | KeyIntent::StopShell),
                "{second:?}"
            );
            assert_eq!(app.input(), "draft");
        }
    }

    #[test]
    fn escape_never_clears_the_draft() {
        let mut app = input_app_with_text("");
        app.composer.set_vim(true);
        keys(&mut app, "draft<<<");
        assert_eq!(app.input(), "draft");
    }

    #[test]
    fn attachments_survive_delete_put_and_undo() {
        let mut app = input_app_with_text("");
        app.composer.set_vim(true);
        keys(&mut app, "see ");
        app.composer.insert_text_chip("one\ntwo");
        keys(&mut app, " and ");
        app.composer.insert_text_chip("three");
        let chips = app.composer.chips.clone();
        let content = app.composer.content();

        keys(&mut app, "<dd");
        assert!(app.composer.chips.is_empty());
        keys(&mut app, "u");
        assert_eq!(app.composer.content(), content);

        // Deleted and put back, a chip keeps its number and its text.
        keys(&mut app, "0wxP");
        assert_eq!(app.composer.content(), content);
        // A copy gets a number of its own.
        keys(&mut app, "yyp");
        let labels: Vec<_> = app.composer.chips.iter().map(|chip| &*chip.label).collect();
        assert_eq!(
            labels,
            [
                "[Text 1: 2 lines]",
                "[Text 2: 1 line]",
                "[Text 3: 2 lines]",
                "[Text 4: 1 line]"
            ]
        );
        assert_eq!(app.composer.chips[2].payload, chips[0].payload);
    }

    #[test]
    fn completion_and_shell_commands_work_in_insert_mode_only() {
        let mut app = input_app_with_text("");
        app.composer.set_vim(true);
        keys(&mut app, "/mod");
        assert!(app.completion.active);
        keys(&mut app, "<");
        assert!(!app.completion.active);
        assert_eq!(app.input(), "/mod");
        keys(&mut app, "a");
        assert!(app.completion.active);

        app.composer.clear_content();
        keys(&mut app, "!ls<");
        assert!(crate::tui::shell_draft::command(app.input()).is_some());
        let enter = press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(enter, KeyIntent::Submit));
    }

    #[test]
    fn pasting_and_typing_elsewhere_work_outside_insert_mode() {
        let mut app = normal("|one");
        app.reduce(AppAction::Input(InputAction::PasteText("two ".to_string())));
        assert_eq!(shown(&app), "two |one");

        app.focus = Focus::Transcript;
        keys(&mut app, "x");
        assert_eq!(shown(&app), "two x|one");
        assert_eq!(app.composer.vim_mode(), Some(VimMode::Insert));
    }

    #[test]
    fn a_selection_made_another_way_is_visual_mode() {
        let mut app = normal("|one two");
        for _ in 0..3 {
            press(&mut app, KeyCode::Right, KeyModifiers::SHIFT);
        }
        assert_eq!(app.composer.vim_mode(), Some(VimMode::Visual));
        keys(&mut app, "d");
        assert_eq!(shown(&app), "| two");
    }

    /// Every character and Esc give the same draft as before the feature.
    #[test]
    fn nothing_changes_while_it_is_off() {
        let mut app = app();
        app.focus = Focus::Input;
        assert_eq!(app.composer.vim_mode(), None);
        keys(&mut app, "ddxu0$gg");
        assert_eq!(shown(&app), "ddxu0$gg|");
        keys(&mut app, "<");
        assert_eq!(app.input(), "");
    }
}

//! Single-line filters keep their own caret, separate from the selected result.
use crate::tui::text_bounds;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

const MAX_BYTES: usize = crate::interaction::MAX_TEXT_ANSWER_BYTES;

#[derive(Debug, Clone)]
pub(crate) enum Edit {
    Insert(char),
    Paste(String),
    Left,
    Right,
    PreviousWord,
    NextWord,
    Start,
    End,
    Backspace,
    Delete,
    Clear,
    DeleteWord,
}

impl Edit {
    pub(super) fn from_key(key: KeyEvent) -> Option<Self> {
        use KeyCode::*;
        use KeyModifiers as M;
        Some(match (key.code, key.modifiers) {
            (Left, M::NONE) => Self::Left,
            (Right, M::NONE) => Self::Right,
            (Left, M::CONTROL) => Self::PreviousWord,
            (Right, M::CONTROL) => Self::NextWord,
            (Char('a'), M::CONTROL) => Self::Start,
            (Char('e'), M::CONTROL) => Self::End,
            (Char('w'), M::CONTROL) => Self::DeleteWord,
            (Char('u'), M::CONTROL) => Self::Clear,
            (Backspace, M::NONE) => Self::Backspace,
            (Delete, M::NONE) => Self::Delete,
            (Char(ch), modifiers) if !ch.is_control() && (modifiers - M::SHIFT).is_empty() => {
                Self::Insert(ch)
            }
            _ => return None,
        })
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Filter<const BYTES: usize = MAX_BYTES> {
    pub(super) text: String,
    // Grapheme index, using the same motion and word boundaries as the composer.
    cursor: usize,
}

impl<const BYTES: usize> Filter<BYTES> {
    pub(super) fn parts(&self) -> (&str, &str) {
        self.text.split_at(self.byte(self.cursor))
    }

    fn byte(&self, index: usize) -> usize {
        text_bounds::byte_index_for_grapheme_index(&self.text, index)
    }

    /// Only actual text edits invalidate the results and their selection.
    pub(super) fn edit(&mut self, edit: Edit) -> bool {
        use Edit::*;
        let here = self.cursor;
        let end = text_bounds::grapheme_count(&self.text);
        let left = here.saturating_sub(1);
        let right = (here + 1).min(end);
        self.cursor = match edit {
            Left => left,
            Right => right,
            Start => 0,
            End => end,
            PreviousWord => text_bounds::previous_word_start(&self.text, here),
            NextWord => text_bounds::next_word_start(&self.text, here),
            Paste(text) => return self.insert(&text),
            Insert(c) => return self.insert(c.encode_utf8(&mut [0; 4])),
            Backspace => return self.remove(left, here),
            Delete => return self.remove(here, right),
            DeleteWord => {
                return self.remove(text_bounds::previous_word_start(&self.text, here), here);
            }
            Clear => return self.remove(0, end),
        };
        false
    }

    fn remove(&mut self, from: usize, to: usize) -> bool {
        if from == to {
            return false;
        }
        let start = self.byte(from);
        self.text.replace_range(start..self.byte(to), "");
        self.cursor = text_bounds::grapheme_index_after_byte(&self.text, start);
        true
    }

    pub(super) fn insert(&mut self, text: &str) -> bool {
        let room = BYTES.saturating_sub(self.text.len());
        let mut len = 0;
        for g in text.graphemes(true) {
            if len + g.len() > room || g.chars().any(char::is_control) {
                break;
            }
            len += g.len();
        }
        if len == 0 {
            return false;
        }
        let at = self.byte(self.cursor);
        self.text.insert_str(at, &text[..len]);
        // Inserting a combining mark or a joiner can merge neighboring glyphs.
        self.cursor = text_bounds::grapheme_index_after_byte(&self.text, at + len);
        true
    }
}

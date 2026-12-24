//! Caret/selection movement by char, word, line, and document.
//!
//! Movement operates on char indices (Unicode scalars). Word boundaries use
//! [`crate::is_word_char`]. Up/down movement preserves the caret's char
//! column within its line, clamped to the target line's content (there is
//! no sticky goal column yet: moving down across a short line then down
//! again starts from the clamped column).

use crate::buffer::{
    Buffer, next_word_end_in, next_word_start_in, prev_word_end_in, prev_word_start_in,
};
use crate::selection::{Selection, SelectionSet};

/// A movement to apply to every selection's head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Movement {
    /// One char left. Without `extend`, a non-caret selection collapses to
    /// its start instead of moving.
    Left,
    /// One char right. Without `extend`, a non-caret selection collapses to
    /// its end instead of moving.
    Right,
    /// To the start of the previous word.
    WordLeft,
    /// To the start of the next word.
    WordRight,
    /// To the end of the next word.
    WordEndRight,
    /// To the end of the previous word.
    WordEndLeft,
    /// One line up, preserving char column.
    LineUp,
    /// One line down, preserving char column.
    LineDown,
    /// By `n` lines (negative is up), preserving char column.
    Lines(i32),
    /// To the start of the current line.
    LineStart,
    /// Smart Home: to the first non-whitespace char of the line; if already
    /// there, to the line start. All-whitespace lines go to content end,
    /// then line start on a second press.
    SmartHome,
    /// To the end of line content (before the line ending).
    LineEnd,
    /// To the start of the document.
    DocumentStart,
    /// To the end of the document.
    DocumentEnd,
}

fn first_non_whitespace(buffer: &Buffer, chars: &[char], line: usize) -> usize {
    let range = buffer.line_content_range(line);
    let mut pos = range.start;
    while pos < range.end && (chars[pos] == ' ' || chars[pos] == '\t') {
        pos += 1;
    }
    pos
}

fn moved_head_in(buffer: &Buffer, chars: &[char], sel: Selection, movement: Movement) -> usize {
    let head = buffer.clamp_char(sel.head);
    let len = chars.len();
    match movement {
        Movement::Left => head.saturating_sub(1),
        Movement::Right => (head + 1).min(len),
        Movement::WordLeft => prev_word_start_in(chars, head),
        Movement::WordRight => next_word_start_in(chars, head),
        Movement::WordEndRight => next_word_end_in(chars, head),
        Movement::WordEndLeft => prev_word_end_in(chars, head),
        Movement::LineUp => {
            let (line, col) = buffer.char_to_line_col(head);
            buffer.line_col_to_char(line.saturating_sub(1), col)
        }
        Movement::LineDown => {
            let (line, col) = buffer.char_to_line_col(head);
            buffer.line_col_to_char(line + 1, col)
        }
        Movement::Lines(n) => {
            let (line, col) = buffer.char_to_line_col(head);
            let target = (line as i64 + i64::from(n)).clamp(0, (buffer.len_lines() - 1) as i64);
            buffer.line_col_to_char(target as usize, col)
        }
        Movement::LineStart => {
            let line = buffer.char_to_line(head);
            buffer.line_to_char(line)
        }
        Movement::SmartHome => {
            let line = buffer.char_to_line(head);
            let target = first_non_whitespace(buffer, chars, line);
            if head == target {
                buffer.line_to_char(line)
            } else {
                target
            }
        }
        Movement::LineEnd => {
            let line = buffer.char_to_line(head);
            buffer.line_content_range(line).end
        }
        Movement::DocumentStart => 0,
        Movement::DocumentEnd => len,
    }
}

/// Applies `movement` to one selection. With `extend`, the anchor is kept
/// and the head moves; without it, the result is a caret at the new head
/// (except plain Left/Right on a selection, which collapse to the
/// selection's start/end — see [`Movement`]).
pub fn move_selection(
    buffer: &Buffer,
    sel: Selection,
    movement: Movement,
    extend: bool,
) -> Selection {
    if !extend && !sel.is_caret() {
        match movement {
            Movement::Left => return Selection::caret(sel.start()),
            Movement::Right => return Selection::caret(sel.end()),
            _ => {}
        }
    }
    let chars = buffer.chars_vec();
    let new_head = moved_head_in(buffer, &chars, sel, movement);
    if extend {
        Selection::new(sel.anchor, new_head)
    } else {
        Selection::caret(new_head)
    }
}

impl SelectionSet {
    /// Applies `movement` to every selection (see [`move_selection`]) and
    /// re-normalizes: carets that land together merge, and the primary
    /// selection (by position in the input order) stays primary. No-op on
    /// an empty set.
    pub fn move_by(&mut self, buffer: &Buffer, movement: Movement, extend: bool) {
        if self.is_empty() {
            return;
        }
        let chars = buffer.chars_vec();
        let primary_input = self.primary_index().unwrap_or(0);
        let moved: Vec<Selection> = self
            .selections()
            .iter()
            .map(|&sel| {
                if !extend && !sel.is_caret() {
                    match movement {
                        Movement::Left => return Selection::caret(sel.start()),
                        Movement::Right => return Selection::caret(sel.end()),
                        _ => {}
                    }
                }
                let new_head = moved_head_in(buffer, &chars, sel, movement);
                if extend {
                    Selection::new(sel.anchor, new_head)
                } else {
                    Selection::caret(new_head)
                }
            })
            .collect();
        *self = SelectionSet::from_selections_with_primary(moved, primary_input);
    }

    /// One char left per selection (`extend` keeps anchors).
    pub fn move_left(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::Left, extend);
    }

    /// One char right per selection.
    pub fn move_right(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::Right, extend);
    }

    /// To the previous word start per selection.
    pub fn move_word_left(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::WordLeft, extend);
    }

    /// To the next word start per selection.
    pub fn move_word_right(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::WordRight, extend);
    }

    /// One line up per selection.
    pub fn move_line_up(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::LineUp, extend);
    }

    /// One line down per selection.
    pub fn move_line_down(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::LineDown, extend);
    }

    /// To each head's line start.
    pub fn move_to_line_start(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::LineStart, extend);
    }

    /// Smart Home per selection (first non-whitespace, else line start).
    pub fn move_to_smart_home(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::SmartHome, extend);
    }

    /// To each head's line-content end.
    pub fn move_to_line_end(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::LineEnd, extend);
    }

    /// To the document start.
    pub fn move_to_document_start(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::DocumentStart, extend);
    }

    /// To the document end.
    pub fn move_to_document_end(&mut self, buffer: &Buffer, extend: bool) {
        self.move_by(buffer, Movement::DocumentEnd, extend);
    }

    /// Selects the whole buffer (one forward selection).
    pub fn select_all(&mut self, buffer: &Buffer) {
        let len = buffer.len_chars();
        *self = SelectionSet::single(Selection::new(0, len));
    }

    /// Expands each caret to its word (see [`Buffer::word_range_at`]);
    /// non-caret selections are unchanged.
    pub fn expand_carets_to_words(&mut self, buffer: &Buffer) {
        if self.is_empty() {
            return;
        }
        let primary_input = self.primary_index().unwrap_or(0);
        let expanded: Vec<Selection> = self
            .selections()
            .iter()
            .map(|&sel| {
                if sel.is_caret() {
                    let range = buffer.word_range_at(sel.head);
                    Selection::new(range.start, range.end)
                } else {
                    sel
                }
            })
            .collect();
        *self = SelectionSet::from_selections_with_primary(expanded, primary_input);
    }
}

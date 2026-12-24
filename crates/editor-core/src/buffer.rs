//! [`Buffer`]: a ropey-backed text buffer and the ONE place in editor-core
//! that converts between char, byte, and line offsets (PLAN.md).
//!
//! All positions everywhere in this crate are char indices (Unicode scalar
//! values, matching ropey). Byte offsets exist only at the boundary with
//! tree-sitter / cosmic-text, via [`Buffer::char_to_byte`] and
//! [`Buffer::byte_to_char`]. No other module converts offsets ad hoc.

use std::ops::Range;

use ropey::Rope;

/// Whether `c` is a "word" character for word movement / whole-word search:
/// Unicode alphanumeric or `_`.
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// An editable text buffer backed by a ropey [`Rope`].
///
/// `Buffer` is the raw text store. Selections, undo, and dirty tracking live
/// in [`Editor`](crate::Editor); editing through a bare `Buffer` bypasses
/// history. CRLF is preserved verbatim: `\r` and `\n` are ordinary chars,
/// and a line ending is `\r\n` or `\n` (a lone `\r` is content, matching
/// ropey line splitting).
#[derive(Debug, Clone, Default)]
pub struct Buffer {
    inner: Rope,
}

impl Buffer {
    /// Creates an empty buffer.
    pub fn new() -> Self {
        Self { inner: Rope::new() }
    }

    /// Creates a buffer holding `text`.
    pub fn from_text(text: &str) -> Self {
        Self {
            inner: Rope::from_str(text),
        }
    }

    /// Number of chars (Unicode scalar values) in the buffer.
    pub fn len_chars(&self) -> usize {
        self.inner.len_chars()
    }

    /// Number of bytes (UTF-8 length) in the buffer.
    pub fn len_bytes(&self) -> usize {
        self.inner.len_bytes()
    }

    /// Number of lines. ropey counts a trailing newline as starting a new
    /// (empty) line, so an empty buffer has 1 line.
    pub fn len_lines(&self) -> usize {
        self.inner.len_lines()
    }

    /// Whether the buffer holds no text.
    pub fn is_empty(&self) -> bool {
        self.inner.len_chars() == 0
    }

    /// Clamps a char index into `0..=len_chars()`.
    pub fn clamp_char(&self, pos: usize) -> usize {
        pos.min(self.len_chars())
    }

    /// Returns the char at char index `at`. Panics if out of bounds.
    pub fn char_at(&self, at: usize) -> char {
        self.inner.char(at)
    }

    /// Inserts `text` at char index `at_char`. Panics if past the end.
    pub fn insert(&mut self, at_char: usize, text: &str) {
        self.inner.insert(at_char, text);
    }

    /// Deletes the char range `range`. Panics if out of bounds.
    pub fn delete(&mut self, range: Range<usize>) {
        self.inner.remove(range);
    }

    /// Replaces the char range `range` with `text`. Panics if out of bounds.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        let start = range.start;
        self.inner.remove(range);
        self.inner.insert(start, text);
    }

    /// Returns the text of the char range `range` as a new `String`.
    /// Panics if `range` is out of bounds.
    pub fn slice(&self, range: Range<usize>) -> String {
        self.inner.slice(range).chars().collect()
    }

    /// Returns the whole buffer contents as a new `String`.
    pub fn text(&self) -> String {
        self.inner.chars().collect()
    }

    /// Collects all chars (used by search/movement without a String roundtrip).
    pub(crate) fn chars_vec(&self) -> Vec<char> {
        self.inner.chars().collect()
    }

    /// Converts a char index to the corresponding byte index.
    /// Panics if `char_idx` is past the end of the buffer.
    pub fn char_to_byte(&self, char_idx: usize) -> usize {
        self.inner.char_to_byte(char_idx)
    }

    /// Converts a byte index to the corresponding char index.
    /// Panics if `byte_idx` is past the end of the buffer or not on a char
    /// boundary.
    pub fn byte_to_char(&self, byte_idx: usize) -> usize {
        self.inner.byte_to_char(byte_idx)
    }

    /// Like [`Buffer::char_to_byte`] but clamps `char_idx` to the end.
    pub fn char_to_byte_clamped(&self, char_idx: usize) -> usize {
        self.char_to_byte(self.clamp_char(char_idx))
    }

    /// Like [`Buffer::byte_to_char`] but clamps `byte_idx` to the last byte
    /// and floors it to the nearest preceding char boundary.
    pub fn byte_to_char_clamped(&self, byte_idx: usize) -> usize {
        let clamped = byte_idx.min(self.len_bytes());
        if clamped == self.len_bytes() {
            return self.len_chars();
        }
        // Floor to a char boundary in the actual text.
        let text = self.text();
        let mut b = clamped;
        while b > 0 && !text.is_char_boundary(b) {
            b -= 1;
        }
        self.byte_to_char(b)
    }

    /// Char index of the start of line `line_idx`. Panics if `line_idx`
    /// is past the last line.
    pub fn line_to_char(&self, line_idx: usize) -> usize {
        self.inner.line_to_char(line_idx)
    }

    /// Line index containing char index `pos` (0-based). `pos` is clamped
    /// to the buffer length, so `pos == len_chars()` is the last line.
    pub fn char_to_line(&self, pos: usize) -> usize {
        self.inner.char_to_line(self.clamp_char(pos))
    }

    /// `(line, column)` for char index `pos`; column is in chars from the
    /// start of its line. `pos` is clamped to the buffer length.
    pub fn char_to_line_col(&self, pos: usize) -> (usize, usize) {
        let pos = self.clamp_char(pos);
        let line = self.inner.char_to_line(pos);
        (line, pos - self.inner.line_to_char(line))
    }

    /// Char index for `(line, column)`, clamping line to the last line and
    /// column to that line's content length (excluding its line ending).
    pub fn line_col_to_char(&self, line: usize, col: usize) -> usize {
        let line = line.min(self.len_lines() - 1);
        let start = self.line_to_char(line);
        let content_len = self.line_content_range(line).len();
        start + col.min(content_len)
    }

    /// Full char range of line `line_idx`, including its line ending when
    /// present. Panics if `line_idx` is out of bounds.
    pub fn line_range(&self, line_idx: usize) -> Range<usize> {
        let start = self.inner.line_to_char(line_idx);
        let end = if line_idx + 1 < self.len_lines() {
            self.inner.line_to_char(line_idx + 1)
        } else {
            self.len_chars()
        };
        start..end
    }

    /// Char range of line `line_idx` excluding its line ending.
    pub fn line_content_range(&self, line_idx: usize) -> Range<usize> {
        let range = self.line_range(line_idx);
        let ending_len = self.line_ending(line_idx).chars().count();
        range.start..(range.end - ending_len)
    }

    /// The line ending of line `line_idx`: `"\r\n"`, `"\n"`, or `""` for a
    /// final line without an ending.
    pub fn line_ending(&self, line_idx: usize) -> &'static str {
        let range = self.line_range(line_idx);
        if range.is_empty() {
            return "";
        }
        let last = self.char_at(range.end - 1);
        if last == '\n' {
            if range.end - range.start >= 2 && self.char_at(range.end - 2) == '\r' {
                "\r\n"
            } else {
                "\n"
            }
        } else {
            ""
        }
    }

    /// Returns the full text of line `line_idx` (0-based), including its
    /// line ending if present. Panics if `line_idx` is out of bounds.
    pub fn line(&self, line_idx: usize) -> String {
        self.slice(self.line_range(line_idx))
    }

    /// Returns line `line_idx` without its line ending.
    pub fn line_content(&self, line_idx: usize) -> String {
        self.slice(self.line_content_range(line_idx))
    }

    /// The word range at `pos` (clamped). If `pos` is on a word char, the
    /// maximal word run containing it; if `pos` is just after a word, that
    /// word; otherwise an empty range at `pos`. Word chars are
    /// [`is_word_char`].
    pub fn word_range_at(&self, pos: usize) -> Range<usize> {
        word_range_at_in(&self.chars_vec(), self.clamp_char(pos))
    }

    /// Start of the previous word from `pos` (see module-level helpers).
    pub fn prev_word_start(&self, pos: usize) -> usize {
        prev_word_start_in(&self.chars_vec(), self.clamp_char(pos))
    }

    /// Start of the next word from `pos`.
    pub fn next_word_start(&self, pos: usize) -> usize {
        next_word_start_in(&self.chars_vec(), self.clamp_char(pos))
    }

    /// End of the next word at/after `pos`.
    pub fn next_word_end(&self, pos: usize) -> usize {
        next_word_end_in(&self.chars_vec(), self.clamp_char(pos))
    }

    /// End of the previous word strictly before `pos`.
    pub fn prev_word_end(&self, pos: usize) -> usize {
        prev_word_end_in(&self.chars_vec(), self.clamp_char(pos))
    }
}

impl std::str::FromStr for Buffer {
    type Err = std::convert::Infallible;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(Self::from_text(text))
    }
}

/// Previous word boundary: skip separators left, then the word itself.
pub(crate) fn prev_word_start_in(chars: &[char], pos: usize) -> usize {
    let mut i = pos.min(chars.len());
    while i > 0 && !is_word_char(chars[i - 1]) {
        i -= 1;
    }
    while i > 0 && is_word_char(chars[i - 1]) {
        i -= 1;
    }
    i
}

/// Next word boundary: skip the word at/after `pos`, then separators.
pub(crate) fn next_word_start_in(chars: &[char], pos: usize) -> usize {
    let mut i = pos.min(chars.len());
    while i < chars.len() && is_word_char(chars[i]) {
        i += 1;
    }
    while i < chars.len() && !is_word_char(chars[i]) {
        i += 1;
    }
    i
}

/// End of the word at/after `pos`: skip separators, then the word.
pub(crate) fn next_word_end_in(chars: &[char], pos: usize) -> usize {
    let mut i = pos.min(chars.len());
    while i < chars.len() && !is_word_char(chars[i]) {
        i += 1;
    }
    while i < chars.len() && is_word_char(chars[i]) {
        i += 1;
    }
    i
}

/// End of the previous word strictly before `pos`.
pub(crate) fn prev_word_end_in(chars: &[char], pos: usize) -> usize {
    let mut i = pos.min(chars.len());
    while i > 0 && is_word_char(chars[i - 1]) {
        i -= 1;
    }
    while i > 0 && !is_word_char(chars[i - 1]) {
        i -= 1;
    }
    while i > 0 && is_word_char(chars[i - 1]) {
        i -= 1;
    }
    while i < chars.len() && is_word_char(chars[i]) {
        i += 1;
    }
    i
}

/// Word range at `pos` within `chars` (see [`Buffer::word_range_at`]).
pub(crate) fn word_range_at_in(chars: &[char], pos: usize) -> Range<usize> {
    let pos = pos.min(chars.len());
    let seed = if pos < chars.len() && is_word_char(chars[pos]) {
        pos
    } else if pos > 0 && is_word_char(chars[pos - 1]) {
        pos - 1
    } else {
        return pos..pos;
    };
    let mut start = seed;
    while start > 0 && is_word_char(chars[start - 1]) {
        start -= 1;
    }
    let mut end = seed + 1;
    while end < chars.len() && is_word_char(chars[end]) {
        end += 1;
    }
    start..end
}

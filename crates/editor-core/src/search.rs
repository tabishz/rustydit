//! Plain-text and regex find over a [`Buffer`], returning char ranges.
//!
//! Plain find is a fast path (no regex engine) with case and whole-word
//! options. Regex find uses fancy-regex (backreferences / look-around) and
//! is the only regex entry point in the crate.

use std::fmt;
use std::ops::Range;

use crate::buffer::{Buffer, is_word_char};

/// Options for plain-text [`Buffer::find_all`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindOptions {
    /// Match case exactly (default: case-insensitive).
    pub case_sensitive: bool,
    /// Require word boundaries (default: off). A word char is
    /// [`is_word_char`]; the match must not touch one on either side.
    pub whole_word: bool,
}

impl FindOptions {
    /// Default options: case-insensitive, substring match.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder: set case sensitivity.
    pub fn with_case_sensitive(mut self, value: bool) -> Self {
        self.case_sensitive = value;
        self
    }

    /// Builder: set whole-word matching.
    pub fn with_whole_word(mut self, value: bool) -> Self {
        self.whole_word = value;
        self
    }
}

/// Error returned by regex search (invalid pattern, or a fancy-regex
/// runtime error such as the backtrack limit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexError {
    message: String,
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "regex error: {}", self.message)
    }
}

impl std::error::Error for RegexError {}

impl From<fancy_regex::Error> for RegexError {
    fn from(error: fancy_regex::Error) -> Self {
        Self {
            message: error.to_string(),
        }
    }
}

fn whole_word_ok(chars: &[char], range: Range<usize>) -> bool {
    let before_ok = range.start == 0 || !is_word_char(chars[range.start - 1]);
    let after_ok = range.end >= chars.len() || !is_word_char(chars[range.end]);
    before_ok && after_ok
}

impl Buffer {
    /// All non-overlapping occurrences of `pattern` as char ranges, left to
    /// right. An empty pattern yields no matches.
    pub fn find_all(&self, pattern: &str, options: &FindOptions) -> Vec<Range<usize>> {
        if pattern.is_empty() {
            return Vec::new();
        }
        if options.case_sensitive {
            self.find_all_case_sensitive(pattern, options.whole_word)
        } else {
            self.find_all_case_insensitive(pattern, options.whole_word)
        }
    }

    fn find_all_case_sensitive(&self, pattern: &str, whole_word: bool) -> Vec<Range<usize>> {
        let text = self.text();
        let chars = self.chars_vec();
        let mut out = Vec::new();
        let mut from = 0usize;
        while from <= text.len() {
            let Some(rel) = text[from..].find(pattern) else {
                break;
            };
            let start_b = from + rel;
            let end_b = start_b + pattern.len();
            let range = self.byte_to_char(start_b)..self.byte_to_char(end_b);
            if !whole_word || whole_word_ok(&chars, range.clone()) {
                out.push(range);
            }
            from = end_b;
        }
        out
    }

    fn find_all_case_insensitive(&self, pattern: &str, whole_word: bool) -> Vec<Range<usize>> {
        let chars = self.chars_vec();
        // Lowercase the haystack char-by-char, remembering which original
        // char each lowered char came from (lowercasing can expand a char,
        // e.g. 'İ').
        let mut lowered: Vec<char> = Vec::with_capacity(chars.len());
        let mut origin: Vec<usize> = Vec::with_capacity(chars.len());
        for (idx, c) in chars.iter().enumerate() {
            for lc in c.to_lowercase() {
                lowered.push(lc);
                origin.push(idx);
            }
        }
        let needle: Vec<char> = pattern.chars().flat_map(|c| c.to_lowercase()).collect();
        let mut out = Vec::new();
        if needle.is_empty() || needle.len() > lowered.len() {
            return out;
        }
        let mut i = 0usize;
        while i + needle.len() <= lowered.len() {
            if lowered[i..i + needle.len()] == needle[..] {
                let range = origin[i]..(origin[i + needle.len() - 1] + 1);
                if !whole_word || whole_word_ok(&chars, range.clone()) {
                    out.push(range);
                }
                i += needle.len();
            } else {
                i += 1;
            }
        }
        out
    }

    /// First match at or after `from_char` (clamped), wrapping to the first
    /// match in the buffer if there is none after it.
    pub fn find_next(
        &self,
        pattern: &str,
        options: &FindOptions,
        from_char: usize,
    ) -> Option<Range<usize>> {
        let from_char = self.clamp_char(from_char);
        let matches = self.find_all(pattern, options);
        matches
            .iter()
            .find(|r| r.start >= from_char)
            .cloned()
            .or_else(|| matches.first().cloned())
    }

    /// Last match ending at or before `from_char` (clamped), wrapping to
    /// the last match in the buffer.
    pub fn find_previous(
        &self,
        pattern: &str,
        options: &FindOptions,
        from_char: usize,
    ) -> Option<Range<usize>> {
        let from_char = self.clamp_char(from_char);
        let matches = self.find_all(pattern, options);
        matches
            .iter()
            .rev()
            .find(|r| r.end <= from_char)
            .cloned()
            .or_else(|| matches.last().cloned())
    }

    /// All non-overlapping regex matches as char ranges, using fancy-regex
    /// (backreferences and look-around supported). Empty matches are
    /// included; after an empty match the search advances one char.
    pub fn regex_find_all(&self, pattern: &str) -> Result<Vec<Range<usize>>, RegexError> {
        let text = self.text();
        let regex = fancy_regex::Regex::new(pattern).map_err(RegexError::from)?;
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos <= text.len() {
            let found = regex.find_from_pos(&text, pos).map_err(RegexError::from)?;
            let Some(m) = found else { break };
            out.push(self.byte_to_char(m.start())..self.byte_to_char(m.end()));
            if m.end() == m.start() {
                if m.end() >= text.len() {
                    break;
                }
                let next = text[m.end()..].chars().next().expect("char at pos");
                pos = m.end() + next.len_utf8();
            } else {
                pos = m.end();
            }
        }
        Ok(out)
    }
}

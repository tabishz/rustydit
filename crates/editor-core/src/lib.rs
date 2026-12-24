//! editor-core: the UI-free text editing engine (PLAN.md Phase 1).
//!
//! - [`Buffer`] over ropey is the single char/byte/line conversion layer.
//! - [`Selection`] / [`SelectionSet`] are normalized multi-selections
//!   (sorted, non-overlapping, merged at all times).
//! - [`Editor`] owns a buffer + selections + undo [`History`] + dirty
//!   tracking and applies every operation to all selections atomically.
//! - Movement ([`Movement`]), line ops, case transforms
//!   ([`CaseTransform`]), comment toggling ([`CommentTokens`]), and
//!   plain/regex find ([`FindOptions`], [`Buffer::regex_find_all`]) live
//!   here so a UI only maps keys to these calls.
//!
//! All positions are char indices (Unicode scalar values, matching ropey),
//! not grapheme clusters or bytes. Byte offsets appear only through
//! [`Buffer::char_to_byte`] / [`Buffer::byte_to_char`] for tree-sitter and
//! cosmic-text. CRLF is preserved verbatim (`\r\n` or `\n` line endings;
//! a lone `\r` is ordinary content).

mod buffer;
mod editor;
mod history;
mod movement;
mod search;
mod selection;
mod transform;

#[cfg(test)]
mod tests;

pub use buffer::{Buffer, is_word_char};
pub use editor::{Editor, SortOrder};
pub use history::History;
pub use movement::{Movement, move_selection};
pub use search::{FindOptions, RegexError};
pub use selection::{Selection, SelectionSet};
pub use transform::{
    CaseTransform, CommentTokens, comment_line, is_blank_line, is_commented_line,
    transform_case_text, uncomment_line, word_segments,
};

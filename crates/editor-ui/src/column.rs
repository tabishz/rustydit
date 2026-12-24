//! Pure rectangular (column/box) selection math.
//!
//! An Option-drag in the editor anchors at one `(line, column)`
//! and extends to another; the rectangle becomes one selection per
//! touched line, each clamped to that line's content length
//! (Sublime-like: short lines contribute a caret at their end
//! when the rectangle starts past them). `app.rs` feeds buffer
//! char indices in and installs the resulting
//! [`SelectionSet`](editor_core::SelectionSet) live during the
//! drag; afterwards normal multi-cursor editing applies.

use editor_core::{Buffer, Selection, SelectionSet};

/// Builds the per-line selection set for the rectangle between
/// `anchor` and `current` (char indices). Columns are char
/// columns from each line's start; both endpoints clamp into
/// their lines' content ranges. Selections run in the drag
/// direction (reversed when dragging up/left) and the selection
/// on `current`'s line is primary.
pub fn rect_selections(buffer: &Buffer, anchor: usize, current: usize) -> SelectionSet {
    let anchor = buffer.clamp_char(anchor);
    let current = buffer.clamp_char(current);
    let (anchor_line, anchor_col) = buffer.char_to_line_col(anchor);
    let (current_line, current_col) = buffer.char_to_line_col(current);
    let col_lo = anchor_col.min(current_col);
    let col_hi = anchor_col.max(current_col);
    let (first_line, last_line) = if anchor_line <= current_line {
        (anchor_line, current_line)
    } else {
        (current_line, anchor_line)
    };
    let reversed = current < anchor;
    let mut selections = Vec::with_capacity(last_line - first_line + 1);
    let mut primary_input = 0usize;
    for line in first_line..=last_line {
        let start = buffer.line_to_char(line);
        let content_len = buffer.line_content_range(line).len();
        let lo = start + col_lo.min(content_len);
        let hi = start + col_hi.min(content_len);
        if line == current_line {
            primary_input = selections.len();
        }
        selections.push(if reversed {
            Selection::new(hi, lo)
        } else {
            Selection::new(lo, hi)
        });
    }
    SelectionSet::from_selections_with_primary(selections, primary_input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(set: &SelectionSet) -> Vec<(usize, usize)> {
        set.selections()
            .iter()
            .map(|s| (s.anchor, s.head))
            .collect()
    }

    #[test]
    fn rectangle_spanning_lines_clamps_to_content() {
        // Lines: "abcd"(0..4) "xy"(5..7) "wxyz"(8..12)
        let buf = Buffer::from_text("abcd\nxy\nwxyz");
        // Anchor line0 col1 (char1), current line2 col3 (char11).
        let set = rect_selections(&buf, 1, 11);
        assert_eq!(ranges(&set), vec![(1, 3), (6, 7), (9, 11)]);
        // Primary is the current line's selection.
        assert_eq!(set.primary(), Some(Selection::new(9, 11)));
    }

    #[test]
    fn ragged_short_lines_get_end_carets() {
        let buf = Buffer::from_text("abcd\nx\nwxyz");
        // Rectangle cols 1..2 over a 1-char line: caret at its end.
        // Chars: line0 "abcd" 0..4, line1 "x" 5..6, line2 "wxyz" 7..11.
        // Anchor char1 = line0 col1, current char9 = line2 col2.
        let set = rect_selections(&buf, 1, 9);
        assert_eq!(ranges(&set), vec![(1, 2), (6, 6), (8, 9)]);
    }

    #[test]
    fn upward_drag_is_reversed_with_current_line_primary() {
        let buf = Buffer::from_text("abcd\nwxyz");
        // Anchor line1 col3 (char8), current line0 col1 (char1).
        let set = rect_selections(&buf, 8, 1);
        assert_eq!(ranges(&set), vec![(3, 1), (8, 6)]);
        assert_eq!(set.primary(), Some(Selection::new(3, 1)));
    }

    #[test]
    fn same_position_is_single_caret() {
        let buf = Buffer::from_text("abcd\nxy");
        let set = rect_selections(&buf, 2, 2);
        assert_eq!(ranges(&set), vec![(2, 2)]);
    }

    #[test]
    fn out_of_range_endpoints_clamp() {
        let buf = Buffer::from_text("ab\ncd");
        let set = rect_selections(&buf, 0, 999);
        // cols 0..2 on both lines, full lines selected.
        assert_eq!(ranges(&set), vec![(0, 2), (3, 5)]);
    }
}

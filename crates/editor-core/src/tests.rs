//! Unit tests for every editor-core operation, plus deterministic seeded
//! pseudo-random edit/undo round-trip tests (no external proptest dep).
//!
//! Positions in expectations are char indices (Unicode scalars).

use crate::buffer::Buffer;
use crate::editor::{Editor, SortOrder};
use crate::movement::{Movement, move_selection};
use crate::search::FindOptions;
use crate::selection::{Selection, SelectionSet};
use crate::transform::{
    CaseTransform, CommentTokens, comment_line, is_commented_line, transform_case_text,
    uncomment_line,
};

fn editor(text: &str) -> Editor {
    Editor::from_text(text)
}

fn selections(ed: &Editor) -> Vec<Selection> {
    ed.selections().selections().to_vec()
}

fn caret_at(ed: &Editor) -> usize {
    ed.primary_selection().expect("a selection").head
}

fn set_caret(ed: &mut Editor, pos: usize) {
    ed.set_selection(Selection::caret(pos));
}

fn set_sel(ed: &mut Editor, anchor: usize, head: usize) {
    ed.set_selection(Selection::new(anchor, head));
}

const SENSITIVE: FindOptions = FindOptions {
    case_sensitive: true,
    whole_word: false,
};

#[test]
fn buffer_conversions_unicode_and_crlf() {
    // chars: a é \r \n 😀 b \n  (bytes 1+2+1+1+4+1+1 = 11)
    let buf = Buffer::from_text("aé\r\n😀b\n");
    assert_eq!(buf.len_chars(), 7);
    assert_eq!(buf.len_bytes(), 11);
    assert_eq!(buf.len_lines(), 3);

    // char <-> byte round-trip at every position.
    for char_idx in 0..=buf.len_chars() {
        let byte_idx = buf.char_to_byte(char_idx);
        assert_eq!(buf.byte_to_char(byte_idx), char_idx);
    }
    assert_eq!(buf.char_to_byte(2), 3); // after é (2 bytes)
    assert_eq!(buf.char_to_byte(4), 5); // before 😀
    assert_eq!(buf.char_to_byte(5), 9); // before b

    // Clamped byte conversion floors inside a multi-byte char.
    assert_eq!(buf.byte_to_char_clamped(6), 4); // inside 😀
    assert_eq!(buf.byte_to_char_clamped(999), 7);
    assert_eq!(buf.char_to_byte_clamped(999), 11);

    // Line conversions (CRLF preserved verbatim).
    assert_eq!(buf.line_to_char(0), 0);
    assert_eq!(buf.line_to_char(1), 4);
    assert_eq!(buf.line_to_char(2), 7);
    assert_eq!(buf.line(0), "aé\r\n");
    assert_eq!(buf.line(1), "😀b\n");
    assert_eq!(buf.line(2), "");
    assert_eq!(buf.line_content(0), "aé");
    assert_eq!(buf.line_content(1), "😀b");
    assert_eq!(buf.line_ending(0), "\r\n");
    assert_eq!(buf.line_ending(1), "\n");
    assert_eq!(buf.line_ending(2), "");
    assert_eq!(buf.line_content_range(1), 4..6);
    assert_eq!(buf.char_to_line_col(5), (1, 1));
    assert_eq!(buf.char_to_line(7), 2);
    assert_eq!(buf.line_col_to_char(1, 99), 6); // clamps to content end
    assert_eq!(buf.line_col_to_char(99, 0), 7); // clamps to last line

    // char -> (line,col) -> char round-trips except on a '\n' itself
    // (its column exceeds the content length and clamps back).
    for pos in 0..=buf.len_chars() {
        if buf.slice(pos..(pos + 1).min(buf.len_chars())) == "\n" {
            continue;
        }
        let (line, col) = buf.char_to_line_col(pos);
        assert_eq!(buf.line_col_to_char(line, col), pos, "pos {pos}");
    }
}

#[test]
fn buffer_empty_and_raw_edits() {
    let mut buf = Buffer::new();
    assert!(buf.is_empty());
    assert_eq!(buf.len_lines(), 1);
    assert_eq!(buf.char_to_byte(0), 0);
    assert_eq!(buf.line_content(0), "");
    assert_eq!(buf.word_range_at(0), 0..0);

    buf.insert(0, "héllo");
    assert_eq!(buf.slice(0..2), "hé");
    buf.delete(1..2);
    assert_eq!(buf.text(), "hllo");
    buf.replace(0..1, "H");
    assert_eq!(buf.text(), "Hllo");
    assert_eq!(buf.char_at(0), 'H');

    let parsed: Buffer = "abc\n".parse().unwrap();
    assert_eq!(parsed.text(), "abc\n");
    assert_eq!(parsed.len_lines(), 2);
}

#[test]
fn buffer_word_helpers() {
    let buf = Buffer::from_text("foo_bar baz  qux");
    assert_eq!(buf.word_range_at(1), 0..7); // '_' is a word char
    assert_eq!(buf.word_range_at(7), 0..7); // just after the word
    assert_eq!(buf.word_range_at(8), 8..11);
    assert_eq!(buf.word_range_at(11), 8..11); // between spaces: previous word
    assert_eq!(buf.next_word_start(0), 8);
    assert_eq!(buf.next_word_start(8), 13);
    assert_eq!(buf.prev_word_start(13), 8);
    assert_eq!(buf.prev_word_start(8), 0);
    assert_eq!(buf.next_word_end(0), 7);
    assert_eq!(buf.next_word_end(7), 11);
    assert_eq!(buf.prev_word_end(13), 11);
    assert_eq!(buf.prev_word_end(8), 7);
}

#[test]
fn word_range_at_handles_php_sigils_and_arrow() {
    let text = "if ($conn->connect_error) {\n$message = $conn->connect_error;\n}\n";
    let buf = Buffer::from_text(text);
    // `$conn`: the range covers `conn` only (sigil excluded) —
    // regression case: double-click on `$conn` selected nothing.
    assert_eq!(buf.slice(buf.word_range_at(5)), "conn");
    assert_eq!(buf.slice(buf.word_range_at(8)), "conn"); // last `n`
    // `connect_error` after `->` (underscore is a word char).
    let ce = text.find("connect_error").unwrap();
    assert_eq!(buf.slice(buf.word_range_at(ce)), "connect_error");
    assert_eq!(buf.slice(buf.word_range_at(ce + 3)), "connect_error");
    assert_eq!(buf.slice(buf.word_range_at(ce + 12)), "connect_error"); // last `r`
    // `$message` on the next line.
    let m = text.find("message").unwrap();
    assert_eq!(buf.slice(buf.word_range_at(m + 2)), "message");
    // On the `$` itself there is no word.
    assert!(buf.word_range_at(4).is_empty());
    // Just after `conn` on the `-` the just-after-word rule gives
    // `conn`; on the `>` the range is empty.
    let arrow = text.find("->").unwrap();
    assert_eq!(buf.slice(buf.word_range_at(arrow)), "conn");
    assert!(buf.word_range_at(arrow + 1).is_empty());
}

#[test]
fn selection_set_normalization() {
    // Sorted, overlapping merged (direction of the incoming non-caret
    // selection wins), last input is primary even after merging.
    let set = SelectionSet::from_selections(vec![
        Selection::caret(5),
        Selection::caret(2),
        Selection::new(4, 2), // reversed 2..4, overlaps caret 2
    ]);
    assert_eq!(
        set.selections(),
        [Selection::new(4, 2), Selection::caret(5)].as_slice()
    );
    assert_eq!(set.primary(), Some(Selection::new(4, 2)));

    // Touching non-caret ranges merge.
    let set = SelectionSet::from_selections(vec![Selection::new(0, 2), Selection::new(2, 4)]);
    assert_eq!(set.selections(), [Selection::new(0, 4)].as_slice());

    // Duplicate carets collapse; distinct carets stay distinct.
    let set = SelectionSet::from_selections(vec![Selection::caret(3), Selection::caret(3)]);
    assert_eq!(set.selections(), [Selection::caret(3)].as_slice());
    let set = SelectionSet::from_selections(vec![Selection::caret(1), Selection::caret(3)]);
    assert_eq!(set.len(), 2);

    // add() makes the added selection primary; merging keeps it primary.
    let mut set = SelectionSet::caret(0);
    set.add(Selection::caret(5));
    assert_eq!(set.primary(), Some(Selection::caret(5)));
    set.add(Selection::new(4, 7));
    assert_eq!(set.primary(), Some(Selection::new(4, 7)));
    assert_eq!(set.selections().len(), 2);

    // set_primary bounds-checks.
    assert!(set.set_primary(0));
    assert_eq!(set.primary(), Some(Selection::caret(0)));
    assert!(!set.set_primary(99));

    // Selection helpers.
    let sel = Selection::new(5, 2);
    assert_eq!(sel.range(), 2..5);
    assert!(sel.is_reversed());
    assert!(sel.contains(2) && sel.contains(4) && !sel.contains(5));
    assert!(Selection::caret(3).contains(3));
    assert!(!Selection::new(0, 2).overlaps(&Selection::new(2, 4)));
}

#[test]
fn movement_char_word_and_collapse() {
    let mut ed = editor("hello world");
    // Plain Left/Right on a selection collapse without extending.
    set_sel(&mut ed, 2, 5);
    ed.move_left(false);
    assert_eq!(selections(&ed), [Selection::caret(2)]);
    set_sel(&mut ed, 2, 5);
    ed.move_right(false);
    assert_eq!(selections(&ed), [Selection::caret(5)]);
    // With extend they move the head.
    set_sel(&mut ed, 2, 5);
    ed.move_left(true);
    assert_eq!(selections(&ed), [Selection::new(2, 4)]);

    // Word movement (single-selection helper too).
    set_caret(&mut ed, 0);
    ed.move_word_right(false);
    assert_eq!(caret_at(&ed), 6);
    ed.move_word_right(false);
    assert_eq!(caret_at(&ed), 11);
    ed.move_word_left(false);
    assert_eq!(caret_at(&ed), 6);
    let buf = Buffer::from_text("hello world");
    assert_eq!(
        move_selection(&buf, Selection::caret(0), Movement::WordEndRight, false),
        Selection::caret(5)
    );
    assert_eq!(
        move_selection(&buf, Selection::caret(11), Movement::WordEndLeft, false),
        Selection::caret(5)
    );
}

#[test]
fn movement_line_and_document() {
    // lines: 0:"abc" 1:"  def" 2:"" 3:"ghi"  (offsets 0,4,10,11; len 14)
    let mut ed = editor("abc\n  def\n\nghi");
    set_caret(&mut ed, 8); // line 1, col 4
    ed.move_to_smart_home(false);
    assert_eq!(caret_at(&ed), 6); // first non-whitespace
    ed.move_to_smart_home(false);
    assert_eq!(caret_at(&ed), 4); // line start
    ed.move_to_line_end(false);
    assert_eq!(caret_at(&ed), 9); // before the newline
    ed.move_line_down(false);
    assert_eq!(caret_at(&ed), 10); // empty line 2, clamped col 0
    ed.move_line_down(false);
    assert_eq!(caret_at(&ed), 11); // line 3 col 0 (col was lost on empty line)
    ed.move_line_up(false);
    assert_eq!(caret_at(&ed), 10);

    set_caret(&mut ed, 0);
    ed.move_selections(Movement::Lines(2), false);
    assert_eq!(caret_at(&ed), 10);
    ed.move_to_document_end(false);
    assert_eq!(caret_at(&ed), 14);
    ed.move_to_document_start(false);
    assert_eq!(caret_at(&ed), 0);
    // Extend to document end keeps the anchor.
    ed.move_to_document_end(true);
    assert_eq!(selections(&ed), [Selection::new(0, 14)]);

    // LineUp on the first line clamps within it.
    set_caret(&mut ed, 2);
    ed.move_line_up(false);
    assert_eq!(caret_at(&ed), 2);

    // Multi-cursor movement merges carets landing together.
    ed.set_selections(SelectionSet::from_selections(vec![
        Selection::caret(0),
        Selection::caret(1),
    ]));
    ed.move_to_document_start(false);
    assert_eq!(selections(&ed), [Selection::caret(0)]);
}

#[test]
fn movement_on_empty_buffer() {
    let mut ed = Editor::new();
    for movement in [
        Movement::Left,
        Movement::Right,
        Movement::WordLeft,
        Movement::WordRight,
        Movement::LineUp,
        Movement::LineDown,
        Movement::LineStart,
        Movement::SmartHome,
        Movement::LineEnd,
        Movement::DocumentStart,
        Movement::DocumentEnd,
    ] {
        ed.move_selections(movement, false);
        assert_eq!(ed.text(), "");
        assert_eq!(caret_at(&ed), 0);
    }
}

#[test]
fn insert_delete_single_and_multi() {
    let mut ed = editor("hello world");
    set_sel(&mut ed, 6, 11);
    assert!(ed.insert("rust"));
    assert_eq!(ed.text(), "hello rust");
    assert_eq!(caret_at(&ed), 10);

    // Multi-cursor insert replaces at every caret atomically.
    let mut ed = editor("ab cd");
    ed.set_selections(SelectionSet::from_selections(vec![
        Selection::caret(1),
        Selection::caret(4),
    ]));
    assert!(ed.insert("X"));
    assert_eq!(ed.text(), "aXb cXd");
    assert_eq!(selections(&ed), [Selection::caret(2), Selection::caret(6)]);
    assert!(ed.undo());
    assert_eq!(ed.text(), "ab cd");

    // Backspace / forward delete.
    let mut ed = editor("abc");
    set_caret(&mut ed, 2);
    assert!(ed.delete_backward());
    assert_eq!(ed.text(), "ac");
    assert_eq!(caret_at(&ed), 1);
    set_caret(&mut ed, 0);
    assert!(!ed.delete_backward());
    assert_eq!(ed.text(), "ac");
    assert!(ed.delete_forward());
    assert_eq!(ed.text(), "c");

    // delete_selection only touches non-caret selections.
    let mut ed = editor("abcd");
    set_sel(&mut ed, 1, 3);
    assert!(ed.delete_selection());
    assert_eq!(ed.text(), "ad");
    assert_eq!(caret_at(&ed), 1);
    assert!(!ed.delete_selection());
    assert_eq!(ed.text(), "ad");
}

#[test]
fn delete_word_and_line_ranges() {
    let mut ed = editor("foo bar");
    set_caret(&mut ed, 7);
    assert!(ed.delete_word_backward());
    assert_eq!(ed.text(), "foo ");
    assert_eq!(caret_at(&ed), 4);

    let mut ed = editor("foo bar");
    set_caret(&mut ed, 0);
    assert!(ed.delete_word_forward());
    assert_eq!(ed.text(), "bar");
    assert_eq!(caret_at(&ed), 0);

    let mut ed = editor("abc\ndef");
    set_caret(&mut ed, 5); // line 1 col 1
    assert!(ed.delete_to_line_start());
    assert_eq!(ed.text(), "abc\nef");
    assert_eq!(caret_at(&ed), 4);
    assert!(ed.delete_to_line_end());
    assert_eq!(ed.text(), "abc\n");
    assert_eq!(caret_at(&ed), 4);
}

#[test]
fn undo_redo_and_coalescing() {
    // Typing burst coalesces into one transaction.
    let mut ed = Editor::new();
    ed.insert("a");
    ed.insert("b");
    ed.insert("c");
    assert_eq!(ed.text(), "abc");
    assert_eq!(ed.history().len(), 1);
    assert!(ed.undo());
    assert_eq!(ed.text(), "");
    assert!(ed.redo());
    assert_eq!(ed.text(), "abc");

    // Whitespace breaks the burst (word-wise undo groups).
    let mut ed = Editor::new();
    ed.insert("a");
    ed.insert(" ");
    ed.insert("b");
    assert_eq!(ed.history().len(), 3);
    while ed.undo() {}
    assert_eq!(ed.text(), "");

    // Explicit break.
    let mut ed = Editor::new();
    ed.insert("a");
    ed.break_undo_group();
    ed.insert("b");
    assert_eq!(ed.history().len(), 2);

    // Movement breaks coalescing.
    let mut ed = Editor::new();
    ed.insert("a");
    ed.move_left(false);
    ed.move_right(false);
    ed.insert("b");
    assert_eq!(ed.history().len(), 2);

    // Backspace and forward-delete bursts coalesce.
    let mut ed = editor("abc");
    set_caret(&mut ed, 3);
    ed.delete_backward();
    ed.delete_backward();
    assert_eq!(ed.text(), "a");
    assert_eq!(ed.history().len(), 1);
    assert!(ed.undo());
    assert_eq!(ed.text(), "abc");
    assert_eq!(caret_at(&ed), 3);

    let mut ed = editor("abc");
    set_caret(&mut ed, 0);
    ed.delete_forward();
    ed.delete_forward();
    assert_eq!(ed.text(), "c");
    assert_eq!(ed.history().len(), 1);
    assert!(ed.undo());
    assert_eq!(ed.text(), "abc");

    // Undo restores selections; a new edit clears redo.
    let mut ed = editor("hello");
    set_sel(&mut ed, 0, 5);
    ed.insert("x");
    assert!(ed.undo());
    assert_eq!(selections(&ed), [Selection::new(0, 5)]);
    ed.insert("y");
    assert!(!ed.can_redo());
    assert!(!editor("").undo());
}

#[test]
fn multi_cursor_typing_and_backspace_bursts_coalesce() {
    let mut ed = editor("x y");
    ed.set_selections(SelectionSet::from_selections(vec![
        Selection::caret(1),
        Selection::caret(3),
    ]));
    ed.insert("a");
    ed.insert("b");
    assert_eq!(ed.text(), "xab yab");
    assert_eq!(ed.history().len(), 1);
    assert!(ed.undo());
    assert_eq!(ed.text(), "x y");
    assert_eq!(selections(&ed), [Selection::caret(1), Selection::caret(3)]);
    assert!(ed.redo());
    assert_eq!(ed.text(), "xab yab");

    ed.delete_backward();
    ed.delete_backward();
    assert_eq!(ed.text(), "x y");
    assert_eq!(ed.history().len(), 2);
    assert!(ed.undo());
    assert_eq!(ed.text(), "xab yab");
    assert!(ed.undo());
    assert_eq!(ed.text(), "x y");
}

#[test]
fn dirty_tracking_by_revision() {
    let mut ed = editor("x");
    assert!(!ed.is_dirty());
    ed.insert("y");
    assert!(ed.is_dirty());
    ed.mark_saved();
    assert!(!ed.is_dirty());
    assert!(ed.undo());
    assert!(ed.is_dirty());
    assert!(ed.redo());
    assert!(!ed.is_dirty()); // back at the saved revision

    // load() resets content, caret, history, and dirtiness.
    ed.insert("z");
    ed.load("fresh");
    assert_eq!(ed.text(), "fresh");
    assert_eq!(caret_at(&ed), 0);
    assert!(!ed.is_dirty());
    assert!(!ed.can_undo() && !ed.can_redo());
}

#[test]
fn apply_edits_validation_and_mapping() {
    let mut ed = editor("abcd");
    // Overlapping edits reject the whole batch.
    assert!(!ed.apply_edits(vec![(0..2, "X".to_string()), (1..3, "Y".to_string())], None));
    assert_eq!(ed.text(), "abcd");
    // Out of bounds rejects.
    assert!(!ed.apply_edits(vec![(0..99, "X".to_string())], None));
    assert_eq!(ed.text(), "abcd");

    // Adjacent edits are fine; selections map through them.
    set_sel(&mut ed, 0, 4);
    assert!(ed.apply_edits(
        vec![(0..1, "XX".to_string()), (1..2, "Y".to_string())],
        None
    ));
    assert_eq!(ed.text(), "XXYcd");
    assert_eq!(selections(&ed), [Selection::new(0, 5)]);

    // Explicit selections_after wins.
    assert!(ed.apply_edits(vec![(0..5, "z".to_string())], Some(SelectionSet::caret(1))));
    assert_eq!(ed.text(), "z");
    assert_eq!(selections(&ed), [Selection::caret(1)]);
    assert!(ed.undo());
    assert_eq!(ed.text(), "XXYcd");
}

#[test]
fn empty_buffer_ops_are_noops() {
    let mut ed = Editor::new();
    assert!(!ed.delete_backward());
    assert!(!ed.delete_forward());
    assert!(!ed.delete_word_backward());
    assert!(!ed.delete_to_line_start());
    assert!(!ed.insert(""));
    assert!(!ed.join_lines());
    assert!(!ed.sort_lines_ascending());
    assert!(!ed.move_lines_up());
    assert!(!ed.move_lines_down());
    assert!(!ed.toggle_line_comment(&CommentTokens::line("//")));
    assert!(!ed.to_uppercase());
    assert_eq!(ed.text(), "");
    assert!(!ed.is_dirty());
}

#[test]
fn duplicate_lines_cases() {
    let mut ed = editor("aa\nbb\ncc");
    set_caret(&mut ed, 4); // line 1 col 1
    assert!(ed.duplicate_lines());
    assert_eq!(ed.text(), "aa\nbb\nbb\ncc");
    assert_eq!(caret_at(&ed), 7); // in the copy, same column
    assert!(ed.undo());
    assert_eq!(ed.text(), "aa\nbb\ncc");

    // Last line without a trailing newline gains a separator.
    let mut ed = editor("aa\nbb");
    set_caret(&mut ed, 4);
    assert!(ed.duplicate_lines());
    assert_eq!(ed.text(), "aa\nbb\nbb");
    assert_eq!(caret_at(&ed), 7);

    // CRLF duplicated verbatim.
    let mut ed = editor("aa\r\nbb\r\n");
    set_caret(&mut ed, 1);
    assert!(ed.duplicate_lines());
    assert_eq!(ed.text(), "aa\r\naa\r\nbb\r\n");

    // Two carets on different lines duplicate both, atomically.
    let mut ed = editor("a\nb\nc");
    ed.set_selections(SelectionSet::from_selections(vec![
        Selection::caret(0),
        Selection::caret(4),
    ]));
    assert!(ed.duplicate_lines());
    assert_eq!(ed.text(), "a\na\nb\nc\nc");
    assert_eq!(selections(&ed), [Selection::caret(2), Selection::caret(8)]);
    assert!(ed.undo());
    assert_eq!(ed.text(), "a\nb\nc");
}

#[test]
fn delete_lines_cases() {
    // Middle line.
    let mut ed = editor("aa\nbb\ncc");
    set_caret(&mut ed, 4);
    assert!(ed.delete_lines());
    assert_eq!(ed.text(), "aa\ncc");
    assert_eq!(caret_at(&ed), 3);
    assert!(ed.undo());
    assert_eq!(ed.text(), "aa\nbb\ncc");

    // Final line without trailing newline: no stray trailing newline.
    let mut ed = editor("aa\nbb");
    set_caret(&mut ed, 4);
    assert!(ed.delete_lines());
    assert_eq!(ed.text(), "aa");

    // Final line with trailing newline.
    let mut ed = editor("aa\nbb\n");
    set_caret(&mut ed, 4);
    assert!(ed.delete_lines());
    assert_eq!(ed.text(), "aa\n");

    // Whole buffer.
    let mut ed = editor("aa\nbb");
    ed.select_all();
    assert!(ed.delete_lines());
    assert_eq!(ed.text(), "");
    assert_eq!(caret_at(&ed), 0);
}

#[test]
fn insert_line_cases() {
    // Below: new line carries indentation, caret after it.
    let mut ed = editor("aa\n  bb\ncc");
    set_caret(&mut ed, 5); // line 1 col 2
    assert!(ed.insert_line_below());
    assert_eq!(ed.text(), "aa\n  bb\n  \ncc");
    assert_eq!(caret_at(&ed), 10);
    assert!(ed.undo());
    assert_eq!(ed.text(), "aa\n  bb\ncc");

    // Above: new line carries indentation before the current line.
    let mut ed = editor("aa\n  bb\ncc");
    set_caret(&mut ed, 5);
    assert!(ed.insert_line_above());
    assert_eq!(ed.text(), "aa\n  \n  bb\ncc");
    assert_eq!(caret_at(&ed), 5);

    // Below the unterminated final line.
    let mut ed = editor("aa\nbb");
    set_caret(&mut ed, 4);
    assert!(ed.insert_line_below());
    assert_eq!(ed.text(), "aa\nbb\n");
    assert_eq!(caret_at(&ed), 6);
}

#[test]
fn add_cursor_and_select_lines_cases() {
    let mut ed = editor("aaa\nb\nccc\nddd");
    set_caret(&mut ed, 5); // line 1 col 1
    assert!(ed.add_cursor_above());
    assert_eq!(selections(&ed), [Selection::caret(1), Selection::caret(5)]);
    // Primary moved to the new cursor: above again is a no-op at
    // the first line, and below targets the existing caret.
    assert!(!ed.add_cursor_above());
    assert!(!ed.add_cursor_below());

    // Walking downward from a single caret, one line per press.
    let mut ed = editor("aaa\nb\nccc\nddd");
    set_caret(&mut ed, 5); // line 1 col 1
    assert!(ed.add_cursor_below());
    assert!(ed.add_cursor_below());
    assert!(!ed.add_cursor_below());
    assert_eq!(
        selections(&ed),
        [
            Selection::caret(5),
            Selection::caret(7),
            Selection::caret(11)
        ]
    );

    // Select line expands to the full line incl. ending.
    let mut ed = editor("aaa\nb\nccc");
    set_caret(&mut ed, 5);
    assert!(ed.select_lines());
    assert_eq!(selections(&ed), [Selection::new(4, 6)]);
}

#[test]
fn move_lines_cases() {
    let mut ed = editor("a\nb\nc");
    set_caret(&mut ed, 0);
    assert!(ed.move_lines_down());
    assert_eq!(ed.text(), "b\na\nc");
    assert_eq!(caret_at(&ed), 2);
    assert!(ed.undo());
    assert_eq!(ed.text(), "a\nb\nc");

    let mut ed = editor("a\nb\nc");
    set_caret(&mut ed, 4); // last line
    assert!(ed.move_lines_up());
    assert_eq!(ed.text(), "a\nc\nb");
    assert_eq!(caret_at(&ed), 2);

    // Boundaries are no-ops.
    let mut ed = editor("a\nb");
    set_caret(&mut ed, 0);
    assert!(!ed.move_lines_up());
    set_caret(&mut ed, 2);
    assert!(!ed.move_lines_down());
    assert_eq!(ed.text(), "a\nb");

    // A two-line selection moves as a block.
    let mut ed = editor("a\nb\nc");
    set_sel(&mut ed, 0, 3);
    assert!(ed.move_lines_down());
    assert_eq!(ed.text(), "c\na\nb");
    assert_eq!(selections(&ed), [Selection::new(2, 5)]);

    // No trailing newline: endings stay positional.
    let mut ed = editor("a\nb");
    set_caret(&mut ed, 2);
    assert!(ed.move_lines_up());
    assert_eq!(ed.text(), "b\na");
    assert_eq!(caret_at(&ed), 0);

    // CRLF preserved.
    let mut ed = editor("a\r\nb\r\nc");
    set_caret(&mut ed, 3);
    assert!(ed.move_lines_up());
    assert_eq!(ed.text(), "b\r\na\r\nc");

    // Adjacent carets on lines 0 and 1 both move down one.
    let mut ed = editor("1\n2\n3\n4");
    ed.set_selections(SelectionSet::from_selections(vec![
        Selection::caret(0),
        Selection::caret(2),
    ]));
    assert!(ed.move_lines_down());
    assert_eq!(ed.text(), "3\n1\n2\n4");
    assert_eq!(selections(&ed), [Selection::caret(2), Selection::caret(4)]);
    assert!(ed.undo());
    assert_eq!(ed.text(), "1\n2\n3\n4");
}

#[test]
fn join_and_sort_lines_cases() {
    let mut ed = editor("foo   \n   bar\nbaz");
    set_caret(&mut ed, 1);
    assert!(ed.join_lines());
    assert_eq!(ed.text(), "foo bar\nbaz");
    assert_eq!(caret_at(&ed), 3); // at the join point
    assert!(ed.undo());
    assert_eq!(ed.text(), "foo   \n   bar\nbaz");

    // A multi-line selection joins its lines plus the following line.
    let mut ed = editor("a\nb\nc\nd");
    set_sel(&mut ed, 0, 3);
    assert!(ed.join_lines());
    assert_eq!(ed.text(), "a b c\nd");
    assert_eq!(caret_at(&ed), 1);

    // Joining on the single last line is a no-op.
    let mut ed = editor("a\nb");
    set_caret(&mut ed, 2);
    assert!(!ed.join_lines());
    assert_eq!(ed.text(), "a\nb");

    // Sort ascending/descending over the whole buffer; one undo restores.
    let mut ed = editor("banana\napple\ncherry");
    ed.select_all();
    assert!(ed.sort_lines(SortOrder::Ascending));
    assert_eq!(ed.text(), "apple\nbanana\ncherry");
    assert!(ed.sort_lines_descending());
    assert_eq!(ed.text(), "cherry\nbanana\napple");
    assert!(ed.undo());
    assert_eq!(ed.text(), "apple\nbanana\ncherry");

    // Mixed endings stay in their positions while contents sort.
    let mut ed = editor("b\r\na\nc");
    ed.select_all();
    assert!(ed.sort_lines_ascending());
    assert_eq!(ed.text(), "a\r\nb\nc");

    // A single touched line cannot sort.
    let mut ed = editor("b\na");
    set_caret(&mut ed, 0);
    assert!(!ed.sort_lines_ascending());
}

#[test]
fn case_transforms_pure_and_editor() {
    assert_eq!(
        transform_case_text("hello WORLD", CaseTransform::Title),
        "Hello World"
    );
    assert_eq!(transform_case_text("ßa", CaseTransform::Upper), "SSA");
    assert_eq!(transform_case_text("ABC", CaseTransform::Lower), "abc");
    assert_eq!(
        transform_case_text("HelloWorld", CaseTransform::Snake),
        "hello_world"
    );
    assert_eq!(
        transform_case_text("HTTPRequest", CaseTransform::Snake),
        "http_request"
    );
    assert_eq!(
        transform_case_text("hello-world test", CaseTransform::Snake),
        "hello_world_test"
    );
    assert_eq!(
        transform_case_text("hello_world", CaseTransform::Camel),
        "helloWorld"
    );
    assert_eq!(
        transform_case_text("HelloWorld", CaseTransform::Camel),
        "helloWorld"
    );
    assert_eq!(
        transform_case_text("HTTPRequest", CaseTransform::Camel),
        "httpRequest"
    );
    assert_eq!(
        transform_case_text("HelloWorld", CaseTransform::Kebab),
        "hello-world"
    );
    assert_eq!(transform_case_text("", CaseTransform::Snake), "");
    assert_eq!(transform_case_text("  ", CaseTransform::Camel), "");

    // Editor: applies to every selection, selections cover new text.
    let mut ed = editor("foo bar");
    ed.set_selections(SelectionSet::from_selections(vec![
        Selection::new(0, 3),
        Selection::new(4, 7),
    ]));
    assert!(ed.to_uppercase());
    assert_eq!(ed.text(), "FOO BAR");
    assert_eq!(
        selections(&ed),
        [Selection::new(0, 3), Selection::new(4, 7)]
    );
    assert!(ed.undo());
    assert_eq!(ed.text(), "foo bar");

    let mut ed = editor("HelloWorld");
    set_sel(&mut ed, 0, 10);
    assert!(ed.to_snake_case());
    assert_eq!(ed.text(), "hello_world");
    assert_eq!(selections(&ed), [Selection::new(0, 11)]);

    // Carets alone are a no-op.
    let mut ed = editor("abc");
    set_caret(&mut ed, 1);
    assert!(!ed.to_uppercase());
    assert_eq!(ed.text(), "abc");
}

#[test]
fn comment_helpers_pure() {
    assert!(is_commented_line("  // x", "//"));
    assert!(!is_commented_line("  x", "//"));
    assert_eq!(comment_line("  code", "//"), "  // code");
    assert_eq!(comment_line("", "//"), "");
    assert_eq!(comment_line("   ", "//"), "   ");
    assert_eq!(uncomment_line("  // code", "//"), "  code");
    assert_eq!(uncomment_line("  //code", "//"), "  code");
    assert_eq!(uncomment_line("  code", "//"), "  code");
    assert_eq!(comment_line("x", "#"), "# x");
}

#[test]
fn toggle_line_comment_cases() {
    let tokens = CommentTokens::line("//");
    let mut ed = editor("fn a() {\n    code\n\n}");
    ed.select_all();
    assert!(ed.toggle_line_comment(&tokens));
    assert_eq!(ed.text(), "// fn a() {\n    // code\n\n// }");
    // Every non-blank line commented -> toggle back off.
    assert!(ed.toggle_line_comment(&tokens));
    assert_eq!(ed.text(), "fn a() {\n    code\n\n}");

    // Mixed state comments only the uncommented lines.
    let mut ed = editor("// x\nplain");
    ed.select_all();
    assert!(ed.toggle_line_comment(&tokens));
    assert_eq!(ed.text(), "// x\n// plain");

    // Hash comments, caret on one line only touches that line.
    let mut ed = editor("one\ntwo");
    set_caret(&mut ed, 5);
    assert!(ed.toggle_comment(&CommentTokens::line("#")));
    assert_eq!(ed.text(), "one\n# two");

    // No line token available.
    let mut ed = editor("x");
    assert!(!ed.toggle_line_comment(&CommentTokens::block("/*", "*/")));
}

#[test]
fn toggle_block_comment_cases() {
    let tokens = CommentTokens::block("/*", "*/");
    // Wrap a selection; selection then covers the inner text.
    let mut ed = editor("x code y");
    set_sel(&mut ed, 2, 6);
    assert!(ed.toggle_block_comment(&tokens));
    assert_eq!(ed.text(), "x /*code*/ y");
    assert_eq!(selections(&ed), [Selection::new(4, 8)]);
    // Toggle again unwraps via the outer tokens.
    assert!(ed.toggle_block_comment(&tokens));
    assert_eq!(ed.text(), "x code y");

    // Unwrap via tokens inside the selection.
    let mut ed = editor("/*code*/");
    ed.select_all();
    assert!(ed.toggle_block_comment(&tokens));
    assert_eq!(ed.text(), "code");

    // Caret wraps its line content and selects it.
    let mut ed = editor("hello");
    set_caret(&mut ed, 2);
    assert!(ed.toggle_block_comment(&tokens));
    assert_eq!(ed.text(), "/*hello*/");
    assert_eq!(selections(&ed), [Selection::new(2, 7)]);

    // toggle_comment prefers the line token when both exist.
    let both = CommentTokens::line_and_block("//", "/*", "*/");
    let mut ed = editor("code");
    set_caret(&mut ed, 1);
    assert!(ed.toggle_comment(&both));
    assert_eq!(ed.text(), "// code");

    // No block pair available.
    let mut ed = editor("x");
    assert!(!ed.toggle_block_comment(&CommentTokens::line("//")));
}

#[test]
fn find_plain_options() {
    let buf = Buffer::from_text("Cat cat CAT scatter");
    let insensitive = FindOptions::default();
    assert_eq!(
        buf.find_all("cat", &insensitive),
        [0..3, 4..7, 8..11, 13..16]
    );
    assert_eq!(buf.find_all("Cat", &SENSITIVE), vec![0..3]);
    let whole = FindOptions {
        whole_word: true,
        ..Default::default()
    };
    assert_eq!(buf.find_all("cat", &whole), [0..3, 4..7, 8..11]);
    let whole_sensitive = FindOptions {
        case_sensitive: true,
        whole_word: true,
    };
    assert_eq!(buf.find_all("cat", &whole_sensitive), vec![4..7]);
    assert!(buf.find_all("", &insensitive).is_empty());
    assert!(buf.find_all("dog", &insensitive).is_empty());

    // Builder form.
    let opts = FindOptions::new()
        .with_case_sensitive(true)
        .with_whole_word(true);
    assert_eq!(buf.find_all("cat", &opts), vec![4..7]);

    // Unicode case-insensitive matches report char ranges.
    let buf = Buffer::from_text("Élan élan");
    assert_eq!(buf.find_all("élan", &insensitive), [0..4, 5..9]);

    // find_next / find_previous wrap around.
    let buf = Buffer::from_text("a a a");
    assert_eq!(buf.find_next("a", &SENSITIVE, 3), Some(4..5));
    assert_eq!(buf.find_next("a", &SENSITIVE, 5), Some(0..1));
    assert_eq!(buf.find_previous("a", &SENSITIVE, 0), Some(4..5));
    assert_eq!(buf.find_previous("a", &SENSITIVE, 4), Some(2..3));
    assert_eq!(buf.find_next("z", &SENSITIVE, 0), None);
}

#[test]
fn find_and_replace_on_editor() {
    let mut ed = editor("cat dog cat");
    assert_eq!(ed.select_all_occurrences("cat", &SENSITIVE), 2);
    assert_eq!(
        selections(&ed),
        [Selection::new(0, 3), Selection::new(8, 11)]
    );
    assert!(ed.insert("fox"));
    assert_eq!(ed.text(), "fox dog fox");

    let mut ed = editor("cat dog cat");
    assert_eq!(ed.replace_all("cat", "fox", &SENSITIVE), 2);
    assert_eq!(ed.text(), "fox dog fox");
    assert!(ed.undo());
    assert_eq!(ed.text(), "cat dog cat");
    assert_eq!(ed.replace_all("zebra", "fox", &SENSITIVE), 0);
    assert_eq!(ed.select_all_occurrences("zebra", &SENSITIVE), 0);
}

#[test]
fn regex_find_and_replace() {
    let buf = Buffer::from_text("a1 b22 c333");
    assert_eq!(buf.regex_find_all(r"\d+").unwrap(), [1..2, 4..6, 8..11]);

    let buf = Buffer::from_text("hi! bye! no");
    assert_eq!(buf.regex_find_all(r"\w+(?=!)").unwrap(), [0..2, 4..7]);

    // Backreferences (fancy-regex feature).
    let buf = Buffer::from_text("foo foo bar");
    assert_eq!(buf.regex_find_all(r"(\w+) \1").unwrap(), vec![0..7]);

    // Empty matches advance one char at a time.
    let buf = Buffer::from_text("bb");
    assert_eq!(buf.regex_find_all("a*").unwrap(), [0..0, 1..1, 2..2]);

    // Unicode text reports char ranges.
    let buf = Buffer::from_text("éé x é");
    assert_eq!(buf.regex_find_all("é+").unwrap(), [0..2, 5..6]);

    // Empty buffer: one empty match, no panic.
    let buf = Buffer::new();
    assert_eq!(buf.regex_find_all("a*").unwrap(), vec![0..0]);

    // Invalid pattern is an Err, not a panic.
    assert!(Buffer::from_text("x").regex_find_all("(").is_err());

    // Replace with group expansion.
    let mut ed = editor("a1 b2");
    assert_eq!(ed.regex_replace_all(r"([a-z])(\d)", "$2$1").unwrap(), 2);
    assert_eq!(ed.text(), "1a 2b");
    assert!(ed.undo());
    assert_eq!(ed.text(), "a1 b2");
    assert!(ed.regex_replace_all("(", "x").is_err());
}

/// Deterministic xorshift64* PRNG for the seeded random tests.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const PIECES: &[&str] = &[
    "a", "b", "xy", " ", "\n", "é", "😀", "e\u{301}", "_", "\r\n", "ß", "aa", "\t",
];

const SEEDS_AND_INITIALS: &[(u64, &str)] = &[
    (1, ""),
    (42, "hello\nworld\r\n"),
    (0xDEAD_BEEF, "é😀 e\u{301}\nxyz"),
    (777, "\n\n"),
    (123_456_789, "aa bb\r\ncc dd\n"),
];

/// Model-based round-trip: random single-caret insert/delete steps checked
/// against a plain Vec<char> model after every step; then undo-all must
/// reproduce the initial text (and a clean dirty flag) and redo-all the
/// final text.
#[test]
fn seeded_random_round_trip_single_caret() {
    for &(seed, initial) in SEEDS_AND_INITIALS {
        let mut rng = Rng::new(seed);
        let mut ed = editor(initial);
        let mut model: Vec<char> = initial.chars().collect();

        for step in 0..300 {
            if rng.below(4) == 0 {
                let pos = rng.below(model.len() + 1);
                set_caret(&mut ed, pos);
            }
            if rng.below(6) == 0 {
                ed.break_undo_group();
            }
            let pos = caret_at(&ed).min(model.len());
            match rng.below(3) {
                0 => {
                    let piece = rng.pick(PIECES);
                    let piece_chars: Vec<char> = piece.chars().collect();
                    assert!(
                        ed.insert(piece),
                        "seed {seed} step {step}: insert {piece:?}"
                    );
                    for (i, c) in piece_chars.iter().enumerate() {
                        model.insert(pos + i, *c);
                    }
                }
                1 => {
                    let changed = ed.delete_backward();
                    assert_eq!(changed, pos > 0, "seed {seed} step {step}: backspace");
                    if changed {
                        model.remove(pos - 1);
                    }
                }
                _ => {
                    let changed = ed.delete_forward();
                    assert_eq!(
                        changed,
                        pos < model.len(),
                        "seed {seed} step {step}: delete"
                    );
                    if changed {
                        model.remove(pos);
                    }
                }
            }
            let expected: String = model.iter().collect();
            assert_eq!(
                ed.text(),
                expected,
                "seed {seed} step {step}: text diverged from model"
            );
        }

        let final_text = ed.text();
        while ed.undo() {}
        assert_eq!(
            ed.text(),
            initial,
            "seed {seed}: undo-all must restore initial"
        );
        assert!(!ed.is_dirty(), "seed {seed}: clean after undo-all");
        while ed.redo() {}
        assert_eq!(
            ed.text(),
            final_text,
            "seed {seed}: redo-all must restore final"
        );

        // Conversion round-trips over whatever text resulted.
        let buf = ed.buffer().clone();
        for char_idx in 0..=buf.len_chars() {
            assert_eq!(buf.byte_to_char(buf.char_to_byte(char_idx)), char_idx);
            let (line, col) = buf.char_to_line_col(char_idx);
            if char_idx < buf.len_chars() && buf.char_at(char_idx) != '\n' {
                assert_eq!(buf.line_col_to_char(line, col), char_idx);
            }
        }
    }
}

/// Multi-cursor variant: random caret sets, insert/backspace at all of
/// them, model-checked, then undo-all / redo-all.
#[test]
fn seeded_random_round_trip_multi_cursor() {
    for &(seed, initial) in SEEDS_AND_INITIALS {
        let mut rng = Rng::new(seed ^ 0x5EED);
        let mut ed = editor(initial);
        let mut model: Vec<char> = initial.chars().collect();

        for step in 0..150 {
            // Random set of 1..=3 distinct caret positions (bounded by the
            // number of distinct positions that exist).
            let count = (1 + rng.below(3)).min(model.len() + 1);
            let mut positions: Vec<usize> = Vec::new();
            while positions.len() < count {
                let p = rng.below(model.len() + 1);
                if !positions.contains(&p) {
                    positions.push(p);
                }
            }
            positions.sort_unstable();
            ed.set_selections(SelectionSet::from_selections(
                positions.iter().map(|&p| Selection::caret(p)).collect(),
            ));

            match rng.below(3) {
                0 => {
                    let piece = rng.pick(PIECES);
                    let piece_chars: Vec<char> = piece.chars().collect();
                    assert!(ed.insert(piece), "seed {seed} step {step}: insert");
                    for &p in positions.iter().rev() {
                        for (i, c) in piece_chars.iter().enumerate() {
                            model.insert(p + i, *c);
                        }
                    }
                }
                1 => {
                    let any = positions.iter().any(|&p| p > 0);
                    assert_eq!(
                        ed.delete_backward(),
                        any,
                        "seed {seed} step {step}: backspace"
                    );
                    for &p in positions.iter().rev() {
                        if p > 0 {
                            model.remove(p - 1);
                        }
                    }
                }
                _ => {
                    let any = positions.iter().any(|&p| p < model.len());
                    assert_eq!(ed.delete_forward(), any, "seed {seed} step {step}");
                    for &p in positions.iter().rev() {
                        if p < model.len() {
                            model.remove(p);
                        }
                    }
                }
            }
            let expected: String = model.iter().collect();
            assert_eq!(
                ed.text(),
                expected,
                "seed {seed} step {step}: multi-cursor text diverged"
            );
        }

        let final_text = ed.text();
        while ed.undo() {}
        assert_eq!(ed.text(), initial, "seed {seed}: multi undo-all");
        while ed.redo() {}
        assert_eq!(ed.text(), final_text, "seed {seed}: multi redo-all");
    }
}

#[test]
fn crlf_and_combining_marks_are_plain_chars() {
    // CRLF: '\r' and '\n' are separate char positions; no normalization.
    let mut ed = editor("a\r\nb");
    assert_eq!(ed.buffer().len_chars(), 4);
    set_caret(&mut ed, 2); // between \r and \n
    assert!(ed.delete_backward()); // removes \r only
    assert_eq!(ed.text(), "a\nb");

    // Combining sequence: 'e' + U+0301 are two char positions; char
    // movement/deletion steps per scalar (documented crate semantics).
    let mut ed = editor("e\u{301}x");
    assert_eq!(ed.buffer().len_chars(), 3);
    set_caret(&mut ed, 2);
    assert!(ed.delete_backward()); // removes the combining mark
    assert_eq!(ed.text(), "ex");

    // Emoji ZWJ sequence: scalars are individually addressable; byte
    // conversion still round-trips.
    let family = "👨\u{200d}👩\u{200d}👧";
    let buf = Buffer::from_text(family);
    assert_eq!(buf.len_chars(), 5);
    for i in 0..=buf.len_chars() {
        assert_eq!(buf.byte_to_char(buf.char_to_byte(i)), i);
    }
}

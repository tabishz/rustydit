//! [`Editor`]: a [`Buffer`] plus selections, undo history, and dirty
//! tracking — the object a UI layer drives. Every editing operation applies
//! to ALL selections atomically as one undo transaction.

use std::ops::Range;

use crate::buffer::Buffer;
use crate::history::{CoalesceKind, EditOp, History, Transaction};
use crate::movement::Movement;
use crate::search::{FindOptions, RegexError};
use crate::selection::{Selection, SelectionSet};
use crate::transform::{
    CaseTransform, CommentTokens, comment_line, is_blank_line, is_commented_line,
    transform_case_text, uncomment_line,
};

/// Sort direction for [`Editor::sort_lines`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    /// Lexicographic ascending (stable).
    Ascending,
    /// Lexicographic descending (stable for equal lines).
    Descending,
}

/// A buffer with selections, undo/redo, and dirty tracking.
///
/// Invariants: selections are never empty (setting an empty set installs a
/// caret at 0) and are always clamped into the buffer and normalized.
/// [`Editor::is_dirty`] compares the current revision against the revision
/// recorded by [`Editor::mark_saved`]; undoing back to the saved revision
/// clears the dirty flag.
#[derive(Debug, Clone)]
pub struct Editor {
    buffer: Buffer,
    selections: SelectionSet,
    history: History,
    revision: u64,
    saved_revision: Option<u64>,
    coalesce_kind: Option<CoalesceKind>,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

impl Editor {
    /// Creates an empty editor (empty buffer, caret at 0, clean).
    pub fn new() -> Self {
        Self {
            buffer: Buffer::new(),
            selections: SelectionSet::caret(0),
            history: History::new(),
            revision: 0,
            saved_revision: Some(0),
            coalesce_kind: None,
        }
    }

    /// Creates an editor holding `text`, clean (as if just loaded from disk).
    pub fn from_text(text: &str) -> Self {
        let mut editor = Self::new();
        editor.buffer = Buffer::from_text(text);
        editor
    }

    /// Replaces the buffer contents with `text` and resets everything:
    /// caret at 0, history cleared, clean. For opening a file.
    pub fn load(&mut self, text: &str) {
        self.buffer = Buffer::from_text(text);
        self.selections = SelectionSet::caret(0);
        self.history.clear();
        self.revision = 0;
        self.saved_revision = Some(0);
        self.coalesce_kind = None;
    }

    /// The underlying buffer (read-only; mutate through `Editor` ops so
    /// history stays consistent).
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// Whole buffer contents.
    pub fn text(&self) -> String {
        self.buffer.text()
    }

    /// Number of chars in the buffer.
    pub fn len_chars(&self) -> usize {
        self.buffer.len_chars()
    }

    /// Number of lines in the buffer.
    pub fn len_lines(&self) -> usize {
        self.buffer.len_lines()
    }

    /// The current selections (normalized, non-empty).
    pub fn selections(&self) -> &SelectionSet {
        &self.selections
    }

    /// The primary selection.
    pub fn primary_selection(&self) -> Option<Selection> {
        self.selections.primary()
    }

    /// Replaces the selections (clamped into the buffer, re-normalized;
    /// an empty set becomes a caret at 0). Breaks typing coalescing.
    pub fn set_selections(&mut self, selections: SelectionSet) {
        self.selections = sanitize(selections, &self.buffer);
        self.break_undo_group();
    }

    /// Replaces the selections with a single selection (clamped).
    pub fn set_selection(&mut self, selection: Selection) {
        self.set_selections(SelectionSet::single(selection));
    }

    /// The undo/redo history (read-only depth info).
    pub fn history(&self) -> &History {
        &self.history
    }

    /// Current revision id (increments per transaction; coalesced
    /// keystrokes within one transaction also advance it).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether the buffer differs from the last [`Editor::mark_saved`]
    /// (by revision; undoing back to that revision reads clean).
    pub fn is_dirty(&self) -> bool {
        self.saved_revision != Some(self.revision)
    }

    /// Records the current revision as saved (call after writing to disk).
    pub fn mark_saved(&mut self) {
        self.saved_revision = Some(self.revision);
    }

    /// Ends the current typing burst: the next edit starts a new undo
    /// transaction even if it would otherwise coalesce. Movement and
    /// selection changes call this implicitly.
    pub fn break_undo_group(&mut self) {
        self.coalesce_kind = None;
    }
}

type EditSpec = (Range<usize>, usize);

fn map_start_pos(pos: usize, edits: &[EditSpec]) -> usize {
    let mut delta: i64 = 0;
    for (range, new_len) in edits {
        if pos <= range.start {
            return (pos as i64 + delta) as usize;
        }
        if pos < range.end {
            return (range.start as i64 + delta) as usize;
        }
        delta += *new_len as i64 - range.len() as i64;
    }
    (pos as i64 + delta) as usize
}

fn map_end_pos(pos: usize, edits: &[EditSpec]) -> usize {
    let mut delta: i64 = 0;
    for (range, new_len) in edits {
        if pos < range.start {
            return (pos as i64 + delta) as usize;
        }
        if range.is_empty() {
            if pos == range.start {
                return (range.start as i64 + delta + *new_len as i64) as usize;
            }
            delta += *new_len as i64;
            continue;
        }
        if pos == range.start {
            return (pos as i64 + delta) as usize;
        }
        if pos <= range.end {
            return (range.start as i64 + delta + *new_len as i64) as usize;
        }
        delta += *new_len as i64 - range.len() as i64;
    }
    (pos as i64 + delta) as usize
}

/// Maps every selection through `edits` (sorted, non-overlapping): range
/// starts hug the start of their replacement, range ends hug its end,
/// carets inside a replaced range land at that range's start. Primary is
/// preserved by input position.
fn mapped_selection_set(
    selections: &SelectionSet,
    edits: &[(Range<usize>, String)],
) -> SelectionSet {
    let specs: Vec<EditSpec> = edits
        .iter()
        .map(|(range, text)| (range.clone(), text.chars().count()))
        .collect();
    let primary_input = selections.primary_index().unwrap_or(0);
    let mapped: Vec<Selection> = selections
        .selections()
        .iter()
        .map(|&sel| {
            if sel.is_caret() {
                Selection::caret(map_start_pos(sel.head, &specs))
            } else {
                let start = map_start_pos(sel.start(), &specs);
                let end = map_end_pos(sel.end(), &specs);
                if sel.is_forward() {
                    Selection::new(start, end)
                } else {
                    Selection::new(end, start)
                }
            }
        })
        .collect();
    SelectionSet::from_selections_with_primary(mapped, primary_input)
}

fn coalescible(last: &[EditOp], new: &[EditOp], kind: CoalesceKind) -> bool {
    if last.len() != new.len() {
        return false;
    }
    let no_whitespace = |ops: &[EditOp]| {
        ops.iter()
            .all(|op| !op.inserted.chars().any(char::is_whitespace))
    };
    // `last` is in pre-batch coordinates; `new` is in post-batch
    // coordinates. Op i's post-batch position shifts by the net delta of
    // the last batch's ops before it.
    let mut delta: i64 = 0;
    let mut pairs = last.iter().zip(new);
    match kind {
        CoalesceKind::Insert => {
            if !no_whitespace(last) || !no_whitespace(new) {
                return false;
            }
            pairs.all(|(l, n)| {
                let expected = l.end_after() as i64 + delta;
                delta += l.inserted_len() as i64 - l.replaced_len() as i64;
                n.replaced.is_empty() && n.start as i64 == expected
            })
        }
        CoalesceKind::DeleteBackward => pairs.all(|(l, n)| {
            let expected = l.start as i64 + delta;
            delta += l.inserted_len() as i64 - l.replaced_len() as i64;
            l.replaced_len() == 1
                && n.replaced_len() == 1
                && l.inserted.is_empty()
                && n.inserted.is_empty()
                && n.end_before() as i64 == expected
        }),
        CoalesceKind::DeleteForward => pairs.all(|(l, n)| {
            let expected = l.start as i64 + delta;
            delta += l.inserted_len() as i64 - l.replaced_len() as i64;
            l.replaced_len() == 1
                && n.replaced_len() == 1
                && l.inserted.is_empty()
                && n.inserted.is_empty()
                && n.start as i64 == expected
        }),
        CoalesceKind::Other => false,
    }
}

/// Clamps a selection set into `buffer`, re-normalizes, and guarantees at
/// least one caret.
fn sanitize(mut selections: SelectionSet, buffer: &Buffer) -> SelectionSet {
    if selections.is_empty() {
        return SelectionSet::caret(0);
    }
    selections.clamp_to_buffer(buffer);
    if selections.is_empty() {
        SelectionSet::caret(0)
    } else {
        selections
    }
}

impl Editor {
    /// Applies `edits` (sorted ascending, non-overlapping, in-bounds —
    /// internal callers guarantee this) as one transaction and adopts
    /// `selections_after`. No-op edits (replaced == inserted) are dropped;
    /// returns whether anything changed.
    fn apply_transaction(
        &mut self,
        edits: Vec<(Range<usize>, String)>,
        selections_after: SelectionSet,
        kind: CoalesceKind,
    ) -> bool {
        let mut edits = edits;
        edits.sort_by(|a, b| a.0.start.cmp(&b.0.start).then(a.0.end.cmp(&b.0.end)));
        let ops: Vec<EditOp> = edits
            .into_iter()
            .filter_map(|(range, text)| {
                let replaced = self.buffer.slice(range.clone());
                if replaced == text {
                    None
                } else {
                    Some(EditOp {
                        start: range.start,
                        replaced,
                        inserted: text,
                    })
                }
            })
            .collect();
        if ops.is_empty() {
            return false;
        }
        let inserted_has_whitespace = kind == CoalesceKind::Insert
            && ops
                .iter()
                .any(|op| op.inserted.chars().any(char::is_whitespace));
        let selections_before = self.selections.clone();
        let revision_before = self.revision;
        let revision_after = self.revision.wrapping_add(1);

        for op in ops.iter().rev() {
            self.buffer.replace(op.start..op.end_before(), &op.inserted);
        }
        self.selections = sanitize(selections_after, &self.buffer);

        // Application order within this batch is right-to-left.
        let mut stored = ops.clone();
        stored.reverse();
        let can_merge = kind != CoalesceKind::Other
            && self.coalesce_kind == Some(kind)
            && self.history.redo_stack.is_empty()
            && self.history.undo_stack.last().is_some_and(|tx| {
                if tx.kind != kind {
                    return false;
                }
                let mut last_batch: Vec<EditOp> = tx.ops[tx.last_batch_start..].to_vec();
                last_batch.sort_by_key(|op| op.start);
                coalescible(&last_batch, &ops, kind)
            });
        if can_merge {
            let tx = self.history.undo_stack.last_mut().expect("checked above");
            tx.last_batch_start = tx.ops.len();
            tx.ops.extend(stored);
            tx.selections_after = self.selections.clone();
            tx.revision_after = revision_after;
        } else {
            self.history.redo_stack.clear();
            self.history.undo_stack.push(Transaction {
                ops: stored,
                last_batch_start: 0,
                selections_before,
                selections_after: self.selections.clone(),
                revision_before,
                revision_after,
                kind,
            });
        }
        self.revision = revision_after;
        self.coalesce_kind = if kind == CoalesceKind::Other || inserted_has_whitespace {
            None
        } else {
            Some(kind)
        };
        true
    }

    /// Applies a batch of edits atomically as one undo transaction:
    /// `edits` are `(char range, replacement)` pairs in pre-edit
    /// coordinates. They are sorted by start; overlapping or out-of-bounds
    /// edits reject the whole batch (returns `false`, nothing changes).
    /// Adjacent ranges are allowed. With `selections_after` = `None`, the
    /// current selections are mapped through the edits.
    pub fn apply_edits(
        &mut self,
        mut edits: Vec<(Range<usize>, String)>,
        selections_after: Option<SelectionSet>,
    ) -> bool {
        if edits.is_empty() {
            return false;
        }
        let len = self.buffer.len_chars();
        edits.sort_by(|a, b| a.0.start.cmp(&b.0.start).then(a.0.end.cmp(&b.0.end)));
        for (range, _) in &edits {
            if range.start > range.end || range.end > len {
                return false;
            }
        }
        for pair in edits.windows(2) {
            if pair[0].0.end > pair[1].0.start {
                return false;
            }
        }
        let after = match selections_after {
            Some(s) => s,
            None => {
                let current = self.selections.clone();
                mapped_selection_set(&current, &edits)
            }
        };
        self.apply_transaction(edits, after, CoalesceKind::Other)
    }

    /// Whether there is an action to undo.
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    /// Whether there is an action to redo.
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Undoes the last transaction (restoring its selections). Returns
    /// whether anything was undone.
    pub fn undo(&mut self) -> bool {
        let Some(tx) = self.history.undo_stack.pop() else {
            return false;
        };
        // Reverse application order: last batch first, rightmost op first
        // within a batch — each op's coordinates are valid again by the
        // time it is undone.
        for op in tx.ops.iter().rev() {
            self.buffer.replace(op.start..op.end_after(), &op.replaced);
        }
        self.selections = sanitize(tx.selections_before.clone(), &self.buffer);
        self.revision = tx.revision_before;
        self.history.redo_stack.push(tx);
        self.coalesce_kind = None;
        true
    }

    /// Redoes the last undone transaction (restoring its selections).
    pub fn redo(&mut self) -> bool {
        let Some(tx) = self.history.redo_stack.pop() else {
            return false;
        };
        // Forward application order (see `undo`).
        for op in &tx.ops {
            self.buffer.replace(op.start..op.end_before(), &op.inserted);
        }
        self.selections = sanitize(tx.selections_after.clone(), &self.buffer);
        self.revision = tx.revision_after;
        self.history.undo_stack.push(tx);
        self.coalesce_kind = None;
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeleteMode {
    Backward,
    Forward,
    SelectionOnly,
    WordBackward,
    WordForward,
    ToLineStart,
    ToLineEnd,
}

impl Editor {
    /// Inserts `text` at every selection, replacing any selected text,
    /// atomically. Selections become carets just after their inserted
    /// text. Consecutive typing without whitespace/newlines coalesces into
    /// one undo transaction (see [`Editor::break_undo_group`]).
    pub fn insert(&mut self, text: &str) -> bool {
        if text.is_empty() && self.selections.selections().iter().all(|s| s.is_caret()) {
            return false;
        }
        let primary_input = self.selections.primary_index().unwrap_or(0);
        let inserted_len = text.chars().count();
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut after: Vec<Selection> = Vec::new();
        let mut delta: i64 = 0;
        for sel in self.selections.selections() {
            let range = sel.range();
            let caret = (range.start as i64 + delta + inserted_len as i64) as usize;
            delta += inserted_len as i64 - range.len() as i64;
            edits.push((range, text.to_string()));
            after.push(Selection::caret(caret));
        }
        let after = SelectionSet::from_selections_with_primary(after, primary_input);
        self.apply_transaction(edits, after, CoalesceKind::Insert)
    }

    /// Alias for [`Editor::insert`].
    pub fn insert_text(&mut self, text: &str) -> bool {
        self.insert(text)
    }

    /// Replaces every selection with `text` as its own undo transaction
    /// (never coalesces with the preceding typing burst).
    pub fn replace_selection(&mut self, text: &str) -> bool {
        self.break_undo_group();
        self.insert(text)
    }

    fn delete_like(&mut self, mode: DeleteMode) -> bool {
        let primary_input = self.selections.primary_index().unwrap_or(0);
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        // Per selection, in order: (edit index into `edits`, caret pre-pos).
        let mut plans: Vec<(Option<usize>, usize)> = Vec::new();
        let mut all_single_char_caret_deletes = true;
        for sel in self.selections.selections() {
            let head = self.buffer.clamp_char(sel.head);
            let plan: Option<Range<usize>> = if !sel.is_caret() {
                Some(sel.range())
            } else {
                match mode {
                    DeleteMode::Backward => {
                        if head > 0 {
                            Some(head - 1..head)
                        } else {
                            None
                        }
                    }
                    DeleteMode::Forward => {
                        if head < self.buffer.len_chars() {
                            Some(head..head + 1)
                        } else {
                            None
                        }
                    }
                    DeleteMode::SelectionOnly => None,
                    DeleteMode::WordBackward => {
                        let start = self.buffer.prev_word_start(head);
                        if start < head {
                            Some(start..head)
                        } else {
                            None
                        }
                    }
                    DeleteMode::WordForward => {
                        let end = self.buffer.next_word_start(head);
                        if end > head { Some(head..end) } else { None }
                    }
                    DeleteMode::ToLineStart => {
                        let line = self.buffer.char_to_line(head);
                        let start = self.buffer.line_to_char(line);
                        if start < head {
                            Some(start..head)
                        } else {
                            None
                        }
                    }
                    DeleteMode::ToLineEnd => {
                        let line = self.buffer.char_to_line(head);
                        let end = self.buffer.line_content_range(line).end;
                        if end > head { Some(head..end) } else { None }
                    }
                }
            };
            match plan {
                Some(range) => {
                    let is_single = sel.is_caret()
                        && range.len() == 1
                        && !matches!(self.buffer.char_at(range.start), '\n' | '\r');
                    if matches!(mode, DeleteMode::Backward | DeleteMode::Forward) && !is_single {
                        all_single_char_caret_deletes = false;
                    }
                    plans.push((Some(edits.len()), head));
                    edits.push((range, String::new()));
                }
                None => plans.push((None, head)),
            }
        }
        if edits.is_empty() {
            return false;
        }
        // Selections after: carets at each edit's start (shifted by earlier
        // edits), or mapped through earlier edits when a selection had no
        // edit of its own.
        let mut after: Vec<Selection> = Vec::with_capacity(plans.len());
        let mut delta: i64 = 0;
        let mut edit_iter = edits.iter();
        let mut next_edit: Option<&(Range<usize>, String)> = edit_iter.next();
        for (edit_idx, head) in &plans {
            let base = match (edit_idx, next_edit) {
                (Some(i), Some(edit)) => {
                    let _ = i;
                    let base = edit.0.start as i64 + delta;
                    delta -= edit.0.len() as i64;
                    next_edit = edit_iter.next();
                    base
                }
                _ => *head as i64 + delta,
            };
            after.push(Selection::caret(base as usize));
        }
        let kind = match mode {
            DeleteMode::Backward if all_single_char_caret_deletes => CoalesceKind::DeleteBackward,
            DeleteMode::Forward if all_single_char_caret_deletes => CoalesceKind::DeleteForward,
            _ => CoalesceKind::Other,
        };
        let after = SelectionSet::from_selections_with_primary(after, primary_input);
        self.apply_transaction(edits, after, kind)
    }

    /// Deletes the selection text if any, else the char before each caret.
    /// Repeated backspaces coalesce into one undo transaction.
    pub fn delete_backward(&mut self) -> bool {
        self.delete_like(DeleteMode::Backward)
    }

    /// Alias for [`Editor::delete_backward`].
    pub fn backspace(&mut self) -> bool {
        self.delete_backward()
    }

    /// Deletes the selection text if any, else the char after each caret.
    /// Repeated forward-deletes coalesce into one undo transaction.
    pub fn delete_forward(&mut self) -> bool {
        self.delete_like(DeleteMode::Forward)
    }

    /// Alias for [`Editor::delete_forward`].
    pub fn delete(&mut self) -> bool {
        self.delete_forward()
    }

    /// Deletes only selected text (carets are unaffected). No-op if every
    /// selection is a caret.
    pub fn delete_selection(&mut self) -> bool {
        self.delete_like(DeleteMode::SelectionOnly)
    }

    /// Deletes selections, else from each caret back to the previous word
    /// start.
    pub fn delete_word_backward(&mut self) -> bool {
        self.delete_like(DeleteMode::WordBackward)
    }

    /// Deletes selections, else from each caret to the next word start.
    pub fn delete_word_forward(&mut self) -> bool {
        self.delete_like(DeleteMode::WordForward)
    }

    /// Deletes selections, else from each caret to its line start.
    pub fn delete_to_line_start(&mut self) -> bool {
        self.delete_like(DeleteMode::ToLineStart)
    }

    /// Deletes selections, else from each caret to its line-content end.
    pub fn delete_to_line_end(&mut self) -> bool {
        self.delete_like(DeleteMode::ToLineEnd)
    }

    /// Applies a [`Movement`] to all selections (see
    /// [`SelectionSet::move_by`]). Breaks typing coalescing.
    pub fn move_selections(&mut self, movement: Movement, extend: bool) {
        let buffer = self.buffer.clone();
        self.selections.move_by(&buffer, movement, extend);
        self.break_undo_group();
    }

    /// One char left (or collapse / extend) for all selections.
    pub fn move_left(&mut self, extend: bool) {
        self.move_selections(Movement::Left, extend);
    }

    /// One char right (or collapse / extend) for all selections.
    pub fn move_right(&mut self, extend: bool) {
        self.move_selections(Movement::Right, extend);
    }

    /// To the previous word start for all selections.
    pub fn move_word_left(&mut self, extend: bool) {
        self.move_selections(Movement::WordLeft, extend);
    }

    /// To the next word start for all selections.
    pub fn move_word_right(&mut self, extend: bool) {
        self.move_selections(Movement::WordRight, extend);
    }

    /// One line up for all selections.
    pub fn move_line_up(&mut self, extend: bool) {
        self.move_selections(Movement::LineUp, extend);
    }

    /// One line down for all selections.
    pub fn move_line_down(&mut self, extend: bool) {
        self.move_selections(Movement::LineDown, extend);
    }

    /// To each head's line start.
    pub fn move_to_line_start(&mut self, extend: bool) {
        self.move_selections(Movement::LineStart, extend);
    }

    /// Smart Home for all selections.
    pub fn move_to_smart_home(&mut self, extend: bool) {
        self.move_selections(Movement::SmartHome, extend);
    }

    /// To each head's line-content end.
    pub fn move_to_line_end(&mut self, extend: bool) {
        self.move_selections(Movement::LineEnd, extend);
    }

    /// To the document start.
    pub fn move_to_document_start(&mut self, extend: bool) {
        self.move_selections(Movement::DocumentStart, extend);
    }

    /// To the document end.
    pub fn move_to_document_end(&mut self, extend: bool) {
        self.move_selections(Movement::DocumentEnd, extend);
    }

    /// Selects the whole buffer.
    pub fn select_all(&mut self) {
        let len = self.buffer.len_chars();
        self.selections = SelectionSet::single(Selection::new(0, len));
        self.break_undo_group();
    }

    /// Expands each caret to its word.
    pub fn expand_carets_to_words(&mut self) {
        let buffer = self.buffer.clone();
        self.selections.expand_carets_to_words(&buffer);
        self.break_undo_group();
    }
}

/// Leading spaces/tabs of a line's content.
fn line_indent(content: &str) -> String {
    content
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// The line's own ending, or `"\n"` for an unterminated final line.
fn line_ending_or_lf(ending: &str) -> &str {
    if ending.is_empty() { "\n" } else { ending }
}

/// Inclusive line ranges touched by each selection, merged across
/// overlapping/adjacent selections. A non-caret selection ending exactly
/// at column 0 does not include that last line.
fn selection_line_blocks(buffer: &Buffer, selections: &[Selection]) -> Vec<(usize, usize)> {
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    for sel in selections {
        let start_line = buffer.char_to_line(sel.start());
        let end_line = if !sel.is_caret()
            && sel.end() > sel.start()
            && buffer.char_to_line_col(sel.end()).1 == 0
        {
            buffer.char_to_line(sel.end() - 1)
        } else {
            buffer.char_to_line(sel.end())
        };
        match blocks.last_mut() {
            Some(last) if start_line <= last.1 + 1 => {
                last.1 = last.1.max(end_line);
            }
            _ => blocks.push((start_line, end_line)),
        }
    }
    blocks
}

fn block_full_range(buffer: &Buffer, start_line: usize, end_line: usize) -> Range<usize> {
    buffer.line_range(start_line).start..buffer.line_range(end_line).end
}

fn block_contents(buffer: &Buffer, start_line: usize, end_line: usize) -> Vec<String> {
    (start_line..=end_line)
        .map(|l| buffer.line_content(l))
        .collect()
}

fn block_endings(buffer: &Buffer, start_line: usize, end_line: usize) -> Vec<&'static str> {
    (start_line..=end_line)
        .map(|l| buffer.line_ending(l))
        .collect()
}

fn contents_with_endings(contents: &[String], endings: &[&str]) -> String {
    let mut out = String::new();
    for (content, ending) in contents.iter().zip(endings) {
        out.push_str(content);
        out.push_str(ending);
    }
    out
}

impl Editor {
    /// Duplicates every line touched by a selection below itself. The
    /// selections move to the copies. One undo transaction.
    pub fn duplicate_lines(&mut self) -> bool {
        let blocks = selection_line_blocks(&self.buffer, self.selections.selections());
        if blocks.is_empty() {
            return false;
        }
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        // Per block: (start_line, end_line, block_start_char, prefix_chars, added_len)
        let mut infos: Vec<(usize, usize, usize, usize, i64)> = Vec::new();
        for &(s, e) in &blocks {
            let range = block_full_range(&self.buffer, s, e);
            let text = self.buffer.slice(range.clone());
            let (new_text, prefix) = if buffer_line_has_ending(&self.buffer, e) {
                (format!("{text}{text}"), 0usize)
            } else {
                let ending = if s > 0 && buffer_line_has_ending(&self.buffer, s - 1) {
                    self.buffer.line_ending(s - 1)
                } else {
                    "\n"
                };
                (format!("{text}{ending}{text}"), ending.chars().count())
            };
            let added = new_text.chars().count() as i64 - range.len() as i64;
            infos.push((s, e, range.start, prefix, added));
            edits.push((range, new_text));
        }
        let fallback = mapped_selection_set(&self.selections.clone(), &edits);
        let primary_input = self.selections.primary_index().unwrap_or(0);
        let mut after: Vec<Selection> = Vec::new();
        for (idx, sel) in self.selections.selections().iter().enumerate() {
            let start_line = self.buffer.char_to_line(sel.start());
            let found = infos
                .iter()
                .enumerate()
                .find(|(_, (s, e, _, _, _))| start_line >= *s && start_line <= *e);
            let mapped = match found {
                Some((block_idx, (_, _, block_start, prefix, _))) => {
                    let delta_before: i64 = infos[..block_idx].iter().map(|info| info.4).sum();
                    let range_end =
                        block_full_range(&self.buffer, blocks[block_idx].0, blocks[block_idx].1)
                            .end;
                    let map_pos = |pos: usize| -> usize {
                        (range_end as i64
                            + *prefix as i64
                            + (pos as i64 - *block_start as i64)
                            + delta_before) as usize
                    };
                    Selection::new(map_pos(sel.anchor), map_pos(sel.head))
                }
                None => fallback.selections()[idx],
            };
            after.push(mapped);
        }
        let after = SelectionSet::from_selections_with_primary(after, primary_input);
        self.apply_transaction(edits, after, CoalesceKind::Other)
    }

    /// Moves every line touched by a selection one line up (selections
    /// follow their lines). Lines already at the top stay. One undo
    /// transaction.
    pub fn move_lines_up(&mut self) -> bool {
        self.move_lines(true)
    }

    /// Moves every line touched by a selection one line down. Lines
    /// already at the bottom stay. One undo transaction.
    pub fn move_lines_down(&mut self) -> bool {
        self.move_lines(false)
    }

    fn move_lines(&mut self, up: bool) -> bool {
        let blocks = selection_line_blocks(&self.buffer, self.selections.selections());
        if blocks.is_empty() {
            return false;
        }
        let last_line = self.buffer.len_lines() - 1;
        let region_start = if up {
            blocks.first().expect("non-empty").0.saturating_sub(1)
        } else {
            blocks.first().expect("non-empty").0
        };
        let region_end = if up {
            blocks.last().expect("non-empty").1
        } else {
            (blocks.last().expect("non-empty").1 + 1).min(last_line)
        };
        // Tags carry the original line index so selections can follow
        // their content through the permutation.
        let mut tags: Vec<(usize, String)> = (region_start..=region_end)
            .map(|l| (l, self.buffer.line_content(l)))
            .collect();
        let endings = block_endings(&self.buffer, region_start, region_end);
        let mut order: Vec<(usize, usize)> = blocks.clone();
        if !up {
            order.reverse();
        }
        let mut changed = false;
        for (s, e) in order {
            let Some(pos) = tags.iter().position(|(l, _)| *l == s) else {
                continue;
            };
            let seg_len = e - s + 1;
            if up {
                if pos == 0 {
                    continue;
                }
                tags[pos - 1..pos + seg_len].rotate_left(1);
            } else {
                if pos + seg_len >= tags.len() {
                    continue;
                }
                tags[pos..pos + seg_len + 1].rotate_right(1);
            }
            changed = true;
        }
        if !changed {
            return false;
        }
        let contents: Vec<String> = tags.iter().map(|(_, c)| c.clone()).collect();
        let region_text = contents_with_endings(&contents, &endings);
        let range = block_full_range(&self.buffer, region_start, region_end);

        // Char start of each line in the final arrangement.
        let region_start_char = self.buffer.line_to_char(region_start);
        let mut final_starts: Vec<usize> = Vec::with_capacity(tags.len());
        let mut acc = region_start_char;
        for (i, (_, content)) in tags.iter().enumerate() {
            final_starts.push(acc);
            acc += content.chars().count() + endings[i].chars().count();
        }
        let map_pos = |pos: usize| -> usize {
            let pos = self.buffer.clamp_char(pos);
            let (line, col) = self.buffer.char_to_line_col(pos);
            let col = col.min(self.buffer.line_content_range(line).len());
            if (region_start..=region_end).contains(&line) {
                let idx = tags
                    .iter()
                    .position(|(l, _)| *l == line)
                    .expect("line in region tags");
                final_starts[idx] + col
            } else {
                self.buffer.line_to_char(line) + col
            }
        };
        let primary_input = self.selections.primary_index().unwrap_or(0);
        let after: Vec<Selection> = self
            .selections
            .selections()
            .iter()
            .map(|sel| Selection::new(map_pos(sel.anchor), map_pos(sel.head)))
            .collect();
        let after = SelectionSet::from_selections_with_primary(after, primary_input);
        self.apply_transaction(vec![(range, region_text)], after, CoalesceKind::Other)
    }
}

fn buffer_line_has_ending(buffer: &Buffer, line: usize) -> bool {
    !buffer.line_ending(line).is_empty()
}

impl Editor {
    /// Joins the lines touched by each selection, plus the following line
    /// when there is one, into a single line: trailing whitespace of each
    /// left line and leading whitespace of each right line are trimmed and
    /// the pieces are joined with one space (empty pieces vanish). Each
    /// selection collapses to a caret at the first join point. One undo
    /// transaction.
    pub fn join_lines(&mut self) -> bool {
        let blocks = selection_line_blocks(&self.buffer, self.selections.selections());
        if blocks.is_empty() {
            return false;
        }
        let last_line = self.buffer.len_lines() - 1;
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        // Per effective block: (start_line, end_line, junction_offset_from_block_start)
        let mut infos: Vec<(usize, usize, usize)> = Vec::new();
        for &(s, e) in &blocks {
            let e2 = (e + 1).min(last_line);
            if e2 == s {
                continue;
            }
            let contents = block_contents(&self.buffer, s, e2);
            let is_space_tab = |c: char| c == ' ' || c == '\t';
            let mut pieces: Vec<String> = Vec::new();
            let mut first_len = 0usize;
            for (i, content) in contents.iter().enumerate() {
                let piece = if i == 0 {
                    content.trim_end_matches(is_space_tab)
                } else if i + 1 == contents.len() {
                    content.trim_start_matches(is_space_tab)
                } else {
                    content.trim_matches(is_space_tab)
                };
                if i == 0 {
                    first_len = piece.chars().count();
                }
                if !piece.is_empty() {
                    pieces.push(piece.to_string());
                }
            }
            let range = self.buffer.line_range(s).start..self.buffer.line_content_range(e2).end;
            infos.push((s, e2, first_len));
            edits.push((range, pieces.join(" ")));
        }
        if edits.is_empty() {
            return false;
        }
        let fallback = mapped_selection_set(&self.selections.clone(), &edits);
        let primary_input = self.selections.primary_index().unwrap_or(0);
        let mut after: Vec<Selection> = Vec::new();
        for (idx, sel) in self.selections.selections().iter().enumerate() {
            let start_line = self.buffer.char_to_line(sel.start());
            let found = infos
                .iter()
                .enumerate()
                .find(|(_, (s, e, _))| start_line >= *s && start_line <= *e);
            let mapped = match found {
                Some((edit_idx, (s, _, first_len))) => {
                    let delta_before: i64 = edits[..edit_idx]
                        .iter()
                        .map(|(r, t)| t.chars().count() as i64 - r.len() as i64)
                        .sum();
                    let junction =
                        self.buffer.line_to_char(*s) as i64 + *first_len as i64 + delta_before;
                    Selection::caret(junction as usize)
                }
                None => fallback.selections()[idx],
            };
            after.push(mapped);
        }
        let after = SelectionSet::from_selections_with_primary(after, primary_input);
        self.apply_transaction(edits, after, CoalesceKind::Other)
    }

    /// Deletes every line touched by a selection, including line
    /// endings. When the deleted block reaches the buffer's final
    /// line and that line has no trailing ending, the previous
    /// line's ending is removed too, so the text does not gain a
    /// stray trailing newline. Selections collapse to carets at the
    /// deletion points. One undo transaction.
    pub fn delete_lines(&mut self) -> bool {
        let blocks = selection_line_blocks(&self.buffer, self.selections.selections());
        if blocks.is_empty() {
            return false;
        }
        let last_line = self.buffer.len_lines() - 1;
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut caret_starts: Vec<usize> = Vec::new();
        for &(s, e) in &blocks {
            let mut start = self.buffer.line_range(s).start;
            let end = self.buffer.line_range(e).end;
            if e == last_line && s > 0 && self.buffer.line_ending(e).is_empty() {
                start = self.buffer.line_content_range(s - 1).end;
            }
            caret_starts.push(start);
            edits.push((start..end, String::new()));
        }
        let primary_input = self.selections.primary_index().unwrap_or(0);
        let mut after: Vec<Selection> = Vec::new();
        let mut delta: i64 = 0;
        for (i, edit) in edits.iter().enumerate() {
            let caret = (caret_starts[i] as i64 + delta).max(0) as usize;
            after.push(Selection::caret(caret));
            delta -= edit.0.len() as i64;
        }
        let after = SelectionSet::from_selections_with_primary(after, primary_input);
        self.apply_edits(edits, Some(after))
    }

    /// Inserts a new line below each line touched by a selection,
    /// pre-filled with that line's indentation; the selections move
    /// to carets on the new lines after the indentation. One undo
    /// transaction. Multiple selections on one line insert once.
    pub fn insert_line_below(&mut self) -> bool {
        let mut lines: Vec<usize> = Vec::new();
        for sel in self.selections.selections() {
            let line = self.buffer.char_to_line(sel.head);
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        if lines.is_empty() {
            return false;
        }
        lines.sort_unstable();
        let primary_line = self
            .selections
            .primary()
            .map(|p| self.buffer.char_to_line(p.head));
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut carets: Vec<usize> = Vec::new();
        let mut primary_idx = 0usize;
        let mut delta: i64 = 0;
        for (idx, &line) in lines.iter().enumerate() {
            let indent = line_indent(&self.buffer.line_content(line));
            let ending = line_ending_or_lf(self.buffer.line_ending(line));
            let insert_at = self.buffer.line_content_range(line).end;
            let inserted = format!("{ending}{indent}");
            carets.push(
                (insert_at as i64
                    + ending.chars().count() as i64
                    + indent.chars().count() as i64
                    + delta) as usize,
            );
            if Some(line) == primary_line {
                primary_idx = idx;
            }
            delta += inserted.chars().count() as i64;
            edits.push((insert_at..insert_at, inserted));
        }
        let after: Vec<Selection> = carets.iter().map(|&c| Selection::caret(c)).collect();
        let after = SelectionSet::from_selections_with_primary(after, primary_idx);
        self.apply_edits(edits, Some(after))
    }

    /// Inserts a new line above each line touched by a selection,
    /// pre-filled with that line's indentation; the selections move
    /// to carets on the new lines after the indentation. One undo
    /// transaction. Multiple selections on one line insert once.
    pub fn insert_line_above(&mut self) -> bool {
        let mut lines: Vec<usize> = Vec::new();
        for sel in self.selections.selections() {
            let line = self.buffer.char_to_line(sel.head);
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        if lines.is_empty() {
            return false;
        }
        lines.sort_unstable();
        let primary_line = self
            .selections
            .primary()
            .map(|p| self.buffer.char_to_line(p.head));
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut carets: Vec<usize> = Vec::new();
        let mut primary_idx = 0usize;
        let mut delta: i64 = 0;
        for (idx, &line) in lines.iter().enumerate() {
            let indent = line_indent(&self.buffer.line_content(line));
            let ending = line_ending_or_lf(self.buffer.line_ending(line));
            let insert_at = self.buffer.line_range(line).start;
            let inserted = format!("{indent}{ending}");
            carets.push((insert_at as i64 + indent.chars().count() as i64 + delta) as usize);
            if Some(line) == primary_line {
                primary_idx = idx;
            }
            delta += inserted.chars().count() as i64;
            edits.push((insert_at..insert_at, inserted));
        }
        let after: Vec<Selection> = carets.iter().map(|&c| Selection::caret(c)).collect();
        let after = SelectionSet::from_selections_with_primary(after, primary_idx);
        self.apply_edits(edits, Some(after))
    }

    /// Adds a cursor on the line above the primary selection (same
    /// columns, clamped; a range selection is mirrored). The new
    /// selection becomes primary, so repeating walks upward. No-op
    /// (returns `false`) when the primary selection is already on
    /// the first line.
    pub fn add_cursor_above(&mut self) -> bool {
        self.add_cursor_relative(-1)
    }

    /// Adds a cursor on the line below the primary selection (same
    /// columns, clamped; a range selection is mirrored). The new
    /// selection becomes primary, so repeating walks downward.
    /// No-op (returns `false`) when the primary selection is
    /// already on the last line.
    pub fn add_cursor_below(&mut self) -> bool {
        self.add_cursor_relative(1)
    }

    fn add_cursor_relative(&mut self, delta_line: i32) -> bool {
        let Some(primary) = self.selections.primary() else {
            return false;
        };
        let (anchor_line, anchor_col) = self.buffer.char_to_line_col(primary.anchor);
        let (head_line, head_col) = self.buffer.char_to_line_col(primary.head);
        let shifted = |line: usize, col: usize| -> Option<usize> {
            let target = line as i32 + delta_line;
            if target < 0 || target as usize >= self.buffer.len_lines() {
                return None;
            }
            Some(self.buffer.line_col_to_char(target as usize, col))
        };
        let (Some(new_anchor), Some(new_head)) = (
            shifted(anchor_line, anchor_col),
            shifted(head_line, head_col),
        ) else {
            return false;
        };
        let before = self.selections.selections().len();
        self.selections.add(Selection::new(new_anchor, new_head));
        self.selections.selections().len() > before
    }

    /// Selects every line touched by a selection in full, including
    /// line endings (the final line keeps whatever). One selection
    /// per merged block.
    pub fn select_lines(&mut self) -> bool {
        let blocks = selection_line_blocks(&self.buffer, self.selections.selections());
        if blocks.is_empty() {
            return false;
        }
        let primary_pos = self.selections.primary().map(|p| p.start()).unwrap_or(0);
        let mut primary_idx = 0usize;
        let mut selections: Vec<Selection> = Vec::new();
        for (idx, &(s, e)) in blocks.iter().enumerate() {
            let start = self.buffer.line_range(s).start;
            let end = self.buffer.line_range(e).end;
            if primary_pos >= start && primary_pos < end {
                primary_idx = idx;
            }
            selections.push(Selection::new(start, end));
        }
        self.selections = SelectionSet::from_selections_with_primary(selections, primary_idx);
        self.break_undo_group();
        true
    }

    /// Sorts the lines touched by each selection (`SortOrder`, stable;
    /// line endings stay in their positions). Selections keep their char
    /// positions. One undo transaction.
    pub fn sort_lines(&mut self, order: SortOrder) -> bool {
        let blocks = selection_line_blocks(&self.buffer, self.selections.selections());
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for &(s, e) in &blocks {
            if e == s {
                continue;
            }
            let mut contents = block_contents(&self.buffer, s, e);
            match order {
                SortOrder::Ascending => contents.sort(),
                SortOrder::Descending => contents.sort_by(|a, b| b.cmp(a)),
            }
            let endings = block_endings(&self.buffer, s, e);
            edits.push((
                block_full_range(&self.buffer, s, e),
                contents_with_endings(&contents, &endings),
            ));
        }
        if edits.is_empty() {
            return false;
        }
        let after = mapped_selection_set(&self.selections.clone(), &edits);
        self.apply_transaction(edits, after, CoalesceKind::Other)
    }

    /// Sorts touched lines ascending.
    pub fn sort_lines_ascending(&mut self) -> bool {
        self.sort_lines(SortOrder::Ascending)
    }

    /// Sorts touched lines descending.
    pub fn sort_lines_descending(&mut self) -> bool {
        self.sort_lines(SortOrder::Descending)
    }

    /// Applies a case transform (see [`CaseTransform`]) to every non-caret
    /// selection's text. Selections then cover the transformed text (same
    /// direction). One undo transaction.
    pub fn transform_selections(&mut self, kind: CaseTransform) -> bool {
        let primary_input = self.selections.primary_index().unwrap_or(0);
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut after: Vec<Selection> = Vec::new();
        let mut delta: i64 = 0;
        for sel in self.selections.selections() {
            if sel.is_caret() {
                after.push(Selection::caret((sel.head as i64 + delta) as usize));
                continue;
            }
            let range = sel.range();
            let transformed = transform_case_text(&self.buffer.slice(range.clone()), kind);
            let new_start = range.start as i64 + delta;
            let new_end = new_start + transformed.chars().count() as i64;
            delta += transformed.chars().count() as i64 - range.len() as i64;
            after.push(if sel.is_forward() {
                Selection::new(new_start as usize, new_end as usize)
            } else {
                Selection::new(new_end as usize, new_start as usize)
            });
            edits.push((range, transformed));
        }
        if edits.is_empty() {
            return false;
        }
        let after = SelectionSet::from_selections_with_primary(after, primary_input);
        self.apply_transaction(edits, after, CoalesceKind::Other)
    }

    /// Uppercases every selection.
    pub fn to_uppercase(&mut self) -> bool {
        self.transform_selections(CaseTransform::Upper)
    }

    /// Lowercases every selection.
    pub fn to_lowercase(&mut self) -> bool {
        self.transform_selections(CaseTransform::Lower)
    }

    /// Title-cases every selection.
    pub fn to_title_case(&mut self) -> bool {
        self.transform_selections(CaseTransform::Title)
    }

    /// Converts every selection to snake_case.
    pub fn to_snake_case(&mut self) -> bool {
        self.transform_selections(CaseTransform::Snake)
    }

    /// Converts every selection to camelCase.
    pub fn to_camel_case(&mut self) -> bool {
        self.transform_selections(CaseTransform::Camel)
    }

    /// Converts every selection to kebab-case.
    pub fn to_kebab_case(&mut self) -> bool {
        self.transform_selections(CaseTransform::Kebab)
    }
}

impl Editor {
    /// Toggles line comments on every line touched by a selection, using
    /// `tokens`' line token: if every non-blank touched line is already
    /// commented, all are uncommented; otherwise every uncommented
    /// non-blank line is commented at its indentation. Blank lines are
    /// untouched. Returns `false` when no line token is available.
    pub fn toggle_line_comment(&mut self, tokens: &CommentTokens) -> bool {
        let Some(token) = tokens.line_token() else {
            return false;
        };
        if token.is_empty() {
            return false;
        }
        let blocks = selection_line_blocks(&self.buffer, self.selections.selections());
        let mut lines: Vec<usize> = Vec::new();
        for (s, e) in blocks {
            lines.extend(s..=e);
        }
        let uncomment = !lines.is_empty()
            && lines.iter().all(|&l| {
                let content = self.buffer.line_content(l);
                is_blank_line(&content) || is_commented_line(&content, token)
            })
            && lines
                .iter()
                .any(|&l| !is_blank_line(&self.buffer.line_content(l)));
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for &l in &lines {
            let content = self.buffer.line_content(l);
            if !uncomment && is_commented_line(&content, token) {
                continue;
            }
            let new_content = if uncomment {
                uncomment_line(&content, token)
            } else {
                comment_line(&content, token)
            };
            if new_content != content {
                edits.push((self.buffer.line_content_range(l), new_content));
            }
        }
        if edits.is_empty() {
            return false;
        }
        let after = mapped_selection_set(&self.selections.clone(), &edits);
        self.apply_transaction(edits, after, CoalesceKind::Other)
    }

    /// Toggles block comments around each selection, using `tokens`' block
    /// pair: a selection already wrapped (tokens just outside it, or just
    /// inside it) is unwrapped; otherwise it is wrapped. A caret wraps its
    /// line's content and the result selects that content. After wrapping,
    /// selections cover the inner text (tokens excluded), direction
    /// preserved. Returns `false` when no block pair is available.
    pub fn toggle_block_comment(&mut self, tokens: &CommentTokens) -> bool {
        let (Some(start_tok), Some(end_tok)) =
            (tokens.block_start_token(), tokens.block_end_token())
        else {
            return false;
        };
        if start_tok.is_empty() || end_tok.is_empty() {
            return false;
        }
        let start_len = start_tok.chars().count();
        let end_len = end_tok.chars().count();
        // Target ranges: selections, with carets expanded to their line
        // content; overlapping ranges merge (direction of the first wins;
        // caret-expanded ranges select forward).
        #[derive(Clone)]
        struct Target {
            range: Range<usize>,
            forward: bool,
        }
        let mut targets: Vec<Target> = Vec::new();
        for sel in self.selections.selections() {
            let (range, forward) = if sel.is_caret() {
                let line = self.buffer.char_to_line(sel.head);
                (self.buffer.line_content_range(line), true)
            } else {
                (sel.range(), sel.is_forward())
            };
            match targets.last_mut() {
                Some(last) if range.start < last.range.end => {
                    last.range.end = last.range.end.max(range.end);
                }
                Some(last) if range.start == last.range.start && range.end == last.range.end => {}
                _ => targets.push(Target { range, forward }),
            }
        }
        if targets.is_empty() {
            return false;
        }
        let char_slice = |range: Range<usize>| -> String { self.buffer.slice(range) };
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut after: Vec<Selection> = Vec::new();
        let mut delta: i64 = 0;
        let len_chars = self.buffer.len_chars();
        for target in &targets {
            let rs = target.range.start;
            let re = target.range.end;
            let selected = char_slice(rs..re);
            let outer_start_ok = rs >= start_len && char_slice(rs - start_len..rs) == start_tok;
            let outer_end_ok = re + end_len <= len_chars && char_slice(re..re + end_len) == end_tok;
            let (edit_range, replacement, new_start_off, new_end_off) =
                if outer_start_ok && outer_end_ok {
                    (
                        (rs - start_len)..(re + end_len),
                        selected.clone(),
                        0usize,
                        re - rs,
                    )
                } else if selected.len() >= start_tok.len() + end_tok.len()
                    && selected.starts_with(start_tok)
                    && selected.ends_with(end_tok)
                {
                    let inner = &selected[start_tok.len()..selected.len() - end_tok.len()];
                    (rs..re, inner.to_string(), 0usize, inner.chars().count())
                } else {
                    (
                        rs..re,
                        format!("{start_tok}{selected}{end_tok}"),
                        start_len,
                        (re - rs) + start_len,
                    )
                };
            let old_len = edit_range.len() as i64;
            let new_start = edit_range.start as i64 + delta + new_start_off as i64;
            let new_end = edit_range.start as i64 + delta + new_end_off as i64;
            delta += replacement.chars().count() as i64 - old_len;
            after.push(if target.forward {
                Selection::new(new_start as usize, new_end as usize)
            } else {
                Selection::new(new_end as usize, new_start as usize)
            });
            edits.push((edit_range, replacement));
        }
        let primary_input = self.selections.primary_index().unwrap_or(0);
        let after = SelectionSet::from_selections_with_primary(after, primary_input);
        self.apply_transaction(edits, after, CoalesceKind::Other)
    }

    /// Toggles comments with `tokens`: line comments when a line token is
    /// available, otherwise block comments.
    pub fn toggle_comment(&mut self, tokens: &CommentTokens) -> bool {
        if tokens.has_line() {
            self.toggle_line_comment(tokens)
        } else {
            self.toggle_block_comment(tokens)
        }
    }

    /// All plain-text occurrences of `pattern` (see [`Buffer::find_all`]).
    pub fn find_all(&self, pattern: &str, options: &FindOptions) -> Vec<Range<usize>> {
        self.buffer.find_all(pattern, options)
    }

    /// All regex occurrences of `pattern` (see [`Buffer::regex_find_all`]).
    pub fn regex_find_all(&self, pattern: &str) -> Result<Vec<Range<usize>>, RegexError> {
        self.buffer.regex_find_all(pattern)
    }

    /// Selects every plain-text occurrence of `pattern` and returns the
    /// count. With no matches the selections are left unchanged. The last
    /// occurrence becomes primary.
    pub fn select_all_occurrences(&mut self, pattern: &str, options: &FindOptions) -> usize {
        let matches = self.buffer.find_all(pattern, options);
        if matches.is_empty() {
            return 0;
        }
        let count = matches.len();
        let selections: Vec<Selection> = matches
            .iter()
            .map(|r| Selection::new(r.start, r.end))
            .collect();
        self.set_selections(SelectionSet::from_selections(selections));
        count
    }

    /// Replaces every plain-text occurrence of `pattern` with
    /// `replacement` as one undo transaction; returns the match count.
    pub fn replace_all(
        &mut self,
        pattern: &str,
        replacement: &str,
        options: &FindOptions,
    ) -> usize {
        let matches = self.buffer.find_all(pattern, options);
        if matches.is_empty() {
            return 0;
        }
        let count = matches.len();
        let edits: Vec<(Range<usize>, String)> = matches
            .into_iter()
            .map(|r| (r, replacement.to_string()))
            .collect();
        let after = mapped_selection_set(&self.selections.clone(), &edits);
        self.apply_transaction(edits, after, CoalesceKind::Other);
        count
    }

    /// Replaces every regex match with `replacement` (`$1`, `$name`, `$$`
    /// group expansion, fancy-regex style) as one undo transaction;
    /// returns the match count.
    pub fn regex_replace_all(
        &mut self,
        pattern: &str,
        replacement: &str,
    ) -> Result<usize, RegexError> {
        let text = self.buffer.text();
        let regex = fancy_regex::Regex::new(pattern).map_err(RegexError::from)?;
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut pos = 0usize;
        while pos <= text.len() {
            let found = regex
                .captures_from_pos(text.as_str(), pos)
                .map_err(RegexError::from)?;
            let Some(captures) = found else { break };
            let m = captures.get(0).expect("group 0 always present");
            let mut expanded = String::new();
            captures.expand(replacement, &mut expanded);
            let range = self.buffer.byte_to_char(m.start())..self.buffer.byte_to_char(m.end());
            edits.push((range, expanded));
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
        let count = edits.len();
        if count == 0 {
            return Ok(0);
        }
        let after = mapped_selection_set(&self.selections.clone(), &edits);
        self.apply_transaction(edits, after, CoalesceKind::Other);
        Ok(count)
    }
}

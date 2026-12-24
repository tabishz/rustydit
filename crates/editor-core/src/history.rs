//! Undo/redo [`History`] over inverse edit operations (no rope snapshots).
//!
//! A [`Transaction`] records, for every text change it made, the replaced
//! text and the inserted text at a char position. Undo replays the
//! replacements in reverse, redo replays the insertions; selections before
//! and after the transaction are restored as part of the transaction.
//! Consecutive typing (single-char inserts / backspaces / forward-deletes
//! at a contiguous position) coalesces into one transaction, so one undo
//! removes a whole typing burst.

use crate::selection::SelectionSet;

/// How a transaction may coalesce with a following one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoalesceKind {
    /// Typing inserts at the end of the previous insert.
    Insert,
    /// Backspace deleting one char at a time, moving left.
    DeleteBackward,
    /// Forward-delete removing one char at a time at a fixed spot.
    DeleteForward,
    /// Everything else: never coalesces.
    Other,
}

/// One atomic text change inside a transaction, in pre-transaction
/// coordinates: chars `start..start+replaced.chars` became `inserted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EditOp {
    pub start: usize,
    pub replaced: String,
    pub inserted: String,
}

impl EditOp {
    /// Char length of the replaced (original) text.
    pub fn replaced_len(&self) -> usize {
        self.replaced.chars().count()
    }

    /// Char length of the inserted text.
    pub fn inserted_len(&self) -> usize {
        self.inserted.chars().count()
    }

    /// End of the replaced range, pre-transaction.
    pub fn end_before(&self) -> usize {
        self.start + self.replaced_len()
    }

    /// End of the inserted range, post-transaction.
    pub fn end_after(&self) -> usize {
        self.start + self.inserted_len()
    }
}

/// One undoable user action: a set of ops applied atomically (e.g. an edit
/// at every selection), plus the selections/revision around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Transaction {
    /// Ops in application order: within one batch, descending by `start`
    /// (right-to-left, so earlier positions stay valid); when typing
    /// bursts coalesce, later batches append in chronological order, each
    /// recorded in the coordinates of the buffer when that batch ran.
    /// Undo replays this list in reverse, redo replays it forward.
    pub ops: Vec<EditOp>,
    /// Index into `ops` where the most recent (last-applied) batch starts;
    /// coalescing compares new batches against that batch only.
    pub last_batch_start: usize,
    pub selections_before: SelectionSet,
    pub selections_after: SelectionSet,
    pub revision_before: u64,
    pub revision_after: u64,
    pub kind: CoalesceKind,
}

/// Undo/redo stacks. Owned by [`Editor`](crate::Editor); exposed read-only
/// here so a UI can display history depth.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct History {
    pub(crate) undo_stack: Vec<Transaction>,
    pub(crate) redo_stack: Vec<Transaction>,
}

impl History {
    /// Creates an empty history.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether there is an action to undo.
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Whether there is an action to redo.
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Number of undoable actions.
    pub fn len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Number of redoable actions.
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    /// Whether the history holds no actions at all.
    pub fn is_empty(&self) -> bool {
        self.undo_stack.is_empty() && self.redo_stack.is_empty()
    }

    /// Drops all undo/redo state (e.g. after loading a file). Revisions
    /// are the caller's concern; `Editor::load` resets them.
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }
}

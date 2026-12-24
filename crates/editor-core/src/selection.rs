//! [`Selection`] and [`SelectionSet`]: normalized multi-selections.
//!
//! A `SelectionSet` is always kept sorted by range start and free of
//! overlaps: adding or setting selections merges overlapping or touching
//! ranges (duplicate carets collapse into one). This normalization is what
//! lets [`Editor`](crate::Editor) apply an edit to all selections atomically
//! without selections fighting over the same text.

use std::ops::Range;

use crate::buffer::Buffer;

/// A single selection or caret, in char indices.
///
/// `anchor` is where the selection started and `head` is the moving end
/// (the caret). For a bare caret, `anchor == head`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    /// Creates a selection from `anchor` to `head` (char indices).
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }

    /// Creates a bare caret at char index `at`.
    pub fn caret(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }

    /// Whether this is a bare caret (no selected text).
    pub fn is_caret(&self) -> bool {
        self.anchor == self.head
    }

    /// The selected range, normalized so `start <= end` regardless of
    /// selection direction.
    pub fn range(&self) -> Range<usize> {
        self.start()..self.end()
    }

    /// Normalized start (`min(anchor, head)`).
    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    /// Normalized end (`max(anchor, head)`).
    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }

    /// Whether the selection runs forward (anchor at or before head).
    pub fn is_forward(&self) -> bool {
        self.anchor <= self.head
    }

    /// Whether the selection runs backward (head before anchor).
    pub fn is_reversed(&self) -> bool {
        self.anchor > self.head
    }

    /// Number of chars selected (0 for a caret).
    pub fn len_chars(&self) -> usize {
        self.head.abs_diff(self.anchor)
    }

    /// Whether `pos` is inside the range: `start <= pos < end`, or exactly
    /// `pos` for a caret.
    pub fn contains(&self, pos: usize) -> bool {
        if self.is_caret() {
            pos == self.anchor
        } else {
            pos >= self.start() && pos < self.end()
        }
    }

    /// Whether the two ranges overlap (touching ranges do not overlap).
    pub fn overlaps(&self, other: &Selection) -> bool {
        self.start() < other.end() && other.start() < self.end()
    }

    /// This selection with a new head, keeping the anchor.
    pub fn with_head(&self, head: usize) -> Self {
        Self {
            anchor: self.anchor,
            head,
        }
    }

    /// Collapses to a caret at the head.
    pub fn collapsed(&self) -> Self {
        Selection::caret(self.head)
    }
}

/// Sorts `input` by range and merges overlaps/touching ranges into one
/// selection each. Returns the normalized vec plus the output index that
/// the input selection at `primary_input` ended up in (after merging).
pub(crate) fn normalize_selections(
    input: &[Selection],
    primary_input: Option<usize>,
) -> (Vec<Selection>, Option<usize>) {
    // Sort input indices by (start, end), keeping direction per selection.
    let mut order: Vec<usize> = (0..input.len()).collect();
    order.sort_by_key(|&i| (input[i].start(), input[i].end()));

    let mut out: Vec<Selection> = Vec::with_capacity(input.len());
    let mut owner: Vec<usize> = vec![0; input.len()]; // input idx -> out idx

    for &idx in &order {
        let s = input[idx];
        if let Some(last) = out.last_mut() {
            let merge = s.start() < last.end()
                || (s.start() == last.end() && !(s.is_caret() && last.is_caret()))
                || (s.start() == last.start() && s.end() == last.end());
            if merge {
                let start = last.start().min(s.start());
                let end = last.end().max(s.end());
                // Direction: prefer the incoming selection's direction when
                // it selects text; otherwise keep the existing direction.
                let reversed = if s.is_caret() {
                    last.is_reversed()
                } else {
                    s.is_reversed()
                };
                *last = if reversed {
                    Selection::new(end, start)
                } else {
                    Selection::new(start, end)
                };
                owner[idx] = out.len() - 1;
                continue;
            }
        }
        owner[idx] = out.len();
        out.push(s);
    }

    let primary = primary_input.filter(|&i| i < input.len()).map(|i| owner[i]);
    (out, primary)
}

/// The set of selections in a buffer: one caret/selection normally, several
/// with multiple cursors. Always normalized (see module docs): sorted by
/// range start, non-overlapping, merged.
///
/// One selection is designated primary (the most recently added / set);
/// [`SelectionSet::primary`] returns it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectionSet {
    selections: Vec<Selection>,
    primary_idx: usize,
}

impl SelectionSet {
    /// Creates an empty set (no selections).
    pub fn new() -> Self {
        Self {
            selections: Vec::new(),
            primary_idx: 0,
        }
    }

    /// Creates a set holding only `selection` (primary).
    pub fn single(selection: Selection) -> Self {
        Self {
            selections: vec![selection],
            primary_idx: 0,
        }
    }

    /// Creates a set holding a single caret at char index `at`.
    pub fn caret(at: usize) -> Self {
        Self::single(Selection::caret(at))
    }

    /// Creates a normalized set from `selections`; the last input selection
    /// becomes primary (even if it merges into a larger range).
    pub fn from_selections(selections: Vec<Selection>) -> Self {
        let primary_input = selections.len().checked_sub(1);
        let (selections, primary) = normalize_selections(&selections, primary_input);
        Self {
            selections,
            primary_idx: primary.unwrap_or(0),
        }
    }

    /// Creates a normalized set where the input selection at
    /// `primary_input` (clamped into range) becomes primary.
    pub fn from_selections_with_primary(selections: Vec<Selection>, primary_input: usize) -> Self {
        let clamped = primary_input.min(selections.len().saturating_sub(1));
        let primary_opt = if selections.is_empty() {
            None
        } else {
            Some(clamped)
        };
        let (selections, primary) = normalize_selections(&selections, primary_opt);
        Self {
            selections,
            primary_idx: primary.unwrap_or(0),
        }
    }

    /// All selections, sorted by range start, non-overlapping.
    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    /// Iterates selections in sorted order.
    pub fn iter(&self) -> impl Iterator<Item = Selection> + '_ {
        self.selections.iter().copied()
    }

    /// The primary selection, if any.
    pub fn primary(&self) -> Option<Selection> {
        self.selections.get(self.primary_idx).copied()
    }

    /// Index (into [`SelectionSet::selections`]) of the primary selection.
    pub fn primary_index(&self) -> Option<usize> {
        if self.selections.is_empty() {
            None
        } else {
            Some(self.primary_idx)
        }
    }

    /// Makes the selection at `idx` primary. Returns `false` (no change)
    /// if `idx` is out of bounds.
    pub fn set_primary(&mut self, idx: usize) -> bool {
        if idx < self.selections.len() {
            self.primary_idx = idx;
            true
        } else {
            false
        }
    }

    /// Adds a selection (merged into the set if it overlaps/touches an
    /// existing range) and makes the result primary.
    pub fn add(&mut self, selection: Selection) {
        self.selections.push(selection);
        let primary_input = self.selections.len() - 1;
        let old = std::mem::take(&mut self.selections);
        let (normalized, primary) = normalize_selections(&old, Some(primary_input));
        self.selections = normalized;
        self.primary_idx = primary.unwrap_or(0);
    }

    /// Replaces all selections with a normalized version of `selections`;
    /// the last input becomes primary.
    pub fn set_selections(&mut self, selections: Vec<Selection>) {
        *self = Self::from_selections(selections);
    }

    /// Removes all selections.
    pub fn clear(&mut self) {
        self.selections.clear();
        self.primary_idx = 0;
    }

    /// Re-normalizes (sorts/merges), preserving which selection is primary.
    pub fn normalize(&mut self) {
        if self.selections.is_empty() {
            return;
        }
        let primary_input = self.primary_idx.min(self.selections.len() - 1);
        let old = std::mem::take(&mut self.selections);
        let (normalized, primary) = normalize_selections(&old, Some(primary_input));
        self.selections = normalized;
        self.primary_idx = primary.unwrap_or(0);
    }

    /// Clamps every anchor/head to at most `len` chars, then re-normalizes.
    pub fn clamp_to_len(&mut self, len: usize) {
        for s in &mut self.selections {
            s.anchor = s.anchor.min(len);
            s.head = s.head.min(len);
        }
        self.normalize();
    }

    /// Clamps every anchor/head into the buffer's range, then re-normalizes.
    pub fn clamp_to_buffer(&mut self, buffer: &Buffer) {
        self.clamp_to_len(buffer.len_chars());
    }

    /// Consumes the set into its selections vec.
    pub fn into_selections(self) -> Vec<Selection> {
        self.selections
    }

    /// Number of selections in the set.
    pub fn len(&self) -> usize {
        self.selections.len()
    }

    /// Whether the set has no selections.
    pub fn is_empty(&self) -> bool {
        self.selections.is_empty()
    }
}

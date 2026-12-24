//! Pure (always-compiled, no PyO3) core of the Phase 5 Python
//! scripting bridge: the [`BridgeState`] snapshot the embedded
//! interpreter reads/writes plus the pending actions it queues for
//! the app to apply, and the [`PythonConsoleState`] for the
//! bottom-panel console UI. The PyO3 module itself lives in
//! `python.rs` behind the `python` feature; everything here is
//! plain Rust over editor-core types so the default (no-Python)
//! build compiles and tests it unchanged.

use editor_core::{Editor, Selection, SelectionSet};

use crate::overlay::LineInput;

/// Maximum output lines kept by the Python console (oldest lines
/// are dropped past this cap).
pub const MAX_CONSOLE_OUTPUT_LINES: usize = 200;
/// Console panel height in logical points (~180px at scale 1).
pub const CONSOLE_HEIGHT_LOGICAL: f32 = 180.0;

/// Actions queued by a Python evaluation, drained by the app after
/// the eval returns. Text effects have already been applied to the
/// editor by [`BridgeState::apply_to_editor`]; the rest are for the
/// app shell (command dispatch, tab opening, status bar).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingActions {
    /// Whether `apply_to_editor` changed the buffer.
    pub text_changed: bool,
    /// Command id queued via `rustedit.run_command(id)`.
    pub command: Option<String>,
    /// Path queued via `rustedit.open_file(path)`.
    pub open: Option<String>,
    /// Message queued via `rustedit.status(msg)`.
    pub status: Option<String>,
}

/// The bridge snapshot: one buffer's text + selections as seen by
/// Python, plus the actions Python queued during an evaluation.
///
/// `text` is the working copy: `set_text` replaces it (and queues
/// a whole-buffer replace), `insert_text` splices into it at the
/// primary selection (and queues the insertion), so `get_text`
/// within one evaluation observes earlier edits from that same
/// evaluation. Selections are char ranges `(start, end)` with
/// `start <= end`, matching editor-core char indexing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeState {
    text: String,
    selections: Vec<(usize, usize)>,
    tabs: Vec<String>,
    pending_text: Option<String>,
    pending_inserts: Vec<String>,
    /// Char pos where the first queued insert landed (the apply
    /// anchor); the working caret has already moved past it.
    insert_anchor: Option<usize>,
    pending_command: Option<String>,
    pending_open: Option<String>,
    status: Option<String>,
    selection_dirty: bool,
}

impl Default for BridgeState {
    fn default() -> Self {
        Self::empty()
    }
}

impl BridgeState {
    /// An empty bridge (empty buffer, one caret at 0, no tabs).
    pub fn empty() -> Self {
        BridgeState {
            text: String::new(),
            selections: vec![(0, 0)],
            tabs: Vec::new(),
            pending_text: None,
            pending_inserts: Vec::new(),
            insert_anchor: None,
            pending_command: None,
            pending_open: None,
            status: None,
            selection_dirty: false,
        }
    }

    /// Snapshots `text` + char-range `selections` (clamped to the
    /// text) + the open-tab labels (`tabs()` in Python).
    pub fn new(text: &str, selections: Vec<(usize, usize)>, tabs: Vec<String>) -> Self {
        let mut state = BridgeState {
            text: text.to_string(),
            selections,
            tabs,
            ..BridgeState::empty()
        };
        state.clamp_selections();
        if state.selections.is_empty() {
            state.selections.push((0, 0));
        }
        state
    }

    fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    fn clamp_selections(&mut self) {
        let len = self.char_len();
        for sel in &mut self.selections {
            sel.0 = sel.0.min(len);
            sel.1 = sel.1.min(len);
            if sel.0 > sel.1 {
                std::mem::swap(&mut sel.0, &mut sel.1);
            }
        }
    }

    /// `rustedit.get_text()`: the working buffer text.
    pub fn get_text(&self) -> &str {
        &self.text
    }

    /// `rustedit.set_text(s)`: replaces the working text and queues
    /// a whole-buffer replace (applied as ONE undoable edit; any
    /// queued inserts are subsumed by it).
    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_string();
        self.pending_text = Some(text.to_string());
        // A whole-buffer replace subsumes any queued inserts.
        self.pending_inserts.clear();
        self.insert_anchor = None;
        self.clamp_selections();
    }

    /// `rustedit.insert_text(s)`: splices `s` into the working text
    /// at the primary selection's head and queues the insertion
    /// (applied at the primary caret when no `set_text` happened).
    pub fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let pos = self.selection().1.min(self.char_len());
        let byte = char_to_byte(&self.text, pos);
        let inserted = text.chars().count();
        self.text.insert_str(byte, text);
        if let Some(pending) = &mut self.pending_text {
            let pbyte = char_to_byte(pending, pos.min(pending.chars().count()));
            pending.insert_str(pbyte, text);
        } else {
            if self.insert_anchor.is_none() {
                self.insert_anchor = Some(pos);
            }
            self.pending_inserts.push(text.to_string());
        }
        // The primary caret follows the insertion.
        if let Some(primary) = self.selections.first_mut() {
            primary.0 = pos + inserted;
            primary.1 = pos + inserted;
        }
        self.selection_dirty = true;
    }

    /// `rustedit.selection()`: the primary `(start, end)` char range.
    pub fn selection(&self) -> (usize, usize) {
        self.selections.first().copied().unwrap_or((0, 0))
    }

    /// All snapshot selections (char ranges).
    pub fn selections(&self) -> &[(usize, usize)] {
        &self.selections
    }

    /// `rustedit.set_selection(start, end)`: replaces the selections
    /// with the single clamped range.
    pub fn set_selection(&mut self, start: usize, end: usize) {
        let len = self.char_len();
        let (a, b) = (start.min(len), end.min(len));
        self.selections = vec![(a.min(b), a.max(b))];
        self.selection_dirty = true;
    }

    /// Whether the script changed the selection since the snapshot.
    pub fn selection_dirty(&self) -> bool {
        self.selection_dirty
    }

    /// `rustedit.tabs()`: open-tab labels (paths when known).
    pub fn tabs(&self) -> &[String] {
        &self.tabs
    }

    /// `rustedit.run_command(id)`: queues a registry command id
    /// (last call wins).
    pub fn run_command(&mut self, id: &str) {
        self.pending_command = Some(id.to_string());
    }

    /// `rustedit.open_file(path)`: queues a file to open as a tab
    /// (last call wins).
    pub fn open_file(&mut self, path: &str) {
        self.pending_open = Some(path.to_string());
    }

    /// `rustedit.status(msg)`: queues a status-bar message.
    pub fn set_status(&mut self, message: &str) {
        self.status = Some(message.to_string());
    }

    /// Applies the queued text effects to `editor` and drains all
    /// pending actions: a queued `set_text` is one whole-buffer
    /// replace edit; otherwise queued inserts are joined and
    /// inserted once at the primary selection (replacing it), as
    /// one undoable edit. A script-changed selection is restored
    /// afterwards. Returns the remaining (command/open/status)
    /// actions for the app shell.
    pub fn apply_to_editor(&mut self, editor: &mut Editor) -> PendingActions {
        let mut actions = PendingActions {
            text_changed: false,
            command: self.pending_command.take(),
            open: self.pending_open.take(),
            status: self.status.take(),
        };
        let pending_text = self.pending_text.take();
        let inserts = std::mem::take(&mut self.pending_inserts);
        let insert_anchor = self.insert_anchor.take();
        let selection_dirty = self.selection_dirty;
        self.selection_dirty = false;
        if let Some(text) = pending_text {
            if editor.text() != text {
                let len = editor.len_chars();
                editor.break_undo_group();
                actions.text_changed = editor.apply_edits(vec![(0..len, text)], None);
            }
        } else if !inserts.is_empty() {
            let joined: String = inserts.concat();
            if !joined.is_empty() {
                // Insert once at the first insert's anchor (the
                // working caret already moved past it); a later
                // script set_selection is restored just below.
                let at = insert_anchor.unwrap_or_else(|| self.selection().1);
                editor.set_selection(Selection::caret(at));
                editor.break_undo_group();
                actions.text_changed = editor.insert_text(&joined);
            }
        }
        if selection_dirty {
            // Restore the script-visible selection(s) exactly (the
            // insert path already positioned the caret; this also
            // covers a bare set_selection with no text edit).
            let sels: Vec<Selection> = self
                .selections
                .iter()
                .map(|&(a, b)| Selection::new(a, b))
                .collect();
            if !sels.is_empty() {
                editor.set_selections(SelectionSet::from_selections(sels));
            }
        }
        self.text = editor.text();
        actions
    }
}

fn char_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map_or(text.len(), |(byte, _)| byte)
}

// ---------------------------------------------------------------------
// Python console panel state (pure; drawn/handled by app.rs)
// ---------------------------------------------------------------------

/// State of the bottom Python console panel: open flag, the
/// single-line input (shared [`LineInput`] editing), and the
/// capped output-line history (echoed commands, printed output,
/// formatted errors).
#[derive(Debug, Clone, Default)]
pub struct PythonConsoleState {
    open: bool,
    input: LineInput,
    output: Vec<String>,
}

impl PythonConsoleState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    /// Flips visibility; returns the new state.
    pub fn toggle(&mut self) -> bool {
        self.open = !self.open;
        self.open
    }

    pub fn input(&self) -> &LineInput {
        &self.input
    }

    pub fn input_mut(&mut self) -> &mut LineInput {
        &mut self.input
    }

    /// Clears the input line (after Enter evaluates it).
    pub fn clear_input(&mut self) {
        self.input.set_text("");
    }

    /// All kept output lines, oldest first.
    pub fn output(&self) -> &[String] {
        &self.output
    }

    /// Appends one display line (the `>>>` echo, an output line, or
    /// a formatted error), dropping the oldest lines past the cap.
    pub fn push_line(&mut self, line: impl Into<String>) {
        self.output.push(line.into());
        let excess = self.output.len().saturating_sub(MAX_CONSOLE_OUTPUT_LINES);
        if excess > 0 {
            self.output.drain(..excess);
        }
    }

    /// Appends possibly multi-line eval output, splitting on `\n`
    /// (a trailing newline does not add an empty line).
    pub fn push_output(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let body = text.strip_suffix('\n').unwrap_or(text);
        for line in body.split('\n') {
            self.push_line(line.trim_end_matches('\r').to_string());
        }
    }

    /// The last `max` output lines (what the panel can draw).
    pub fn visible_output(&self, max: usize) -> &[String] {
        let start = self.output.len().saturating_sub(max);
        &self.output[start..]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_core::Editor;

    fn bridge(text: &str, caret: usize) -> BridgeState {
        BridgeState::new(text, vec![(caret, caret)], vec!["a.rs".to_string()])
    }

    #[test]
    fn snapshot_get_text_and_selection() {
        let b = bridge("héllo", 2);
        assert_eq!(b.get_text(), "héllo");
        assert_eq!(b.selection(), (2, 2));
        assert_eq!(b.tabs(), ["a.rs".to_string()]);
    }

    #[test]
    fn set_text_applies_as_one_undoable_replace() {
        let mut b = bridge("old text", 0);
        b.set_text("new text");
        assert_eq!(b.get_text(), "new text");
        let mut ed = Editor::from_text("old text");
        let actions = b.apply_to_editor(&mut ed);
        assert!(actions.text_changed);
        assert_eq!(ed.text(), "new text");
        assert!(ed.undo());
        assert_eq!(ed.text(), "old text");
        // Pending state was drained: a second apply is a no-op.
        let again = b.apply_to_editor(&mut ed);
        assert!(!again.text_changed);
        assert_eq!(ed.text(), "old text");
    }

    #[test]
    fn insert_text_alters_bridge_text_and_applies_at_primary_caret() {
        let mut b = bridge("ab", 1);
        b.insert_text("X");
        b.insert_text("Y");
        assert_eq!(b.get_text(), "aXYb");
        let mut ed = Editor::from_text("ab");
        ed.set_selection(Selection::caret(1));
        let actions = b.apply_to_editor(&mut ed);
        assert!(actions.text_changed);
        assert_eq!(ed.text(), "aXYb");
        assert_eq!(ed.primary_selection(), Some(Selection::caret(3)));
        assert!(ed.undo());
        assert_eq!(ed.text(), "ab");
    }

    #[test]
    fn insert_after_set_text_is_subsumed_by_replace() {
        let mut b = bridge("old", 3);
        b.set_text("AB");
        b.insert_text("C");
        assert_eq!(b.get_text(), "ABC");
        let mut ed = Editor::from_text("old");
        let actions = b.apply_to_editor(&mut ed);
        assert!(actions.text_changed);
        assert_eq!(ed.text(), "ABC");
    }

    #[test]
    fn set_selection_clamps_and_restores_on_apply() {
        let mut b = bridge("hello", 0);
        b.set_selection(99, 2);
        assert_eq!(b.selection(), (2, 5));
        assert!(b.selection_dirty());
        let mut ed = Editor::from_text("hello");
        let actions = b.apply_to_editor(&mut ed);
        assert!(!actions.text_changed);
        assert_eq!(ed.primary_selection(), Some(Selection::new(2, 5)));
    }

    #[test]
    fn command_open_and_status_are_queued_once() {
        let mut b = bridge("x", 0);
        b.run_command("editor.save");
        b.run_command("editor.undo");
        b.open_file("/tmp/a.rs");
        b.set_status("hi");
        let mut ed = Editor::from_text("x");
        let actions = b.apply_to_editor(&mut ed);
        assert_eq!(actions.command.as_deref(), Some("editor.undo"));
        assert_eq!(actions.open.as_deref(), Some("/tmp/a.rs"));
        assert_eq!(actions.status.as_deref(), Some("hi"));
        let again = b.apply_to_editor(&mut ed);
        assert_eq!(again, PendingActions::default());
    }

    #[test]
    fn console_output_is_capped_and_split() {
        let mut c = PythonConsoleState::new();
        assert!(!c.is_open());
        assert!(c.toggle());
        c.push_output("one\ntwo\n");
        assert_eq!(c.output(), ["one".to_string(), "two".to_string()]);
        for i in 0..500 {
            c.push_line(format!("line{i}"));
        }
        assert_eq!(c.output().len(), MAX_CONSOLE_OUTPUT_LINES);
        assert_eq!(c.output()[0], "line300");
        assert_eq!(
            c.visible_output(2),
            ["line498".to_string(), "line499".to_string()]
        );
        assert!(!c.toggle());
        assert!(!c.is_open());
    }
}

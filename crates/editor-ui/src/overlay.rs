//! Pure overlay logic for Phase 2: the find & replace bar state and
//! the occurrence-selection commands (`Cmd+D`, `Cmd+K, Cmd+D`,
//! `Cmd+Shift+L`).
//!
//! Everything here is GUI-free: key input arrives as a [`KeyChord`]
//! (the winit mapping lives in `app.rs`), text positions are char
//! indices exactly as in editor-core, and the editor operations work
//! on an [`Editor`] directly. That keeps the state transitions and
//! occurrence math unit-testable without a window (there is no GUI
//! test harness).

use std::ops::Range;

use editor_core::{Editor, FindOptions, Selection, SelectionSet, is_word_char};

// ---------------------------------------------------------------------
// Single-line text input (the find / replace fields)
// ---------------------------------------------------------------------

/// A one-line editable field with a caret and an optional selection,
/// all in char indices. Used for both find-bar fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineInput {
    text: String,
    anchor: usize,
    head: usize,
}

impl LineInput {
    /// Creates an empty field with the caret at 0.
    pub fn new() -> Self {
        Self::default()
    }

    /// The field text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The caret (head) char index.
    pub fn caret(&self) -> usize {
        self.head
    }

    /// The anchor char index of the current selection.
    pub fn anchor(&self) -> usize {
        self.anchor
    }

    /// The selected char range (empty for a bare caret).
    pub fn selection_range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// Whether the whole field text is selected (and non-empty).
    pub fn is_all_selected(&self) -> bool {
        !self.text.is_empty() && self.selection_range() == (0..self.text.chars().count())
    }

    /// Replaces the text; the caret lands at the end.
    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_string();
        self.head = self.text.chars().count();
        self.anchor = self.head;
    }

    /// Selects the whole field (`Cmd+A` in the bar).
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.head = self.text.chars().count();
    }

    /// Places a caret at `at` (clamped), collapsing any selection.
    pub fn set_caret(&mut self, at: usize) {
        self.head = at.min(self.text.chars().count());
        self.anchor = self.head;
    }

    /// Sets the selection by anchor/head char indices (both
    /// clamped), for mouse drag selection in the field.
    pub fn set_selection(&mut self, anchor: usize, head: usize) {
        let len = self.text.chars().count();
        self.anchor = anchor.min(len);
        self.head = head.min(len);
    }

    fn chars(&self) -> Vec<char> {
        self.text.chars().collect()
    }

    fn rebuild(&mut self, chars: &[char], caret: usize) {
        self.text = chars.iter().collect();
        self.head = caret.min(chars.len());
        self.anchor = self.head;
    }

    /// Inserts `inserted` (control chars are dropped), replacing the
    /// current selection. The caret lands after the inserted text.
    pub fn insert_str(&mut self, inserted: &str) {
        let mut chars = self.chars();
        let range = self.selection_range();
        let addition: Vec<char> = inserted.chars().filter(|c| !c.is_control()).collect();
        if range.is_empty() && addition.is_empty() {
            return;
        }
        let tail: Vec<char> = chars.split_off(range.end);
        chars.truncate(range.start);
        let caret = range.start + addition.len();
        chars.extend(addition);
        chars.extend(tail);
        self.rebuild(&chars, caret);
    }

    /// Deletes the selection, or the char before the caret.
    pub fn backspace(&mut self) {
        let range = self.selection_range();
        if range.is_empty() {
            if self.head == 0 {
                return;
            }
            let mut chars = self.chars();
            chars.remove(self.head - 1);
            let caret = self.head - 1;
            self.rebuild(&chars, caret);
        } else {
            let mut chars = self.chars();
            chars.drain(range.clone());
            self.rebuild(&chars, range.start);
        }
    }

    /// Deletes from the caret to the field start (`Cmd+Backspace`).
    pub fn delete_to_start(&mut self) {
        if self.head == 0 && self.anchor == 0 {
            return;
        }
        let mut chars = self.chars();
        chars.drain(..self.head);
        self.rebuild(&chars, 0);
    }

    /// Deletes the char after the caret (or the selection).
    pub fn delete_forward(&mut self) {
        let range = self.selection_range();
        if !range.is_empty() {
            let mut chars = self.chars();
            chars.drain(range.clone());
            self.rebuild(&chars, range.start);
            return;
        }
        if self.head >= self.text.chars().count() {
            return;
        }
        let mut chars = self.chars();
        chars.remove(self.head);
        let caret = self.head;
        self.rebuild(&chars, caret);
    }

    /// Deletes back to the previous word boundary (`Alt+Backspace`):
    /// skips separators, then the word, mirroring editor movement.
    pub fn delete_word_backward(&mut self) {
        let range = self.selection_range();
        if !range.is_empty() {
            let mut chars = self.chars();
            chars.drain(range.clone());
            self.rebuild(&chars, range.start);
            return;
        }
        let chars = self.chars();
        let mut i = self.head;
        while i > 0 && !is_word_char(chars[i - 1]) {
            i -= 1;
        }
        while i > 0 && is_word_char(chars[i - 1]) {
            i -= 1;
        }
        let mut kept: Vec<char> = chars[..i].to_vec();
        kept.extend_from_slice(&chars[self.head..]);
        self.rebuild(&kept, i);
    }

    /// Moves the caret one char left. Without `extend`, an existing
    /// selection collapses to its start instead of moving.
    pub fn move_left(&mut self, extend: bool) {
        if !extend && !self.selection_range().is_empty() {
            self.set_caret(self.selection_range().start);
            return;
        }
        self.head = self.head.saturating_sub(1);
        if !extend {
            self.anchor = self.head;
        }
    }

    /// Moves the caret one char right (see [`LineInput::move_left`]).
    pub fn move_right(&mut self, extend: bool) {
        let len = self.text.chars().count();
        if !extend && !self.selection_range().is_empty() {
            self.set_caret(self.selection_range().end);
            return;
        }
        self.head = (self.head + 1).min(len);
        if !extend {
            self.anchor = self.head;
        }
    }

    /// Moves the caret to the previous word start (`Alt+Left`).
    pub fn move_word_left(&mut self, extend: bool) {
        let chars = self.chars();
        let mut i = self.head;
        while i > 0 && !is_word_char(chars[i - 1]) {
            i -= 1;
        }
        while i > 0 && is_word_char(chars[i - 1]) {
            i -= 1;
        }
        self.head = i;
        if !extend {
            self.anchor = self.head;
        }
    }

    /// Moves the caret to the next word start (`Alt+Right`).
    pub fn move_word_right(&mut self, extend: bool) {
        let chars = self.chars();
        let mut i = self.head;
        while i < chars.len() && is_word_char(chars[i]) {
            i += 1;
        }
        while i < chars.len() && !is_word_char(chars[i]) {
            i += 1;
        }
        self.head = i;
        if !extend {
            self.anchor = self.head;
        }
    }

    /// Moves the caret to the field start (Home / `Cmd+Left`).
    pub fn home(&mut self, extend: bool) {
        self.head = 0;
        if !extend {
            self.anchor = 0;
        }
    }

    /// Moves the caret to the field end (End / `Cmd+Right`).
    pub fn end(&mut self, extend: bool) {
        self.head = self.text.chars().count();
        if !extend {
            self.anchor = self.head;
        }
    }
}

/// The visible char window of a field for a given pixel budget: the
/// slice of `text` (as a char range) that keeps the caret visible,
/// showing as much tail text as fits. Pure helper for the renderer.
pub fn field_window(text: &str, caret: usize, max_chars: usize) -> Range<usize> {
    let len = text.chars().count();
    let caret = caret.min(len);
    if max_chars == 0 || len <= max_chars {
        return 0..len;
    }
    // Prefer showing the caret with as much following text as fits,
    // shifting left only when the caret would fall off the right edge.
    let start = caret.saturating_sub(max_chars - 1).min(len - max_chars);
    start..start + max_chars
}

// ---------------------------------------------------------------------
// Abstract key chords (the winit mapping lives in app.rs)
// ---------------------------------------------------------------------

/// The key part of a [`KeyChord`]. `Character` carries a lowercase
/// letter when Cmd/Alt/Ctrl is held (App normalizes, dodging the
/// macOS Option-layer character mapping) and the literal character
/// otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyKind {
    Character(char),
    Enter,
    Escape,
    Backspace,
    Delete,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Home,
    End,
    Tab,
    /// Physical backslash key under modifiers (Cmd+Alt+\ toggles
    /// the split pane; macOS Option-layer characters would
    /// otherwise disguise it, so App maps it from the physical key).
    Backslash,
    /// F12 (Goto Definition; with Shift: Goto References).
    F12,
    /// F11 (with Shift: toggle Distraction-Free/Zen mode).
    F11,
    #[default]
    Other,
}

/// A key press with its modifier state, GUI-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyChord {
    pub cmd: bool,
    pub alt: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub key: KeyKind,
}

impl KeyChord {
    /// A chord with no modifiers held.
    pub fn new(key: KeyKind) -> Self {
        Self {
            key,
            ..Default::default()
        }
    }

    /// Builder: mark Cmd held.
    pub fn with_cmd(mut self) -> Self {
        self.cmd = true;
        self
    }

    /// Builder: mark Alt held.
    pub fn with_alt(mut self) -> Self {
        self.alt = true;
        self
    }

    /// Builder: mark Shift held.
    pub fn with_shift(mut self) -> Self {
        self.shift = true;
        self
    }

    /// Builder: mark Ctrl held.
    pub fn with_ctrl(mut self) -> Self {
        self.ctrl = true;
        self
    }

    /// Lowercase letter of a plain Cmd chord, if this is one.
    fn cmd_letter(&self) -> Option<char> {
        if self.cmd && !self.alt && !self.ctrl {
            match self.key {
                KeyKind::Character(c) => Some(c.to_ascii_lowercase()),
                _ => None,
            }
        } else {
            None
        }
    }
}

/// Tracks the `Cmd+K` chord prefix (`Cmd+K, Cmd+D` = skip
/// occurrence, `Cmd+K, Cmd+B` = toggle sidebar).
/// No timeout: the pending prefix clears on the next editor key
/// (which is then processed normally) or on mouse input (App clears).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChordTracker {
    pending_cmd_k: bool,
}

/// Outcome of feeding one editor key through a [`ChordTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordStep {
    /// Not a chord key; process normally.
    Normal,
    /// `Cmd+K` was pressed; swallow and wait for the next key.
    Pending,
    /// `Cmd+K` was pending and this key is `Cmd+D`: skip occurrence.
    SkipOccurrence,
    /// `Cmd+K` was pending and this key is `Cmd+B`: toggle sidebar.
    ToggleSidebar,
}

impl ChordTracker {
    /// Creates a tracker with nothing pending.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a `Cmd+K` prefix is currently pending.
    pub fn is_pending(&self) -> bool {
        self.pending_cmd_k
    }

    /// Drops any pending prefix (mouse input, tab switch, ...).
    pub fn clear(&mut self) {
        self.pending_cmd_k = false;
    }

    /// Feeds one key press. `Cmd+Shift+D` does not complete the chord
    /// (it stays duplicate-line, the Phase 1 binding); an incomplete
    /// chord clears the prefix and the key is processed normally.
    /// Completions after `Cmd+K`: `Cmd+D` skips the next occurrence,
    /// `Cmd+B` toggles the sidebar.
    pub fn on_editor_key(&mut self, chord: &KeyChord) -> ChordStep {
        if chord.cmd_letter() == Some('k') && !chord.shift {
            self.pending_cmd_k = true;
            return ChordStep::Pending;
        }
        if self.pending_cmd_k {
            self.pending_cmd_k = false;
            if chord.cmd_letter() == Some('d') && !chord.shift {
                return ChordStep::SkipOccurrence;
            }
            if chord.cmd_letter() == Some('b') && !chord.shift {
                return ChordStep::ToggleSidebar;
            }
        }
        ChordStep::Normal
    }
}

// ---------------------------------------------------------------------
// Find & replace bar state
// ---------------------------------------------------------------------

/// Which find-bar field currently has keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindFocus {
    Find,
    Replace,
}

/// Clickable parts of the rendered find bar (hit-tested by App).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarClickTarget {
    FindField,
    ReplaceField,
    ToggleCase,
    ToggleWholeWord,
    ToggleRegex,
    PreviousButton,
    NextButton,
    SelectAllButton,
    ReplaceAllButton,
}

/// What the find bar did with a key press; App executes the editor
/// side effects for the match-moving actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayAction {
    /// Not ours: App falls through to the normal editor handling.
    Unhandled,
    /// Consumed with no visible effect beyond a redraw (caret move
    /// inside a field, unrecognized combo while the bar is open).
    Consumed,
    /// The focused field's text changed: recompute matches.
    TextChanged,
    /// A toggle flipped (case / whole-word / regex): recompute matches.
    Toggled,
    /// Focus moved between fields: redraw only.
    FocusChanged,
    /// Enter: go to the next match.
    NextMatch,
    /// Shift+Enter: go to the previous match.
    PreviousMatch,
    /// Alt+Enter: select all occurrences as multiple selections.
    SelectAllOccurrences,
    /// Cmd+Alt+Enter in replace mode: replace all.
    ReplaceAll,
    /// Esc: the bar has closed; keyboard focus returns to the editor.
    Closed,
}

/// Computes all matches of `pattern` in `editor` under the current
/// options. An empty pattern matches nothing. A regex error is
/// returned as the `Err` string (shown non-fatally by the bar).
pub fn compute_matches(
    editor: &Editor,
    pattern: &str,
    options: &FindOptions,
    regex: bool,
) -> Result<Vec<Range<usize>>, String> {
    if pattern.is_empty() {
        return Ok(Vec::new());
    }
    if regex {
        editor.regex_find_all(pattern).map_err(|e| e.to_string())
    } else {
        Ok(editor.find_all(pattern, options))
    }
}

/// Index of the match after (`forward`) or before the current one,
/// wrapping around. `current` is the index highlighted last; when it
/// is `None`, `primary` (the editor's primary selection) anchors the
/// search: the first match starting at/after its end (forward), or
/// the last match ending at/before its start (backward).
pub fn stepped_index(
    matches: &[Range<usize>],
    current: Option<usize>,
    primary: Option<Selection>,
    forward: bool,
) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    if let Some(cur) = current.filter(|&c| c < matches.len()) {
        let next = if forward {
            (cur + 1) % matches.len()
        } else {
            (cur + matches.len() - 1) % matches.len()
        };
        return Some(next);
    }
    let primary_range = primary.map_or(0..0, |s| s.range());
    if forward {
        matches
            .iter()
            .position(|m| m.start >= primary_range.end && *m != primary_range)
            .or_else(|| matches.iter().position(|m| *m != primary_range))
    } else {
        matches
            .iter()
            .rposition(|m| m.end <= primary_range.start && *m != primary_range)
            .or_else(|| matches.iter().rposition(|m| *m != primary_range))
    }
}

/// The find & replace bar: open/closed, the two fields, the option
/// toggles, and the live match list for the active editor.
#[derive(Debug, Clone)]
pub struct FindBarState {
    open: bool,
    replace_visible: bool,
    focus: FindFocus,
    find: LineInput,
    replace: LineInput,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    matches: Vec<Range<usize>>,
    current: Option<usize>,
    error: Option<String>,
    message: Option<String>,
}

impl Default for FindBarState {
    fn default() -> Self {
        Self::default_fields()
    }
}

impl FindBarState {
    /// Creates a closed bar (plain find, case-insensitive, no regex).
    pub fn new() -> Self {
        Self::default()
    }

    fn default_fields() -> Self {
        Self {
            open: false,
            replace_visible: false,
            focus: FindFocus::Find,
            find: LineInput::new(),
            replace: LineInput::new(),
            case_sensitive: false,
            whole_word: false,
            regex: false,
            matches: Vec::new(),
            current: None,
            error: None,
            message: None,
        }
    }

    /// Whether the bar is currently shown.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the replace row is shown.
    pub fn replace_visible(&self) -> bool {
        self.replace_visible && self.open
    }

    /// The field with keyboard focus.
    pub fn focus(&self) -> FindFocus {
        self.focus
    }

    /// The find field.
    pub fn find_input(&self) -> &LineInput {
        &self.find
    }

    /// The replace field.
    pub fn replace_input(&self) -> &LineInput {
        &self.replace
    }

    /// The input that receives typed text.
    pub fn focused_input(&self) -> &LineInput {
        match self.focus {
            FindFocus::Find => &self.find,
            FindFocus::Replace => &self.replace,
        }
    }

    /// Places the focused field's caret (mouse click in the field).
    pub fn set_focused_caret(&mut self, at: usize) {
        self.focused_input_mut().set_caret(at);
    }

    /// Sets the focused field's selection (mouse drag in the field).
    pub fn set_focused_selection(&mut self, anchor: usize, head: usize) {
        self.focused_input_mut().set_selection(anchor, head);
    }

    fn focused_input_mut(&mut self) -> &mut LineInput {
        match self.focus {
            FindFocus::Find => &mut self.find,
            FindFocus::Replace => &mut self.replace,
        }
    }

    /// The find text.
    pub fn find_text(&self) -> &str {
        self.find.text()
    }

    /// The replace text.
    pub fn replace_text(&self) -> &str {
        self.replace.text()
    }

    /// Plain-find options for the current toggles (regex mode ignores
    /// these in editor-core).
    pub fn options(&self) -> FindOptions {
        FindOptions {
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
        }
    }

    /// Whether case-sensitive matching is on.
    pub fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    /// Whether whole-word matching is on.
    pub fn whole_word(&self) -> bool {
        self.whole_word
    }

    /// Whether regex (fancy-regex) matching is on.
    pub fn is_regex(&self) -> bool {
        self.regex
    }

    /// Live matches in the active editor (char ranges, left to right).
    pub fn matches(&self) -> &[Range<usize>] {
        &self.matches
    }

    /// Index of the currently highlighted match, if any.
    pub fn current_index(&self) -> Option<usize> {
        self.current
    }

    /// The currently highlighted match range, if any.
    pub fn current_match(&self) -> Option<Range<usize>> {
        self.current.and_then(|i| self.matches.get(i).cloned())
    }

    /// The regex error to show non-fatally, if the pattern is invalid.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// A transient status message (e.g. the replace-all count).
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Sets the transient status message.
    pub fn set_message(&mut self, message: Option<String>) {
        self.message = message;
    }

    /// Opens the bar on the find field (`Cmd+F`), selecting the
    /// existing find text for quick retyping (Sublime-style). The
    /// replace row keeps whatever visibility it had.
    pub fn open_find(&mut self) {
        self.open = true;
        self.focus = FindFocus::Find;
        self.find.select_all();
        self.message = None;
    }

    /// Replaces the find field's text (Cmd+F seeding from the
    /// editor selection), selecting it all for quick retyping.
    pub fn set_find_text(&mut self, text: &str) {
        self.find.set_text(text);
        self.find.select_all();
    }

    /// `Cmd+Alt+F`: opens the bar if closed (focus moves to the
    /// replace field), hides the replace row if it is showing, or
    /// shows it and focuses the replace field.
    pub fn toggle_replace(&mut self) {
        if !self.open {
            self.open = true;
            self.replace_visible = true;
            self.focus = FindFocus::Replace;
            self.replace.select_all();
        } else if self.replace_visible {
            self.replace_visible = false;
            self.focus = FindFocus::Find;
        } else {
            self.replace_visible = true;
            self.focus = FindFocus::Replace;
        }
        self.message = None;
    }

    /// Closes the bar (Esc); keyboard focus returns to the editor.
    /// Field contents and toggles are kept for the next open; the
    /// editor selection is left where the search put it.
    pub fn close(&mut self) {
        self.open = false;
        self.focus = FindFocus::Find;
        self.message = None;
    }

    /// Flips case-sensitive matching (`Cmd+Alt+C` / the `[Aa]` hint).
    pub fn toggle_case(&mut self) {
        self.case_sensitive = !self.case_sensitive;
        self.message = None;
    }

    /// Flips whole-word matching (`Cmd+Alt+W` / the `[W]` hint).
    pub fn toggle_whole_word(&mut self) {
        self.whole_word = !self.whole_word;
        self.message = None;
    }

    /// Flips regex mode (`Cmd+Alt+R` / the `.*` hint). Case and
    /// whole-word toggles are ignored by the regex engine.
    pub fn toggle_regex(&mut self) {
        self.regex = !self.regex;
        self.message = None;
    }

    /// Gives keyboard focus to a field (mouse click). The replace
    /// field can only take focus while its row is visible.
    pub fn focus_field(&mut self, focus: FindFocus) {
        if focus == FindFocus::Replace && !self.replace_visible {
            return;
        }
        self.focus = focus;
    }

    /// Recomputes the live match list from `editor` (after typing in
    /// the bar, a toggle flip, or an editor text change). An invalid
    /// regex lands in `error` with an empty match list. The current
    /// index follows the editor's primary selection when it selects
    /// a match, stays while valid, and otherwise clears.
    pub fn refresh_matches(&mut self, editor: &Editor) {
        match compute_matches(editor, self.find_text(), &self.options(), self.regex) {
            Ok(matches) => {
                self.matches = matches;
                self.error = None;
            }
            Err(message) => {
                self.matches = Vec::new();
                self.error = Some(message);
            }
        }
        let primary = editor.primary_selection();
        self.current = primary
            .and_then(|sel| {
                self.matches
                    .iter()
                    .position(|m| *m == sel.range() && !sel.is_caret())
            })
            .or_else(|| self.current.filter(|&i| i < self.matches.len()));
        if self.matches.is_empty() {
            self.current = None;
        }
    }

    /// Re-syncs the current index to the editor's primary selection
    /// without recomputing matches (caret movement while searching).
    pub fn sync_current_to_selection(&mut self, editor: &Editor) {
        if let Some(sel) = editor.primary_selection() {
            if !sel.is_caret() {
                if let Some(idx) = self.matches.iter().position(|m| *m == sel.range()) {
                    self.current = Some(idx);
                    return;
                }
            }
        }
        if self.current.is_some_and(|i| i >= self.matches.len()) {
            self.current = None;
        }
    }

    /// Advances the highlighted match one step (wrapping) and returns
    /// its range; `None` when there are no matches. Call only after
    /// [`FindBarState::refresh_matches`].
    pub fn advance(&mut self, editor: &Editor, forward: bool) -> Option<Range<usize>> {
        let idx = stepped_index(
            &self.matches,
            self.current,
            editor.primary_selection(),
            forward,
        )?;
        self.current = Some(idx);
        self.matches.get(idx).cloned()
    }

    /// Handles a mouse click on a bar part. Field clicks only move
    /// focus here (App places the caret from the x position).
    pub fn handle_click(&mut self, target: BarClickTarget) -> OverlayAction {
        match target {
            BarClickTarget::FindField => {
                self.focus_field(FindFocus::Find);
                OverlayAction::FocusChanged
            }
            BarClickTarget::ReplaceField => {
                self.focus_field(FindFocus::Replace);
                OverlayAction::FocusChanged
            }
            BarClickTarget::ToggleCase => {
                self.toggle_case();
                OverlayAction::Toggled
            }
            BarClickTarget::ToggleWholeWord => {
                self.toggle_whole_word();
                OverlayAction::Toggled
            }
            BarClickTarget::ToggleRegex => {
                self.toggle_regex();
                OverlayAction::Toggled
            }
            BarClickTarget::PreviousButton => OverlayAction::PreviousMatch,
            BarClickTarget::NextButton => OverlayAction::NextMatch,
            BarClickTarget::SelectAllButton => OverlayAction::SelectAllOccurrences,
            BarClickTarget::ReplaceAllButton => {
                if self.replace_visible {
                    OverlayAction::ReplaceAll
                } else {
                    OverlayAction::Consumed
                }
            }
        }
    }

    /// Inserts committed IME text into the focused field. Returns
    /// whether the text changed (App then refreshes matches).
    pub fn insert_focused_text(&mut self, text: &str) -> bool {
        if !self.open {
            return false;
        }
        let before = self.focused_input().text().to_string();
        self.focused_input_mut().insert_str(text);
        let changed = self.focused_input().text() != before;
        if changed {
            self.message = None;
        }
        changed
    }

    /// Routes one key press while the bar is open. Bindings:
    /// Enter next, Shift+Enter previous, Alt+Enter select all
    /// occurrences, Cmd+Alt+Enter replace all (replace row shown),
    /// Esc close, Tab switch fields, Cmd+F focus find, Cmd+Alt+F
    /// toggle the replace row, Cmd+Alt+C/W/R the case / whole-word /
    /// regex toggles, Cmd+A select all in the focused field. Plain
    /// editing keys act on the focused field. Anything else is
    /// `Unhandled` so App can fall through to the editor handling
    /// (undo, save, arrow-up/down in the text, ...).
    pub fn handle_key(&mut self, chord: &KeyChord) -> OverlayAction {
        if !self.open {
            return OverlayAction::Unhandled;
        }
        let extend = chord.shift;
        match chord.key {
            KeyKind::Escape if !chord.cmd && !chord.ctrl && !chord.alt => {
                self.close();
                OverlayAction::Closed
            }
            KeyKind::Enter => {
                if chord.cmd && chord.alt && !chord.ctrl {
                    if self.replace_visible {
                        OverlayAction::ReplaceAll
                    } else {
                        OverlayAction::Consumed
                    }
                } else if chord.alt && !chord.cmd && !chord.ctrl {
                    OverlayAction::SelectAllOccurrences
                } else if !chord.cmd && !chord.alt && !chord.ctrl {
                    if chord.shift {
                        OverlayAction::PreviousMatch
                    } else {
                        OverlayAction::NextMatch
                    }
                } else {
                    OverlayAction::Consumed
                }
            }
            KeyKind::Tab if !chord.cmd && !chord.ctrl && !chord.alt => {
                if self.replace_visible {
                    self.focus = match self.focus {
                        FindFocus::Find => FindFocus::Replace,
                        FindFocus::Replace => FindFocus::Find,
                    };
                    OverlayAction::FocusChanged
                } else {
                    OverlayAction::Consumed
                }
            }
            KeyKind::Backspace => {
                if chord.cmd && !chord.alt && !chord.ctrl {
                    self.focused_input_mut().delete_to_start();
                    self.message = None;
                    OverlayAction::TextChanged
                } else if chord.alt && !chord.cmd && !chord.ctrl {
                    self.focused_input_mut().delete_word_backward();
                    self.message = None;
                    OverlayAction::TextChanged
                } else if !chord.cmd && !chord.alt && !chord.ctrl {
                    self.focused_input_mut().backspace();
                    self.message = None;
                    OverlayAction::TextChanged
                } else {
                    OverlayAction::Consumed
                }
            }
            KeyKind::Delete => {
                if !chord.cmd && !chord.alt && !chord.ctrl {
                    self.focused_input_mut().delete_forward();
                    self.message = None;
                    OverlayAction::TextChanged
                } else {
                    OverlayAction::Consumed
                }
            }
            KeyKind::ArrowLeft => {
                if chord.alt && !chord.cmd && !chord.ctrl {
                    self.focused_input_mut().move_word_left(extend);
                } else if chord.cmd && !chord.alt && !chord.ctrl {
                    self.focused_input_mut().home(extend);
                } else if !chord.alt && !chord.ctrl {
                    self.focused_input_mut().move_left(extend);
                } else {
                    return OverlayAction::Consumed;
                }
                OverlayAction::Consumed
            }
            KeyKind::ArrowRight => {
                if chord.alt && !chord.cmd && !chord.ctrl {
                    self.focused_input_mut().move_word_right(extend);
                } else if chord.cmd && !chord.alt && !chord.ctrl {
                    self.focused_input_mut().end(extend);
                } else if !chord.alt && !chord.ctrl {
                    self.focused_input_mut().move_right(extend);
                } else {
                    return OverlayAction::Consumed;
                }
                OverlayAction::Consumed
            }
            KeyKind::Home => {
                self.focused_input_mut().home(extend);
                OverlayAction::Consumed
            }
            KeyKind::End => {
                self.focused_input_mut().end(extend);
                OverlayAction::Consumed
            }
            KeyKind::Character(c) => self.handle_character(chord, c),
            _ => OverlayAction::Unhandled,
        }
    }

    fn handle_character(&mut self, chord: &KeyChord, c: char) -> OverlayAction {
        if chord.cmd && chord.alt && !chord.ctrl {
            match c.to_ascii_lowercase() {
                'f' => {
                    self.toggle_replace();
                    OverlayAction::FocusChanged
                }
                'c' => {
                    self.toggle_case();
                    OverlayAction::Toggled
                }
                'w' => {
                    self.toggle_whole_word();
                    OverlayAction::Toggled
                }
                'r' => {
                    self.toggle_regex();
                    OverlayAction::Toggled
                }
                _ => OverlayAction::Consumed,
            }
        } else if chord.cmd && !chord.alt && !chord.ctrl {
            match c.to_ascii_lowercase() {
                'a' => {
                    self.focused_input_mut().select_all();
                    OverlayAction::Consumed
                }
                'f' => {
                    self.focus = FindFocus::Find;
                    self.find.select_all();
                    OverlayAction::FocusChanged
                }
                // Undo/save/copy/paste/quit/... stay editor commands
                // while the bar is open (App falls through).
                _ => OverlayAction::Unhandled,
            }
        } else if chord.ctrl && !chord.cmd && !chord.alt {
            match c.to_ascii_lowercase() {
                'a' => {
                    self.focused_input_mut().home(chord.shift);
                    OverlayAction::Consumed
                }
                'e' => {
                    self.focused_input_mut().end(chord.shift);
                    OverlayAction::Consumed
                }
                _ => OverlayAction::Unhandled,
            }
        } else if chord.alt {
            // Alt+letter text never lands in the editor from the bar:
            // leave the key to App's editor fall-through (word moves).
            OverlayAction::Unhandled
        } else {
            let mut buf = [0u8; 4];
            self.focused_input_mut().insert_str(c.encode_utf8(&mut buf));
            self.message = None;
            OverlayAction::TextChanged
        }
    }
}

// ---------------------------------------------------------------------
// Occurrence selections (Cmd+D, Cmd+K Cmd+D, Cmd+Shift+L)
// ---------------------------------------------------------------------

/// The first occurrence in `matches` (in wrap-around order starting
/// at `after_end`) whose range is not in `existing`. Pure helper.
pub fn next_unselected_match(
    matches: &[Range<usize>],
    existing: &[Range<usize>],
    after_end: usize,
) -> Option<Range<usize>> {
    let is_free = |m: &Range<usize>| !existing.contains(m);
    matches
        .iter()
        .find(|m| m.start >= after_end && is_free(m))
        .or_else(|| matches.iter().find(|m| is_free(m)))
        .cloned()
}

/// Expands a caret primary selection to its word in place. Returns
/// the expanded range, or `None` when the word at the caret is empty
/// (caret on whitespace/punctuation with no adjacent word char).
fn expand_primary_caret(editor: &mut Editor) -> Option<Range<usize>> {
    let sel = editor.primary_selection()?;
    if !sel.is_caret() {
        return Some(sel.range());
    }
    let range = editor.buffer().word_range_at(sel.head);
    if range.is_empty() {
        return None;
    }
    let primary_idx = editor.selections().primary_index().unwrap_or(0);
    let mut sels: Vec<Selection> = editor.selections().selections().to_vec();
    if let Some(slot) = sels.get_mut(primary_idx) {
        *slot = Selection::new(range.start, range.end);
    }
    editor.set_selections(SelectionSet::from_selections_with_primary(
        sels,
        primary_idx,
    ));
    Some(range)
}

/// `Cmd+D`: adds the next occurrence of the primary selection's text.
///
/// A caret primary is first expanded to its word (no-op when the
/// caret touches no word). Occurrences are exact, case-sensitive
/// substring matches of the primary's text; the search starts after
/// the primary and wraps around, skipping ranges already selected.
/// The new selection becomes primary. Returns whether the selection
/// set changed (expansion alone counts).
pub fn add_next_occurrence(editor: &mut Editor) -> bool {
    let before = editor.selections().clone();
    let Some(target) = expand_primary_caret(editor) else {
        return false;
    };
    if target.is_empty() {
        return false;
    }
    let text = editor.buffer().slice(target.clone());
    let options = FindOptions {
        case_sensitive: true,
        whole_word: false,
    };
    let matches = editor.buffer().find_all(&text, &options);
    let existing: Vec<Range<usize>> = editor
        .selections()
        .selections()
        .iter()
        .map(|s| s.range())
        .collect();
    let Some(next) = next_unselected_match(&matches, &existing, target.end) else {
        // Nothing to add, but a caret expansion may already have changed
        // the set; report that honestly.
        return *editor.selections() != before;
    };
    let primary_idx = editor.selections().selections().len();
    let mut sels: Vec<Selection> = editor.selections().selections().to_vec();
    sels.push(Selection::new(next.start, next.end));
    editor.set_selections(SelectionSet::from_selections_with_primary(
        sels,
        primary_idx,
    ));
    *editor.selections() != before
}

/// `Cmd+K, Cmd+D`: skips the primary occurrence and selects the next
/// one instead. A caret primary is expanded to its word first (then
/// skipped). When no other occurrence exists the selections are left
/// unchanged (beyond any caret expansion). Returns whether the set
/// changed.
pub fn skip_occurrence(editor: &mut Editor) -> bool {
    let before = editor.selections().clone();
    let Some(target) = expand_primary_caret(editor) else {
        return false;
    };
    if target.is_empty() {
        return false;
    }
    let text = editor.buffer().slice(target.clone());
    let options = FindOptions {
        case_sensitive: true,
        whole_word: false,
    };
    let matches = editor.buffer().find_all(&text, &options);
    let primary_idx = editor.selections().primary_index().unwrap_or(0);
    let others: Vec<Range<usize>> = editor
        .selections()
        .selections()
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != primary_idx)
        .map(|(_, s)| s.range())
        .collect();
    let Some(next) = next_unselected_match(&matches, &others, target.end) else {
        return *editor.selections() != before;
    };
    if next == target {
        return *editor.selections() != before;
    }
    let mut sels: Vec<Selection> = editor
        .selections()
        .selections()
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != primary_idx)
        .map(|s| *s.1)
        .collect();
    let new_idx = sels.len();
    sels.push(Selection::new(next.start, next.end));
    editor.set_selections(SelectionSet::from_selections_with_primary(sels, new_idx));
    *editor.selections() != before
}

/// Lines touched by one selection: a non-caret selection ending at
/// column 0 does not touch that last line (editor-core convention).
fn selection_lines(buffer: &editor_core::Buffer, sel: Selection) -> Vec<usize> {
    let start_line = buffer.char_to_line(sel.start());
    let mut end_line = buffer.char_to_line(sel.end());
    if sel.end() > sel.start() && buffer.char_to_line_col(sel.end()).1 == 0 {
        end_line = end_line.saturating_sub(1);
    }
    (start_line..=end_line).collect()
}

/// `Cmd+Shift+L`: splits every selection into one selection per line
/// it touches. Each line's selection covers the original selection's
/// portion of that line's content; a portion empty on a blank line
/// becomes a caret at the line's content start. Carets stay carets
/// (their single line). Direction is preserved per portion. Returns
/// whether the selection set changed.
pub fn split_selections_into_lines(editor: &mut Editor) -> bool {
    let before = editor.selections().clone();
    let buffer = editor.buffer().clone();
    let primary_input = before.primary_index().unwrap_or(0);
    let mut expanded: Vec<Selection> = Vec::new();
    let mut primary_expanded = 0usize;
    for (idx, sel) in before.selections().iter().enumerate() {
        if idx == primary_input {
            primary_expanded = expanded.len();
        }
        if sel.is_caret() {
            expanded.push(*sel);
            continue;
        }
        let forward = sel.is_forward();
        for line in selection_lines(&buffer, *sel) {
            let content = buffer.line_content_range(line);
            let start = sel.start().max(content.start);
            let end = sel.end().min(content.end);
            let portion = if start >= end {
                Selection::caret(content.start)
            } else if forward {
                Selection::new(start, end)
            } else {
                Selection::new(end, start)
            };
            expanded.push(portion);
        }
        if expanded.is_empty() {
            expanded.push(*sel);
        }
    }
    if expanded.is_empty() {
        return false;
    }
    editor.set_selections(SelectionSet::from_selections_with_primary(
        expanded,
        primary_expanded,
    ));
    *editor.selections() != before
}

/// Selects every range in `matches` as multiple selections (the
/// Alt+Enter find-bar action, plain or regex). The last match becomes
/// primary. Returns whether anything was selected.
pub fn select_all_matches(editor: &mut Editor, matches: &[Range<usize>]) -> bool {
    if matches.is_empty() {
        return false;
    }
    let sels: Vec<Selection> = matches
        .iter()
        .map(|m| Selection::new(m.start, m.end))
        .collect();
    editor.set_selections(SelectionSet::from_selections(sels));
    true
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    fn ranges(editor: &Editor) -> Vec<Range<usize>> {
        editor
            .selections()
            .selections()
            .iter()
            .map(|s| s.range())
            .collect()
    }

    fn chord(key: KeyKind) -> KeyChord {
        KeyChord::new(key)
    }

    fn cmd_key(c: char) -> KeyChord {
        chord(KeyKind::Character(c)).with_cmd()
    }

    fn type_text(bar: &mut FindBarState, text: &str) {
        for c in text.chars() {
            assert_eq!(
                bar.handle_key(&chord(KeyKind::Character(c))),
                OverlayAction::TextChanged
            );
        }
    }

    // -- LineInput ----------------------------------------------------

    #[test]
    fn line_input_insert_replace_and_caret_moves() {
        let mut input = LineInput::new();
        input.insert_str("hello");
        input.insert_str("!");
        assert_eq!(input.text(), "hello!");
        assert_eq!(input.caret(), 6);
        input.move_left(false);
        input.insert_str("?");
        assert_eq!(input.text(), "hello?!");
        input.home(false);
        assert_eq!(input.caret(), 0);
        input.move_right(false);
        assert_eq!(input.caret(), 1);
        input.end(false);
        assert_eq!(input.caret(), 7);
        // Selection replacement.
        input.select_all();
        assert_eq!(input.selection_range(), 0..7);
        input.insert_str("bye");
        assert_eq!(input.text(), "bye");
        assert_eq!(input.caret(), 3);
        assert!(input.selection_range().is_empty());
    }

    #[test]
    fn line_input_backspace_delete_and_word_ops() {
        let mut input = LineInput::new();
        input.set_text("foo bar baz");
        input.backspace();
        assert_eq!(input.text(), "foo bar ba");
        input.delete_word_backward();
        assert_eq!(input.text(), "foo bar ");
        input.delete_word_backward();
        assert_eq!(input.text(), "foo ");
        input.home(false);
        input.delete_forward();
        assert_eq!(input.text(), "oo ");
        input.set_caret(3);
        input.delete_to_start();
        assert_eq!(input.text(), "");
        input.backspace();
        assert_eq!(input.text(), "");
    }

    #[test]
    fn line_input_selection_collapse_and_extend() {
        let mut input = LineInput::new();
        input.set_text("abcd");
        input.select_all();
        input.move_left(false);
        assert_eq!(input.caret(), 0, "left collapses to selection start");
        input.select_all();
        input.move_right(false);
        assert_eq!(input.caret(), 4, "right collapses to selection end");
        input.home(false);
        input.move_right(true);
        input.move_right(true);
        assert_eq!(input.selection_range(), 0..2);
        input.move_word_right(false);
        assert_eq!(input.caret(), 4);
    }

    #[test]
    fn line_input_set_selection_clamps_and_orders() {
        let mut input = LineInput::new();
        input.set_text("abcd");
        input.set_selection(1, 3);
        assert_eq!(input.selection_range(), 1..3);
        assert_eq!(input.anchor(), 1);
        assert_eq!(input.caret(), 3);
        // Backwards drag: anchor stays, head moves left.
        input.set_selection(3, 1);
        assert_eq!(input.selection_range(), 1..3);
        assert_eq!(input.anchor(), 3);
        assert_eq!(input.caret(), 1);
        // Out-of-range indices clamp to the text length.
        input.set_selection(0, 99);
        assert_eq!(input.selection_range(), 0..4);
        input.set_selection(99, 99);
        assert_eq!(input.selection_range(), 4..4);
    }

    #[test]
    fn line_input_handles_unicode_by_chars() {
        let mut input = LineInput::new();
        input.insert_str("éllo");
        assert_eq!(input.caret(), 4);
        input.move_left(false);
        input.insert_str("ß");
        assert_eq!(input.text(), "éllßo");
        assert_eq!(input.caret(), 4);
        input.backspace();
        assert_eq!(input.text(), "éllo");
    }

    #[test]
    fn field_window_keeps_caret_visible() {
        assert_eq!(field_window("abc", 1, 10), 0..3);
        assert_eq!(field_window("abcdefghij", 0, 4), 0..4);
        assert_eq!(field_window("abcdefghij", 9, 4), 6..10);
        assert_eq!(field_window("abcdefghij", 5, 4), 2..6);
        assert_eq!(field_window("abcdefghij", 5, 0), 0..10);
    }

    // -- ChordTracker -------------------------------------------------

    #[test]
    fn chord_cmd_k_then_cmd_d_skips() {
        let mut tracker = ChordTracker::new();
        assert_eq!(tracker.on_editor_key(&cmd_key('k')), ChordStep::Pending);
        assert!(tracker.is_pending());
        assert_eq!(
            tracker.on_editor_key(&cmd_key('d')),
            ChordStep::SkipOccurrence
        );
        assert!(!tracker.is_pending());
    }

    #[test]
    fn chord_incomplete_clears_and_shift_d_does_not_complete() {
        let mut tracker = ChordTracker::new();
        tracker.on_editor_key(&cmd_key('k'));
        // Some other key: prefix drops, key processes normally.
        assert_eq!(tracker.on_editor_key(&cmd_key('s')), ChordStep::Normal);
        assert!(!tracker.is_pending());
        // Cmd+Shift+D is duplicate-line, never a chord completion.
        tracker.on_editor_key(&cmd_key('k'));
        let shift_d = chord(KeyKind::Character('d')).with_cmd().with_shift();
        assert_eq!(tracker.on_editor_key(&shift_d), ChordStep::Normal);
        // Cmd+Shift+K does not arm the chord.
        let shift_k = chord(KeyKind::Character('k')).with_cmd().with_shift();
        assert_eq!(tracker.on_editor_key(&shift_k), ChordStep::Normal);
        assert!(!tracker.is_pending());
    }

    // -- FindBarState transitions -------------------------------------

    #[test]
    fn bar_open_close_and_cmd_a_scope() {
        let mut bar = FindBarState::new();
        assert!(!bar.is_open());
        assert_eq!(
            bar.handle_key(&cmd_key('a')),
            OverlayAction::Unhandled,
            "closed bar handles nothing"
        );
        bar.open_find();
        assert!(bar.is_open());
        bar.find.set_text("find-me");
        bar.replace.set_text("rep");
        // Cmd+A selects only the focused (find) field.
        assert_eq!(bar.handle_key(&cmd_key('a')), OverlayAction::Consumed);
        assert!(bar.find_input().is_all_selected());
        assert!(!bar.replace_input().is_all_selected());
        let action = bar.handle_key(&chord(KeyKind::Escape));
        assert_eq!(action, OverlayAction::Closed);
        assert!(!bar.is_open());
        assert_eq!(bar.focus(), FindFocus::Find);
    }

    #[test]
    fn bar_replace_row_toggle_and_tab_focus() {
        let mut bar = FindBarState::new();
        bar.toggle_replace();
        assert!(bar.is_open());
        assert!(bar.replace_visible());
        assert_eq!(bar.focus(), FindFocus::Replace);
        assert_eq!(
            bar.handle_key(&chord(KeyKind::Tab)),
            OverlayAction::FocusChanged
        );
        assert_eq!(bar.focus(), FindFocus::Find);
        bar.toggle_replace();
        assert!(bar.is_open());
        assert!(!bar.replace_visible());
        assert_eq!(bar.focus(), FindFocus::Find);
        // Cmd+Alt+F via handle_key reopens the row onto Replace.
        let action = bar.handle_key(&chord(KeyKind::Character('f')).with_cmd().with_alt());
        assert_eq!(action, OverlayAction::FocusChanged);
        assert!(bar.replace_visible());
        assert_eq!(bar.focus(), FindFocus::Replace);
    }

    #[test]
    fn bar_toggle_keys_flip_options() {
        let mut bar = FindBarState::new();
        bar.open_find();
        for (key, expected) in [('c', "case"), ('w', "word"), ('r', "regex")] {
            let action = bar.handle_key(&chord(KeyKind::Character(key)).with_cmd().with_alt());
            assert_eq!(action, OverlayAction::Toggled, "{key}");
            match expected {
                "case" => assert!(bar.case_sensitive()),
                "word" => assert!(bar.whole_word()),
                _ => assert!(bar.is_regex()),
            }
        }
    }

    #[test]
    fn bar_enter_keys_map_to_actions() {
        let mut bar = FindBarState::new();
        bar.open_find();
        assert_eq!(
            bar.handle_key(&chord(KeyKind::Enter)),
            OverlayAction::NextMatch
        );
        assert_eq!(
            bar.handle_key(&chord(KeyKind::Enter).with_shift()),
            OverlayAction::PreviousMatch
        );
        assert_eq!(
            bar.handle_key(&chord(KeyKind::Enter).with_alt()),
            OverlayAction::SelectAllOccurrences
        );
        // Replace-all needs the replace row.
        assert_eq!(
            bar.handle_key(&chord(KeyKind::Enter).with_cmd().with_alt()),
            OverlayAction::Consumed
        );
        bar.toggle_replace();
        assert_eq!(
            bar.handle_key(&chord(KeyKind::Enter).with_cmd().with_alt()),
            OverlayAction::ReplaceAll
        );
    }

    #[test]
    fn bar_typing_editing_and_field_isolation() {
        let mut bar = FindBarState::new();
        bar.open_find();
        type_text(&mut bar, "cat");
        assert_eq!(bar.find_text(), "cat");
        assert_eq!(
            bar.handle_key(&chord(KeyKind::Backspace)),
            OverlayAction::TextChanged
        );
        assert_eq!(bar.find_text(), "ca");
        assert_eq!(
            bar.handle_key(&chord(KeyKind::ArrowLeft)),
            OverlayAction::Consumed
        );
        assert_eq!(bar.find_input().caret(), 1);
        assert_eq!(
            bar.handle_key(&chord(KeyKind::Home)),
            OverlayAction::Consumed
        );
        assert_eq!(bar.find_input().caret(), 0);
        assert_eq!(
            bar.handle_key(&chord(KeyKind::End)),
            OverlayAction::Consumed
        );
        assert_eq!(bar.find_input().caret(), 2);
        // Reopened find re-selects existing text (Cmd+F behavior).
        bar.open_find();
        assert!(bar.find_input().is_all_selected());
        type_text(&mut bar, "dog");
        assert_eq!(bar.find_text(), "dog");
        // Unhandled editor commands fall through while open.
        assert_eq!(bar.handle_key(&cmd_key('z')), OverlayAction::Unhandled);
        assert_eq!(
            bar.handle_key(&chord(KeyKind::ArrowUp)),
            OverlayAction::Unhandled
        );
    }

    #[test]
    fn bar_live_matches_and_invalid_regex_is_nonfatal() {
        let editor = Editor::from_text("Cat cat CAT scatter");
        let mut bar = FindBarState::new();
        bar.open_find();
        type_text(&mut bar, "cat");
        bar.refresh_matches(&editor);
        assert_eq!(bar.matches().len(), 4, "case-insensitive by default");
        assert!(bar.error().is_none());
        bar.toggle_case();
        bar.refresh_matches(&editor);
        assert_eq!(
            bar.matches(),
            [4..7, 13..16].as_slice(),
            "case-sensitive substring also hits the 'cat' in 'scatter'"
        );
        bar.toggle_whole_word();
        bar.refresh_matches(&editor);
        assert_eq!(bar.matches(), [4..7].as_slice());
        bar.toggle_case();
        bar.refresh_matches(&editor);
        assert_eq!(
            bar.matches(),
            [0..3, 4..7, 8..11].as_slice(),
            "whole-word drops the 'cat' inside 'scatter'"
        );
        // Regex mode: pattern language changes, errors are data.
        bar.toggle_regex();
        bar.find.set_text("(");
        bar.refresh_matches(&editor);
        assert!(bar.matches().is_empty());
        assert!(bar.error().is_some(), "invalid regex reported, not fatal");
        bar.find.set_text(r"(?i)c.t");
        bar.refresh_matches(&editor);
        assert!(bar.error().is_none());
        assert_eq!(bar.matches().len(), 4, "regex honors inline (?i) flag");
    }

    #[test]
    fn bar_next_previous_wraps_and_follows_selection() {
        let mut editor = Editor::from_text("a a a");
        let mut bar = FindBarState::new();
        bar.open_find();
        type_text(&mut bar, "a");
        bar.refresh_matches(&editor);
        // Caret at 0: next lands on the first match at/after the caret end.
        let first = bar.advance(&editor, true).expect("match");
        assert_eq!(first, 0..1);
        editor.set_selection(Selection::new(first.start, first.end));
        bar.sync_current_to_selection(&editor);
        assert_eq!(bar.current_match(), Some(0..1));
        let second = bar.advance(&editor, true).expect("match");
        assert_eq!(second, 2..3);
        editor.set_selection(Selection::new(second.start, second.end));
        bar.sync_current_to_selection(&editor);
        let third = bar.advance(&editor, true).expect("match");
        assert_eq!(third, 4..5);
        editor.set_selection(Selection::new(third.start, third.end));
        bar.sync_current_to_selection(&editor);
        let wrapped = bar.advance(&editor, true).expect("match");
        assert_eq!(wrapped, 0..1, "next wraps to the first match");
        let back = bar.advance(&editor, false).expect("match");
        assert_eq!(back, 4..5, "previous wraps to the last match");
        // No matches: advance is None, never panics.
        bar.find.set_text("zzz");
        bar.refresh_matches(&editor);
        assert_eq!(bar.advance(&editor, true), None);
        assert_eq!(bar.advance(&editor, false), None);
    }

    #[test]
    fn stepped_index_anchors_on_primary_when_no_current() {
        let matches = [0..1, 2..3, 4..5];
        let fwd = stepped_index(&matches, None, Some(Selection::caret(3)), true);
        assert_eq!(fwd, Some(2));
        let back = stepped_index(&matches, None, Some(Selection::caret(3)), false);
        assert_eq!(back, Some(1));
        assert_eq!(stepped_index(&[], None, None, true), None);
    }

    // -- Occurrence selections -----------------------------------------

    #[test]
    fn add_next_expands_caret_to_word_then_adds_and_wraps() {
        let mut editor = Editor::from_text("foo bar foo baz foo");
        editor.set_selection(Selection::caret(1)); // inside first "foo"
        assert!(add_next_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [0..3, 8..11]);
        assert_eq!(
            editor.primary_selection().map(|s| s.range()),
            Some(8..11),
            "new occurrence becomes primary"
        );
        assert!(add_next_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [0..3, 8..11, 16..19]);
        assert!(
            !add_next_occurrence(&mut editor),
            "all occurrences selected: nothing changes"
        );
        assert_eq!(ranges(&editor), [0..3, 8..11, 16..19]);
    }

    #[test]
    fn add_next_wraps_around_from_last_occurrence() {
        let mut editor = Editor::from_text("foo bar foo");
        editor.set_selection(Selection::new(8, 11)); // last "foo"
        assert!(add_next_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [0..3, 8..11]);
    }

    #[test]
    fn add_next_no_word_at_caret_is_noop() {
        let mut editor = Editor::from_text("foo  bar");
        editor.set_selection(Selection::caret(4)); // second space
        assert!(!add_next_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [4..4]);
    }

    #[test]
    fn add_next_is_case_sensitive_and_uses_primary_text() {
        let mut editor = Editor::from_text("Foo foo FOO foo");
        editor.set_selection(Selection::new(4, 7)); // lowercase "foo"
        assert!(add_next_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [4..7, 12..15]);
    }

    #[test]
    fn add_next_expands_caret_at_word_end() {
        let mut editor = Editor::from_text("foo foo");
        editor.set_selection(Selection::caret(3)); // just after "foo"
        assert!(add_next_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [0..3, 4..7]);
    }

    #[test]
    fn skip_replaces_primary_with_next_occurrence() {
        let mut editor = Editor::from_text("foo bar foo baz foo");
        editor.set_selection(Selection::new(0, 3));
        assert!(skip_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [8..11]);
        assert!(skip_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [16..19]);
        assert!(skip_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [0..3], "skip wraps around");
    }

    #[test]
    fn skip_with_multiple_keeps_others_and_skips_primary() {
        let mut editor = Editor::from_text("foo foo foo foo");
        editor.set_selections(SelectionSet::from_selections(vec![
            Selection::new(0, 3),
            Selection::new(4, 7),
        ]));
        // from_selections makes the last input (4..7) primary.
        assert!(skip_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [0..3, 8..11]);
    }

    #[test]
    fn skip_only_occurrence_and_caret_cases() {
        let mut editor = Editor::from_text("foo bar baz");
        editor.set_selection(Selection::new(0, 3));
        assert!(!skip_occurrence(&mut editor), "nowhere to skip to");
        assert_eq!(ranges(&editor), [0..3]);
        // Caret expands, then skips that word when another exists.
        let mut editor = Editor::from_text("foo foo");
        editor.set_selection(Selection::caret(1));
        assert!(skip_occurrence(&mut editor));
        assert_eq!(ranges(&editor), [4..7]);
        // Caret with a unique word: expands and stays.
        let mut editor = Editor::from_text("foo bar");
        editor.set_selection(Selection::caret(5));
        assert!(skip_occurrence(&mut editor), "expansion itself is a change");
        assert_eq!(ranges(&editor), [4..7]);
    }

    #[test]
    fn split_into_lines_gives_one_selection_per_line() {
        let mut editor = Editor::from_text("one two\nthree four\nfive");
        // Select from inside line 0 to inside line 1.
        editor.set_selection(Selection::new(2, 15));
        assert!(split_selections_into_lines(&mut editor));
        assert_eq!(ranges(&editor), [2..7, 8..15]);
    }

    #[test]
    fn split_into_lines_excludes_line_start_endings_and_handles_carets() {
        let mut editor = Editor::from_text("one\ntwo\nthree");
        // 0..4 == "one\n": ends at line 1 start, touches only line 0, so
        // the split is that line's content portion (newline excluded).
        editor.set_selection(Selection::new(0, 4));
        assert!(split_selections_into_lines(&mut editor));
        assert_eq!(ranges(&editor), [0..3]);
        // A bare caret is already one-per-line.
        editor.set_selection(Selection::caret(5));
        assert!(!split_selections_into_lines(&mut editor));
        assert_eq!(ranges(&editor), [5..5]);
    }

    #[test]
    fn split_into_lines_blank_line_becomes_caret_and_direction_kept() {
        let mut editor = Editor::from_text("aa\n\nbb");
        // Reversed selection across all three lines.
        editor.set_selection(Selection::new(6, 0));
        assert!(split_selections_into_lines(&mut editor));
        let sels = editor.selections().selections();
        assert_eq!(sels.len(), 3);
        assert_eq!(sels[0], Selection::new(2, 0));
        assert_eq!(sels[1], Selection::caret(3), "blank line portion");
        assert_eq!(sels[2], Selection::new(6, 4));
    }

    #[test]
    fn select_all_matches_sets_every_occurrence() {
        let mut editor = Editor::from_text("x x");
        assert!(select_all_matches(&mut editor, &[0..1, 2..3]));
        assert_eq!(ranges(&editor), [0..1, 2..3]);
        assert!(!select_all_matches(&mut editor, &[]));
    }

    #[test]
    fn next_unselected_match_wraps_and_skips_existing() {
        let matches = [0..1, 2..3, 4..5];
        assert_eq!(next_unselected_match(&matches, &[0..1], 1), Some(2..3));
        assert_eq!(next_unselected_match(&matches, &[4..5], 5), Some(0..1));
        assert_eq!(
            next_unselected_match(&matches, &[0..1, 2..3, 4..5], 0),
            None
        );
    }
}

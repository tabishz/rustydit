//! Macros (Phase 4): record/playback of command + text-edit
//! sequences from the same registry the Command Palette uses.
//!
//! A macro is an ordered list of [`MacroStep`]s persisted to
//! `<data dir>/macro.json` (format also documented in README.md):
//!
//! ```json
//! {
//!   "steps": [
//!     { "type": "insert", "text": "hello" },
//!     { "type": "command", "id": "editor.duplicate_line" },
//!     { "type": "backspace", "count": 2 }
//!   ]
//! }
//! ```
//!
//! Recording hooks (in `app.rs`, kept minimal at the existing
//! choke points):
//!
//! - Every [`crate::commands::CommandAction`] dispatched through
//!   `dispatch_command` is recorded as a `command` step — except
//!   the macro-control commands themselves (Record / Stop / Play /
//!   Insert Snippet…), and except while a macro is playing back.
//!   Edits made *inside* a dispatched command are not recorded
//!   separately (the command step replays them).
//! - Text edits that reach the editor outside a dispatched
//!   command (typing, paste, IME commits, Backspace/Delete,
//!   Enter, indent, keyboard undo/redo) are diffed old-vs-new
//!   text at that boundary and recorded as `insert` /
//!   `backspace` steps. A replacement records as backspace +
//!   insert.
//!
//! Not recorded (honest gaps): caret/selection movement (arrows,
//! Home/End, mouse clicks/drags), tab switches except through
//! the recorded commands that cause them, typing inside
//! find/picker/panel fields, snippet field tabbing, and save
//! via the keyboard shortcut (no text change; the palette/menu
//! Save command *is* recorded). Multi-cursor edits are diffed
//! as one whole-buffer change, so replay reproduces them only
//! approximately at a single caret.
//!
//! This module is pure: step representation, the recorder state
//! machine, persistence, and playback onto a bare
//! [`editor_core::Editor`] (for the editor-local command subset)
//! are unit tested here; `app.rs` re-dispatches steps through
//! the live UI paths for full command coverage.

use std::path::{Path, PathBuf};

use editor_core::Editor;
use serde::{Deserialize, Serialize};

/// One recorded step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MacroStep {
    /// A `commands.rs` registry dispatch, by stable command id.
    Command {
        /// e.g. `"editor.duplicate_line"`.
        id: String,
    },
    /// Insert text at the caret(s) (typing/paste/IME commit).
    Insert {
        /// The inserted text.
        text: String,
    },
    /// Delete `count` chars backward (Backspace key presses).
    Backspace {
        /// Number of chars.
        count: usize,
    },
}

/// The persisted macro (`macro.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Macro {
    /// Ordered steps.
    pub steps: Vec<MacroStep>,
}

impl Macro {
    /// Path of the macro file inside a data directory.
    pub fn path_in(data_dir: &Path) -> PathBuf {
        data_dir.join("macro.json")
    }

    /// Loads the last recorded macro from
    /// `<data_dir>/macro.json`. A missing/unreadable/malformed
    /// file yields `None` (plus a notice for the malformed case);
    /// loading never panics.
    pub fn load(data_dir: Option<&Path>) -> (Option<Self>, Option<String>) {
        let Some(dir) = data_dir else {
            return (None, None);
        };
        let path = Self::path_in(dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Macro>(&text) {
                Ok(macro_) => (Some(macro_), None),
                Err(err) => (None, Some(format!("macro.json: {err} (macro ignored)"))),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (None, None),
            Err(err) => (None, Some(format!("macro.json: {err}"))),
        }
    }

    /// Atomically writes the macro to `<data_dir>/macro.json`
    /// (temp file + rename, like the live session).
    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        let path = Self::path_in(data_dir);
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// Whether any steps were recorded.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

/// The recording state machine. `app.rs` owns one; steps are
/// appended only while recording.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MacroRecorder {
    active: bool,
    steps: Vec<MacroStep>,
}

impl MacroRecorder {
    /// A stopped recorder with no steps.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether recording is currently on.
    pub fn is_recording(&self) -> bool {
        self.active
    }

    /// Steps captured so far in this recording.
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    /// Whether no steps have been captured yet.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Starts (or restarts) a recording, discarding any steps
    /// captured by an unfinished previous recording.
    pub fn start(&mut self) {
        self.active = true;
        self.steps.clear();
    }

    /// Appends a step when recording; a no-op otherwise.
    pub fn record(&mut self, step: MacroStep) {
        if self.active {
            self.steps.push(step);
        }
    }

    /// Stops recording and returns the captured macro. Returns
    /// `None` when recording was not active.
    pub fn stop(&mut self) -> Option<Macro> {
        if !self.active {
            return None;
        }
        self.active = false;
        Some(Macro {
            steps: std::mem::take(&mut self.steps),
        })
    }
}

/// Derives replayable steps from one text-diff edit (old text
/// before, new text after, char-based). Pure insertion →
/// [`MacroStep::Insert`]; pure deletion → [`MacroStep::Backspace`];
/// replacement → backspace then insert.
pub fn steps_for_text_diff(old: &str, new: &str) -> Vec<MacroStep> {
    let old_chars: Vec<char> = old.chars().collect();
    let new_chars: Vec<char> = new.chars().collect();
    let mut prefix = 0;
    while prefix < old_chars.len()
        && prefix < new_chars.len()
        && old_chars[prefix] == new_chars[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_chars.len() - prefix
        && suffix < new_chars.len() - prefix
        && old_chars[old_chars.len() - 1 - suffix] == new_chars[new_chars.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let removed = old_chars.len() - prefix - suffix;
    let inserted: String = new_chars[prefix..new_chars.len() - suffix].iter().collect();
    let mut steps = Vec::new();
    if removed > 0 {
        steps.push(MacroStep::Backspace { count: removed });
    }
    if !inserted.is_empty() {
        steps.push(MacroStep::Insert { text: inserted });
    }
    steps
}

/// Plays `steps` onto a bare editor-core [`Editor`], returning
/// how many steps were applied. `insert`/`backspace` steps apply
/// directly; `command` steps apply only when the command id maps
/// to an editor-local operation (line ops, sorts, case
/// transforms, undo/redo, select-all) — the full command set
/// needs the live UI and is replayed by `app.rs` through
/// `dispatch_command` instead. Unknown/unmappable commands are
/// skipped (not counted).
pub fn play_on_editor(editor: &mut Editor, steps: &[MacroStep]) -> usize {
    let mut applied = 0;
    for step in steps {
        let did = match step {
            MacroStep::Insert { text } => {
                editor.insert(text);
                true
            }
            MacroStep::Backspace { count } => {
                for _ in 0..*count {
                    editor.delete_backward();
                }
                true
            }
            MacroStep::Command { id } => play_editor_command(editor, id),
        };
        if did {
            applied += 1;
        }
    }
    applied
}

/// The editor-local subset of the command registry.
fn play_editor_command(editor: &mut Editor, id: &str) -> bool {
    match id {
        "editor.duplicate_line" => editor.duplicate_lines(),
        "editor.move_line_up" => editor.move_lines_up(),
        "editor.move_line_down" => editor.move_lines_down(),
        "editor.sort_ascending" => editor.sort_lines_ascending(),
        "editor.sort_descending" => editor.sort_lines_descending(),
        "editor.upper_case" => editor.to_uppercase(),
        "editor.lower_case" => editor.to_lowercase(),
        "editor.title_case" => editor.to_title_case(),
        "editor.snake_case" => editor.to_snake_case(),
        "editor.camel_case" => editor.to_camel_case(),
        "editor.kebab_case" => editor.to_kebab_case(),
        "editor.undo" => editor.undo(),
        "editor.redo" => editor.redo(),
        "editor.select_all" => {
            editor.select_all();
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorder_only_captures_between_start_and_stop() {
        let mut recorder = MacroRecorder::new();
        recorder.record(MacroStep::Insert {
            text: "early".into(),
        });
        assert_eq!(recorder.len(), 0);
        recorder.start();
        recorder.record(MacroStep::Insert { text: "hi".into() });
        recorder.record(MacroStep::Backspace { count: 1 });
        assert_eq!(recorder.len(), 2);
        let macro_ = recorder.stop().expect("was recording");
        assert_eq!(macro_.steps.len(), 2);
        assert!(!recorder.is_recording());
        // Stopping again is not an error, just nothing to take.
        assert!(recorder.stop().is_none());
        // A fresh start discards an unfinished recording.
        recorder.start();
        recorder.record(MacroStep::Insert { text: "x".into() });
        recorder.start();
        assert!(recorder.is_empty());
    }

    #[test]
    fn text_diff_becomes_insert_backspace_or_both() {
        assert_eq!(
            steps_for_text_diff("hello", "hello world"),
            [MacroStep::Insert {
                text: " world".into()
            }]
        );
        assert_eq!(
            steps_for_text_diff("hello world", "hello"),
            [MacroStep::Backspace { count: 6 }]
        );
        assert_eq!(
            steps_for_text_diff("abc", "axc"),
            [
                MacroStep::Backspace { count: 1 },
                MacroStep::Insert { text: "x".into() }
            ]
        );
        assert!(steps_for_text_diff("same", "same").is_empty());
    }

    #[test]
    fn macro_json_round_trips_and_loads() {
        let dir = std::env::temp_dir().join(format!("rustedit-macro-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (none, notice) = Macro::load(Some(&dir));
        assert!(none.is_none() && notice.is_none());

        let macro_ = Macro {
            steps: vec![
                MacroStep::Insert {
                    text: "hi\n".into(),
                },
                MacroStep::Command {
                    id: "editor.duplicate_line".into(),
                },
                MacroStep::Backspace { count: 2 },
            ],
        };
        macro_.save(&dir).unwrap();
        let (loaded, notice) = Macro::load(Some(&dir));
        assert_eq!(loaded, Some(macro_));
        assert!(notice.is_none());

        std::fs::write(Macro::path_in(&dir), "{broken").unwrap();
        let (loaded, notice) = Macro::load(Some(&dir));
        assert!(loaded.is_none());
        assert!(notice.unwrap().contains("macro.json"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playback_replays_a_scripted_sequence_on_a_fresh_editor() {
        // Build the sequence directly (as the recorder would):
        // type two lines, delete the last char with a backspace
        // step (caret is at the end), select all, uppercase.
        let steps = vec![
            MacroStep::Insert {
                text: "hello\nworld".into(),
            },
            MacroStep::Backspace { count: 1 },
            MacroStep::Command {
                id: "editor.select_all".into(),
            },
            MacroStep::Command {
                id: "editor.upper_case".into(),
            },
        ];
        let mut editor = Editor::new();
        let applied = play_on_editor(&mut editor, &steps);
        assert_eq!(applied, steps.len());
        assert_eq!(editor.text(), "HELLO\nWORL");

        // Editor-local commands replay; UI commands are skipped.
        let steps = vec![
            MacroStep::Insert {
                text: "b\na".into(),
            },
            MacroStep::Command {
                id: "editor.select_all".into(),
            },
            MacroStep::Command {
                id: "editor.sort_ascending".into(),
            },
            MacroStep::Command {
                id: "editor.find".into(),
            },
        ];
        let mut editor = Editor::new();
        assert_eq!(play_on_editor(&mut editor, &steps), 3);
        assert_eq!(editor.text(), "a\nb");
    }
}

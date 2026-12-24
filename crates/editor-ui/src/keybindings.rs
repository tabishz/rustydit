//! User key bindings (Phase 4): `keybindings.json` in the data
//! directory maps chord strings to command ids in the
//! [`crate::commands`] registry. Format (also documented in
//! README.md):
//!
//! ```json
//! [
//!   { "keys": "cmd+shift+f", "command": "editor.find_in_files" },
//!   { "keys": "command+alt+k", "command": "editor.toggle_sidebar" }
//! ]
//! ```
//!
//! `"command"` is accepted as an alias for `cmd`; `"key"` is
//! accepted as an alias for `"keys"`. Parsing is total: invalid
//! entries (bad chord, unknown command, missing fields, typing
//! keys without modifiers) are skipped, never a panic. Bindings
//! dispatch before the built-in editor shortcuts (see `app.rs`),
//! except that a chord with no Cmd/Alt/Ctrl modifier whose key is
//! a character can never shadow text typing.

use std::path::{Path, PathBuf};

use crate::commands::{CommandAction, command_by_id};
use crate::overlay::{KeyChord, KeyKind};

/// One parsed user binding: chord -> command action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBinding {
    pub chord: KeyChord,
    pub action: CommandAction,
}

/// The set of user bindings loaded from `keybindings.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyBindings {
    bindings: Vec<KeyBinding>,
}

impl KeyBindings {
    /// Path of the bindings file inside a data directory.
    pub fn path_in(data_dir: &Path) -> PathBuf {
        data_dir.join("keybindings.json")
    }

    /// Load bindings from `data_dir/keybindings.json`. A missing or
    /// unreadable file yields no bindings; a malformed document
    /// yields no bindings plus a notice for the status bar.
    /// Individually invalid entries are skipped silently (they
    /// cannot be told apart from a typo the user will spot when
    /// the binding does not fire), while a wholly malformed file
    /// gets a notice.
    pub fn load(data_dir: Option<&Path>) -> (Self, Option<String>) {
        let Some(dir) = data_dir else {
            return (Self::default(), None);
        };
        let path = Self::path_in(dir);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return (Self::default(), None);
            }
            Err(err) => {
                return (
                    Self::default(),
                    Some(format!(
                        "Cannot read {}: {err}; using built-in key bindings",
                        path.display()
                    )),
                );
            }
        };
        match Self::from_json_str(&text) {
            Ok(bindings) => (bindings, None),
            Err(err) => (
                Self::default(),
                Some(format!(
                    "{}: {err}; using built-in key bindings",
                    path.display()
                )),
            ),
        }
    }

    /// Parses the documented JSON array format. Entries that are
    /// not objects, lack a usable chord/command, name an unknown
    /// command id, or would shadow plain text typing are skipped.
    /// A document that is not a JSON array is an error.
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|err| format!("invalid JSON: {err}"))?;
        let entries = value
            .as_array()
            .ok_or_else(|| "keybindings.json must be a JSON array".to_string())?;
        let mut bindings = Vec::new();
        for entry in entries {
            let Some(binding) = parse_entry(entry) else {
                continue;
            };
            bindings.push(binding);
        }
        Ok(Self { bindings })
    }

    /// The action bound to `chord`, if any. Later entries win over
    /// earlier ones for the same chord. Chords that a user could
    /// not have bound (plain typing keys) never match.
    pub fn lookup(&self, chord: &KeyChord) -> Option<CommandAction> {
        if !is_bindable(chord) {
            return None;
        }
        self.bindings
            .iter()
            .rev()
            .find(|b| &b.chord == chord)
            .map(|b| b.action)
    }

    /// Number of active bindings (for tests/diagnostics).
    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    /// Whether no bindings are loaded.
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }
}

fn parse_entry(entry: &serde_json::Value) -> Option<KeyBinding> {
    let object = entry.as_object()?;
    let chord_text = object.get("keys").or_else(|| object.get("key"))?.as_str()?;
    let command_id = object.get("command")?.as_str()?;
    let chord = parse_chord(chord_text)?;
    if !is_bindable(&chord) {
        return None;
    }
    let action = command_by_id(command_id.trim())?.action;
    Some(KeyBinding { chord, action })
}

/// Whether a chord may be user-bound: text-typing chords (a
/// character key with no Cmd/Alt/Ctrl modifier — Shift alone just
/// capitalizes/punctuates) are never bindable.
pub fn is_bindable(chord: &KeyChord) -> bool {
    if chord.cmd || chord.alt || chord.ctrl {
        return true;
    }
    !matches!(chord.key, KeyKind::Character(_))
}

/// Parses a chord string such as `"cmd+shift+f"`, `"command+alt+k"`,
/// `"ctrl+g"` or `"f12"` into a [`KeyChord`]. Modifier tokens are
/// case-insensitive (`cmd`/`command`/`meta`/`super`, `alt`/`option`/
/// `opt`, `ctrl`/`control`, `shift`); the last `+`-separated token
/// is the key. A single-character key under Cmd/Alt/Ctrl is
/// lowercased, matching how `app.rs` normalizes physical letters.
pub fn parse_chord(text: &str) -> Option<KeyChord> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    // A literal '+' key ("cmd++") splits to an empty final token;
    // treat a trailing '+' as the '+' key itself.
    let (head, key_token) = if let Some(stripped) = trimmed.strip_suffix("++") {
        (stripped, "+")
    } else {
        match trimmed.rsplit_once('+') {
            Some((head, key)) if !head.is_empty() => (head, key),
            // A leading '+' ("+f") has an empty modifier part.
            Some(_) => return None,
            None => ("", trimmed),
        }
    };
    let mut chord = KeyChord::default();
    if !head.is_empty() {
        for token in head.split('+') {
            match token.trim().to_ascii_lowercase().as_str() {
                "cmd" | "command" | "meta" | "super" => chord.cmd = true,
                "alt" | "option" | "opt" => chord.alt = true,
                "ctrl" | "control" => chord.ctrl = true,
                "shift" => chord.shift = true,
                "" => return None,
                _ => return None,
            }
        }
    }
    chord.key = parse_key_token(key_token.trim(), chord.cmd || chord.alt || chord.ctrl)?;
    Some(chord)
}

fn parse_key_token(token: &str, with_modifier: bool) -> Option<KeyKind> {
    if token.len() == 1 {
        let c = token.chars().next()?;
        if c.is_control() {
            return None;
        }
        return Some(KeyKind::Character(if with_modifier {
            c.to_ascii_lowercase()
        } else {
            c
        }));
    }
    Some(match token.to_ascii_lowercase().as_str() {
        "enter" | "return" => KeyKind::Enter,
        "escape" | "esc" => KeyKind::Escape,
        "backspace" => KeyKind::Backspace,
        "delete" | "del" => KeyKind::Delete,
        "arrowup" | "up" => KeyKind::ArrowUp,
        "arrowdown" | "down" => KeyKind::ArrowDown,
        "arrowleft" | "left" => KeyKind::ArrowLeft,
        "arrowright" | "right" => KeyKind::ArrowRight,
        "home" => KeyKind::Home,
        "end" => KeyKind::End,
        "tab" => KeyKind::Tab,
        "backslash" | "\\" => KeyKind::Backslash,
        "f12" => KeyKind::F12,
        "space" => KeyKind::Character(' '),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(cmd: bool, alt: bool, shift: bool, ctrl: bool, key: KeyKind) -> KeyChord {
        KeyChord {
            cmd,
            alt,
            shift,
            ctrl,
            key,
        }
    }

    #[test]
    fn parses_modifier_chords_and_aliases() {
        assert_eq!(
            parse_chord("cmd+shift+f"),
            Some(chord(true, false, true, false, KeyKind::Character('f')))
        );
        assert_eq!(
            parse_chord("command+alt+k"),
            Some(chord(true, true, false, false, KeyKind::Character('k')))
        );
        assert_eq!(
            parse_chord("CMD+SHIFT+F"),
            Some(chord(true, false, true, false, KeyKind::Character('f')))
        );
        assert_eq!(
            parse_chord("ctrl+g"),
            Some(chord(false, false, false, true, KeyKind::Character('g')))
        );
        assert_eq!(
            parse_chord("cmd+/"),
            Some(chord(true, false, false, false, KeyKind::Character('/')))
        );
        assert_eq!(parse_chord("f12"), Some(KeyChord::new(KeyKind::F12)));
        assert_eq!(
            parse_chord(" shift + f12 "),
            Some(chord(false, false, true, false, KeyKind::F12))
        );
    }

    #[test]
    fn parses_named_and_special_keys() {
        assert_eq!(
            parse_chord("cmd+enter"),
            Some(chord(true, false, false, false, KeyKind::Enter))
        );
        assert_eq!(
            parse_chord("alt+backslash"),
            Some(chord(false, true, false, false, KeyKind::Backslash))
        );
        assert_eq!(parse_chord("escape"), Some(KeyChord::new(KeyKind::Escape)));
        assert_eq!(
            parse_chord("cmd++"),
            Some(chord(true, false, false, false, KeyKind::Character('+')))
        );
    }

    #[test]
    fn rejects_invalid_chords() {
        for bad in [
            "",
            "  ",
            "cmd+",
            "cmd+shift",
            "hyper+f",
            "cmd+banana",
            "+f",
            "cmd+f12x",
        ] {
            assert_eq!(parse_chord(bad), None, "{bad:?} should not parse");
        }
    }

    #[test]
    fn loads_valid_entries_and_skips_invalid_ones() {
        let bindings = KeyBindings::from_json_str(
            r#"[
                {"keys": "cmd+shift+f", "command": "editor.find_in_files"},
                {"keys": "command+s", "command": "editor.save"},
                {"keys": "cmd+banana", "command": "editor.save"},
                {"keys": "cmd+x", "command": "editor.no_such_command"},
                {"command": "editor.save"},
                {"keys": "cmd+y"},
                "not an object",
                {"keys": "a", "command": "editor.select_all"},
                {"keys": "shift+a", "command": "editor.select_all"}
            ]"#,
        )
        .unwrap();
        // Only the two valid modified bindings survive; plain `a`
        // and `shift+a` are typing keys and must not bind.
        assert_eq!(bindings.len(), 2);
        assert_eq!(
            bindings.lookup(&chord(true, false, true, false, KeyKind::Character('f'))),
            Some(CommandAction::FindInFiles)
        );
        assert_eq!(
            bindings.lookup(&chord(true, false, false, false, KeyKind::Character('s'))),
            Some(CommandAction::Save)
        );
        assert_eq!(
            bindings.lookup(&KeyChord::new(KeyKind::Character('a'))),
            None
        );
    }

    #[test]
    fn later_binding_wins_for_same_chord() {
        let bindings = KeyBindings::from_json_str(
            r#"[
                {"keys": "cmd+s", "command": "editor.save"},
                {"keys": "cmd+s", "command": "editor.find"}
            ]"#,
        )
        .unwrap();
        assert_eq!(
            bindings.lookup(&chord(true, false, false, false, KeyKind::Character('s'))),
            Some(CommandAction::Find)
        );
    }

    #[test]
    fn malformed_document_is_error_missing_file_is_empty() {
        assert!(KeyBindings::from_json_str("{nope").is_err());
        assert!(KeyBindings::from_json_str(r#"{"keys": "cmd+s"}"#).is_err());
        let dir = std::env::temp_dir().join(format!("rustedit-keys-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (bindings, notice) = KeyBindings::load(Some(&dir));
        assert!(bindings.is_empty());
        assert!(notice.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

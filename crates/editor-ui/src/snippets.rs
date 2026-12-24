//! Snippets (Phase 4): file-based snippets with tab-triggered
//! expansion and field tab-stops.
//!
//! Files are JSON arrays of `{name, trigger, body}` objects
//! (format also documented in README.md):
//!
//! ```json
//! [
//!   { "name": "Function", "trigger": "fn",
//!     "body": "fn $1($2) {\n    $0\n}" }
//! ]
//! ```
//!
//! Bodies may contain `$1`..`$9` field placeholders (expanded to
//! empty text, then selected in order as Tab cycles through them)
//! and `$0`, the final caret position when the fields are done.
//! `$$` expands to a literal `$`; a `$` followed by anything else
//! is literal text.
//!
//! Search order (later overrides earlier on the same trigger):
//! built-in snippets, then `<data dir>/snippets/*.json`, then
//! `<workspace>/.editor/snippets/*.json` (each directory's files
//! in filename order). Malformed files yield a status-bar notice
//! and are skipped; malformed entries inside a valid array are
//! skipped. Loading never panics.
//!
//! This module is pure (no GUI types): parsing, body expansion,
//! and the [`SnippetSession`] tab-stop state machine are unit
//! tested here; `app.rs` applies the results to the live editor.

use std::ops::Range;
use std::path::{Path, PathBuf};

use editor_core::Selection;

/// One snippet definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    /// Display name (picker list).
    pub name: String,
    /// Word typed before Tab that expands this snippet.
    pub trigger: String,
    /// Body text, with `$1`..`$9`/`$0` placeholders.
    pub body: String,
}

/// Built-in snippets shipped in code (lowest precedence).
pub fn builtin_snippets() -> Vec<Snippet> {
    let raw = [
        ("Function", "fn", "fn $1($2) {\n    $0\n}"),
        ("If statement", "if", "if $1 {\n    $0\n}"),
        ("For loop", "for", "for $1 in $2 {\n    $0\n}"),
        ("Println", "println", "println!(\"$1\");\n$0"),
        ("Log", "log", "println!(\"$1 = {:?}\", $1);\n$0"),
    ];
    raw.into_iter()
        .map(|(name, trigger, body)| Snippet {
            name: name.to_string(),
            trigger: trigger.to_string(),
            body: body.to_string(),
        })
        .collect()
}

/// Parses one snippets file (`[{name, trigger, body}, ...]`).
/// Whole-file malformation (invalid JSON, non-array) is an `Err`;
/// individual entries with missing/empty fields or a trigger
/// containing non-word characters are skipped.
pub fn parse_snippets(text: &str) -> Result<Vec<Snippet>, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    let entries = value
        .as_array()
        .ok_or_else(|| "expected a JSON array of snippets".to_string())?;
    let mut out = Vec::new();
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let field = |key: &str| obj.get(key).and_then(serde_json::Value::as_str);
        let (Some(name), Some(trigger), Some(body)) =
            (field("name"), field("trigger"), field("body"))
        else {
            continue;
        };
        let name = name.trim();
        let trigger = trigger.trim();
        if name.is_empty() || trigger.is_empty() || !trigger.chars().all(editor_core::is_word_char)
        {
            continue;
        }
        out.push(Snippet {
            name: name.to_string(),
            trigger: trigger.to_string(),
            body: body.to_string(),
        });
    }
    Ok(out)
}

/// Merges `incoming` into `base`, replacing any entry with the
/// same trigger in place (later definitions win).
fn merge_into(base: &mut Vec<Snippet>, incoming: Vec<Snippet>) {
    for snippet in incoming {
        if let Some(existing) = base.iter_mut().find(|s| s.trigger == snippet.trigger) {
            *existing = snippet;
        } else {
            base.push(snippet);
        }
    }
}

/// Sorted `*.json` files directly inside `dir` (empty when the
/// directory does not exist or cannot be read).
fn snippet_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                && p.is_file()
        })
        .collect();
    files.sort();
    files
}

/// Loads every snippet: built-ins, then `<data>/snippets/*.json`,
/// then `<workspace>/.editor/snippets/*.json` (later files win on
/// duplicate triggers). Returns the merged set plus a combined
/// notice when any file was malformed (never panics).
pub fn load_snippets(
    data_dir: Option<&Path>,
    workspace_root: Option<&Path>,
) -> (Vec<Snippet>, Option<String>) {
    let mut snippets = builtin_snippets();
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = data_dir {
        dirs.push(dir.join("snippets"));
    }
    if let Some(root) = workspace_root {
        dirs.push(root.join(".editor").join("snippets"));
    }
    let mut notices: Vec<String> = Vec::new();
    for dir in &dirs {
        for path in snippet_files(dir) {
            match std::fs::read_to_string(&path) {
                Ok(text) => match parse_snippets(&text) {
                    Ok(found) => merge_into(&mut snippets, found),
                    Err(err) => {
                        notices.push(format!("snippets {}: {err}", path.display()));
                    }
                },
                Err(err) => {
                    notices.push(format!("snippets {}: {err}", path.display()));
                }
            }
        }
    }
    let notice = if notices.is_empty() {
        None
    } else {
        Some(format!("Bad snippet file(s): {}", notices.join("; ")))
    };
    (snippets, notice)
}

/// Finds the snippet whose trigger exactly equals `word`.
pub fn snippet_by_trigger<'a>(snippets: &'a [Snippet], word: &str) -> Option<&'a Snippet> {
    snippets.iter().find(|s| s.trigger == word)
}

/// The trailing word (word chars only) ending at `pos` in
/// `chars`, as a char range. Empty when `pos` is 0 or the char
/// before it is not a word char.
pub fn word_before_caret(chars: &[char], pos: usize) -> Range<usize> {
    let mut start = pos.min(chars.len());
    while start > 0 && editor_core::is_word_char(chars[start - 1]) {
        start -= 1;
    }
    start..pos.min(chars.len())
}

/// One tab-stop field in expanded text (char indices relative to
/// the expansion start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldStop {
    /// Placeholder number, 1..=9.
    pub index: u8,
    /// Char range of the (initially empty) field in the text.
    pub range: Range<usize>,
}

/// The result of expanding a snippet body: plain text plus the
/// field stops and final caret offset (all char indices relative
/// to the expansion start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expansion {
    /// Text to insert (placeholders removed).
    pub text: String,
    /// Field stops in tab order: `$1` first, then `$2`, ...;
    /// repeated placeholders appear per occurrence, in position
    /// order within the same number.
    pub stops: Vec<FieldStop>,
    /// Char offset of `$0` (or the end of the text when absent).
    pub final_caret: usize,
}

/// Expands a snippet body, resolving `$1`..`$9` fields, `$0`, and
/// `$$` (literal dollar). Pure; no mirroring of repeated fields
/// (each occurrence is its own stop).
pub fn expand_body(body: &str) -> Expansion {
    let mut text = String::new();
    let mut stops: Vec<FieldStop> = Vec::new();
    let mut final_caret: Option<usize> = None;
    let mut chars = body.chars().peekable();
    // Char length of the text built so far.
    let mut len = 0usize;
    while let Some(c) = chars.next() {
        if c == '$' {
            match chars.peek() {
                Some(&'$') => {
                    chars.next();
                    text.push('$');
                    len += 1;
                    continue;
                }
                Some(&next @ '0'..='9') => {
                    chars.next();
                    let digit = next.to_digit(10).expect("ascii digit") as u8;
                    if digit == 0 {
                        if final_caret.is_none() {
                            final_caret = Some(len);
                        }
                    } else {
                        stops.push(FieldStop {
                            index: digit,
                            range: len..len,
                        });
                    }
                    continue;
                }
                _ => {}
            }
        }
        text.push(c);
        len += 1;
    }
    stops.sort_by_key(|s| (s.index, s.range.start));
    Expansion {
        text,
        stops,
        final_caret: final_caret.unwrap_or(len),
    }
}

/// Live tab-stop session after an expansion is inserted into a
/// buffer. Ranges are absolute char indices in the buffer; the
/// session is nudged through [`SnippetSession::on_edit`] as the
/// user types inside fields. Arrows/Esc/clicks end the session
/// (the caller simply drops it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetSession {
    /// Remaining/all stops in tab order (absolute char ranges).
    stops: Vec<FieldStop>,
    /// Index of the stop currently selected.
    current: usize,
    /// Absolute char offset of `$0`.
    final_caret: usize,
}

impl SnippetSession {
    /// Starts a session for `expansion` inserted at char `base`.
    /// Returns `None` when the body has no fields (the caller
    /// just places the caret at the final position).
    pub fn new(expansion: &Expansion, base: usize) -> Option<Self> {
        if expansion.stops.is_empty() {
            return None;
        }
        let stops = expansion
            .stops
            .iter()
            .map(|s| FieldStop {
                index: s.index,
                range: base + s.range.start..base + s.range.end,
            })
            .collect();
        Some(SnippetSession {
            stops,
            current: 0,
            final_caret: base + expansion.final_caret,
        })
    }

    /// Whether any session is active.
    pub fn is_active(&self) -> bool {
        !self.stops.is_empty()
    }

    /// The stop currently selected.
    pub fn current_range(&self) -> Option<Range<usize>> {
        self.stops.get(self.current).map(|s| s.range.clone())
    }

    /// Selection to apply for the current stop.
    pub fn current_selection(&self) -> Option<Selection> {
        self.current_range().map(|r| Selection::new(r.start, r.end))
    }

    /// Selection for the final `$0` caret.
    pub fn final_selection(&self) -> Selection {
        Selection::caret(self.final_caret)
    }

    /// Char range covering the whole session (all stops + `$0`).
    pub fn region(&self) -> Range<usize> {
        let start = self
            .stops
            .iter()
            .map(|s| s.range.start)
            .chain(std::iter::once(self.final_caret))
            .min()
            .unwrap_or(self.final_caret);
        let end = self
            .stops
            .iter()
            .map(|s| s.range.end)
            .chain(std::iter::once(self.final_caret))
            .max()
            .unwrap_or(self.final_caret);
        start..end
    }

    /// Advances to the next stop. Returns the selection to apply,
    /// or `None` when fields are exhausted (caller applies
    /// [`SnippetSession::final_selection`] and ends the session).
    pub fn advance(&mut self) -> Option<Selection> {
        if self.current + 1 < self.stops.len() {
            self.current += 1;
            self.current_selection()
        } else {
            None
        }
    }

    /// Maps one buffer edit (char `range` replaced by
    /// `inserted_len` chars) onto every stop and `$0`. Returns
    /// `false` when the edit lies wholly outside the session
    /// region (the caller should end the session).
    pub fn on_edit(&mut self, range: Range<usize>, inserted_len: usize) -> bool {
        let region = self.region();
        let overlaps = if range.is_empty() {
            range.start >= region.start && range.start <= region.end
        } else {
            range.start <= region.end && range.end >= region.start
        };
        if !overlaps {
            return false;
        }
        for stop in &mut self.stops {
            stop.range.start = map_boundary(range.clone(), inserted_len, stop.range.start, true);
            stop.range.end = map_boundary(range.clone(), inserted_len, stop.range.end, false);
            if stop.range.end < stop.range.start {
                stop.range.end = stop.range.start;
            }
        }
        self.final_caret = map_boundary(range, inserted_len, self.final_caret, false);
        true
    }
}

/// Maps one stop boundary through an edit. Start boundaries stick
/// to text inserted at the boundary (typing at a field start
/// grows the field); end boundaries move with text inserted
/// before them and collapse to the end of text inserted over
/// them.
fn map_boundary(edit: Range<usize>, inserted_len: usize, pos: usize, is_start: bool) -> usize {
    let edit_end = edit.end;
    let delta = inserted_len as i64 - (edit.end - edit.start) as i64;
    if is_start {
        if pos <= edit.start {
            pos
        } else if pos < edit_end {
            edit.start
        } else {
            (pos as i64 + delta).max(0) as usize
        }
    } else if pos < edit.start {
        pos
    } else if pos <= edit_end && edit.start < edit_end {
        // Inside (or at the end of) the replaced text: land just
        // after the inserted text. A pure insertion at `pos`
        // (empty edit) takes the branch below instead so the
        // boundary grows to cover the new text.
        edit.start + inserted_len
    } else {
        (pos as i64 + delta).max(0) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triggers(snippets: &[Snippet]) -> Vec<&str> {
        snippets.iter().map(|s| s.trigger.as_str()).collect()
    }

    #[test]
    fn builtins_cover_required_triggers() {
        let builtins = builtin_snippets();
        for trigger in ["fn", "if", "for", "println"] {
            assert!(
                snippet_by_trigger(&builtins, trigger).is_some(),
                "missing builtin {trigger}"
            );
        }
        assert!(triggers(&builtins).len() >= 4);
    }

    #[test]
    fn parse_skips_bad_entries_and_rejects_bad_documents() {
        let found = parse_snippets(
            r#"[
                {"name": "Fn", "trigger": "fn", "body": "fn $1() {}"},
                {"name": "No body", "trigger": "nb"},
                {"name": "", "trigger": "x", "body": "y"},
                {"name": "Bad trigger", "trigger": "a-b", "body": "y"},
                "not an object",
                {"name": "Log", "trigger": "log", "body": "log($1)"}
            ]"#,
        )
        .unwrap();
        assert_eq!(triggers(&found), ["fn", "log"]);
        assert!(parse_snippets("{oops").is_err());
        assert!(parse_snippets(r#"{"name": "x"}"#).is_err());
        assert_eq!(parse_snippets("[]").unwrap().len(), 0);
    }

    #[test]
    fn expansion_resolves_fields_final_and_literal_dollar() {
        let exp = expand_body("fn $1($2) {\n    $0\n}");
        assert_eq!(exp.text, "fn () {\n    \n}");
        assert_eq!(
            exp.stops,
            [
                FieldStop {
                    index: 1,
                    range: 3..3
                },
                FieldStop {
                    index: 2,
                    range: 4..4
                },
            ]
        );
        assert_eq!(exp.final_caret, 12);

        let exp = expand_body("costs $$5 for $x and $1");
        assert_eq!(exp.text, "costs $5 for $x and ");
        assert_eq!(exp.stops.len(), 1);
        assert_eq!(exp.final_caret, exp.text.chars().count());

        // Out-of-order and repeated placeholders: tab order is by
        // field number, then position.
        let exp = expand_body("$2-$1-$2");
        assert_eq!(exp.text, "--");
        assert_eq!(
            exp.stops
                .iter()
                .map(|s| (s.index, s.range.clone()))
                .collect::<Vec<_>>(),
            [(1, 1..1), (2, 0..0), (2, 2..2)]
        );
    }

    #[test]
    fn session_starts_at_first_field_and_tabs_through() {
        let exp = expand_body("fn $1($2) {\n    $0\n}");
        let mut session = SnippetSession::new(&exp, 100).expect("has fields");
        assert_eq!(session.current_selection(), Some(Selection::new(103, 103)));
        assert_eq!(session.advance(), Some(Selection::new(104, 104)));
        // Exhausted: caller applies the final caret and clears.
        assert_eq!(session.advance(), None);
        assert_eq!(session.final_selection(), Selection::caret(112));

        // No fields -> no session.
        assert!(SnippetSession::new(&expand_body("plain $0 text"), 0).is_none());
    }

    #[test]
    fn session_tracks_typing_inside_a_field() {
        // "println!(\"\");\n" with $1 inside the quotes at char 10.
        let exp = expand_body("println!(\"$1\");\n$0");
        let mut session = SnippetSession::new(&exp, 0).unwrap();
        assert_eq!(session.current_range(), Some(10..10));
        // Typing "hi" replaces the empty field.
        assert!(session.on_edit(10..10, 2));
        assert_eq!(session.current_range(), Some(10..12));
        // Typing one more char at the caret (end of field) grows it.
        assert!(session.on_edit(12..12, 1));
        assert_eq!(session.current_range(), Some(10..13));
        // Backspace at the end shrinks it.
        assert!(session.on_edit(12..13, 0));
        assert_eq!(session.current_range(), Some(10..12));
        // $0 moved with every edit before it: was 14, +2, +1, -1.
        assert_eq!(session.final_selection(), Selection::caret(16));
    }

    #[test]
    fn session_shifts_later_stops_and_rejects_disjoint_edits() {
        let exp = expand_body("fn $1($2) {\n    $0\n}");
        let mut session = SnippetSession::new(&exp, 0).unwrap();
        // Type "main" (4 chars) into $1 at 3..3.
        assert!(session.on_edit(3..3, 4));
        assert_eq!(session.current_range(), Some(3..7));
        // $2 (was 4..4) shifted to 8..8; $0 (was 12) to 16.
        assert_eq!(session.advance(), Some(Selection::new(8, 8)));
        assert_eq!(session.final_selection(), Selection::caret(16));
        // An edit wholly before the session region ends it.
        assert!(!session.on_edit(0..1, 0));
    }

    #[test]
    fn word_before_caret_scans_back_over_word_chars() {
        let chars: Vec<char> = "let my_fn2 = ".chars().collect();
        assert_eq!(word_before_caret(&chars, 13), 13..13);
        let chars: Vec<char> = "let my_fn2".chars().collect();
        let range = word_before_caret(&chars, chars.len());
        assert_eq!(range, 4..10);
        assert_eq!(chars[range.clone()].iter().collect::<String>(), "my_fn2");
        assert_eq!(word_before_caret(&[], 0), 0..0);
    }

    #[test]
    fn load_merges_dirs_with_later_trigger_winning() {
        let root =
            std::env::temp_dir().join(format!("rustedit-snippets-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("data");
        let workspace = root.join("ws");
        std::fs::create_dir_all(data.join("snippets")).unwrap();
        std::fs::create_dir_all(workspace.join(".editor").join("snippets")).unwrap();
        std::fs::write(
            data.join("snippets").join("mine.json"),
            r#"[{"name": "MineFn", "trigger": "fn", "body": "user fn"},
               {"name": "Mine", "trigger": "mine", "body": "m"}]"#,
        )
        .unwrap();
        std::fs::write(
            workspace.join(".editor").join("snippets").join("proj.json"),
            r#"[{"name": "ProjFn", "trigger": "fn", "body": "project fn"}]"#,
        )
        .unwrap();
        std::fs::write(data.join("snippets").join("broken.json"), "{not json").unwrap();

        let (snippets, notice) = load_snippets(Some(&data), Some(&workspace));
        let by_trigger = |t: &str| snippet_by_trigger(&snippets, t).unwrap().clone();
        assert_eq!(by_trigger("fn").body, "project fn");
        assert_eq!(by_trigger("mine").body, "m");
        assert!(by_trigger("if").body.starts_with("if "));
        assert!(notice.unwrap().contains("broken.json"));

        let _ = std::fs::remove_dir_all(&root);
    }
}

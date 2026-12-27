//! winit application: window/event loop, tabs, keyboard/mouse/IME
//! handling, syntax refresh, and per-frame quad building (only the
//! visible lines are shaped — viewport culling).
//!
//! Threading note (PLAN.md): parsing ideally runs off the UI thread.
//! Phase 1 keeps a single `SyntaxEngine` on the UI thread and reparses
//! incrementally on each edit (byte-diff -> `SyntaxEngine::edit`); the
//! parse is synchronous but incremental, so typing stays responsive
//! for ordinary files. Moving it to a worker is deferred.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use cosmic_text::{
    Attrs, Buffer, Color, Family, FontSystem, Metrics, PhysicalGlyph, Renderer, Shaping, Style,
    SwashCache, SwashContent, Wrap,
};
use editor_core::{CommentTokens, Editor, Movement, Selection, SelectionSet};
use editor_syntax::{HighlightSpan, LanguageId, ParsedDocument, SyntaxEngine};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Fullscreen, Window, WindowAttributes, WindowId};

use crate::commands::{CommandAction, command_by_id, filter_commands};
use crate::completion::{CompletionState, build_candidates, word_prefix_at};
use crate::findfiles::{
    DisplayRow, FileMatch, FindFilesAction, FindFilesClick, FindFilesFocus, FindFilesState,
    ReplaceResults, SearchResults, spawn_replace, spawn_search,
};
use crate::gitstatus::{GitFileStatus, GitInfo, query_git};
use crate::goto::{
    GotoContext, GotoMode, GotoTarget, PickerAction, PickerItem, PickerKind, PickerState,
    SymbolRef, WorkspaceSymbol, build_goto_candidates, language_name, language_picker_items,
    parse_goto_query, word_candidates, workspace_root_for_paths,
};
use crate::index::{
    HoverTracker, IndexHandle, IndexedSymbol, ReferenceHit, build_hover_popup,
    collect_references_in_text, definition_context, definition_matches, line_of_byte,
    spawn_reference_search,
};
use crate::jsonfmt::{prettify_json, prettify_json_document};
use crate::keybindings::KeyBindings;
use crate::macros::{Macro, MacroRecorder, MacroStep};
use crate::overlay::{
    BarClickTarget, ChordStep, ChordTracker, FindBarState, FindFocus, KeyChord, KeyKind,
    OverlayAction, split_selections_into_lines,
};
use crate::panels::{
    MAX_SIDEBAR_ENTRIES, MINIMAP_MAX_ROW_H, MINIMAP_MIN_ROW_H, MINIMAP_W_LOGICAL, NO_FOLDER_TEXT,
    Pane, SIDEBAR_W_LOGICAL, SidebarEntry, SidebarState, build_sidebar_entries, collect_listing,
    is_split_toggle_chord, line_at_minimap_y, line_char_lens, minimap_bars, minimap_visible,
    other_tab_choice, scroll_to_center_line, viewport_indicator,
};
#[cfg(feature = "python")]
use crate::pybridge::{BridgeState, PythonConsoleState};
use crate::render::{Atlas, Gpu, Quads};
use crate::session::{LiveSession, LiveSplit, LiveTab};
use crate::snippets::{Snippet, SnippetSession};
use crate::spell::{Dictionary, Misspelling};
use crate::theme::{Theme, resolve_theme, rgba};

/// Line height per point of font size: the historical 19pt line
/// height at the 13.5pt default font, scaled proportionally when
/// `UiOptions.font_size` changes the layout font.
const LINE_HEIGHT_RATIO: f32 = 19.0 / 13.5;
/// Debounce for live-session writes: after the last detected
/// change, wait this long before writing `session.json` (quit
/// always writes immediately).
const SESSION_DEBOUNCE: Duration = Duration::from_millis(300);
/// Logical tab-bar height.
const TAB_BAR_H: f32 = 30.0;
/// Padding inside the text area, logical points.
const TEXT_PADDING: f32 = 8.0;
/// Picker rows rendered at once (the candidate list is capped at
/// `goto::MAX_RESULTS`; the window follows the selection).
const PICKER_RENDERED: usize = 12;
/// Files larger than this open without syntax highlighting
/// (parse/highlight cost per edit grows with size).
const LARGE_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Find-in-Files result rows rendered at once (headers + matches).
const FIND_FILES_RENDERED: usize = 12;
/// Fixed Find-in-Files panel rows above the results (find, replace,
/// include/exclude, hints).
const FIND_FILES_FIXED_ROWS: f32 = 4.0;
/// Background-poll cadence while the index builds / a reference
/// search runs (wakeup via `about_to_wait` control flow).
const BACKGROUND_POLL_MS: u64 = 50;
/// Sidebar walk cap (dirs + files collected before tree building).
const MAX_SIDEBAR_LISTING: usize = 20_000;
/// Logical window width below which the sidebar is squeezed to
/// half the window so the text area stays usable.
const MIN_WINDOW_LOGICAL_FOR_SIDEBAR: f32 = 480.0;

/// Clickable parts of the rendered picker (hit-tested by App).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerHit {
    Input,
    Row(usize),
}

/// One open buffer: an `Editor` plus its syntax state.
struct Tab {
    path: Option<PathBuf>,
    editor: Editor,
    language: LanguageId,
    /// Encoding used when saving this tab (UTF-8 unless the
    /// file's BOM said otherwise or the user picked another in
    /// the status-bar Encoding picker).
    encoding: crate::encoding::Encoding,
    /// Large file (opened without syntax parsing so edits stay
    /// responsive; see `LARGE_FILE_BYTES`).
    large: bool,
    /// Preview tab (VS Code style): shown italic and replaced
    /// by the next sidebar single-click open; promoted to a
    /// permanent tab on a second click, double-click, or edit.
    preview: bool,
    parsed: Option<ParsedDocument>,
    spans: Vec<HighlightSpan>,
    /// Misspellings from the last spellcheck pass (empty when
    /// spellcheck is off, has no dictionary, or the buffer is
    /// over the size cap).
    spell_misspellings: Vec<Misspelling>,
    /// Foldable ranges from the last syntax sync (row spans).
    fold_ranges: Vec<editor_syntax::FoldingRange>,
    /// Start rows of currently folded ranges.
    folded: std::collections::BTreeSet<usize>,
    /// Bumped on every fold/unfold so the display-rows cache
    /// (keyed by revision + cols + this) invalidates.
    fold_version: u64,
    /// Cached display rows: `(revision, cols, fold_version,
    /// wrap, rows)` from the last build for this tab.
    rows_cache: RowsCache,
}

/// Cached display-rows entry: `(revision, cols, fold_version,
/// wrap, rows)` from the last build for a tab.
type RowsCache = Option<(u64, usize, u64, bool, std::rc::Rc<Vec<VisualRow>>)>;

/// One visual row of a pane: a slice of one buffer line (the
/// whole line, or one wrapped segment of it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VisualRow {
    line: usize,
    /// First char column (in the line) shown on this row.
    col_start: usize,
    /// One past the last char column shown.
    col_end: usize,
}

/// Side-by-side compare state: the two files and their
/// unmatched (changed) line indices per side.
struct CompareState {
    left: PathBuf,
    right: PathBuf,
    left_changed: std::collections::BTreeSet<usize>,
    right_changed: std::collections::BTreeSet<usize>,
}

impl Tab {
    fn new(path: Option<PathBuf>) -> Self {
        let language = path
            .as_deref()
            .map_or(LanguageId::PlainText, LanguageId::from_path);
        let mut large = false;
        let (text, encoding) = match &path {
            Some(p) => match std::fs::read(p) {
                Ok(bytes) => {
                    large = bytes.len() > LARGE_FILE_BYTES;
                    crate::encoding::Encoding::decode_auto(&bytes)
                }
                Err(e) => {
                    eprintln!("editor-ui: could not open {}: {e}", p.display());
                    (String::new(), crate::encoding::Encoding::Utf8)
                }
            },
            None => (String::new(), crate::encoding::Encoding::Utf8),
        };
        Self {
            path,
            preview: false,
            editor: Editor::from_text(&text),
            language,
            encoding,
            large,
            parsed: None,
            spans: Vec::new(),
            spell_misspellings: Vec::new(),
            fold_ranges: Vec::new(),
            folded: std::collections::BTreeSet::new(),
            fold_version: 0,
            rows_cache: None,
        }
    }

    /// A tab restored from the live session: file contents come
    /// from disk, then saved dirty `contents` (when present and
    /// different) are applied as one edit so the tab reads dirty
    /// exactly like an unsaved buffer, and the caret is restored.
    fn restored(saved: &LiveTab) -> Self {
        let language = saved
            .path
            .as_deref()
            .map_or(LanguageId::PlainText, LanguageId::from_path);
        let mut large = false;
        let (disk_text, encoding) = match &saved.path {
            Some(p) => match std::fs::read(p) {
                Ok(bytes) => {
                    large = bytes.len() > LARGE_FILE_BYTES;
                    crate::encoding::Encoding::decode_auto(&bytes)
                }
                Err(_) => (String::new(), crate::encoding::Encoding::Utf8),
            },
            None => (String::new(), crate::encoding::Encoding::Utf8),
        };
        let mut editor = Editor::from_text(&disk_text);
        if let Some(contents) = &saved.contents
            && *contents != disk_text
        {
            let len = disk_text.chars().count();
            editor.apply_edits(vec![(0..len, contents.clone())], None);
        }
        editor.set_selection(Selection::caret(saved.caret));
        Self {
            path: saved.path.clone(),
            preview: false,
            editor,
            language,
            encoding,
            large,
            parsed: None,
            spans: Vec::new(),
            spell_misspellings: Vec::new(),
            fold_ranges: Vec::new(),
            folded: std::collections::BTreeSet::new(),
            fold_version: 0,
            rows_cache: None,
        }
    }

    fn title(&self) -> String {
        match &self.path {
            Some(p) => p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
            None => "Untitled".to_string(),
        }
    }

    /// Re-syncs the parse tree + highlight spans to `new_text`.
    /// `old_text` is the text before the edit (for the incremental
    /// byte-diff path); when it does not match the parsed source
    /// (pass the current text, or `""` at tab creation) a full parse
    /// of `new_text` happens instead.
    fn sync_syntax_text(&mut self, engine: &mut SyntaxEngine, new_text: &str, old_text: &str) {
        if self.large {
            self.parsed = None;
            self.spans.clear();
            self.fold_ranges.clear();
            self.folded.clear();
            return;
        }
        let parsed = match &mut self.parsed {
            Some(doc) if doc.source() == old_text => {
                let (start, old_end, replacement) = byte_diff(old_text, new_text);
                engine.edit(doc, start, old_end, &replacement);
                doc
            }
            _ => {
                let doc = engine.parse(self.language, new_text);
                self.spans = engine.highlight(&doc);
                self.parsed = Some(doc);
                self.refresh_fold_ranges(engine);
                return;
            }
        };
        self.spans = engine.highlight(parsed);
        self.refresh_fold_ranges(engine);
    }

    /// Recomputes fold ranges from the parse tree and drops
    /// folded starts that no longer exist (e.g. after edits).
    fn refresh_fold_ranges(&mut self, engine: &mut SyntaxEngine) {
        let ranges = match &self.parsed {
            Some(doc) => engine.folding_ranges(doc),
            None => Vec::new(),
        };
        self.fold_ranges = ranges;
        let starts: std::collections::BTreeSet<usize> =
            self.fold_ranges.iter().map(|r| r.start_row).collect();
        self.folded.retain(|s| starts.contains(s));
    }

    /// Re-syncs syntax to the editor's current text, capturing that
    /// text here. Prefer [`Tab::sync_syntax_text`] when the caller
    /// already captured the post-edit text (the Phase 5 dedup:
    /// `Editor::text()` on a ~1MB buffer costs several ms, and the
    /// typing path was capturing it three times per edit).
    fn sync_syntax(&mut self, engine: &mut SyntaxEngine, old_text: &str) {
        let text = self.editor.text();
        self.sync_syntax_text(engine, &text, old_text);
    }
}

/// Byte range `(start, old_end, replacement)` turning `old` into `new`
/// via their common prefix/suffix — the incremental edit shape
/// editor-syntax needs.
fn byte_diff(old: &str, new: &str) -> (usize, usize, String) {
    let a = old.as_bytes();
    let b = new.as_bytes();
    let mut start = 0;
    while start < a.len().min(b.len()) && a[start] == b[start] {
        start += 1;
    }
    let mut suffix = 0;
    while suffix < (a.len() - start).min(b.len() - start)
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    (
        start,
        a.len() - suffix,
        new[start..b.len() - suffix].to_string(),
    )
}

/// Native-menu ids for the File items added with Cmd+T / Cmd+N /
/// Cmd+Shift+S support. The same constants feed the menu builder
/// and [`menu_action_for_id`], so an accelerator can never be
/// attached to an id that dispatch does not recognise.
const MENU_NEW_TAB: &str = "menu.new_tab";
const MENU_NEW_WINDOW: &str = "menu.new_window";
const MENU_OPEN_FILE: &str = "menu.open_file";
const MENU_OPEN_FOLDER: &str = "menu.open_folder";
const MENU_SAVE_AS: &str = "menu.save_as";
const MENU_SAVE_ALL: &str = "menu.save_all";
const MENU_PREFERENCES: &str = "menu.preferences";

/// Maps a native-menu id to the command it dispatches. Clipboard
/// items (`menu.cut`/`copy`/`paste`), Quit, and unknown ids return
/// `None` and are handled directly by `dispatch_menu_event`.
fn menu_action_for_id(id: &str) -> Option<CommandAction> {
    Some(match id {
        MENU_NEW_TAB => CommandAction::NewTab,
        MENU_NEW_WINDOW => CommandAction::NewWindow,
        MENU_OPEN_FILE => CommandAction::OpenFile,
        MENU_OPEN_FOLDER => CommandAction::OpenFolder,
        MENU_SAVE_AS => CommandAction::SaveAs,
        "menu.save" => CommandAction::Save,
        MENU_SAVE_ALL => CommandAction::SaveAll,
        "menu.close_tab" => CommandAction::CloseTab,
        "menu.undo" => CommandAction::Undo,
        "menu.redo" => CommandAction::Redo,
        "menu.find" => CommandAction::Find,
        "menu.find_in_files" => CommandAction::FindInFiles,
        "menu.toggle_sidebar" => CommandAction::ToggleSidebar,
        "menu.toggle_split" => CommandAction::ToggleSplit,
        "menu.goto_anything" => CommandAction::GotoAnything,
        "menu.python_console" => CommandAction::PythonConsole,
        MENU_PREFERENCES => CommandAction::Preferences,
        "menu.zoom_in" => CommandAction::ZoomIn,
        "menu.zoom_out" => CommandAction::ZoomOut,
        "menu.zoom_reset" => CommandAction::ZoomReset,
        _ => return None,
    })
}

/// Whether an environment value marks a child window process.
/// Any present value counts (`RUSTEDIT_CHILD_WINDOW=1` is what the
/// spawner sets); only absence means "primary window".
fn is_child_window_env(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some()
}

/// Events delivered to the winit loop from outside it: native-menu
/// activations (muda, forwarded from its global handler) and
/// file-open requests forwarded over the local IPC socket by
/// another `rustydit` invocation (see [`crate::ipc`]).
#[derive(Debug)]
pub(crate) enum AppUserEvent {
    Menu(muda::MenuEvent),
    OpenPaths(Vec<PathBuf>),
}

/// CLI arguments for a spawned child window: no file args (the
/// child opens one untitled tab), plus `--config-dir <dir>` when
/// the parent has a data dir so settings/keybindings still load.
fn child_window_args(data_dir: Option<&Path>) -> Vec<std::ffi::OsString> {
    let mut args = Vec::new();
    if let Some(dir) = data_dir {
        args.push(std::ffi::OsString::from("--config-dir"));
        args.push(dir.as_os_str().to_os_string());
    }
    args
}

/// Spawns a new editor window as a separate process running `exe`
/// with [`crate::CHILD_WINDOW_ENV`] set, opening `paths` (files
/// and/or a folder) in it. The child handle is waited on a
/// background thread by callers so a finished child cannot linger
/// as a zombie in this (long-lived) parent. Errors are returned
/// for the caller to show as a status notice — never a panic.
fn spawn_child_window(
    exe: &Path,
    data_dir: Option<&Path>,
    paths: &[PathBuf],
) -> std::io::Result<std::process::Child> {
    let mut command = std::process::Command::new(exe);
    command.args(paths.iter().map(|p| p.as_os_str()));
    command
        .args(child_window_args(data_dir))
        .env(crate::CHILD_WINDOW_ENV, "1")
        .spawn()
}

/// Outcome of one save attempt, mapped to its status-bar notice by
/// [`save_outcome_notice`]. Every save path ends in one of these —
/// a save must never fail (or succeed) silently.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SaveOutcome {
    /// Written to this path.
    Saved(PathBuf),
    /// The save dialog was cancelled; the buffer is untouched.
    Cancelled,
    /// Writing failed: `(path, io error message)`.
    Failed(PathBuf, String),
}

/// File-name display for notices: the final path component, or the
/// whole path when there is none.
fn save_display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The user's answer to the unsaved-changes prompt shown before a
/// dirty tab closes (or the app quits).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseChoice {
    /// Save the buffer, then close.
    Save,
    /// Close without saving (discard the changes).
    Discard,
    /// Abort the close/quit; everything stays as it is.
    Cancel,
}

/// Maps the native confirmation dialog result to a [`CloseChoice`].
/// Anything unexpected (including the dialog being dismissed) is a
/// Cancel: closing must never proceed on an ambiguous answer.
fn map_dialog_result(result: rfd::MessageDialogResult) -> CloseChoice {
    match result {
        rfd::MessageDialogResult::Yes => CloseChoice::Save,
        rfd::MessageDialogResult::No => CloseChoice::Discard,
        _ => CloseChoice::Cancel,
    }
}

/// Whether a close may proceed given the prompt answer and (for
/// [`CloseChoice::Save`]) the save attempt's outcome. A cancelled or
/// failed save aborts the close so unsaved work is never lost.
fn should_proceed_close(choice: CloseChoice, save: Option<&SaveOutcome>) -> bool {
    match choice {
        CloseChoice::Discard => true,
        CloseChoice::Cancel => false,
        CloseChoice::Save => matches!(save, Some(SaveOutcome::Saved(_))),
    }
}

/// Indices of tabs whose dirty flags are set, in tab order.
fn dirty_tab_indices(flags: &[bool]) -> Vec<usize> {
    flags
        .iter()
        .enumerate()
        .filter_map(|(i, dirty)| dirty.then_some(i))
        .collect()
}

/// The status-bar notice for a [`SaveOutcome`].
fn save_outcome_notice(outcome: &SaveOutcome) -> String {
    match outcome {
        SaveOutcome::Saved(path) => format!("Saved {}", save_display_name(path)),
        SaveOutcome::Cancelled => "Save cancelled".to_string(),
        SaveOutcome::Failed(path, err) => {
            format!("Could not save {}: {err}", save_display_name(path))
        }
    }
}

/// Hitbox of the status-bar language name: `(x, y, w, h)` in
/// physical px. The status text starts at `pad`; the language name
/// follows `prefix` (e.g. `"Ln 3, Col 5    "`), monospace at
/// `char_width` per char. Pure so the layout math is unit-tested.
/// Chip colour for a completion kind label (popup tags).
fn kind_chip_rgb(kind: &str, theme: &crate::theme::Theme) -> [u8; 3] {
    match kind {
        "fn" | "meth" => theme.scope_function,
        "class" | "struct" | "enum" | "trait" | "iface" | "type" | "mod" => theme.scope_type,
        "const" => theme.scope_number,
        "var" => theme.scope_property,
        "snippet" => theme.accent,
        _ => theme.gutter_foreground,
    }
}

fn status_language_rect(
    pad: f32,
    char_width: f32,
    prefix: &str,
    name: &str,
    y: f32,
    h: f32,
) -> (f32, f32, f32, f32) {
    let x = pad + prefix.chars().count() as f32 * char_width;
    let w = name.chars().count() as f32 * char_width + pad * 0.5;
    (x, y, w, h)
}

/// Comment tokens for `Cmd+/` (JSON has no comment syntax).
fn comment_tokens(language: LanguageId) -> Option<CommentTokens> {
    match language {
        LanguageId::Rust
        | LanguageId::TypeScript
        | LanguageId::Tsx
        | LanguageId::JavaScript
        | LanguageId::C
        | LanguageId::Cpp
        | LanguageId::Go
        | LanguageId::Java
        | LanguageId::CSharp
        | LanguageId::Groovy
        | LanguageId::Php => Some(CommentTokens::line_and_block("//", "/*", "*/")),
        LanguageId::Sql => Some(CommentTokens::line_and_block("--", "/*", "*/")),
        LanguageId::Lua => Some(CommentTokens::line_and_block("--", "--[[", "]]")),
        LanguageId::Python
        | LanguageId::Yaml
        | LanguageId::Toml
        | LanguageId::Bash
        | LanguageId::PowerShell => Some(CommentTokens::line("#")),
        LanguageId::Ini => Some(CommentTokens::line(";")),
        LanguageId::Html | LanguageId::Markdown => Some(CommentTokens::block("<!--", "-->")),
        LanguageId::Css => Some(CommentTokens::block("/*", "*/")),
        LanguageId::Json | LanguageId::PlainText => None,
    }
}

/// If the caret at `caret` touches a bracket char (just before or just
/// at the caret), returns both char indices of the matching pair.
fn matching_bracket(chars: &[char], caret: usize) -> Option<(usize, usize)> {
    let close_of = |c: char| match c {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        other => other,
    };
    let open_of = |c: char| match c {
        ')' => '(',
        ']' => '[',
        '}' => '{',
        other => other,
    };
    let pair = |c: char| -> Option<(char, char, bool)> {
        // (open, close, is_open)
        match c {
            '(' | '[' | '{' => Some((c, close_of(c), true)),
            ')' | ']' | '}' => Some((open_of(c), c, false)),
            _ => None,
        }
    };
    for idx in [caret.checked_sub(1), Some(caret)] {
        let Some(idx) = idx else { continue };
        let Some(&c) = chars.get(idx) else {
            continue;
        };
        let Some((open, close, is_open)) = pair(c) else {
            continue;
        };
        if is_open {
            let mut depth = 0usize;
            for (j, &other) in chars.iter().enumerate().skip(idx + 1) {
                if other == open {
                    depth += 1;
                } else if other == close {
                    if depth == 0 {
                        return Some((idx, j));
                    }
                    depth -= 1;
                }
            }
        } else {
            let mut depth = 0usize;
            for j in (0..idx).rev() {
                let other = chars[j];
                if other == close {
                    depth += 1;
                } else if other == open {
                    if depth == 0 {
                        return Some((j, idx));
                    }
                    depth -= 1;
                }
            }
        }
    }
    None
}

/// Char-range deletions removing trailing spaces/tabs on every line
/// (the save pipeline's trim step, as one `Editor::apply_edits` batch).
fn trailing_whitespace_edits(editor: &Editor) -> Vec<(std::ops::Range<usize>, String)> {
    let buffer = editor.buffer();
    let mut edits = Vec::new();
    for line in 0..buffer.len_lines() {
        let content = buffer.line_content(line);
        let trimmed_len = content.trim_end_matches([' ', '\t']).chars().count();
        let start = buffer.line_to_char(line);
        if trimmed_len < content.chars().count() {
            edits.push((
                start + trimmed_len..start + content.chars().count(),
                String::new(),
            ));
        }
    }
    edits
}

/// Splits `line_text` into coloured segments using the highlight spans
/// overlapping it. `line_byte_start` is the byte offset of the line in
/// the whole document (spans use document byte offsets).
fn line_segments(
    line_text: &str,
    line_byte_start: usize,
    spans: &[HighlightSpan],
    theme: &Theme,
) -> Vec<(String, Color)> {
    let line_end = line_byte_start + line_text.len();
    let mut points: Vec<usize> = vec![0, line_text.len()];
    let mut covering: Vec<&HighlightSpan> = Vec::new();
    for span in spans {
        if span.end <= line_byte_start || span.start >= line_end {
            continue;
        }
        covering.push(span);
        points.push(
            span.start
                .saturating_sub(line_byte_start)
                .min(line_text.len()),
        );
        points.push(
            span.end
                .saturating_sub(line_byte_start)
                .min(line_text.len()),
        );
    }
    points.sort_unstable();
    points.dedup();
    let default = theme.foreground;
    let mut out: Vec<(String, Color)> = Vec::new();
    for window in points.windows(2) {
        let (a, b) = (window[0], window[1]);
        if a >= b {
            continue;
        }
        let byte_at = line_byte_start + a;
        let rgb = covering
            .iter()
            .find(|s| s.start <= byte_at && byte_at < s.end)
            .map_or(default, |s| theme.scope_color(&s.scope));
        out.push((
            line_text[a..b].to_string(),
            Color::rgb(rgb[0], rgb[1], rgb[2]),
        ));
    }
    if out.is_empty() {
        out.push((
            String::new(),
            Color::rgb(default[0], default[1], default[2]),
        ));
    }
    out
}

/// One laid-out glyph's hitbox, relative to its line's text origin.
#[derive(Debug, Clone, Copy)]
struct GlyphBound {
    start_byte: usize,
    end_byte: usize,
    x: f32,
    w: f32,
}

/// Layout retained from the last frame for mouse hit-testing.
#[derive(Debug, Clone)]
struct LineInfo {
    line_idx: usize,
    top: f32,
    height: f32,
    origin_x: f32,
    glyphs: Vec<GlyphBound>,
    /// Char index of this line's first content char in the document.
    line_start_char: usize,
    /// Text actually shaped (committed line, or line+preedit splice).
    display_text: String,
    /// Byte range of spliced preedit text in `display_text`, if any.
    preedit_range: Option<(usize, usize)>,
    /// First char column of the underlying buffer line shown
    /// in this visual row (0 unless word-wrapped).
    col_start: usize,
}

/// `Renderer` that rasterises each physical glyph through the swash
/// cache into the atlas and emits a textured quad.
struct GlyphRenderer<'a> {
    // Raw pointer, not `&mut`: cosmic-text 0.19's `Buffer::render`
    // takes `&mut FontSystem` alongside `&mut renderer`, so a borrow
    // held here would double-borrow. The pointee outlives every
    // renderer (callers own it across the render call).
    font_system: *mut FontSystem,
    cache: &'a mut SwashCache,
    atlas: &'a mut Atlas,
    quads: &'a mut Quads,
    origin_x: f32,
    origin_y: f32,
}

impl Renderer for GlyphRenderer<'_> {
    fn rectangle(&mut self, _x: i32, _y: i32, _w: u32, _h: u32, _color: Color) {
        // Buffer::render only emits glyphs; rectangles are drawn by
        // the caller through Quads::rect.
    }

    fn glyph(&mut self, glyph: PhysicalGlyph, color: Color) {
        // SAFETY: see the field note — the caller keeps the
        // FontSystem alive and unmoved for the whole render call.
        let font_system = unsafe { &mut *self.font_system };
        let Some(image) = self.cache.get_image(font_system, glyph.cache_key) else {
            return;
        };
        let placement = image.placement;
        let (w, h) = (placement.width, placement.height);
        if w == 0 || h == 0 {
            return;
        }
        // Persistent atlas (Phase 5): a glyph rasterised in an
        // earlier frame reuses its texels — no re-pack, no re-upload.
        // The cache key covers font, size, subpixel bin, and weight,
        // so a hit is an exact raster match.
        let (ax, ay, gw, gh) = match self.atlas.glyph_entry(&glyph.cache_key) {
            Some((x, y, ew, eh)) => (x, y, ew, eh),
            None => {
                let Some((x, y)) = self.atlas.pack(w, h) else {
                    // Full: drop this glyph for this frame (Phase 1
                    // behaviour) and reset at the next frame boundary
                    // instead of invalidating quads already emitted.
                    self.atlas.mark_full();
                    return;
                };
                match image.content {
                    SwashContent::Color if image.data.len() >= (w * h * 4) as usize => {
                        self.atlas.put_color(x, y, w, h, &image.data);
                    }
                    SwashContent::SubpixelMask => {
                        let alpha: Vec<u8> = image
                            .data
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .map(|triple| triple[1])
                            .collect();
                        self.atlas.put_mask(x, y, w, h, &alpha);
                    }
                    _ => {
                        self.atlas.put_mask(x, y, w, h, &image.data);
                    }
                }
                self.atlas.insert_glyph(glyph.cache_key, x, y, w, h);
                (x, y, w, h)
            }
        };
        // Colour-vs-mask is a property of the glyph (in the cache
        // key), so a hit reuses the same content type as the miss
        // path computed above.
        let is_color = matches!(image.content, SwashContent::Color)
            && image.data.len() >= (gw * gh * 4) as usize;
        let (uv_min, uv_max) = self.atlas.uv_rect(ax, ay, gw, gh);
        let quad_color = if is_color {
            [1.0, 1.0, 1.0, 1.0]
        } else {
            let (r, g, b, a) = color.as_rgba_tuple();
            [
                f32::from(r) / 255.0,
                f32::from(g) / 255.0,
                f32::from(b) / 255.0,
                f32::from(a) / 255.0,
            ]
        };
        self.quads.textured(
            self.origin_x + glyph.x as f32 + placement.left as f32,
            self.origin_y + glyph.y as f32 - placement.top as f32,
            w as f32,
            h as f32,
            uv_min,
            uv_max,
            quad_color,
        );
    }
}

/// Shapes one line of coloured segments at `(x, y_top)` into
/// `quads`/`atlas`; optionally collects glyph hitboxes. Returns the
/// laid-out width. `line_buffer` is reused across all lines of a
/// frame (one shaping buffer, reset per line).
#[allow(clippy::too_many_arguments)]
fn draw_segments(
    font_system: &mut FontSystem,
    cache: &mut SwashCache,
    line_buffer: &mut Buffer,
    atlas: &mut Atlas,
    quads: &mut Quads,
    segments: &[(String, Color)],
    default_attrs: &Attrs,
    x: f32,
    y_top: f32,
    width: f32,
    height: f32,
    collect: Option<&mut Vec<GlyphBound>>,
) -> f32 {
    line_buffer.set_size(Some(width.max(1.0)), Some(height.max(1.0)));
    let spans: Vec<(&str, Attrs)> = segments
        .iter()
        .map(|(text, color)| (text.as_str(), default_attrs.clone().color(*color)))
        .collect();
    line_buffer.set_rich_text(spans, default_attrs, Shaping::Advanced, None);
    // cosmic-text 0.19: layout_runs() only returns already-shaped
    // lines; without this the glyph bounds/widths below are empty
    // (rendering still worked because render() shapes internally,
    // but hit-testing silently collapsed to end-of-line).
    line_buffer.shape_until_scroll(font_system, false);
    let mut laid_width = 0.0f32;
    if let Some(bounds) = collect {
        for run in line_buffer.layout_runs() {
            laid_width = laid_width.max(run.line_w);
            for glyph in run.glyphs {
                bounds.push(GlyphBound {
                    start_byte: glyph.start,
                    end_byte: glyph.end,
                    x: glyph.x,
                    w: glyph.w,
                });
            }
        }
    } else {
        for run in line_buffer.layout_runs() {
            laid_width = laid_width.max(run.line_w);
        }
    }
    let mut renderer = GlyphRenderer {
        font_system: font_system as *mut FontSystem,
        cache,
        atlas,
        quads,
        origin_x: x,
        origin_y: y_top,
    };
    line_buffer.render(font_system, &mut renderer, Color::rgb(255, 255, 255));
    laid_width
}

/// UV rect for file-icon `stem` in the glyph atlas, packing its
/// rasterized bitmap on first use (and again after any atlas
/// reset cleared `rects`). `None` when the icon cannot rasterize
/// or the atlas is full (the caller then draws no icon that
/// frame). Free function over the two atlas fields so tab-bar
/// drawing can call it while iterating `self.tabs`.
fn icon_uv_rect(
    atlas: &mut Atlas,
    rects: &mut std::collections::HashMap<String, (u32, u32, u32, u32)>,
    stem: &str,
) -> Option<([f32; 2], [f32; 2])> {
    if let Some(&(x, y, w, h)) = rects.get(stem) {
        return Some(atlas.uv_rect(x, y, w, h));
    }
    let pixels = crate::fileicons::rasterize(stem)?;
    let side = crate::fileicons::ICON_PIXELS;
    let (x, y) = atlas.pack(side, side)?;
    atlas.put_color(x, y, side, side, &pixels);
    rects.insert(stem.to_string(), (x, y, side, side));
    Some(atlas.uv_rect(x, y, side, side))
}

/// Shapes `segments` into `line_buffer` (no rendering yet), collecting
/// glyph hitboxes into `bounds`. Split from rendering so selection /
/// highlight rects can be queued before the glyphs that sit on them.
#[allow(clippy::too_many_arguments)]
fn shape_segments(
    font_system: &mut FontSystem,
    line_buffer: &mut Buffer,
    segments: &[(String, Color)],
    default_attrs: &Attrs,
    width: f32,
    height: f32,
    bounds: &mut Vec<GlyphBound>,
) -> f32 {
    line_buffer.set_size(Some(width.max(1.0)), Some(height.max(1.0)));
    let spans: Vec<(&str, Attrs)> = segments
        .iter()
        .map(|(text, color)| (text.as_str(), default_attrs.clone().color(*color)))
        .collect();
    line_buffer.set_rich_text(spans, default_attrs, Shaping::Advanced, None);
    // Shape before layout_runs (see draw_segments): 0.19 returns
    // only already-shaped lines.
    line_buffer.shape_until_scroll(font_system, false);
    let mut laid_width = 0.0f32;
    bounds.clear();
    for run in line_buffer.layout_runs() {
        laid_width = laid_width.max(run.line_w);
        for glyph in run.glyphs {
            bounds.push(GlyphBound {
                start_byte: glyph.start,
                end_byte: glyph.end,
                x: glyph.x,
                w: glyph.w,
            });
        }
    }
    laid_width
}

/// Renders the currently shaped `line_buffer` at `(x, y_top)`.
fn render_shaped(
    font_system: &mut FontSystem,
    cache: &mut SwashCache,
    line_buffer: &mut Buffer,
    atlas: &mut Atlas,
    quads: &mut Quads,
    x: f32,
    y_top: f32,
) {
    let mut renderer = GlyphRenderer {
        font_system: font_system as *mut FontSystem,
        cache,
        atlas,
        quads,
        origin_x: x,
        origin_y: y_top,
    };
    line_buffer.render(font_system, &mut renderer, Color::rgb(255, 255, 255));
}

/// X offset (relative to line origin) of a byte index in a line, from
/// laid-out glyph hitboxes. `byte == text_len` maps past the last glyph.
fn x_for_byte(bounds: &[GlyphBound], byte: usize) -> f32 {
    for b in bounds {
        if byte < b.start_byte {
            return b.x;
        }
        if byte < b.end_byte {
            let span = (b.end_byte - b.start_byte).max(1) as f32;
            return b.x + (byte - b.start_byte) as f32 / span * b.w;
        }
    }
    bounds.last().map_or(0.0, |b| b.x + b.w)
}

/// Char index of `byte` in `text`, clamped to the char count.
fn byte_to_char_in(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

/// Byte index of char `char_idx` in `text`, clamped.
fn char_to_byte_in(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map_or(text.len(), |(byte, _)| byte)
}

/// The winit application state.
struct App {
    initial_paths: Vec<PathBuf>,
    started: bool,
    setup_error: Option<String>,
    window: Option<std::sync::Arc<Window>>,
    gpu: Option<Gpu>,
    font_system: FontSystem,
    swash: SwashCache,
    syntax: SyntaxEngine,
    atlas: Atlas,
    /// Packed Material-icon texel rects by SVG stem; cleared
    /// whenever the atlas resets (icons re-pack on next draw).
    icon_rects: std::collections::HashMap<String, (u32, u32, u32, u32)>,
    theme: Theme,
    /// The font family the layout code names explicitly
    /// (`Family::Name(name)`), or `None` for the generic
    /// monospace family. Leaked to `'static` (one allocation per
    /// font switch); the persisted setting is `font_family`.
    named_family: Option<&'static str>,
    /// The font family setting (persisted to `settings.json`).
    font_family: String,
    /// Sidebar counterpart of `named_family`.
    sidebar_named_family: Option<&'static str>,
    /// Sidebar font family setting (persisted to
    /// `settings.json`; follows the editor family until changed).
    sidebar_font_family: String,
    /// Font size at startup (the Cmd+0 zoom-reset target).
    base_font_size: f32,
    /// Global indent width in columns (1..=16).
    tab_size: u32,
    /// Global Tab behaviour: insert spaces (true) or a tab.
    translate_tabs_to_spaces: bool,
    /// Detect indentation from buffer content when no
    /// per-language override applies to a tab.
    detect_indentation: bool,
    /// Per-language indentation overrides (`syntax_settings`).
    syntax_indent: Vec<crate::SyntaxIndentSetting>,
    /// Render whitespace markers over the text.
    show_whitespaces: bool,
    /// Word wrap for panes (display-rows model). Session-only
    /// toggle (default off, like Sublime's word_wrap default).
    word_wrap: bool,
    /// Fold gutter markers from the last frame:
    /// `(tab_idx, start_line, x, y, w, h)`.
    fold_rects: Vec<(usize, usize, f32, f32, f32, f32)>,
    /// Whether the preferences panel (`Cmd+,`) is open.
    prefs_open: bool,
    /// Preferences panel state (focused row + list positions).
    prefs: crate::prefs::PrefsState,
    /// Theme choices shown in the panel, refreshed on open.
    prefs_theme_choices: Vec<(String, String)>,
    /// Lazily scanned code-font families for the panel (first
    /// preferences open only; never at startup).
    font_families: Option<Vec<String>>,
    /// Panel rect recorded by the last prefs draw (mouse routing).
    prefs_panel_rect: Option<(f32, f32, f32, f32)>,
    /// Row hitboxes recorded by the last prefs draw.
    prefs_row_rects: Vec<(f32, f32, f32, f32, crate::prefs::PrefRow)>,
    /// Font-size `[-]`/`[+]` hitboxes from the last prefs draw.
    prefs_size_minus_rect: Option<(f32, f32, f32, f32)>,
    prefs_size_plus_rect: Option<(f32, f32, f32, f32)>,
    /// Sidebar font-size `[-]`/`[+]` hitboxes from the last draw.
    prefs_sidebar_size_minus_rect: Option<(f32, f32, f32, f32)>,
    prefs_sidebar_size_plus_rect: Option<(f32, f32, f32, f32)>,
    /// Paths forwarded over IPC before the window finished
    /// starting; drained into tabs in `resumed`.
    pending_ipc_paths: Vec<PathBuf>,
    /// Outcome text for the preferences "Terminal" install row.
    terminal_cmd_status: Option<String>,
    tabs: Vec<Tab>,
    scale: f64,
    size_phys: (u32, u32),
    char_width: f32,
    /// Sidebar monospace advance at the sidebar font/size.
    sidebar_char_width: f32,
    modifiers: ModifiersState,
    mouse_pos: (f64, f64),
    mouse_down: bool,
    drag_anchor: Option<usize>,
    last_click: Option<(Instant, f64, f64)>,
    last_click_count: usize,
    internal_clipboard: String,
    preedit: Option<String>,
    clipboard: Option<arboard::Clipboard>,
    line_infos: Vec<LineInfo>,
    tab_rects: Vec<(f32, f32)>,
    /// Hitbox of the status-bar language name from the last frame
    /// `(x, y, w, h)` physical px; clicking it opens the language
    /// picker. `None` in Zen / before the first frame.
    status_language_rect: Option<(f32, f32, f32, f32)>,
    /// Hitbox of the `git:<branch>` status segment; clicking
    /// it opens the branch picker.
    status_branch_rect: Option<(f32, f32, f32, f32)>,
    /// Hitbox of the encoding label segment in the status
    /// bar; clicking it opens the Encoding picker.
    status_encoding_rect: Option<(f32, f32, f32, f32)>,
    /// Line-ending label hitbox in the status bar.
    status_ending_rect: Option<(f32, f32, f32, f32)>,
    /// Fractional mouse-wheel carry for picker scrolling
    /// (trackpad pixel deltas smaller than one row).
    picker_wheel_acc: f32,
    /// Cached local branch names for the branch picker
    /// (refreshed with git status / on picker open).
    git_branches: Vec<String>,
    text_top: f32,
    text_height: f32,
    origin_x: f32,
    caret_px: Option<(f32, f32)>,
    needs_redraw: bool,
    find_bar: FindBarState,
    /// Find in Files panel (`Cmd+Shift+F`; closed = no layout).
    /// Mutually exclusive with the find bar and the picker.
    find_files: FindFilesState,
    /// In-flight worker search for the panel (polled, never joined).
    ff_search_rx: Option<Receiver<SearchResults>>,
    /// In-flight worker replace for the panel.
    ff_replace_rx: Option<Receiver<ReplaceResults>>,
    /// Hitboxes of the panel controls from the last frame:
    /// (target, x, y, w, h) in physical pixels.
    ff_rects: Vec<(FindFilesClick, f32, f32, f32, f32)>,
    /// Hitboxes of the rendered result rows from the last frame.
    ff_row_rects: Vec<(DisplayRow, f32, f32, f32, f32)>,
    /// Visible-window starts of the four panel fields (click caret).
    ff_find_window_start: usize,
    ff_replace_window_start: usize,
    ff_include_window_start: usize,
    ff_exclude_window_start: usize,
    /// Goto Anything / Command Palette picker (closed = no layout).
    picker: PickerState,
    /// Workspace root derived from the launch paths, if any.
    workspace_root: Option<PathBuf>,
    /// Whether `workspace_root` was explicitly chosen (folder
    /// opened or passed on the command line / restored from
    /// session) vs derived from tab paths at startup. Only
    /// explicit roots are persisted back into the session, so
    /// a derived guess never locks itself in.
    root_explicit: bool,
    /// Workspace file snapshot published by the background index
    /// worker (empty until the first snapshot lands).
    workspace_files: Vec<PathBuf>,
    workspace_walked: bool,
    /// Background symbol index (worker thread); `None` without a
    /// workspace root. Polled non-blockingly, never joined here.
    index: Option<IndexHandle>,
    /// Flattened index symbols for the `@` picker, rebuilt only
    /// when the snapshot generation changes.
    index_symbols_cache: Vec<WorkspaceSymbol>,
    index_cache_generation: u64,
    /// Hover dwell tracker (600ms) + visible definition popup.
    hover: HoverTracker,
    /// In-flight whole-workspace reference search, if any.
    ref_rx: Option<Receiver<Vec<ReferenceHit>>>,
    /// Matches in the active (possibly dirty) buffer found at
    /// search spawn time; merged with the worker's disk hits.
    ref_buffer_hits: Vec<ReferenceHit>,
    /// Word of the in-flight reference search (Intel picker title).
    ref_word: String,
    /// Transient status-bar notice (index/def/ref feedback).
    notice: Option<String>,
    /// Autocomplete popup state (Phase 3; closed = no layout).
    completion: CompletionState,
    /// Hitboxes of rendered completion rows: (candidate idx, x, y, w, h).
    completion_rects: Vec<(usize, f32, f32, f32, f32)>,
    /// Open editor context menu (right-click), if any.
    context_menu: Option<ContextMenu>,
    /// Context-menu row hitboxes from the last frame:
    /// `(action, enabled, x, y, w, h)`.
    context_rects: Vec<(ContextAction, bool, f32, f32, f32, f32)>,
    /// Editor revision right after an accept: suppresses the popup
    /// refresh triggered by the accept edit itself (the next typed
    /// char bumps the revision and re-enables completion).
    completion_blocked_revision: Option<u64>,
    /// Git branch + sidebar markers (Phase 3), refreshed
    /// synchronously on sidebar open / tab switch.
    git_info: GitInfo,
    /// Canonical-path view of `git_info.statuses` (sidebar paths
    /// come from the workspace walk and may differ by symlink /
    /// relative form from git's absolutized paths).
    git_canonical: std::collections::HashMap<PathBuf, GitFileStatus>,
    /// Memoized `git_status_for` results (cleared on refresh) so
    /// clean sidebar rows don't re-canonicalize on every frame.
    git_lookup_cache: std::collections::HashMap<PathBuf, Option<GitFileStatus>>,
    /// Hitboxes of the picker parts from the last frame.
    picker_rects: Vec<(PickerHit, f32, f32, f32, f32)>,
    /// Char index where the picker input's visible window starts.
    picker_window_start: usize,
    chord_tracker: ChordTracker,
    /// Hitboxes of the find bar parts from the last frame:
    /// (target, x, y, w, h) in physical pixels.
    bar_rects: Vec<(BarClickTarget, f32, f32, f32, f32)>,
    /// Char index where the find field's visible window starts.
    find_window_start: usize,
    /// Whether the find-bar field currently owns the keyboard.
    /// The bar can stay visible with focus back in the editor
    /// (after clicking into the text); typing/clipboard then
    /// act on the buffer, not the field.
    find_field_focused: bool,
    /// Anchor char of an in-progress mouse drag inside the
    /// focused find-bar field, if any.
    find_drag_anchor: Option<usize>,
    /// Char index where the replace field's visible window starts.
    replace_window_start: usize,
    /// Sidebar state (open flag + scroll) and its walked tree.
    sidebar: SidebarState,
    /// Sidebar width in logical px (divider-drag resizable,
    /// persisted in the live session).
    sidebar_width: f32,
    /// True while the sidebar divider is being dragged.
    sidebar_drag: bool,
    /// Last cursor icon set on the window (change-only updates).
    cursor_icon: winit::window::CursorIcon,
    sidebar_entries: Vec<SidebarEntry>,
    sidebar_built: bool,
    /// Hitboxes of visible sidebar rows: (entry idx, x, y, w, h).
    sidebar_rects: Vec<(usize, f32, f32, f32, f32)>,
    /// Sidebar region from the last frame (x, y, w, h); None when
    /// the sidebar is hidden by width even if toggled open.
    sidebar_rect: Option<(f32, f32, f32, f32)>,
    /// Vertical split (two distinct tabs); None = single pane.
    /// Invariant while split: `active` is the focused pane's tab.
    /// Split grid: rows of panes (the focused pane is
    /// `pane_focus`). Always at least one pane.
    panes: Vec<Vec<Pane>>,
    /// `(row, col)` of the focused pane; `active` mirrors its tab.
    pane_focus: (usize, usize),
    next_pane_id: u64,
    /// Pane rects from the last frame: `(pane_id, x, y, w, h)`.
    pane_rects: Vec<(u64, f32, f32, f32, f32)>,
    /// Per-pane line infos for unfocused panes (the focused
    /// pane's infos live in `line_infos`).
    infos_by_pane: std::collections::HashMap<u64, Vec<LineInfo>>,
    /// Active two-file compare (see `CompareState`).
    compare: Option<CompareState>,
    /// Scroll offset (physical px) of the right pane.
    /// Laid-out lines of the left/single and right panes from the
    /// last frame (mouse hit-testing per pane).
    /// Minimap strip from the last frame (x, y, w, h); None when
    /// hidden (window too narrow).
    minimap_rect: Option<(f32, f32, f32, f32)>,
    /// Sampling used to build the last minimap bars (click invert).
    minimap_sampling: crate::panels::MinimapSampling,
    /// Tab a text drag started in (drag continues in that pane).
    drag_tab: Option<usize>,
    /// Pane the current text drag started in (drag continuation
    /// resolves against it, not the focused pane).
    drag_pane: Option<u64>,
    /// Physical press point of the current left-button press;
    /// drag continuations within a few px of it are treated as
    /// press jitter so a click-count selection (word/line)
    /// is not shrunk by the synthetic/resting move event that
    /// follows a press.
    drag_start: Option<(f64, f64)>,
    /// A minimap drag is in progress (mouse held on the strip).
    minimap_drag: bool,
    /// Whether the theme setting is `"auto"` (follows the macOS
    /// appearance via winit theme events).
    theme_auto: bool,
    /// The current theme setting name (as handed in via
    /// `UiOptions`, then updated by the theme picker; persisted
    /// to `settings.json` on every picker accept).
    theme_name: String,
    /// Logical font size in points from the options.
    font_size: f32,
    /// Sidebar tree font size in points, independent of the
    /// editor size once customized.
    sidebar_font_size: f32,
    /// Data directory for `keybindings.json`/`session.json`/
    /// `themes/`; `None` disables file-backed persistence.
    data_dir: Option<PathBuf>,
    /// This process is a child window (Cmd+N): skip live-session
    /// restore and never write `session.json` (`write_session` and
    /// the debounce poll both honour this).
    child_window: bool,
    /// User key bindings (`keybindings.json`), dispatched before
    /// the built-in editor shortcuts.
    keybindings: KeyBindings,
    /// Snippets loaded at startup (built-ins + files); Tab
    /// expansion and the Insert Snippet picker read this list.
    snippets: Vec<Snippet>,
    /// Active snippet tab-stop session (typing inside fields
    /// adjusts it via the `edit_active` text diff; arrows, Esc,
    /// clicks, tab switches, and overlays drop it).
    snippet_session: Option<SnippetSession>,
    /// Macro recorder state (captures at the `dispatch_command`
    /// and `edit_active` choke points while active).
    macro_recorder: MacroRecorder,
    /// Steps of the last recorded/loaded macro available for
    /// playback (empty = no macro).
    macro_steps: Vec<MacroStep>,
    /// Whether a macro playback loop is currently running
    /// (capture is suspended and re-entrant Play is ignored).
    macro_playing: bool,
    /// Nesting depth of dispatch_command execution; text edits
    /// made inside a dispatched command are captured as the
    /// command step only, not also as text diffs.
    macro_suppress: u32,
    /// Recent-files list (shell seed merged with the session
    /// file's list); kept fresh in every session snapshot.
    recent_files: Vec<PathBuf>,
    /// Session tabs to restore at startup (empty when CLI file
    /// paths take precedence or no session exists).
    restore_tabs: Vec<LiveTab>,
    /// Active-tab index / split pair from the restored session.
    restore_active: usize,
    restore_split: Option<LiveSplit>,
    /// Cheap change signature of the last session snapshot
    /// written (or taken at startup); the debounce compares
    /// against it in `about_to_wait`.
    session_signature: Option<String>,
    /// When the last session write happened (debounce clock).
    session_last_write: Option<Instant>,
    /// Native menu bar (muda), built once in `resumed()` and kept
    /// alive for the app's lifetime; `None` until then.
    menu: Option<muda::Menu>,
    /// Distraction-Free (Zen) mode: chrome hidden, focused pane
    /// centred (see `zen.rs`); the window is also borderless
    /// fullscreen while on.
    zen: bool,
    /// Spell checking toggle (palette); off by default.
    spell_enabled: bool,
    /// Merged spellcheck dictionary, or `None` when no `.dic`
    /// file was found (toggling on then only reports a notice).
    spell_dict: Option<Dictionary>,
    /// In-progress Option+drag column selection:
    /// `(tab_idx, anchor_char)`.
    column_drag: Option<(usize, usize)>,
    /// Set once the first frame has been presented (timing log).
    first_frame_logged: bool,
    /// Suppresses picker character inserts leaked by the chord
    /// that opened the picker (Phase 5; see `chordguard.rs`).
    chord_guard: crate::chordguard::ChordGuard,
    /// Embedded-Python console panel (Phase 5; `python` feature
    /// only — without it the palette command shows a notice and
    /// no panel state exists).
    #[cfg(feature = "python")]
    py_console: PythonConsoleState,
    /// Panel rect (x, y, w, h) from the last frame; click target
    /// for placing the console input caret.
    #[cfg(feature = "python")]
    py_console_rect: Option<(f32, f32, f32, f32)>,
    /// Input-field rect + visible-window start from the last frame.
    #[cfg(feature = "python")]
    py_console_input_rect: Option<(f32, f32, f32, f32)>,
    #[cfg(feature = "python")]
    py_console_window_start: usize,
}

/// Loads one font system containing both the editor and sidebar
/// families.
///
/// Both-Menlo takes the direct-load fast path (a Menlo.ttc load
/// into a fresh fontdb, no system scan) when present and
/// parseable; any other requested family needs the full system
/// scan (only ever paid on an explicit non-Menlo request, never
/// on the default startup path where the sidebar follows the
/// editor). Returns the system plus the family each surface
/// should name explicitly (`Some(family)`/`Some("Menlo")`
/// fallback), or `None` when even Menlo is unavailable (generic
/// monospace then). An unknown family falls back to Menlo so text
/// always renders.
fn load_font_system_for_two(
    editor_family: &str,
    sidebar_family: &str,
) -> (FontSystem, Option<String>, Option<String>) {
    let menlo_path = Path::new("/System/Library/Fonts/Menlo.ttc");
    let load_menlo_direct = |menlo_path: &Path| -> Option<FontSystem> {
        let bytes = std::fs::read(menlo_path).ok()?;
        let mut db = fontdb::Database::new();
        db.load_font_data(bytes);
        let menlo_ok = db
            .query(&fontdb::Query {
                families: &[fontdb::Family::Name("Menlo")],
                stretch: fontdb::Stretch::Normal,
                style: fontdb::Style::Normal,
                weight: fontdb::Weight::NORMAL,
            })
            .is_some();
        menlo_ok.then(|| {
            db.set_monospace_family("Menlo");
            let locale = sys_locale::get_locale().unwrap_or_else(|| "en-US".to_string());
            FontSystem::new_with_locale_and_db(locale, db)
        })
    };
    let menlo_fallback = |menlo_path: &Path| menlo_path.exists().then(|| "Menlo".to_string());
    let is_menlo = |family: &str| family.eq_ignore_ascii_case("Menlo");
    if is_menlo(editor_family) && is_menlo(sidebar_family) {
        return match load_menlo_direct(menlo_path) {
            Some(system) => (system, Some("Menlo".to_string()), Some("Menlo".to_string())),
            None => {
                let fallback = menlo_fallback(menlo_path);
                (FontSystem::new(), fallback.clone(), fallback)
            }
        };
    }
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    // Menlo may not be part of the system scan on every setup;
    // load it directly when available so it can serve as the
    // fallback (and as an explicitly requested surface font).
    let has_menlo = |db: &fontdb::Database| {
        db.query(&fontdb::Query {
            families: &[fontdb::Family::Name("Menlo")],
            stretch: fontdb::Stretch::Normal,
            style: fontdb::Style::Normal,
            weight: fontdb::Weight::NORMAL,
        })
        .is_some()
    };
    if !has_menlo(&db)
        && let Ok(bytes) = std::fs::read(menlo_path)
    {
        db.load_font_data(bytes);
    }
    let resolve = |db: &fontdb::Database, family: &str| -> Option<String> {
        let found = db
            .query(&fontdb::Query {
                families: &[fontdb::Family::Name(family)],
                stretch: fontdb::Stretch::Normal,
                style: fontdb::Style::Normal,
                weight: fontdb::Weight::NORMAL,
            })
            .is_some();
        if found {
            Some(family.to_string())
        } else if has_menlo(db) {
            Some("Menlo".to_string())
        } else {
            menlo_fallback(menlo_path)
        }
    };
    let named_editor = resolve(&db, editor_family);
    let named_sidebar = resolve(&db, sidebar_family);
    db.set_monospace_family(
        named_editor
            .clone()
            .or_else(|| named_sidebar.clone())
            .unwrap_or_else(|| "Menlo".to_string()),
    );
    let locale = sys_locale::get_locale().unwrap_or_else(|| "en-US".to_string());
    (
        FontSystem::new_with_locale_and_db(locale, db),
        named_editor,
        named_sidebar,
    )
}

/// Leaks a font family name to feed `Attrs<'static>`/`Family::Name`.
/// One small allocation per font switch (bounded by the number of
/// switches); the alternative — restructuring every layout call
/// site around a borrowed family — is far more invasive.
fn leak_family_name(name: String) -> &'static str {
    Box::leak(name.into_boxed_str())
}

/// Scans the system fonts once and returns the sorted, deduped
/// monospace/code family names offered by the preferences panel
/// (see [`crate::prefs::family_is_code_candidate`]). Menlo is
/// always present (inserted first when the scan somehow misses
/// it). Runs on first preferences open only — never at startup.
fn scan_font_families() -> Vec<String> {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let mut families: Vec<String> = db
        .faces()
        .filter_map(|face| face.families.first().map(|(name, _)| name.clone()))
        .filter(|name| crate::prefs::family_is_code_candidate(name))
        .collect();
    families.sort_by_key(|a| a.to_lowercase());
    families.dedup();
    if !families.iter().any(|f| f.eq_ignore_ascii_case("Menlo")) {
        families.insert(0, "Menlo".to_string());
    }
    families
}

impl App {
    fn new(paths: Vec<PathBuf>, options: crate::UiOptions) -> Self {
        let options = options.sanitized();
        // Font load (Phase 5 measurement: the fontdb system scan
        // inside FontSystem::new() dominated startup — ~130-180ms
        // cold, ~13-21ms warm on the M4 — while a direct Menlo load
        // is ~0ms). Try the direct Menlo-only load first and fall
        // back to the full system scan only when Menlo is absent or
        // yields no usable face. Trade-off of the direct path: the
        // database holds only Menlo's faces, so glyphs outside
        // Menlo (CJK, colour emoji, rare symbols) are skipped by
        // the renderer instead of falling back to a system font.
        let font_t = Instant::now();
        let (font_system, named_family, sidebar_named_family) = load_font_system_for_two(
            &options.font_family,
            &options
                .sidebar_font_family
                .clone()
                .unwrap_or_else(|| options.font_family.clone()),
        );
        let named_family = named_family.map(leak_family_name);
        let sidebar_named_family = sidebar_named_family.map(leak_family_name);
        crate::timing::duration("font_load", font_t.elapsed());
        // Live session: restored only when no CLI file args were
        // given (a directory arg still sets the workspace below
        // and does not block restore). CLI files take precedence
        // for tabs; the recent list is kept either way.
        // Child window (Cmd+N process): no session restore and no
        // session saving at all, so this process cannot clobber the
        // primary window's session.json. Set via UiOptions by the
        // shell and/or directly via the RUSTEDIT_CHILD_WINDOW env
        // var the spawner sets — either route marks the process.
        let child_window = options.child_window
            || is_child_window_env(std::env::var_os(crate::CHILD_WINDOW_ENV).as_deref());
        let live_session = if child_window {
            LiveSession::default()
        } else {
            options
                .data_dir
                .as_deref()
                .map_or_else(LiveSession::default, LiveSession::load)
        };
        let has_cli_files = paths.iter().any(|p| !p.is_dir());
        let (restore_tabs, restore_active, restore_split) = if child_window || has_cli_files {
            (Vec::new(), 0, None)
        } else {
            (
                live_session.tabs.clone(),
                live_session.active_index(),
                live_session.valid_split(),
            )
        };
        // Recent files: the shell seed wins order, then the
        // session file's list, deduped and capped.
        let mut recent_files: Vec<PathBuf> = Vec::new();
        for path in options
            .recent_files
            .iter()
            .chain(live_session.recent_files.iter())
        {
            if !recent_files.contains(path) {
                recent_files.push(path.clone());
            }
        }
        recent_files.truncate(crate::session::MAX_RECENT_FILES);
        let (root, root_explicit) = match workspace_root_for_paths(&paths) {
            Some(r) => (Some(r), true),
            None => match live_session.workspace_root.clone().filter(|p| p.is_dir()) {
                Some(r) => (Some(r), true),
                None => {
                    let restored_paths: Vec<PathBuf> =
                        restore_tabs.iter().filter_map(|t| t.path.clone()).collect();
                    (workspace_root_for_paths(&restored_paths), false)
                }
            },
        };
        // Sidebar defaults open when a workspace folder is
        // present (an explicit session choice wins), at the
        // persisted width when there is one.
        let sidebar_open_initial = live_session.sidebar_open.unwrap_or_else(|| root.is_some());
        let sidebar_width_initial = live_session.sidebar_width.map_or(SIDEBAR_W_LOGICAL, |w| {
            w.clamp(
                crate::panels::MIN_SIDEBAR_W_LOGICAL,
                crate::panels::MAX_SIDEBAR_W_LOGICAL,
            )
        });
        // Theme: "auto" resolves against the live window theme in
        // resumed(); everything else resolves now (custom JSON
        // colour schemes layered over the dark builtin, with a
        // status-bar notice instead of a panic on bad files).
        let theme_auto = options.theme_is_auto();
        let (theme, theme_notice) = if theme_auto {
            (Theme::dark(), None)
        } else {
            resolve_theme(&options.theme, options.data_dir.as_deref(), root.as_deref())
        };
        let (keybindings, keys_notice) = KeyBindings::load(options.data_dir.as_deref());
        // Snippets + last macro load alongside the other data
        // files; failures become status-bar notices, never
        // startup errors.
        let (snippets, snippets_notice) =
            crate::snippets::load_snippets(options.data_dir.as_deref(), root.as_deref());
        let (loaded_macro, macro_notice) = Macro::load(options.data_dir.as_deref());
        let startup_parts: Vec<String> = [theme_notice, keys_notice, snippets_notice, macro_notice]
            .into_iter()
            .flatten()
            .collect();
        let startup_notice = if startup_parts.is_empty() {
            None
        } else {
            Some(startup_parts.join("; "))
        };
        // Start the background index now (worker thread walks +
        // parses; the UI thread never waits on it).
        let index = root.clone().map(IndexHandle::start);
        // Spellcheck dictionary (merged from every search path);
        // None = no dictionary found, reported only on toggle.
        let spell_dict =
            crate::spell::load_dictionary(options.data_dir.as_deref(), root.as_deref());
        Self {
            initial_paths: paths,
            started: false,
            setup_error: None,
            window: None,
            gpu: None,
            font_system,
            swash: SwashCache::new(),
            syntax: SyntaxEngine::new(),
            atlas: Atlas::new(),
            icon_rects: std::collections::HashMap::new(),
            theme,
            named_family,
            font_family: options.font_family.clone(),
            sidebar_named_family,
            sidebar_font_family: sidebar_named_family
                .map(|n| n.to_string())
                .unwrap_or_else(|| {
                    options
                        .sidebar_font_family
                        .clone()
                        .unwrap_or_else(|| options.font_family.clone())
                }),
            base_font_size: options.font_size,
            tab_size: options.tab_size,
            translate_tabs_to_spaces: options.translate_tabs_to_spaces,
            detect_indentation: options.detect_indentation,
            syntax_indent: options.syntax_indent.clone(),
            show_whitespaces: options.show_whitespaces,
            word_wrap: false,
            fold_rects: Vec::new(),
            prefs_open: false,
            prefs: crate::prefs::PrefsState::new(0, 0, 0),
            prefs_theme_choices: Vec::new(),
            font_families: None,
            prefs_panel_rect: None,
            prefs_row_rects: Vec::new(),
            prefs_size_minus_rect: None,
            prefs_size_plus_rect: None,
            prefs_sidebar_size_minus_rect: None,
            prefs_sidebar_size_plus_rect: None,
            pending_ipc_paths: Vec::new(),
            terminal_cmd_status: None,
            tabs: Vec::new(),
            scale: 1.0,
            size_phys: (0, 0),
            char_width: 0.0,
            sidebar_char_width: 0.0,
            modifiers: ModifiersState::empty(),
            mouse_pos: (0.0, 0.0),
            mouse_down: false,
            drag_anchor: None,
            last_click: None,
            last_click_count: 0,
            internal_clipboard: String::new(),
            preedit: None,
            clipboard: arboard::Clipboard::new().ok(),
            line_infos: Vec::new(),
            tab_rects: Vec::new(),
            status_language_rect: None,
            status_branch_rect: None,
            status_encoding_rect: None,
            status_ending_rect: None,
            picker_wheel_acc: 0.0,
            git_branches: Vec::new(),
            text_top: 0.0,
            text_height: 0.0,
            origin_x: 0.0,
            caret_px: None,
            needs_redraw: true,
            find_bar: FindBarState::new(),
            find_files: FindFilesState::new(),
            ff_search_rx: None,
            ff_replace_rx: None,
            ff_rects: Vec::new(),
            ff_row_rects: Vec::new(),
            ff_find_window_start: 0,
            ff_replace_window_start: 0,
            ff_include_window_start: 0,
            ff_exclude_window_start: 0,
            picker: PickerState::new(),
            workspace_root: root,
            root_explicit,
            workspace_files: Vec::new(),
            workspace_walked: false,
            index,
            index_symbols_cache: Vec::new(),
            index_cache_generation: 0,
            hover: HoverTracker::new(),
            ref_rx: None,
            ref_buffer_hits: Vec::new(),
            ref_word: String::new(),
            notice: startup_notice,
            completion: CompletionState::new(),
            completion_rects: Vec::new(),
            context_menu: None,
            context_rects: Vec::new(),
            completion_blocked_revision: None,
            git_info: GitInfo::default(),
            git_canonical: std::collections::HashMap::new(),
            git_lookup_cache: std::collections::HashMap::new(),
            picker_rects: Vec::new(),
            picker_window_start: 0,
            chord_tracker: ChordTracker::new(),
            bar_rects: Vec::new(),
            find_window_start: 0,
            find_field_focused: false,
            find_drag_anchor: None,
            replace_window_start: 0,
            sidebar: {
                let mut s = SidebarState::new();
                s.set_open(sidebar_open_initial);
                s
            },
            sidebar_width: sidebar_width_initial,
            sidebar_drag: false,
            cursor_icon: winit::window::CursorIcon::Default,
            sidebar_entries: Vec::new(),
            sidebar_built: false,
            sidebar_rects: Vec::new(),
            sidebar_rect: None,
            panes: vec![vec![Pane::new(1, 0)]],
            pane_focus: (0, 0),
            next_pane_id: 2,
            pane_rects: Vec::new(),
            infos_by_pane: std::collections::HashMap::new(),
            compare: None,
            minimap_rect: None,
            minimap_sampling: crate::panels::MinimapSampling::default(),
            drag_tab: None,
            drag_pane: None,
            drag_start: None,
            minimap_drag: false,
            theme_auto,
            theme_name: options.theme.clone(),
            font_size: options.font_size,
            sidebar_font_size: options.sidebar_font_size.unwrap_or(options.font_size),
            data_dir: options.data_dir.clone(),
            child_window,
            keybindings,
            snippets,
            snippet_session: None,
            macro_recorder: MacroRecorder::new(),
            macro_steps: loaded_macro.map_or_else(Vec::new, |m| m.steps),
            macro_playing: false,
            macro_suppress: 0,
            recent_files,
            restore_tabs,
            restore_active,
            restore_split,
            session_signature: None,
            session_last_write: None,
            menu: None,
            zen: false,
            spell_enabled: false,
            spell_dict,
            column_drag: None,
            first_frame_logged: false,
            chord_guard: crate::chordguard::ChordGuard::new(),
            #[cfg(feature = "python")]
            py_console: PythonConsoleState::new(),
            #[cfg(feature = "python")]
            py_console_rect: None,
            #[cfg(feature = "python")]
            py_console_input_rect: None,
            #[cfg(feature = "python")]
            py_console_window_start: 0,
        }
    }

    fn metrics(&self) -> Metrics {
        Metrics::new(self.font_size * self.scale as f32, self.line_height())
    }

    fn sidebar_metrics(&self) -> Metrics {
        Metrics::new(
            self.sidebar_font_size * self.scale as f32,
            self.sidebar_line_height(),
        )
    }

    fn line_height(&self) -> f32 {
        self.font_size * LINE_HEIGHT_RATIO * self.scale as f32
    }

    fn sidebar_line_height(&self) -> f32 {
        self.sidebar_font_size * LINE_HEIGHT_RATIO * self.scale as f32
    }

    fn padding(&self) -> f32 {
        TEXT_PADDING * self.scale as f32
    }

    fn default_attrs(&self) -> Attrs<'static> {
        let fg = self.theme.foreground;
        Attrs::new()
            .family(match self.named_family {
                Some(name) => Family::Name(name),
                None => Family::Monospace,
            })
            .color(Color::rgb(fg[0], fg[1], fg[2]))
    }

    /// Sidebar counterpart of [`Self::default_attrs`]: same
    /// foreground, but the sidebar's own family.
    fn sidebar_attrs(&self) -> Attrs<'static> {
        let fg = self.theme.foreground;
        Attrs::new()
            .family(match self.sidebar_named_family {
                Some(name) => Family::Name(name),
                None => Family::Monospace,
            })
            .color(Color::rgb(fg[0], fg[1], fg[2]))
    }

    /// Measures a probable monospace advance for `attrs` at
    /// `metrics` by shaping a probe string; falls back to a 0.6em
    /// estimate.
    fn measure_char_width(&mut self, attrs: &Attrs, metrics: Metrics) -> f32 {
        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_wrap(Wrap::None);
        buffer.set_size(Some(1000.0), Some(metrics.line_height));
        buffer.set_text("MMMMMMMMMM", attrs, Shaping::Advanced, None);
        // Shape first (0.19 layout_runs returns only shaped lines);
        // without this the probe silently used the 0.6em fallback.
        buffer.shape_until_scroll(&mut self.font_system, false);
        if let Some(run) = buffer.layout_runs().next() {
            let w = run.line_w / 10.0;
            if w > 0.0 {
                return w;
            }
        }
        metrics.font_size * 0.6
    }

    /// Re-probes the editor advance and, alongside it, the
    /// sidebar advance (font-system or scale changes affect both
    /// surfaces).
    fn probe_char_width(&mut self) -> f32 {
        let attrs = self.default_attrs();
        let w = self.measure_char_width(&attrs, self.metrics());
        self.sidebar_char_width = self.probe_sidebar_char_width();
        w
    }

    /// Measures the sidebar advance at the sidebar font/size.
    fn probe_sidebar_char_width(&mut self) -> f32 {
        let attrs = self.sidebar_attrs();
        self.measure_char_width(&attrs, self.sidebar_metrics())
    }

    /// The focused pane (its tab is the active tab).
    fn focused_pane(&self) -> &Pane {
        &self.panes[self.pane_focus.0][self.pane_focus.1]
    }

    fn focused_pane_mut(&mut self) -> &mut Pane {
        let (r, c) = self.pane_focus;
        &mut self.panes[r][c]
    }

    fn focused_pane_id(&self) -> u64 {
        self.focused_pane().id
    }

    /// Active tab index: the focused pane's tab.
    fn active_idx(&self) -> usize {
        self.focused_pane()
            .tab
            .min(self.tabs.len().saturating_sub(1))
    }

    /// Shows `idx` in the focused pane (switch-tab semantics).
    fn set_active_tab(&mut self, idx: usize) {
        self.focused_pane_mut().tab = idx;
    }

    /// `(row, col)` of a pane id, if present.
    fn pane_pos_of_id(&self, id: u64) -> Option<(usize, usize)> {
        self.panes
            .iter()
            .enumerate()
            .find_map(|(r, row)| row.iter().position(|p| p.id == id).map(|c| (r, c)))
    }

    /// Tab index shown in the pane with `id` (`pane_pos_of_id`
    /// returns the grid position, not the tab — hit-testing
    /// needs this).
    fn pane_tab_of_id(&self, id: u64) -> Option<usize> {
        self.panes
            .iter()
            .flatten()
            .find(|pane| pane.id == id)
            .map(|pane| pane.tab)
    }

    fn focus_pane_id_raw(&mut self, id: u64) {
        if let Some(pos) = self.pane_pos_of_id(id) {
            self.pane_focus = pos;
        }
    }

    /// Focuses the first pane showing `tab` (if any).
    fn focus_pane_showing(&mut self, tab: usize) -> bool {
        for (r, row) in self.panes.iter().enumerate() {
            for (c, pane) in row.iter().enumerate() {
                if pane.tab == tab {
                    self.pane_focus = (r, c);
                    return true;
                }
            }
        }
        false
    }

    /// Total number of panes in the grid.
    fn pane_count(&self) -> usize {
        self.panes.iter().map(|row| row.len()).sum()
    }

    /// Allocates a fresh pane id.
    fn alloc_pane_id(&mut self) -> u64 {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        id
    }

    fn active_tab(&self) -> &Tab {
        &self.tabs[self.active_idx().min(self.tabs.len() - 1)]
    }

    fn active_tab_mut(&mut self) -> &mut Tab {
        let idx = self.active_idx().min(self.tabs.len() - 1);
        &mut self.tabs[idx]
    }

    fn update_title(&self) {
        if let Some(window) = &self.window {
            let tab = self.active_tab();
            let dirty = if tab.editor.is_dirty() { "● " } else { "" };
            window.set_title(&format!("{}{}", dirty, tab.title()));
        }
    }

    /// Builds the native macOS menu bar (muda): an app menu plus
    /// File/Edit/View submenus whose items dispatch into the same
    /// [`CommandAction`] registry (clipboard items call the same
    /// helpers the keyboard paths use). Menu events arrive through
    /// the winit user-event channel (see `run_editor`); standard
    /// accelerators are attached, so those chords are handled by
    /// the menu before they reach winit key handling. Called once
    /// from `resumed()` (muda requires the main thread on macOS);
    /// a build failure leaves the app menu-less rather than
    /// crashing startup.
    fn build_native_menu(&mut self) {
        use muda::accelerator::{Accelerator, Code, Modifiers};
        fn item(
            id: &'static str,
            text: &'static str,
            accelerator: Option<Accelerator>,
        ) -> muda::MenuItem {
            muda::MenuItem::with_id(id, text, true, accelerator)
        }
        fn accel(mods: Modifiers, key: Code) -> Option<Accelerator> {
            Some(Accelerator::new(mods, key))
        }
        let meta = Modifiers::META;
        let built = (|| -> muda::Result<muda::Menu> {
            let menu = muda::Menu::new();

            let app_sub = muda::Submenu::new("Rustydit", true);
            app_sub.append(&muda::PredefinedMenuItem::about(None, None))?;
            app_sub.append(&muda::PredefinedMenuItem::separator())?;
            // Settings… (Cmd+,) with an accelerator like the File
            // items; the winit fallback in on_key covers the menu
            // accelerator being consumed differently per macOS state.
            app_sub.append(&item(
                MENU_PREFERENCES,
                "Settings...",
                accel(meta, Code::Comma),
            ))?;
            // Own Quit item (no accelerator): Cmd+Q stays on the
            // winit path so it respects keybindings.json, and a
            // click still flushes the live session before exit.
            app_sub.append(&item("menu.quit", "Quit Rustydit", None))?;
            menu.append(&app_sub)?;

            let file_sub = muda::Submenu::new("File", true);
            file_sub.append(&item(MENU_NEW_TAB, "New Tab", accel(meta, Code::KeyT)))?;
            file_sub.append(&item(
                MENU_NEW_WINDOW,
                "New Window",
                accel(meta, Code::KeyN),
            ))?;
            file_sub.append(&item(MENU_OPEN_FILE, "Open...", accel(meta, Code::KeyO)))?;
            file_sub.append(&item(MENU_OPEN_FOLDER, "Open Folder...", None))?;
            file_sub.append(&item("menu.save", "Save", accel(meta, Code::KeyS)))?;
            file_sub.append(&item(
                MENU_SAVE_AS,
                "Save As...",
                accel(meta | Modifiers::SHIFT, Code::KeyS),
            ))?;
            file_sub.append(&item(MENU_SAVE_ALL, "Save All", None))?;
            file_sub.append(&item(
                "menu.close_tab",
                "Close Tab",
                accel(meta, Code::KeyW),
            ))?;
            menu.append(&file_sub)?;

            let edit_sub = muda::Submenu::new("Edit", true);
            edit_sub.append(&item("menu.undo", "Undo", accel(meta, Code::KeyZ)))?;
            edit_sub.append(&item(
                "menu.redo",
                "Redo",
                accel(meta | Modifiers::SHIFT, Code::KeyZ),
            ))?;
            edit_sub.append(&muda::PredefinedMenuItem::separator())?;
            edit_sub.append(&item("menu.cut", "Cut", accel(meta, Code::KeyX)))?;
            edit_sub.append(&item("menu.copy", "Copy", accel(meta, Code::KeyC)))?;
            edit_sub.append(&item("menu.paste", "Paste", accel(meta, Code::KeyV)))?;
            edit_sub.append(&muda::PredefinedMenuItem::separator())?;
            edit_sub.append(&item("menu.find", "Find", accel(meta, Code::KeyF)))?;
            edit_sub.append(&item(
                "menu.find_in_files",
                "Find in Files",
                accel(meta | Modifiers::SHIFT, Code::KeyF),
            ))?;
            menu.append(&edit_sub)?;

            let view_sub = muda::Submenu::new("View", true);
            view_sub.append(&item(
                "menu.toggle_sidebar",
                "Toggle Sidebar",
                accel(meta, Code::KeyB),
            ))?;
            view_sub.append(&item(
                "menu.toggle_split",
                "Toggle Split Editor",
                accel(meta | Modifiers::ALT, Code::Backslash),
            ))?;
            view_sub.append(&item("menu.zoom_in", "Zoom In", accel(meta, Code::Equal)))?;
            view_sub.append(&item("menu.zoom_out", "Zoom Out", accel(meta, Code::Minus)))?;
            view_sub.append(&item(
                "menu.zoom_reset",
                "Zoom Reset",
                accel(meta, Code::Digit0),
            ))?;
            view_sub.append(&muda::PredefinedMenuItem::separator())?;
            view_sub.append(&item(
                "menu.goto_anything",
                "Goto Anything",
                accel(meta, Code::KeyP),
            ))?;
            view_sub.append(&item("menu.python_console", "Python Console", None))?;
            menu.append(&view_sub)?;

            #[cfg(target_os = "macos")]
            menu.init_for_nsapp();
            Ok(menu)
        })();
        match built {
            Ok(menu) => self.menu = Some(menu),
            Err(err) => eprintln!("editor-ui: native menu unavailable: {err}"),
        }
    }

    /// Dispatches one native-menu activation by its stable id.
    /// Returns `true` when the app should quit (the Quit item
    /// flushes the live session first, here).
    /// Menu Paste: routes to the focused overlay field when
    /// one owns the keyboard. macOS menu accelerators bypass
    /// winit entirely, so the overlay-aware winit clipboard
    /// paths never see Cmd+V while an overlay is open — without
    /// this routing the paste lands in the buffer behind the
    /// find bar. The preferences panel owns the keyboard too
    /// and simply swallows the action.
    fn menu_paste(&mut self) {
        if self.prefs_open {
            return;
        }
        if self.picker.is_open() {
            let text = self.clipboard_text();
            if self.picker.insert_text(&text) {
                self.refresh_picker();
            }
        } else if self.find_bar.is_open() && self.find_field_focused {
            let text = self.clipboard_text();
            if self.find_bar.insert_focused_text(&text) {
                self.refresh_find_matches();
            }
        } else if self.find_files.is_open() {
            let text = self.clipboard_text();
            if self.find_files.insert_focused_text(&text)
                && self.find_files.focus() != FindFilesFocus::Replace
            {
                self.refresh_find_files_search();
            }
        } else if self.python_console_open() {
            #[cfg(feature = "python")]
            {
                let text = self.clipboard_text();
                self.py_console.input_mut().insert_str(&text);
            }
        } else {
            self.paste();
        }
    }

    /// Menu Copy: see [`Self::menu_paste`] for why the routing
    /// exists (focused overlay field wins over the buffer).
    fn menu_copy(&mut self) {
        if self.prefs_open {
            return;
        }
        if self.picker.is_open() {
            let text = selected_text_of(self.picker.input());
            if !text.is_empty() {
                self.set_clipboard_text(text);
            }
        } else if self.find_bar.is_open() && self.find_field_focused {
            let text = selected_text_of(self.find_bar.focused_input());
            if !text.is_empty() {
                self.set_clipboard_text(text);
            }
        } else if self.find_files.is_open() {
            let text = selected_text_of(self.find_files.focused_input());
            if !text.is_empty() {
                self.set_clipboard_text(text);
            }
        } else if self.python_console_open() {
            #[cfg(feature = "python")]
            {
                let text = selected_text_of(self.py_console.input());
                if !text.is_empty() {
                    self.set_clipboard_text(text);
                }
            }
        } else {
            self.copy_selection();
        }
    }

    /// Menu Cut: see [`Self::menu_paste`].
    fn menu_cut(&mut self) {
        if self.prefs_open {
            return;
        }
        if self.picker.is_open() {
            let text = selected_text_of(self.picker.input());
            if !text.is_empty() {
                self.set_clipboard_text(text);
            }
            if self.picker.insert_text("") {
                self.refresh_picker();
            }
        } else if self.find_bar.is_open() && self.find_field_focused {
            let text = selected_text_of(self.find_bar.focused_input());
            if !text.is_empty() {
                self.set_clipboard_text(text);
            }
            if self.find_bar.insert_focused_text("") {
                self.refresh_find_matches();
            }
        } else if self.find_files.is_open() {
            let text = selected_text_of(self.find_files.focused_input());
            if !text.is_empty() {
                self.set_clipboard_text(text);
            }
            if self.find_files.insert_focused_text("")
                && self.find_files.focus() != FindFilesFocus::Replace
            {
                self.refresh_find_files_search();
            }
        } else if self.python_console_open() {
            #[cfg(feature = "python")]
            {
                let text = selected_text_of(self.py_console.input());
                if !text.is_empty() {
                    self.set_clipboard_text(text);
                }
                self.py_console.input_mut().insert_str("");
            }
        } else {
            self.copy_selection();
            self.edit_active(|e| e.delete_selection());
        }
    }

    fn dispatch_menu_event(&mut self, id: &str) -> bool {
        match id {
            "menu.cut" => self.menu_cut(),
            "menu.copy" => self.menu_copy(),
            "menu.paste" => self.menu_paste(),
            "menu.quit" => {
                if self.confirm_quit() {
                    self.write_session();
                    return true;
                }
            }
            _ => {
                if let Some(action) = menu_action_for_id(id) {
                    self.dispatch_command(action);
                }
            }
        }
        self.needs_redraw = true;
        false
    }

    /// Cheap signature of everything the live session persists
    /// (per-tab path/revision/dirty/caret, active tab, split);
    /// compared in `about_to_wait` to debounce session writes
    /// without serializing buffers every poll.
    fn session_signature(&self) -> String {
        let mut sig = String::new();
        for tab in &self.tabs {
            let caret = tab.editor.primary_selection().map_or(0, |s| s.head);
            sig.push_str(&format!(
                "{}|{}|{}|{};",
                tab.path
                    .as_ref()
                    .map_or_else(String::new, |p| p.display().to_string()),
                tab.editor.revision(),
                tab.editor.is_dirty(),
                caret,
            ));
        }
        sig.push_str(&format!("#{}|", self.active_idx()));
        sig.push_str(
            &self
                .panes
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|pane| pane.tab.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .collect::<Vec<_>>()
                .join("/"),
        );
        sig.push_str(&format!("{:?}", self.pane_focus));
        sig.push_str(&format!(
            "|{}|{}|{:?}",
            self.sidebar.is_open(),
            self.sidebar_width as i32,
            self.workspace_root
        ));
        sig
    }

    /// Builds the live session snapshot from the current tabs.
    fn live_session(&self) -> LiveSession {
        let mut session = LiveSession {
            recent_files: self.recent_files.clone(),
            tabs: self
                .tabs
                .iter()
                .map(|tab| LiveTab {
                    path: tab.path.clone(),
                    name: tab.title(),
                    contents: if tab.editor.is_dirty() {
                        Some(tab.editor.text())
                    } else {
                        None
                    },
                    caret: tab.editor.primary_selection().map_or(0, |s| s.head),
                })
                .collect(),
            active_tab: self.active_idx(),
            split: if self.panes.len() == 1 && self.panes[0].len() == 2 {
                Some(LiveSplit {
                    left: self.panes[0][0].tab,
                    right: self.panes[0][1].tab,
                    focus_right: self.pane_focus == (0, 1),
                })
            } else {
                None
            },
            sidebar_open: Some(self.sidebar.is_open()),
            sidebar_width: Some(self.sidebar_width),
            workspace_root: if self.root_explicit {
                self.workspace_root.clone()
            } else {
                None
            },
            saved_at_unix: 0,
            ..LiveSession::default()
        };
        // Open tabs are the most recent files (first tab foremost),
        // ahead of the shell/session seed list.
        for tab in self.tabs.iter().rev() {
            if let Some(path) = &tab.path {
                session.touch_recent(path);
            }
        }
        session
    }

    /// Writes the live session now (quit path and debounce expiry).
    /// A failed write is left silent here: the next poll/quit
    /// retries because the signature is only latched on success.
    fn write_session(&mut self) {
        // Child windows never write session.json (see App::new):
        // the primary process owns the one session file.
        if self.child_window {
            return;
        }
        let Some(dir) = self.data_dir.clone() else {
            return;
        };
        if self.tabs.is_empty() {
            return;
        }
        let mut session = self.live_session();
        if session.save(&dir).is_ok() {
            self.session_signature = Some(self.session_signature());
            self.session_last_write = Some(Instant::now());
        }
    }

    /// Debounced session poll called from `about_to_wait`: writes
    /// when the snapshot changed and the debounce window passed,
    /// and returns the deadline to wake at while a write is due.
    fn session_poll_deadline(&mut self) -> Option<Instant> {
        if self.child_window || self.data_dir.is_none() || self.tabs.is_empty() {
            return None;
        }
        let signature = self.session_signature();
        if self.session_signature.as_deref() == Some(signature.as_str()) {
            return None;
        }
        let now = Instant::now();
        let due = self
            .session_last_write
            .map_or(now, |t| t + SESSION_DEBOUNCE);
        if now >= due {
            self.write_session();
            None
        } else {
            Some(due)
        }
    }

    /// Runs an editor mutation, then re-syncs syntax (incrementally,
    /// via byte-diff), keeps the caret visible, and marks redraw.
    fn edit_active<F: FnOnce(&mut Editor) -> bool>(&mut self, f: F) -> bool {
        let old_text = self.active_tab().editor.text();
        let changed = f(&mut self.active_tab_mut().editor);
        // Capture the post-edit text once and share it between the
        // syntax sync and the snippet/macro diff below (Phase 5:
        // this was three separate `Editor::text()` rope->String
        // copies per edit — several ms each on a ~1MB buffer).
        let new_text = if changed {
            Some(self.active_tab().editor.text())
        } else {
            None
        };
        if changed {
            let idx = self.active_idx().min(self.tabs.len() - 1);
            // Editing a preview tab makes it permanent.
            self.tabs[idx].preview = false;
            let new_text = new_text.as_deref().unwrap_or("");
            let App { tabs, syntax, .. } = &mut *self;
            tabs[idx].sync_syntax_text(syntax, new_text, &old_text);
            self.ensure_caret_visible();
            self.needs_redraw = true;
            self.update_title();
        }
        if changed {
            // One old-vs-new text diff feeds both Phase 4
            // features that hang off this choke point: the
            // snippet session's tab-stop ranges follow the edit
            // (a disjoint edit ends the session), and an active
            // macro recording captures the edit as replayable
            // insert/backspace steps (suppressed inside a
            // dispatched command, which records itself instead,
            // and during playback).
            let new_text = new_text.as_deref().unwrap_or("");
            let (range, inserted_len) = text_diff_edit(&old_text, new_text);
            if let Some(session) = &mut self.snippet_session
                && !session.on_edit(range, inserted_len)
            {
                self.snippet_session = None;
            }
            if self.macro_recorder.is_recording() && !self.macro_playing && self.macro_suppress == 0
            {
                for step in crate::macros::steps_for_text_diff(&old_text, new_text) {
                    self.macro_recorder.record(step);
                }
            }
        }
        if changed && self.find_bar.is_open() {
            self.refresh_find_matches();
        }
        if changed && self.compare.is_some() {
            self.refresh_compare();
        }
        if changed && self.picker.is_open() {
            self.refresh_picker();
        }
        if changed && self.spell_enabled {
            let idx = self.active_idx().min(self.tabs.len().saturating_sub(1));
            self.refresh_spell_tab(idx);
        }
        if changed {
            // Debounce = recompute only here, on buffer changes
            // (never on a timer / caret move alone).
            self.refresh_completion();
        }
        changed
    }

    /// Height of the find bar rows (0 when closed, so the closed
    /// layout is exactly the Phase 1 layout).
    fn find_bar_height(&self) -> f32 {
        if !self.find_bar.is_open() {
            return 0.0;
        }
        let rows = 1.0
            + if self.find_bar.replace_visible() {
                1.0
            } else {
                0.0
            };
        self.line_height() * rows
    }

    /// Recomputes the find bar's live matches for the active tab.
    fn refresh_find_matches(&mut self) {
        let idx = self.active_idx().min(self.tabs.len() - 1);
        let App { tabs, find_bar, .. } = &mut *self;
        find_bar.refresh_matches(&tabs[idx].editor);
    }

    /// Re-syncs the bar's current-match index to the editor selection.
    fn sync_find_current(&mut self) {
        if !self.find_bar.is_open() {
            return;
        }
        let idx = self.active_idx().min(self.tabs.len() - 1);
        let App { tabs, find_bar, .. } = &mut *self;
        find_bar.sync_current_to_selection(&tabs[idx].editor);
    }

    /// Enter / Shift+Enter in the bar: select the next/previous match.
    fn goto_match(&mut self, forward: bool) {
        let range = {
            let idx = self.active_idx().min(self.tabs.len() - 1);
            let App { tabs, find_bar, .. } = &mut *self;
            find_bar.advance(&tabs[idx].editor, forward)
        };
        if let Some(range) = range {
            self.move_active(|e| {
                e.set_selection(Selection::new(range.start, range.end));
            });
        }
    }

    /// Alt+Enter in the bar: select all occurrences at once.
    fn select_all_bar_matches(&mut self) {
        let matches: Vec<std::ops::Range<usize>> = self.find_bar.matches().to_vec();
        if crate::overlay::select_all_matches(&mut self.active_tab_mut().editor, &matches) {
            self.ensure_caret_visible();
            self.needs_redraw = true;
        }
    }

    /// Cmd+Alt+Enter in replace mode: replace every occurrence as one
    /// undo transaction (plain via `Editor::replace_all`, regex via
    /// `Editor::regex_replace_all`), then report the count in the bar.
    fn replace_all_from_bar(&mut self) {
        let pattern = self.find_bar.find_text().to_string();
        let replacement = self.find_bar.replace_text().to_string();
        let mut result: Result<usize, String> = Ok(0);
        if pattern.is_empty() {
            self.find_bar.set_message(None);
            return;
        }
        if self.find_bar.is_regex() {
            self.edit_active(|e| match e.regex_replace_all(&pattern, &replacement) {
                Ok(n) => {
                    result = Ok(n);
                    n > 0
                }
                Err(err) => {
                    result = Err(err.to_string());
                    false
                }
            });
        } else {
            let options = self.find_bar.options();
            self.edit_active(|e| {
                let n = e.replace_all(&pattern, &replacement, &options);
                result = Ok(n);
                n > 0
            });
        }
        // edit_active already refreshed matches when text changed; an
        // invalid regex changes nothing, so refresh the error here.
        self.refresh_find_matches();
        self.find_bar.set_message(match result {
            Ok(n) => Some(format!("Replaced {n}")),
            Err(_) => None,
        });
        self.needs_redraw = true;
    }

    /// Executes one consumed find-bar action.
    fn execute_bar_action(&mut self, action: OverlayAction) {
        match action {
            OverlayAction::NextMatch => self.goto_match(true),
            OverlayAction::PreviousMatch => self.goto_match(false),
            OverlayAction::SelectAllOccurrences => self.select_all_bar_matches(),
            OverlayAction::ReplaceAll => self.replace_all_from_bar(),
            OverlayAction::TextChanged | OverlayAction::Toggled => {
                self.refresh_find_matches();
                self.needs_redraw = true;
            }
            OverlayAction::Closed => {
                self.preedit = None;
                self.needs_redraw = true;
            }
            OverlayAction::Consumed | OverlayAction::FocusChanged => {
                self.needs_redraw = true;
            }
            OverlayAction::Unhandled => {}
        }
    }

    /// Opens the find bar (`Cmd+F` / `Cmd+Alt+F` from the editor).
    fn open_find_bar(&mut self, replace: bool) {
        self.find_field_focused = true;
        self.snippet_session = None;
        self.preedit = None;
        self.picker.close();
        self.find_files.close();
        self.close_python_console();
        self.chord_tracker.clear();
        if replace {
            self.find_bar.toggle_replace();
        } else {
            self.find_bar.open_find();
            // Seed from a single-line editor selection
            // (Sublime behaviour); multiline/caret selections
            // keep the previous find text.
            if let Some(seed) = self.find_seed_from_selection() {
                self.find_bar.set_find_text(&seed);
            }
        }
        self.refresh_find_matches();
        self.needs_redraw = true;
    }

    /// Cmd+F seed: the active selection's text when it is a
    /// single non-empty line, else None.
    fn find_seed_from_selection(&self) -> Option<String> {
        let editor = &self.active_tab().editor;
        let sel = editor.primary_selection()?;
        if sel.is_caret() {
            return None;
        }
        let text = editor.buffer().slice(sel.range());
        if text.is_empty() || text.contains('\n') || text.contains('\r') {
            None
        } else {
            Some(text)
        }
    }

    // -----------------------------------------------------------------
    // Phase 3: Find in Files panel (worker-thread search/replace)
    // -----------------------------------------------------------------

    /// Panel height: the four fixed rows plus up to
    /// `FIND_FILES_RENDERED` result rows (at least one status row).
    /// 0 when closed, so the closed layout is unchanged.
    fn find_files_height(&self) -> f32 {
        if !self.find_files.is_open() {
            return 0.0;
        }
        let rendered = self
            .find_files
            .results()
            .groups
            .iter()
            .map(|g| g.matches.len() + 1)
            .sum::<usize>()
            .clamp(1, FIND_FILES_RENDERED) as f32;
        self.line_height() * (FIND_FILES_FIXED_ROWS + rendered)
    }

    /// Opens the Find-in-Files panel (`Cmd+Shift+F` / palette),
    /// closing the find bar and picker (mutual exclusion, like
    /// the existing overlays). A retained pattern re-searches
    /// immediately on the worker.
    fn open_find_files(&mut self, replace_focused: bool) {
        self.snippet_session = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.picker.close();
        self.close_python_console();
        self.hover.hide();
        self.chord_tracker.clear();
        self.find_files.open_panel(replace_focused);
        self.refresh_find_files_search();
        self.needs_redraw = true;
    }

    /// (Re)starts the worker search from the panel fields. An
    /// empty pattern just clears the results; without a workspace
    /// root there is nothing to walk (honest status, no panic).
    /// The previous receiver is dropped, abandoning its search.
    fn refresh_find_files_search(&mut self) {
        if self.find_files.options().pattern.is_empty() {
            self.ff_search_rx = None;
            self.find_files.clear_results();
            self.needs_redraw = true;
            return;
        }
        let Some(root) = self
            .find_files
            .folder()
            .map(|f| f.to_path_buf())
            .or_else(|| self.workspace_root.clone())
        else {
            self.ff_search_rx = None;
            self.find_files.clear_results();
            self.find_files
                .set_message(Some("Choose a folder to search".to_string()));
            self.needs_redraw = true;
            return;
        };
        self.find_files.set_searching(true);
        self.ff_search_rx = Some(spawn_search(root, self.find_files.options()));
        self.needs_redraw = true;
    }

    /// Executes one consumed panel action.
    fn execute_ff_action(&mut self, action: FindFilesAction) {
        match action {
            FindFilesAction::TextChanged | FindFilesAction::Toggled => {
                // The replace field does not affect the match list.
                if self.find_files.focus() != FindFilesFocus::Replace
                    || action == FindFilesAction::Toggled
                {
                    self.refresh_find_files_search();
                }
                self.needs_redraw = true;
            }
            FindFilesAction::JumpSelected => {
                if let Some(m) = self.find_files.selected_match().cloned() {
                    self.jump_to_file_match(&m);
                }
            }
            FindFilesAction::ReplaceAll => self.start_replace_in_files(),
            FindFilesAction::ChooseFolder => self.choose_find_folder(),
            FindFilesAction::Closed => {
                self.preedit = None;
                self.needs_redraw = true;
            }
            FindFilesAction::Consumed
            | FindFilesAction::FocusChanged
            | FindFilesAction::SelectionMoved => {
                self.needs_redraw = true;
            }
            FindFilesAction::Unhandled => {}
        }
    }

    /// Jumps to one match: opens/switches to its file (focused
    /// pane) and selects the matched range. The panel stays open
    /// so Enter/arrow keys walk further matches.
    fn jump_to_file_match(&mut self, m: &FileMatch) {
        match self.find_tab_for_path(&m.path) {
            Some(idx) => self.switch_tab(idx),
            None => self.open_or_switch(&m.path),
        }
        let buffer = self.active_tab().editor.buffer();
        // The open buffer may differ from the searched disk text
        // (unsaved edits); clamping keeps the jump in range.
        let start = buffer.byte_to_char_clamped(m.byte);
        let end = buffer.byte_to_char_clamped(m.byte_end).max(start);
        self.move_active(|e| e.set_selection(Selection::new(start, end)));
        self.needs_redraw = true;
    }

    /// `Cmd+Enter` / Replace All: replaces in exactly the result
    /// files on a worker thread. Completion (see
    /// `poll_background`) reloads changed open tabs that are not
    /// dirty; dirty tabs stay stale and are reported, never
    /// silently overwritten.
    fn start_replace_in_files(&mut self) {
        let options = self.find_files.options();
        let files = self.find_files.results().paths();
        if options.pattern.is_empty() || files.is_empty() {
            self.find_files
                .set_message(Some("Nothing to replace — run a search first".to_string()));
            self.needs_redraw = true;
            return;
        }
        self.find_files.set_message(Some("Replacing…".to_string()));
        self.ff_replace_rx = Some(spawn_replace(files, options));
        self.needs_redraw = true;
    }

    /// Height of the picker rows (0 when closed, so the closed
    /// layout is exactly the Phase 1 / find-bar layout).
    fn picker_height(&self) -> f32 {
        if !self.picker.is_open() {
            return 0.0;
        }
        let rows = self.picker.items().len().clamp(1, PICKER_RENDERED) as f32;
        self.line_height() * (1.0 + rows)
    }

    /// Whether the open picker anchors above the status bar
    /// (status-bar-originated: Language) instead of below the
    /// tab bar.
    fn picker_at_bottom(&self) -> bool {
        self.picker.is_open()
            && matches!(
                self.picker.kind(),
                PickerKind::Language
                    | PickerKind::GitBranch
                    | PickerKind::Encoding
                    | PickerKind::LineEnding
            )
    }

    /// Vertical space the picker reserves at the TOP of the
    /// text area (zero when bottom-anchored: it overlays the
    /// lowest text lines instead of pushing them down).
    fn picker_top_reserved(&self) -> f32 {
        if self.picker_at_bottom() {
            0.0
        } else {
            self.picker_height()
        }
    }

    /// Opens Goto Anything (`Cmd+P`; `preset` is `":"` for goto-line
    /// via `Ctrl+G`/`Cmd+G`, `"@"` for goto-symbol via `Cmd+R`).
    fn open_goto_picker(&mut self, preset: &str) {
        self.snippet_session = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.find_files.close();
        self.close_python_console();
        self.chord_tracker.clear();
        self.ensure_workspace_files();
        self.picker.open_goto(preset);
        self.refresh_picker();
    }

    /// Opens the Command Palette (`Cmd+Shift+P`).
    fn open_palette_picker(&mut self) {
        self.snippet_session = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.find_files.close();
        self.close_python_console();
        self.chord_tracker.clear();
        self.picker.open_palette();
        self.refresh_picker();
    }

    // -----------------------------------------------------------------
    // Phase 5: embedded-Python console (feature "python")
    // -----------------------------------------------------------------

    /// Whether the Python console panel is open (always false
    /// without the `python` feature, where no panel state exists).
    fn python_console_open(&self) -> bool {
        #[cfg(feature = "python")]
        {
            self.py_console.is_open()
        }
        #[cfg(not(feature = "python"))]
        {
            false
        }
    }

    /// Panel height in physical px (0 when closed/Zen/feature off,
    /// so the closed layout is exactly the Phase 1-4 layout).
    fn python_console_height(&self) -> f32 {
        if self.zen || !self.python_console_open() {
            return 0.0;
        }
        crate::pybridge::CONSOLE_HEIGHT_LOGICAL * self.scale as f32
    }

    /// Top edge (physical px) of the open console panel from the
    /// last frame, for mouse routing.
    fn python_console_top(&self) -> Option<f32> {
        #[cfg(feature = "python")]
        {
            self.py_console_rect.map(|r| r.1)
        }
        #[cfg(not(feature = "python"))]
        {
            None
        }
    }

    /// Closes the console panel (no-op without the feature).
    fn close_python_console(&mut self) {
        #[cfg(feature = "python")]
        self.py_console.close();
    }

    /// Palette/View-menu `editor.python_console`: toggles the
    /// bottom panel. Without the `python` feature there is no
    /// interpreter to talk to, so this only posts a notice.
    fn open_python_console(&mut self) {
        #[cfg(feature = "python")]
        {
            if self.py_console.is_open() {
                self.py_console.close();
            } else {
                self.snippet_session = None;
                self.preedit = None;
                self.drag_anchor = None;
                self.picker.close();
                self.find_bar.close();
                self.find_files.close();
                self.chord_tracker.clear();
                self.py_console.open();
                if self.py_console.output().is_empty() {
                    self.py_console
                        .push_line("Rustydit Python console — try: rustedit.insert_text('hello')");
                }
            }
            self.needs_redraw = true;
        }
        #[cfg(not(feature = "python"))]
        {
            self.notice = Some(
                "Python support not compiled in — build with --features python (see README)"
                    .to_string(),
            );
            self.needs_redraw = true;
        }
    }

    /// Evaluates the console input line: snapshots the active tab
    /// into the bridge, runs the code, echoes the output, then
    /// applies queued text edits (one undoable edit via
    /// `edit_active`), a queued command/open/status.
    #[cfg(feature = "python")]
    fn eval_python_console(&mut self) {
        let code = self.py_console.input().text().trim().to_string();
        if code.is_empty() {
            return;
        }
        self.py_console.push_line(format!(">>> {code}"));
        self.py_console.clear_input();
        let snapshot = {
            let editor = &self.active_tab().editor;
            let selections = editor
                .selections()
                .selections()
                .iter()
                .map(|s| {
                    let r = s.range();
                    (r.start, r.end)
                })
                .collect();
            let tabs = self
                .tabs
                .iter()
                .map(|t| match &t.path {
                    Some(p) => p.display().to_string(),
                    None => t.title(),
                })
                .collect();
            BridgeState::new(&editor.text(), selections, tabs)
        };
        match crate::python::run_eval(snapshot, &code) {
            Ok(outcome) => {
                self.py_console.push_output(&outcome.output);
                self.apply_bridge(outcome.bridge);
            }
            Err(e) => {
                self.py_console
                    .push_line(format!("Error: {e} (no changes applied)"));
            }
        }
        self.needs_redraw = true;
    }

    /// Applies a drained bridge after an eval: text effects go
    /// through `edit_active` (syntax sync + one undo group), then
    /// a queued registry command, a queued file open, and a queued
    /// status message, in that order.
    #[cfg(feature = "python")]
    fn apply_bridge(&mut self, mut bridge: BridgeState) {
        let mut pending = None;
        self.edit_active(|e| {
            let actions = bridge.apply_to_editor(e);
            let changed = actions.text_changed;
            pending = Some(actions);
            changed
        });
        let Some(actions) = pending else { return };
        if let Some(id) = actions.command {
            match command_by_id(&id) {
                Some(cmd) => {
                    let action = cmd.action;
                    self.dispatch_command(action);
                }
                None => {
                    self.notice = Some(format!("Python: unknown command '{id}'"));
                }
            }
        }
        if let Some(path) = actions.open {
            self.open_or_switch(Path::new(&path));
        }
        if let Some(message) = actions.status {
            self.notice = Some(message);
        }
        self.needs_redraw = true;
    }

    /// Keys for the console input (feature build): Enter evaluates,
    /// Esc closes, editing keys mirror the find bar, plain
    /// characters type into the input. Always handled — the panel
    /// owns the keyboard while open.
    #[cfg(feature = "python")]
    fn on_python_console_key(&mut self, chord: &KeyChord) -> KeyOutcome {
        if chord.cmd && !chord.alt && !chord.ctrl {
            match chord.key {
                KeyKind::Character('v') => {
                    let text = self.clipboard_text();
                    self.py_console.input_mut().insert_str(&text);
                    self.needs_redraw = true;
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('c') | KeyKind::Character('x') => {
                    let cut = chord.key == KeyKind::Character('x');
                    let input = self.py_console.input().clone();
                    let sel = input.selection_range();
                    let text: String = input
                        .text()
                        .chars()
                        .skip(sel.start)
                        .take(sel.len())
                        .collect();
                    if !text.is_empty() {
                        self.internal_clipboard = text.clone();
                        if let Some(clipboard) = &mut self.clipboard {
                            let _ = clipboard.set_text(text);
                        }
                    }
                    if cut {
                        self.py_console.input_mut().insert_str("");
                    }
                    self.needs_redraw = true;
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('a') => {
                    self.py_console.input_mut().select_all();
                    self.needs_redraw = true;
                    return KeyOutcome::Handled;
                }
                _ => {}
            }
        }
        if chord.key == KeyKind::Enter && !chord.cmd && !chord.alt && !chord.ctrl {
            self.eval_python_console();
            return KeyOutcome::Handled;
        }
        if chord.key == KeyKind::Escape && !chord.cmd && !chord.alt && !chord.ctrl {
            self.py_console.close();
            self.needs_redraw = true;
            return KeyOutcome::Handled;
        }
        let input = self.py_console.input_mut();
        let extend = chord.shift;
        match chord.key {
            KeyKind::Backspace if chord.cmd && !chord.alt && !chord.ctrl => {
                input.delete_to_start();
            }
            KeyKind::Backspace if chord.alt && !chord.cmd && !chord.ctrl => {
                input.delete_word_backward();
            }
            KeyKind::Backspace if !chord.cmd && !chord.alt && !chord.ctrl => {
                input.backspace();
            }
            KeyKind::Delete if !chord.cmd && !chord.alt && !chord.ctrl => {
                input.delete_forward();
            }
            KeyKind::ArrowLeft if chord.alt && !chord.cmd && !chord.ctrl => {
                input.move_word_left(extend);
            }
            KeyKind::ArrowLeft if chord.cmd && !chord.alt && !chord.ctrl => {
                input.home(extend);
            }
            KeyKind::ArrowLeft if !chord.alt && !chord.ctrl => {
                input.move_left(extend);
            }
            KeyKind::ArrowRight if chord.alt && !chord.cmd && !chord.ctrl => {
                input.move_word_right(extend);
            }
            KeyKind::ArrowRight if chord.cmd && !chord.alt && !chord.ctrl => {
                input.end(extend);
            }
            KeyKind::ArrowRight if !chord.alt && !chord.ctrl => {
                input.move_right(extend);
            }
            KeyKind::Home => input.home(extend),
            KeyKind::End => input.end(extend),
            KeyKind::Character(c) if !chord.cmd && !chord.alt && !chord.ctrl => {
                let mut buf = [0u8; 4];
                input.insert_str(c.encode_utf8(&mut buf));
            }
            _ => {}
        }
        self.needs_redraw = true;
        KeyOutcome::Handled
    }

    /// IME commits land in the console input while it is open.
    #[cfg(feature = "python")]
    fn insert_python_console_text(&mut self, text: &str) {
        self.py_console.input_mut().insert_str(text);
        self.needs_redraw = true;
    }

    #[cfg(not(feature = "python"))]
    fn on_python_console_key(&mut self, _chord: &KeyChord) -> KeyOutcome {
        KeyOutcome::Handled
    }

    #[cfg(not(feature = "python"))]
    fn insert_python_console_text(&mut self, _text: &str) {}

    /// Ensures the background index is running (started in
    /// `App::new` when a root exists). The walk itself happens on
    /// the worker; this never blocks the UI thread. The published
    /// file list arrives via [`Self::sync_index_cache`].
    fn ensure_workspace_files(&mut self) {
        if self.workspace_walked {
            return;
        }
        self.workspace_walked = true;
        if self.index.is_none()
            && let Some(root) = self.workspace_root.clone()
        {
            self.index = Some(IndexHandle::start(root));
        }
    }

    /// Non-blockingly drains the index worker. When a newer
    /// snapshot landed, refreshes the file list + the flattened
    /// `@`-picker symbol cache (only then), and optionally
    /// refreshes an open Goto picker so results appear
    /// incrementally while the build is still running.
    fn sync_index_cache(&mut self, refresh_open_picker: bool) {
        let Some(handle) = &mut self.index else {
            return;
        };
        if !handle.poll() {
            return;
        }
        let snapshot = handle.snapshot().clone();
        if snapshot.generation() <= self.index_cache_generation {
            return;
        }
        self.index_cache_generation = snapshot.generation();
        self.workspace_files = snapshot.files().to_vec();
        self.index_symbols_cache = snapshot
            .all_symbols()
            .into_iter()
            .map(|s| WorkspaceSymbol {
                path: s.path,
                name: s.name,
                kind: format!("{:?}", s.kind),
                byte: s.start_byte,
            })
            .collect();
        self.workspace_walked = true;
        self.needs_redraw = true;
        if refresh_open_picker && self.picker.is_open() && self.picker.kind() == PickerKind::Goto {
            self.refresh_picker();
        }
    }

    /// Polls all background work without blocking: the symbol
    /// index, any in-flight reference search, and the hover
    /// dwell. Called from `about_to_wait` (scheduled wakeups)
    /// and at the top of each window event.
    fn poll_background(&mut self) {
        // Find-in-Files search completion -> panel results.
        if let Some(rx) = &self.ff_search_rx {
            match rx.try_recv() {
                Ok(results) => {
                    self.ff_search_rx = None;
                    self.find_files.set_results(results);
                    self.needs_redraw = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.ff_search_rx = None;
                    self.find_files.set_searching(false);
                    self.needs_redraw = true;
                }
            }
        }
        // Find-in-Files replace completion: reload changed open
        // tabs (clean ones only; dirty tabs stay stale, reported
        // in the panel message), then re-search so the list
        // reflects the rewritten files.
        if let Some(rx) = &self.ff_replace_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.ff_replace_rx = None;
                    let mut stale = 0usize;
                    for path in &res.changed_files {
                        let Some(idx) = self.find_tab_for_path(path) else {
                            continue;
                        };
                        if self.tabs[idx].editor.is_dirty() {
                            stale += 1;
                            continue;
                        }
                        let old_text = self.tabs[idx].editor.text();
                        self.tabs[idx] = Tab::new(Some(path.clone()));
                        let App {
                            tabs,
                            syntax,
                            index,
                            ..
                        } = &mut *self;
                        tabs[idx].sync_syntax(syntax, &old_text);
                        if let Some(handle) = index {
                            let text = tabs[idx].editor.text();
                            handle.mark_dirty(path, &text);
                        }
                    }
                    let mut message = format!(
                        "Replaced {} in {} file(s)",
                        res.replacements,
                        res.changed_files.len()
                    );
                    if stale > 0 {
                        message.push_str(&format!(
                            "; {stale} dirty tab(s) not reloaded — close/reopen to refresh"
                        ));
                    }
                    if let Some(first) = res.errors.first() {
                        message.push_str(&format!("; {first}"));
                    }
                    self.find_files.set_message(Some(message));
                    self.refresh_find_matches();
                    self.refresh_find_files_search();
                    self.needs_redraw = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.ff_replace_rx = None;
                    self.find_files
                        .set_message(Some("Replace failed (worker stopped)".to_string()));
                    self.needs_redraw = true;
                }
            }
        }
        self.sync_index_cache(true);
        // Reference search completion -> Intel picker.
        if let Some(rx) = &self.ref_rx {
            match rx.try_recv() {
                Ok(mut hits) => {
                    self.ref_rx = None;
                    hits.append(&mut self.ref_buffer_hits);
                    hits.sort_by(|a, b| a.path.cmp(&b.path).then(a.byte.cmp(&b.byte)));
                    hits.dedup_by(|a, b| a.path == b.path && a.byte == b.byte);
                    hits.truncate(crate::index::MAX_REFERENCE_RESULTS);
                    self.open_reference_picker(hits);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.ref_rx = None;
                    self.ref_buffer_hits.clear();
                }
            }
        }
        // Hover dwell elapsed -> build the popup (if a def exists).
        if self.hover.poll_ready(Instant::now()) {
            self.build_hover_popup_now();
        }
    }

    /// Whether background work is in flight (poll wakeups needed).
    fn background_busy(&self) -> bool {
        self.ref_rx.is_some()
            || self.ff_search_rx.is_some()
            || self.ff_replace_rx.is_some()
            || self.index.as_ref().is_some_and(|h| h.is_building())
    }

    /// Symbol snapshot of the active tab (editor-syntax), forcing a
    /// sync parse when the tab has no tree yet.
    fn current_symbol_refs(&mut self) -> Vec<SymbolRef> {
        let idx = self.active_idx().min(self.tabs.len() - 1);
        if self.tabs[idx].parsed.is_none() {
            let App { tabs, syntax, .. } = &mut *self;
            tabs[idx].sync_syntax(syntax, "");
        }
        match &self.tabs[idx].parsed {
            Some(doc) => self
                .syntax
                .symbols(doc)
                .into_iter()
                .map(|s| SymbolRef {
                    name: s.name,
                    kind: format!("{:?}", s.kind),
                    byte: s.start_byte,
                })
                .collect(),
            None => Vec::new(),
        }
    }

    /// Rebuilds picker items from snapshots for the current input.
    fn refresh_picker(&mut self) {
        if !self.picker.is_open() {
            return;
        }
        let items: Vec<PickerItem> = match self.picker.kind() {
            PickerKind::Palette => filter_commands(self.picker.text())
                .into_iter()
                .map(|c| PickerItem::Command {
                    name: c.name.to_string(),
                    action: c.action,
                })
                .collect(),
            PickerKind::Language => {
                let query = self.picker.text().to_string();
                let current = self.active_tab().language;
                crate::goto::filter_picker_items(language_picker_items(current), &query)
            }
            PickerKind::Theme => {
                let query = self.picker.text().to_string();
                let choices = crate::theme::theme_choices(
                    self.data_dir.as_deref(),
                    self.workspace_root.as_deref(),
                );
                let items = crate::goto::theme_picker_items(&choices, &self.theme_name);
                crate::goto::filter_picker_items(items, &query)
            }
            PickerKind::Snippet => {
                let query = self.picker.text().to_string();
                let items: Vec<PickerItem> = self
                    .snippets
                    .iter()
                    .map(|s| PickerItem::Snippet {
                        name: s.name.clone(),
                        trigger: s.trigger.clone(),
                    })
                    .collect();
                crate::goto::filter_picker_items(items, &query)
            }
            PickerKind::GitBranch => {
                let query = self.picker.text().to_string();
                let current = self.git_info.branch.clone();
                let mut items = crate::goto::filter_picker_items(
                    crate::goto::git_branch_items(&self.git_branches, current.as_deref(), ""),
                    &query,
                );
                // Typing a new name offers creating it directly.
                let q = query.trim();
                if !q.is_empty() && !self.git_branches.iter().any(|b| b == q) {
                    items.push(PickerItem::GitBranchCreate {
                        name: q.to_string(),
                    });
                }
                items
            }
            PickerKind::Encoding => {
                let query = self.picker.text().to_string();
                let current = self.active_tab().encoding;
                crate::goto::filter_picker_items(
                    crate::goto::encoding_picker_items(current),
                    &query,
                )
            }
            PickerKind::LineEnding => {
                let query = self.picker.text().to_string();
                let current = dominant_line_ending(self.active_tab().editor.buffer()) == "CRLF";
                crate::goto::filter_picker_items(
                    crate::goto::line_ending_picker_items(current),
                    &query,
                )
            }
            // Fixed-result picker: keep the items App set once
            // (input edits do not rebuild definitions/references).
            PickerKind::Intel => self.picker.items().to_vec(),
            PickerKind::Goto => {
                let query = parse_goto_query(self.picker.text());
                if query.mode == GotoMode::Symbols {
                    // Background index only (never a sync scan):
                    // empty cache = current-file symbols, exactly
                    // the Phase 2 fallback while building/no root.
                    self.sync_index_cache(false);
                }
                let symbols = if query.mode == GotoMode::Symbols {
                    self.current_symbol_refs()
                } else {
                    Vec::new()
                };
                let words = if query.mode == GotoMode::Word {
                    word_candidates(&self.active_tab().editor.text())
                } else {
                    Vec::new()
                };
                let tabs: Vec<(usize, Option<PathBuf>, String)> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (i, t.path.clone(), t.title()))
                    .collect();
                let ctx = GotoContext {
                    workspace_files: &self.workspace_files,
                    workspace_root: self.workspace_root.as_deref(),
                    open_tabs: &tabs,
                    current_symbols: &symbols,
                    workspace_symbols: &self.index_symbols_cache,
                    current_words: &words,
                    current_file: self.active_tab().path.clone(),
                };
                build_goto_candidates(&ctx, &query)
                    .into_iter()
                    .map(PickerItem::Goto)
                    .collect()
            }
        };
        self.picker.set_items(items);
        self.needs_redraw = true;
    }

    /// Executes one consumed picker action.
    fn execute_picker_action(&mut self, action: PickerAction) {
        match action {
            PickerAction::Accept(idx) => self.accept_picker(idx),
            PickerAction::TextChanged => self.refresh_picker(),
            PickerAction::Closed => {
                self.preedit = None;
                self.needs_redraw = true;
            }
            PickerAction::Consumed => {
                self.needs_redraw = true;
            }
            PickerAction::Unhandled => {}
        }
    }

    /// Closes the picker and runs the chosen item (goto target or
    /// palette command dispatch).
    fn accept_picker(&mut self, idx: usize) {
        self.accept_picker_side(idx, false);
    }

    /// `accept_picker` with side-by-side routing: `Cmd+click` on
    /// an intelligence-picker row opens the definition in the
    /// other pane (enabling the split when it was off).
    fn accept_picker_side(&mut self, idx: usize, side_by_side: bool) {
        let Some(item) = self.picker.items().get(idx).cloned() else {
            return;
        };
        let intel = self.picker.kind() == PickerKind::Intel;
        self.picker.close();
        self.preedit = None;
        match item {
            PickerItem::Goto(candidate) if intel => {
                self.execute_intel_target(candidate.target, side_by_side);
            }
            PickerItem::Goto(candidate) => self.execute_goto_target(candidate.target),
            PickerItem::Command { action, .. } => self.dispatch_command(action),
            PickerItem::Snippet { trigger, .. } => {
                if let Some(snippet) =
                    crate::snippets::snippet_by_trigger(&self.snippets, &trigger).cloned()
                {
                    self.expand_snippet_at_caret(&snippet);
                }
            }
            PickerItem::Language { language, .. } => {
                self.set_active_language(language);
            }
            PickerItem::Theme {
                name, theme_name, ..
            } => {
                self.apply_theme_setting(&theme_name, &name);
            }
            PickerItem::GitBranch { name, .. } => self.switch_to_branch(&name, false),
            PickerItem::GitBranchCreate { name } => self.switch_to_branch(&name, true),
            PickerItem::Encoding { encoding, .. } => {
                self.set_active_encoding(encoding);
            }
            PickerItem::LineEnding { crlf, .. } => {
                self.convert_line_endings_active(crlf);
            }
        }
        self.needs_redraw = true;
    }

    /// Accepts a Goto Anything row into the other pane
    /// (Cmd+click, Tab Multi-Select): files open permanently
    /// opposite, symbols/lines jump there, focus follows.
    fn accept_goto_side(&mut self, idx: usize) {
        let Some(item) = self.picker.items().get(idx).cloned() else {
            return;
        };
        self.picker.close();
        self.preedit = None;
        if let PickerItem::Goto(candidate) = item {
            match candidate.target {
                GotoTarget::OpenFile(path) => self.open_file_in_other_pane(&path),
                GotoTarget::SwitchTab(tab_idx) => self.open_tab_in_other_pane(tab_idx),
                GotoTarget::Symbol { file, byte } => {
                    self.jump_to_symbol(file, byte, true);
                }
                GotoTarget::Line { file, line } => {
                    if let Some(path) = &file {
                        let current = self.active_tab().path.clone();
                        let same = current
                            .as_deref()
                            .is_some_and(|cur| Self::paths_same_file(cur, path));
                        if !same {
                            let tab_idx = self.ensure_tab(path);
                            self.open_tab_in_other_pane(tab_idx);
                            self.focus_pane_showing(tab_idx);
                        }
                    }
                    self.jump_to_line(line);
                }
                other => self.execute_goto_target(other),
            }
        }
        self.needs_redraw = true;
    }

    /// Executes a definition/reference picker target with
    /// split-aware routing (see `jump_to_symbol`).
    fn execute_intel_target(&mut self, target: GotoTarget, side_by_side: bool) {
        match target {
            GotoTarget::Symbol { file, byte } => {
                self.jump_to_symbol(file, byte, side_by_side);
            }
            GotoTarget::Line { file, line } => {
                if let Some(path) = &file {
                    self.jump_to_symbol(Some(path.clone()), 0, side_by_side);
                }
                self.jump_to_line(line);
            }
            other => self.execute_goto_target(other),
        }
    }

    /// The single dispatch for every registered command
    /// (`commands.rs`); exhaustive over `CommandAction`.
    ///
    /// Macro capture wraps the real dispatch: while recording,
    /// every non-macro-control action is recorded as a `command`
    /// step, and text edits made inside the command are
    /// suppressed from the `edit_active` text-diff capture (the
    /// command step replays them). Playback re-enters here with
    /// capture suspended via `macro_playing`.
    fn dispatch_command(&mut self, action: CommandAction) {
        let macro_control = matches!(
            action,
            CommandAction::RecordMacro
                | CommandAction::StopRecording
                | CommandAction::PlayMacro
                | CommandAction::InsertSnippet
        );
        if !macro_control
            && self.macro_recorder.is_recording()
            && !self.macro_playing
            && let Some(cmd) = crate::commands::COMMANDS
                .iter()
                .find(|c| c.action == action)
        {
            let id = cmd.id.to_string();
            self.macro_recorder.record(MacroStep::Command { id });
        }
        self.macro_suppress += 1;
        self.dispatch_command_inner(action);
        self.macro_suppress -= 1;
    }

    fn dispatch_command_inner(&mut self, action: CommandAction) {
        match action {
            CommandAction::NewTab => self.new_tab(),
            CommandAction::NewWindow => self.new_window(),
            CommandAction::OpenFile => self.open_file_dialog(),
            CommandAction::OpenFolder => self.open_folder_dialog(),
            CommandAction::Save => self.save_active(),
            CommandAction::SaveAs => self.save_as_active(),
            CommandAction::SaveAll => self.save_all_tabs(),
            CommandAction::SelectLanguage => self.open_language_picker(),
            CommandAction::SelectTheme => self.open_theme_picker(),
            CommandAction::CloseTab => {
                let idx = self.active_idx();
                self.close_tab(idx);
            }
            CommandAction::Find => self.open_find_bar(false),
            CommandAction::FindReplace => self.open_find_bar(true),
            CommandAction::FindNext => {
                self.open_find_bar(false);
                self.goto_match(true);
            }
            CommandAction::FindPrevious => {
                self.open_find_bar(false);
                self.goto_match(false);
            }
            CommandAction::FindInFiles => self.open_find_files(false),
            CommandAction::ReplaceInFiles => self.open_find_files(true),
            CommandAction::AddNextOccurrence => {
                self.move_active(|e| {
                    crate::overlay::add_next_occurrence(e);
                });
            }
            CommandAction::SkipOccurrence => {
                self.move_active(|e| {
                    crate::overlay::skip_occurrence(e);
                });
            }
            CommandAction::SplitIntoLines => {
                self.move_active(|e| {
                    split_selections_into_lines(e);
                });
            }
            CommandAction::DuplicateLine => {
                self.edit_active(|e| e.duplicate_lines());
            }
            CommandAction::MoveLineUp => {
                self.edit_active(|e| e.move_lines_up());
            }
            CommandAction::MoveLineDown => {
                self.edit_active(|e| e.move_lines_down());
            }
            CommandAction::SortAscending => {
                self.edit_active(|e| e.sort_lines_ascending());
            }
            CommandAction::Reindent => self.reindent_active(),
            CommandAction::ToggleFold => {
                let idx = self.active_idx().min(self.tabs.len() - 1);
                let caret_line = {
                    let e = &self.tabs[idx].editor;
                    let head = e.primary_selection().map_or(0, |s| s.head);
                    e.buffer().char_to_line(head)
                };
                let start = self.tabs[idx]
                    .fold_ranges
                    .iter()
                    .filter(|r| r.start_row <= caret_line && caret_line <= r.end_row)
                    .min_by_key(|r| r.end_row - r.start_row)
                    .map(|r| r.start_row);
                match start {
                    Some(line) => self.toggle_fold(idx, line),
                    None => {
                        self.notice = Some("Nothing to fold here".to_string());
                        self.needs_redraw = true;
                    }
                }
            }
            CommandAction::FoldAll => {
                let idx = self.active_idx().min(self.tabs.len() - 1);
                let tab = &mut self.tabs[idx];
                tab.folded = tab.fold_ranges.iter().map(|r| r.start_row).collect();
                tab.fold_version += 1;
                self.notice = Some("Folded all".to_string());
                self.needs_redraw = true;
            }
            CommandAction::UnfoldAll => {
                let idx = self.active_idx().min(self.tabs.len() - 1);
                let tab = &mut self.tabs[idx];
                tab.folded.clear();
                tab.fold_version += 1;
                self.notice = Some("Unfolded all".to_string());
                self.needs_redraw = true;
            }
            CommandAction::ToggleWordWrap => {
                self.word_wrap = !self.word_wrap;
                self.notice = Some(if self.word_wrap {
                    "Word wrap on".to_string()
                } else {
                    "Word wrap off".to_string()
                });
                self.needs_redraw = true;
            }
            CommandAction::ConvertToLf => self.convert_line_endings_active(false),
            CommandAction::ConvertToCrlf => self.convert_line_endings_active(true),
            CommandAction::CompareFiles => self.compare_files_dialog(),
            CommandAction::SortDescending => {
                self.edit_active(|e| e.sort_lines_descending());
            }
            CommandAction::UpperCase => {
                self.edit_active(|e| e.to_uppercase());
            }
            CommandAction::LowerCase => {
                self.edit_active(|e| e.to_lowercase());
            }
            CommandAction::TitleCase => {
                self.edit_active(|e| e.to_title_case());
            }
            CommandAction::SnakeCase => {
                self.edit_active(|e| e.to_snake_case());
            }
            CommandAction::CamelCase => {
                self.edit_active(|e| e.to_camel_case());
            }
            CommandAction::KebabCase => {
                self.edit_active(|e| e.to_kebab_case());
            }
            CommandAction::ToggleComment => {
                if let Some(tokens) = comment_tokens(self.active_tab().language) {
                    self.edit_active(|e| e.toggle_comment(&tokens));
                }
            }
            CommandAction::Undo => {
                self.edit_active(|e| e.undo());
            }
            CommandAction::Redo => {
                self.edit_active(|e| e.redo());
            }
            CommandAction::SelectAll => {
                self.move_active(|e| e.select_all());
            }
            CommandAction::GotoAnything => self.open_goto_picker(""),
            CommandAction::GotoLine => self.open_goto_picker(":"),
            CommandAction::GotoSymbol => self.open_goto_picker("@"),
            CommandAction::GotoSymbolInProject => self.open_goto_picker("@"),
            CommandAction::GotoDefinition => self.goto_definition_at_caret(false),
            CommandAction::GotoReference => self.goto_references_at_caret(),
            CommandAction::PrettifyJson => self.prettify_json_active(),
            CommandAction::ToggleSidebar => self.toggle_sidebar(),
            CommandAction::ToggleSplit => self.toggle_split(),
            CommandAction::SplitPaneRight => self.split_focused_pane(false),
            CommandAction::SplitPaneDown => self.split_focused_pane(true),
            CommandAction::ClosePane => self.close_focused_pane(),
            CommandAction::InsertSnippet => self.open_snippet_picker(),
            CommandAction::RecordMacro => self.start_macro_recording(),
            CommandAction::StopRecording => self.stop_macro_recording(),
            CommandAction::PlayMacro => self.play_macro(),
            CommandAction::ToggleDistractionFree => self.toggle_zen(),
            CommandAction::ToggleSpellcheck => self.toggle_spellcheck(),
            CommandAction::FixSpelling => self.fix_spelling(),
            CommandAction::PythonConsole => self.open_python_console(),
            CommandAction::Preferences => self.toggle_prefs(),
            CommandAction::ZoomIn => {
                self.set_font_size(crate::prefs::zoom_step(self.font_size, 1));
                self.persist_all_settings();
            }
            CommandAction::ZoomOut => {
                self.set_font_size(crate::prefs::zoom_step(self.font_size, -1));
                self.persist_all_settings();
            }
            CommandAction::ZoomReset => {
                let base = self.base_font_size;
                self.set_font_size(base);
                self.persist_all_settings();
            }
            CommandAction::ToggleWhitespace => {
                self.show_whitespaces = !self.show_whitespaces;
                self.persist_all_settings();
                self.notice = Some(if self.show_whitespaces {
                    "Whitespace visible".to_string()
                } else {
                    "Whitespace hidden".to_string()
                });
                self.needs_redraw = true;
            }
            CommandAction::JoinLines => {
                self.edit_active(|e| e.join_lines());
            }
            CommandAction::DeleteLine => {
                self.edit_active(|e| e.delete_lines());
            }
            CommandAction::InsertLineBelow => {
                self.edit_active(|e| e.insert_line_below());
            }
            CommandAction::InsertLineAbove => {
                self.edit_active(|e| e.insert_line_above());
            }
            CommandAction::AddCursorAbove => {
                self.move_active(|e| {
                    e.add_cursor_above();
                });
            }
            CommandAction::AddCursorBelow => {
                self.move_active(|e| {
                    e.add_cursor_below();
                });
            }
            CommandAction::SelectLine => {
                self.move_active(|e| {
                    e.select_lines();
                });
            }
            CommandAction::NextTab => self.next_tab(),
            CommandAction::PrevTab => self.prev_tab(),
        }
    }

    // -----------------------------------------------------------------
    // Phase 4: snippets and macros
    // -----------------------------------------------------------------

    /// The word range + text immediately before a single collapsed
    /// caret (the Tab-expansion trigger candidate).
    fn word_before_caret(&self) -> Option<(std::ops::Range<usize>, String)> {
        let editor = &self.active_tab().editor;
        let selections = editor.selections().selections();
        if selections.len() != 1 || !selections[0].is_caret() {
            return None;
        }
        let head = selections[0].head.min(editor.len_chars());
        let buffer = editor.buffer();
        let mut start = head;
        while start > 0 && editor_core::is_word_char(buffer.char_at(start - 1)) {
            start -= 1;
        }
        if start == head {
            return None;
        }
        Some((start..head, buffer.slice(start..head)))
    }

    /// Expands `snippet` at the active caret: replaces the trigger
    /// word before the caret when it matches, otherwise the
    /// current selection, then starts a tab-stop session (or
    /// places the caret at `$0` for field-less bodies). Returns
    /// whether an expansion happened.
    fn expand_snippet_at_caret(&mut self, snippet: &Snippet) -> bool {
        self.snippet_session = None;
        let (replace_range, base) = {
            let editor = &self.active_tab().editor;
            let selections = editor.selections().selections();
            if selections.len() != 1 {
                self.notice = Some("Snippets need a single caret".to_string());
                self.needs_redraw = true;
                return false;
            }
            let sel = selections[0];
            match self.word_before_caret() {
                Some((range, word)) if word == snippet.trigger => (range.clone(), range.start),
                _ => (sel.range(), sel.range().start),
            }
        };
        let expansion = crate::snippets::expand_body(&snippet.body);
        let text = expansion.text.clone();
        let applied = self.edit_active(|e| e.apply_edits(vec![(replace_range, text)], None));
        if !applied {
            return false;
        }
        // The expansion edit must not pop autocomplete open over
        // the first field (same suppression as accept_completion).
        self.completion.close();
        self.completion_blocked_revision = Some(self.active_tab().editor.revision());
        match SnippetSession::new(&expansion, base) {
            Some(session) => {
                let selection = session.current_selection();
                self.snippet_session = Some(session);
                if let Some(selection) = selection {
                    self.active_tab_mut().editor.set_selection(selection);
                }
            }
            None => {
                self.active_tab_mut()
                    .editor
                    .set_selection(Selection::caret(base + expansion.final_caret));
            }
        }
        self.needs_redraw = true;
        true
    }

    /// Tab in the editor (no overlay/preedit): advances an active
    /// snippet session to its next field, or expands the trigger
    /// word before the caret. Returns whether Tab was consumed.
    fn snippet_tab(&mut self) -> bool {
        if self.overlay_open() || self.preedit.is_some() {
            return false;
        }
        if self.snippet_session.is_some() {
            let (next, final_sel) = {
                let session = self.snippet_session.as_mut().expect("checked above");
                let final_sel = session.final_selection();
                (session.advance(), final_sel)
            };
            match next {
                Some(selection) => {
                    self.active_tab_mut().editor.set_selection(selection);
                }
                None => {
                    self.snippet_session = None;
                    self.active_tab_mut().editor.set_selection(final_sel);
                }
            }
            self.ensure_caret_visible();
            self.needs_redraw = true;
            return true;
        }
        let Some((_, word)) = self.word_before_caret() else {
            return false;
        };
        let Some(snippet) = crate::snippets::snippet_by_trigger(&self.snippets, &word).cloned()
        else {
            return false;
        };
        self.expand_snippet_at_caret(&snippet)
    }

    /// Opens the Insert Snippet picker listing every loaded
    /// snippet (Intel-kind fixed list, like definitions).
    fn open_snippet_picker(&mut self) {
        if self.snippets.is_empty() {
            self.notice = Some("No snippets available".to_string());
            self.needs_redraw = true;
            return;
        }
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.find_files.close();
        self.chord_tracker.clear();
        self.hover.hide();
        self.snippet_session = None;
        self.picker.open_snippets();
        let items = self
            .snippets
            .iter()
            .map(|s| PickerItem::Snippet {
                name: s.name.clone(),
                trigger: s.trigger.clone(),
            })
            .collect();
        self.picker.set_items(items);
        self.needs_redraw = true;
    }

    /// Starts a fresh macro recording (discarding an unfinished
    /// one). Ignored during playback.
    fn start_macro_recording(&mut self) {
        if self.macro_playing {
            self.notice = Some("Cannot record while a macro is playing".to_string());
            self.needs_redraw = true;
            return;
        }
        self.macro_recorder.start();
        self.notice = Some("Recording macro… (Cmd+Shift+M or Stop Recording)".to_string());
        self.needs_redraw = true;
    }

    /// Stops recording, keeps the macro for playback, and
    /// persists it to `<data dir>/macro.json` when a data dir
    /// exists (in-memory only otherwise).
    fn stop_macro_recording(&mut self) {
        let Some(macro_) = self.macro_recorder.stop() else {
            self.notice = Some("No macro recording in progress".to_string());
            self.needs_redraw = true;
            return;
        };
        let count = macro_.steps.len();
        self.macro_steps = macro_.steps.clone();
        let suffix = match &self.data_dir {
            Some(dir) => match macro_.save(dir) {
                Ok(()) => " (saved to macro.json)",
                Err(err) => {
                    self.notice = Some(format!("Macro recorded but not saved: {err}"));
                    self.needs_redraw = true;
                    return;
                }
            },
            None => " (not persisted: no data dir this run)",
        };
        self.notice = Some(format!("Macro recorded: {count} step(s){suffix}"));
        self.needs_redraw = true;
    }

    /// `Cmd+Shift+M`: stop when recording, start when idle.
    fn toggle_macro_recording(&mut self) {
        if self.macro_recorder.is_recording() {
            self.stop_macro_recording();
        } else {
            self.start_macro_recording();
        }
    }

    /// Replays the last macro through the same dispatch/edit
    /// paths it was captured from. Capture is suspended while
    /// playing (and a Play step inside a hand-edited macro.json
    /// cannot recurse).
    fn play_macro(&mut self) {
        if self.macro_playing {
            return;
        }
        if self.macro_steps.is_empty() {
            self.notice = Some("No macro recorded yet".to_string());
            self.needs_redraw = true;
            return;
        }
        let steps = self.macro_steps.clone();
        self.snippet_session = None;
        self.macro_playing = true;
        for step in &steps {
            match step {
                MacroStep::Command { id } => {
                    if let Some(cmd) = command_by_id(id) {
                        let action = cmd.action;
                        self.dispatch_command(action);
                    }
                }
                MacroStep::Insert { text } => {
                    let text = text.clone();
                    self.edit_active(|e| e.insert(&text));
                }
                MacroStep::Backspace { count } => {
                    for _ in 0..*count {
                        self.edit_active(|e| e.delete_backward());
                    }
                }
            }
        }
        self.macro_playing = false;
        self.notice = Some(format!("Played macro ({} step(s))", steps.len()));
        self.needs_redraw = true;
    }

    /// Executes a chosen goto target.
    fn execute_goto_target(&mut self, target: GotoTarget) {
        match target {
            GotoTarget::OpenFile(path) => self.open_or_switch(&path),
            GotoTarget::SwitchTab(idx) => self.switch_tab(idx),
            GotoTarget::Symbol { file, byte } => {
                if let Some(path) = &file {
                    self.open_or_switch(path);
                }
                self.jump_to_byte(byte);
            }
            GotoTarget::Line { file, line } => {
                if let Some(path) = &file {
                    self.open_or_switch(path);
                }
                self.jump_to_line(line);
            }
            GotoTarget::Word { range } => {
                let len = self.active_tab().editor.len_chars();
                let end = range.end.min(len);
                let start = range.start.min(end);
                self.move_active(|e| e.set_selection(Selection::new(start, end)));
            }
        }
    }

    // -----------------------------------------------------------------
    // Phase 3 intelligence: definition / references / hover
    // -----------------------------------------------------------------

    /// Whether two paths name the same file (string or canonical).
    fn paths_same_file(a: &Path, b: &Path) -> bool {
        a == b
            || (std::fs::canonicalize(a).ok().is_some()
                && std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok())
    }

    /// Finds the tab showing `path`, if any (path/canonical eq).
    fn find_tab_for_path(&self, path: &Path) -> Option<usize> {
        self.tabs.iter().position(|t| match &t.path {
            Some(p) => Self::paths_same_file(p, path),
            None => false,
        })
    }

    /// Returns the tab for `path`, creating + syntax-syncing it
    /// when absent, without switching panes (callers route it).
    fn ensure_tab(&mut self, path: &Path) -> usize {
        if let Some(idx) = self.find_tab_for_path(path) {
            return idx;
        }
        if looks_binary_path(path) {
            self.notice = Some(format!("Binary file — not opened: {}", path.display()));
            self.needs_redraw = true;
            return self.active_idx().min(self.tabs.len() - 1);
        }
        self.tabs.push(Tab::new(Some(path.to_path_buf())));
        let idx = self.tabs.len() - 1;
        let App { tabs, syntax, .. } = &mut *self;
        tabs[idx].sync_syntax(syntax, "");
        idx
    }

    /// Jumps to byte `byte` in definition file `file`. Routing:
    /// same-file (or no file) just moves the caret; otherwise the
    /// definition opens in the *other* pane when `side_by_side`
    /// (Cmd+click) or a split already exists, and is focused
    /// there; with no split it opens in the focused pane.
    fn jump_to_symbol(&mut self, file: Option<PathBuf>, byte: usize, side_by_side: bool) {
        let focused_path = self.active_tab().path.clone();
        let same_file = match (&file, &focused_path) {
            (None, _) => true,
            (Some(p), Some(cur)) => Self::paths_same_file(p, cur),
            (Some(_), None) => false,
        };
        if same_file {
            self.jump_to_byte(byte);
            return;
        }
        let path = file.expect("non-same-file jump has a path");
        let idx = self.ensure_tab(&path);
        if side_by_side || self.pane_count() > 1 {
            if self.focused_pane().tab != idx {
                self.open_tab_in_other_pane(idx);
                self.focus_pane_showing(idx);
            }
        } else {
            self.switch_tab(idx);
        }
        self.jump_to_byte(byte);
    }

    /// Symbols of tab `idx` as indexed symbols (path may be empty
    /// for untitled tabs), syncing its parse tree first if needed.
    fn symbols_for_tab(&mut self, idx: usize) -> Vec<IndexedSymbol> {
        if idx >= self.tabs.len() {
            return Vec::new();
        }
        if self.tabs[idx].parsed.is_none() {
            let App { tabs, syntax, .. } = &mut *self;
            tabs[idx].sync_syntax(syntax, "");
        }
        let path = self.tabs[idx].path.clone().unwrap_or_default();
        match &self.tabs[idx].parsed {
            Some(doc) => {
                let source = doc.source().to_string();
                self.syntax
                    .symbols(doc)
                    .into_iter()
                    .map(|s| IndexedSymbol {
                        line: line_of_byte(&source, s.start_byte),
                        path: path.clone(),
                        name: s.name,
                        kind: s.kind,
                        start_byte: s.start_byte,
                    })
                    .collect()
            }
            None => Vec::new(),
        }
    }

    /// Word at the active caret (or the selection text when it is
    /// a single word). `None` when the caret touches no word.
    fn word_at_active_caret(&self) -> Option<String> {
        let editor = &self.active_tab().editor;
        if let Some(sel) = editor.primary_selection()
            && !sel.is_caret()
        {
            let text = editor.buffer().slice(sel.range());
            let trimmed = text.trim();
            if !trimmed.is_empty() && trimmed.chars().all(editor_core::is_word_char) {
                return Some(trimmed.to_string());
            }
        }
        crate::index::word_at(
            &editor.text(),
            editor.primary_selection().map_or(0, |s| s.head),
        )
        .map(|(w, _)| w)
    }

    /// Shared definition lookup for `word` (index + tab symbols).
    fn definition_candidates(&mut self, word: &str, tab_idx: usize) -> Vec<IndexedSymbol> {
        self.sync_index_cache(false);
        let current = self.symbols_for_tab(tab_idx);
        let snapshot = self.index.as_ref().map(|h| h.snapshot().clone());
        match &snapshot {
            Some(snap) => definition_matches(word, Some(snap), &current),
            None => definition_matches(word, None, &current),
        }
    }

    /// Relative display path for picker/hover labels.
    fn display_path(&self, path: &Path) -> String {
        match &self.workspace_root {
            Some(root) => path
                .strip_prefix(root)
                .map_or_else(|_| path.display().to_string(), |r| r.display().to_string()),
            None => path.display().to_string(),
        }
    }

    /// Opens the fixed-result Intel picker for definition hits.
    fn open_definition_picker(&mut self, word: &str, defs: Vec<IndexedSymbol>) {
        self.snippet_session = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.find_files.close();
        self.chord_tracker.clear();
        self.hover.hide();
        self.picker.open_intel(word);
        let items = defs
            .into_iter()
            .map(|d| {
                let detail = if d.path.as_os_str().is_empty() {
                    format!("{:?} · current file:{}", d.kind, d.line + 1)
                } else {
                    format!(
                        "{:?} · {}:{}",
                        d.kind,
                        self.display_path(&d.path),
                        d.line + 1
                    )
                };
                PickerItem::Goto(crate::goto::GotoCandidate {
                    label: d.name.clone(),
                    detail,
                    target: GotoTarget::Symbol {
                        file: if d.path.as_os_str().is_empty() {
                            None
                        } else {
                            Some(d.path.clone())
                        },
                        byte: d.start_byte,
                    },
                })
            })
            .collect();
        self.picker.set_items(items);
        self.needs_redraw = true;
    }

    /// Opens the fixed-result Intel picker for reference hits.
    fn open_reference_picker(&mut self, hits: Vec<ReferenceHit>) {
        self.snippet_session = None;
        if hits.is_empty() {
            self.notice = Some(format!("No references to “{}”", self.ref_word));
            self.needs_redraw = true;
            return;
        }
        self.notice = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.find_files.close();
        self.chord_tracker.clear();
        self.hover.hide();
        let word = self.ref_word.clone();
        self.picker.open_intel(&word);
        let items = hits
            .into_iter()
            .map(|h| {
                let label = format!("{}:{}", self.display_path(&h.path), h.line + 1);
                PickerItem::Goto(crate::goto::GotoCandidate {
                    detail: h.snippet.clone(),
                    label,
                    target: GotoTarget::Symbol {
                        file: Some(h.path.clone()),
                        byte: h.byte,
                    },
                })
            })
            .collect();
        self.picker.set_items(items);
        self.needs_redraw = true;
    }

    /// Goto Definition for the word at the active caret.
    fn goto_definition_at_caret(&mut self, side_by_side: bool) {
        self.hover.hide();
        let Some(word) = self.word_at_active_caret() else {
            self.notice = Some("No word at caret".to_string());
            self.needs_redraw = true;
            return;
        };
        self.goto_definition_for_word(word, side_by_side);
    }

    /// Goto Definition for an explicit word (caret or clicked):
    /// 0 hits = notice, 1 = jump, many = Intel picker.
    fn goto_definition_for_word(&mut self, word: String, side_by_side: bool) {
        let tab_idx = self.active_idx();
        let defs = self.definition_candidates(&word, tab_idx);
        match defs.len() {
            0 => {
                let building = self.index.as_ref().is_some_and(|h| h.is_building());
                self.notice = Some(if building {
                    format!("{word}: index still building…")
                } else {
                    format!("No definition for “{word}”")
                });
                self.needs_redraw = true;
            }
            1 => {
                let def = defs.into_iter().next().expect("len 1");
                self.notice = None;
                let file = if def.path.as_os_str().is_empty() {
                    None
                } else {
                    Some(def.path)
                };
                self.jump_to_symbol(file, def.start_byte, side_by_side);
            }
            _ => {
                self.notice = None;
                self.open_definition_picker(&word, defs);
            }
        }
    }

    /// Goto Definition for the word at char `ch` in tab `tab_idx`
    /// (Cmd+click in the editor). Caller focuses the clicked pane
    /// first, so `tab_idx` is the active tab.
    fn goto_definition_at(&mut self, tab_idx: usize, ch: usize, side_by_side: bool) {
        self.hover.hide();
        let text = self.tabs[tab_idx].editor.text();
        let Some((word, _)) = crate::index::word_at(&text, ch) else {
            self.notice = Some("No word there".to_string());
            self.needs_redraw = true;
            return;
        };
        if tab_idx != self.active_idx() {
            self.switch_tab(tab_idx);
        }
        self.goto_definition_for_word(word, side_by_side);
    }

    // -----------------------------------------------------------------
    // Phase 3: autocomplete, JSON prettify, git markers
    // -----------------------------------------------------------------

    /// Whether any text-owning overlay is open (completion never
    /// triggers or draws then; Phase 1/2 behavior preserved).
    fn overlay_open(&self) -> bool {
        self.picker.is_open()
            || self.find_bar.is_open()
            || self.find_files.is_open()
            || self.prefs_open
            || self.python_console_open()
    }

    /// Recomputes autocomplete candidates for the active tab.
    /// Called only from `edit_active` after a text change (the
    /// debounce: no timers, no caret-move recomputation). Shows
    /// the popup when the caret ends a >=2-char word prefix in a
    /// single-caret editor with no overlay/preedit; closes it on
    /// non-identifier boundaries, multi-cursor, Esc suppression
    /// (same word start), or right after an accept (blocked
    /// revision). Candidate pools are cost-capped in
    /// `completion::build_candidates`; current-file symbols are
    /// skipped for buffers over the scan cap (their words still
    /// contribute via the buffer-word pool).
    fn refresh_completion(&mut self) {
        if self.tabs.is_empty() {
            self.completion.close();
            return;
        }
        let idx = self.active_idx().min(self.tabs.len() - 1);
        let (text, caret, single_caret, revision, path, len_chars) = {
            let editor = &self.tabs[idx].editor;
            let sels = editor.selections().selections();
            (
                editor.text(),
                editor.primary_selection().map_or(0, |s| s.head),
                sels.len() == 1 && sels[0].is_caret(),
                editor.revision(),
                self.tabs[idx].path.clone(),
                editor.len_chars(),
            )
        };
        if self.overlay_open()
            || self.preedit.is_some()
            || !single_caret
            || self.completion_blocked_revision == Some(revision)
        {
            self.completion.close();
            return;
        }
        let Some(prefix) = word_prefix_at(&text, caret) else {
            // Word boundary crossed: clear Esc suppression so the
            // next word can trigger fresh.
            self.completion.clear_dismissal();
            self.completion.close();
            return;
        };
        if prefix.text.chars().count() < crate::completion::MIN_PREFIX
            || self.completion.is_dismissed_for(&prefix.range)
        {
            self.completion.close();
            return;
        }
        let current_symbols = if len_chars <= crate::completion::MAX_SCAN_CHARS {
            self.symbols_for_tab(idx)
        } else {
            Vec::new()
        };
        let snapshot = self.index.as_ref().map(|h| h.snapshot().clone());
        let snippet_pool: Vec<(String, String)> = self
            .snippets
            .iter()
            .map(|s| (s.trigger.clone(), s.name.clone()))
            .collect();
        let candidates = build_candidates(
            &prefix.text,
            &text,
            &current_symbols,
            snapshot.as_deref(),
            path.as_deref(),
            &snippet_pool,
        );
        let range = prefix.range.clone();
        self.completion.show(idx, range, candidates);
        if self.completion.is_open() {
            self.needs_redraw = true;
        }
    }

    /// Accepts completion candidate `cand_idx` for the active tab:
    /// replaces the current word prefix as ONE undoable edit via
    /// `apply_edits`, caret after the completion. Suppresses the
    /// popup until the next buffer change (see field docs).
    fn accept_completion(&mut self, cand_idx: usize) {
        // Snippet candidates expand as ONE edit (prefix range
        // replaced by the expanded body) and start a snippet
        // field session, like Tab-trigger expansion.
        let snippet_trigger = self
            .completion
            .candidates()
            .get(cand_idx)
            .filter(|c| c.source == crate::completion::CompletionSource::Snippet)
            .map(|c| c.name.clone());
        if let Some(trigger) = &snippet_trigger
            && let Some(snippet) =
                crate::snippets::snippet_by_trigger(&self.snippets, trigger).cloned()
        {
            let Some((range, _, _)) = self.completion.accept_edit(cand_idx) else {
                return;
            };
            self.snippet_session = None;
            let expansion = crate::snippets::expand_body(&snippet.body);
            let base = range.start;
            let body = expansion.text.clone();
            let applied = self.edit_active(|e| e.apply_edits(vec![(range, body)], None));
            self.completion.close();
            if applied {
                self.completion_blocked_revision = Some(self.active_tab().editor.revision());
                match SnippetSession::new(&expansion, base) {
                    Some(session) => {
                        let selection = session.current_selection();
                        self.snippet_session = Some(session);
                        if let Some(selection) = selection {
                            self.active_tab_mut().editor.set_selection(selection);
                        }
                    }
                    None => {
                        self.active_tab_mut()
                            .editor
                            .set_selection(Selection::caret(base + expansion.final_caret));
                    }
                }
            }
            self.needs_redraw = true;
            return;
        }
        let Some((range, text, caret_after)) = self.completion.accept_edit(cand_idx) else {
            return;
        };
        self.snippet_session = None;
        let caret_set = SelectionSet::caret(caret_after);
        let applied = self.edit_active(|e| e.apply_edits(vec![(range, text)], Some(caret_set)));
        self.completion.close();
        if applied {
            self.completion_blocked_revision = Some(self.active_tab().editor.revision());
        }
        self.needs_redraw = true;
    }

    /// F12 from the popup: definition peek for the selected
    /// candidate (side-by-side via `jump_to_symbol` when a split
    /// is on; without a split it opens in the focused pane).
    /// Buffer-word candidates fall back to the Phase 3 definition
    /// action for their name.
    fn completion_definition_peek(&mut self) {
        let Some(cand) = self.completion.selected().cloned() else {
            return;
        };
        self.completion.close();
        let side_by_side = self.pane_count() > 1;
        match cand.definition {
            Some(def) => {
                self.notice = None;
                let file = if def.path.as_os_str().is_empty() {
                    None
                } else {
                    Some(def.path)
                };
                self.jump_to_symbol(file, def.start_byte, side_by_side);
            }
            None => self.goto_definition_for_word(cand.name.clone(), side_by_side),
        }
    }

    /// Prettify JSON (palette): formats the primary selection when
    /// non-empty, else the whole buffer, as ONE undoable edit.
    /// Invalid JSON leaves the buffer untouched and reports a
    /// non-fatal status-bar notice.
    fn prettify_json_active(&mut self) {
        let editor = &self.active_tab().editor;
        let whole_range = 0..editor.len_chars();
        let (range, slice, is_whole) = match editor.primary_selection() {
            Some(sel) if !sel.is_caret() && sel.end() > sel.start() => {
                (sel.range(), editor.buffer().slice(sel.range()), false)
            }
            _ => (whole_range, editor.text(), true),
        };
        let formatted = if is_whole {
            prettify_json_document(&slice)
        } else {
            prettify_json(&slice)
        };
        match formatted {
            Err(msg) => {
                self.notice = Some(format!("Prettify JSON: {msg}"));
                self.needs_redraw = true;
            }
            Ok(new_text) => {
                if new_text == slice {
                    self.notice = Some("JSON already formatted".to_string());
                    self.needs_redraw = true;
                    return;
                }
                let caret = SelectionSet::caret(range.start + new_text.chars().count());
                let applied =
                    self.edit_active(|e| e.apply_edits(vec![(range, new_text)], Some(caret)));
                if applied {
                    // The prettify edit itself must not pop
                    // autocomplete at the new caret (e.g. after a
                    // trailing `true`); suppress until next edit.
                    self.completion.close();
                    self.completion_blocked_revision = Some(self.active_tab().editor.revision());
                    self.notice = Some("JSON prettified".to_string());
                }
                self.needs_redraw = true;
            }
        }
    }

    /// Opens the git branch picker (current branch first) at
    /// the bottom of the window, above the status bar.
    fn open_git_branch_picker(&mut self) {
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        self.git_branches = crate::gitstatus::list_branches(&root);
        let current = self.git_info.branch.clone();
        self.picker.open_git_branch();
        self.picker.set_items(crate::goto::git_branch_items(
            &self.git_branches,
            current.as_deref(),
            "",
        ));
        self.needs_redraw = true;
    }

    /// Switches (or creates + switches) git branch via the CLI,
    /// then refreshes branch/status state. Failures (dirty tree
    /// conflicts, invalid names) surface in the status notice.
    fn switch_to_branch(&mut self, name: &str, create: bool) {
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        match crate::gitstatus::switch_branch(&root, name, create) {
            Ok(branch) => {
                self.notice = Some(format!("Switched to branch '{branch}'"));
                self.git_branches = crate::gitstatus::list_branches(&root);
                self.refresh_git();
            }
            Err(e) => {
                self.notice = Some(format!("git switch failed: {e}"));
            }
        }
        self.needs_redraw = true;
    }

    /// Refreshes git branch + sidebar statuses synchronously via
    /// the system git CLI (fast and bounded; see `gitstatus`
    /// module docs). Called on sidebar open and tab switch;
    /// degrades silently without git/repo.
    fn refresh_git(&mut self) {
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        self.git_info = query_git(&root);
        self.git_branches = crate::gitstatus::list_branches(&root);
        self.git_canonical = self
            .git_info
            .statuses
            .iter()
            .map(|(p, s)| (std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()), *s))
            .collect();
        self.git_lookup_cache.clear();
        self.needs_redraw = true;
    }

    /// Git status for a sidebar row path: exact match, then
    /// workspace-relative -> repo-root join, then canonical path.
    /// Memoized per refresh (see `git_lookup_cache`).
    fn git_status_for(&mut self, path: &Path) -> Option<GitFileStatus> {
        if let Some(cached) = self.git_lookup_cache.get(path) {
            return *cached;
        }
        let found = self.git_status_for_uncached(path);
        self.git_lookup_cache.insert(path.to_path_buf(), found);
        found
    }

    fn git_status_for_uncached(&self, path: &Path) -> Option<GitFileStatus> {
        if self.git_info.statuses.is_empty() {
            return None;
        }
        if let Some(st) = self.git_info.status_for(path) {
            return Some(st);
        }
        if let (Some(root), Some(base)) = (&self.workspace_root, &self.git_info.root)
            && let Ok(rel) = path.strip_prefix(root)
            && let Some(st) = self.git_info.status_for(&base.join(rel))
        {
            return Some(st);
        }
        let canon = std::fs::canonicalize(path).ok()?;
        self.git_canonical.get(&canon).copied()
    }

    /// Goto References for the word at the active caret: buffer
    /// hits now, disk hits from a worker search (capped).
    fn goto_references_at_caret(&mut self) {
        self.hover.hide();
        let Some(word) = self.word_at_active_caret() else {
            self.notice = Some("No word at caret".to_string());
            self.needs_redraw = true;
            return;
        };
        self.sync_index_cache(false);
        self.ref_word = word.clone();
        // Buffer hits (covers unsaved edits); the active file is
        // excluded from the disk search when dirty to avoid stale
        // offsets duplicating these.
        let active_path = self.active_tab().path.clone();
        let active_dirty = self.active_tab().editor.is_dirty();
        let buffer_text = self.active_tab().editor.text();
        self.ref_buffer_hits = match &active_path {
            Some(p) => collect_references_in_text(
                p,
                &buffer_text,
                &word,
                crate::index::MAX_REFERENCE_RESULTS,
            ),
            None => Vec::new(),
        };
        let mut files: Vec<PathBuf> = if self.workspace_files.is_empty() {
            active_path.clone().into_iter().collect()
        } else {
            self.workspace_files.clone()
        };
        if let (Some(p), true) = (&active_path, active_dirty) {
            files.retain(|f| !Self::paths_same_file(f, p));
        }
        self.notice = Some(format!("Searching references for “{word}”…"));
        self.ref_rx = Some(spawn_reference_search(
            files,
            word,
            crate::index::MAX_REFERENCE_RESULTS,
        ));
        self.needs_redraw = true;
    }

    /// Builds the hover popup for the dwelling word (called when
    /// the tracker reports readiness). On a miss it just drops
    /// the pending word so it does not retry every frame.
    fn build_hover_popup_now(&mut self) {
        let Some((word, tab_idx, _, x, y)) = self
            .hover
            .pending()
            .map(|(w, t, c, x, y)| (w.to_string(), t, c, x, y))
        else {
            return;
        };
        if tab_idx >= self.tabs.len() {
            self.hover.clear_pending();
            return;
        }
        let defs = self.definition_candidates(&word, tab_idx);
        let Some(def) = defs.into_iter().next() else {
            self.hover.clear_pending();
            return;
        };
        // Context: the open buffer when the definition lives in
        // one, else that single indexed file (<=256KB by index cap).
        let context = if let Some(open_idx) =
            self.tabs.iter().position(|t| match (&t.path, &def.path) {
                (Some(p), d) if !d.as_os_str().is_empty() => Self::paths_same_file(p, d),
                _ => false,
            }) {
            definition_context(&self.tabs[open_idx].editor.text(), def.line, 3)
        } else if def.path.as_os_str().is_empty() {
            definition_context(&self.tabs[tab_idx].editor.text(), def.line, 3)
        } else {
            match crate::index::read_indexed_file(&def.path) {
                Some(text) => definition_context(&text, def.line, 3),
                None => Vec::new(),
            }
        };
        let display = if def.path.as_os_str().is_empty() {
            "current file".to_string()
        } else {
            self.display_path(&def.path)
        };
        let popup = build_hover_popup(&word, &def, &display, context, x, y, tab_idx);
        self.hover.show(popup);
        self.needs_redraw = true;
    }

    /// Switches to tab `idx` (bounds-checked), resetting scroll.
    /// With a split, the focused pane takes the tab (or focus
    /// moves to the other pane when it already shows `idx`); the
    /// unfocused pane is untouched. Single-pane: unchanged.
    fn switch_tab(&mut self, idx: usize) {
        self.snippet_session = None;
        if idx >= self.tabs.len() {
            self.needs_redraw = true;
            return;
        }
        self.completion.close();
        if self.spell_enabled {
            self.refresh_spell_tab(idx);
        }
        if idx != self.active_idx() {
            self.refresh_git();
        }
        // Already visible in some pane: just focus that pane.
        if self.focus_pane_showing(idx) {
            self.ensure_caret_visible();
            self.refresh_find_matches();
            self.needs_redraw = true;
            self.update_title();
            return;
        }
        self.set_active_tab(idx);
        self.focused_pane_mut().scroll_y = 0.0;
        self.preedit = None;
        self.ensure_caret_visible();
        self.refresh_find_matches();
        self.needs_redraw = true;
        self.update_title();
    }

    /// Opens `path` as a new tab, or switches to its existing tab
    /// (path equality, then canonical equality).
    /// Opens `path` as a permanent tab (double-click in the
    /// sidebar): promotes an existing preview, else opens via
    /// [`Self::open_or_switch`].
    /// Opens `path` permanently in the other pane (Tab
    /// Multi-Select: Cmd+click on a sidebar file or Goto row),
    /// enabling the split when it was off. Focus stays put.
    fn open_file_in_other_pane(&mut self, path: &Path) {
        if looks_binary_path(path) {
            self.notice = Some(format!("Binary file — not opened: {}", path.display()));
            self.needs_redraw = true;
            return;
        }
        let idx = self.ensure_tab(path);
        if idx < self.tabs.len() {
            self.tabs[idx].preview = false;
            self.open_tab_in_other_pane(idx);
        }
        self.needs_redraw = true;
    }

    fn open_permanent(&mut self, path: &Path) {
        if let Some(idx) = self.find_tab_for_path(path) {
            self.tabs[idx].preview = false;
            self.switch_tab(idx);
        } else {
            self.open_or_switch(path);
        }
    }

    /// Opens `path` as a preview tab (sidebar single-click, VS
    /// Code style): activates it if already open, replaces the
    /// existing clean preview tab's file in place, or appends a
    /// new preview tab.
    fn open_preview(&mut self, path: &Path) {
        if let Some(idx) = self.find_tab_for_path(path) {
            self.switch_tab(idx);
            return;
        }
        if looks_binary_path(path) {
            self.notice = Some(format!("Binary file — not opened: {}", path.display()));
            self.needs_redraw = true;
            return;
        }
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|t| t.preview && !t.editor.is_dirty())
        {
            self.tabs[idx] = Tab::new(Some(path.to_path_buf()));
            self.tabs[idx].preview = true;
            self.switch_tab(idx);
            let App { tabs, syntax, .. } = &mut *self;
            tabs[idx].sync_syntax(syntax, "");
            return;
        }
        self.open_or_switch(path);
        let idx = self.active_idx().min(self.tabs.len() - 1);
        self.tabs[idx].preview = true;
    }

    fn open_or_switch(&mut self, path: &Path) {
        let existing = self.find_tab_for_path(path);
        if let Some(idx) = existing {
            self.switch_tab(idx);
            return;
        }
        if looks_binary_path(path) {
            self.notice = Some(format!("Binary file — not opened: {}", path.display()));
            self.needs_redraw = true;
            return;
        }
        self.tabs.push(Tab::new(Some(path.to_path_buf())));
        self.set_active_tab(self.tabs.len() - 1);
        self.completion.close();
        self.refresh_git();
        let idx = self.active_idx();
        let App { tabs, syntax, .. } = &mut *self;
        tabs[idx].sync_syntax(syntax, "");
        // New tab opens in the focused pane; other panes keep
        // their tabs and scrolls.
        self.focused_pane_mut().scroll_y = 0.0;
        self.refresh_find_matches();
        self.needs_redraw = true;
        self.update_title();
    }

    /// Places a caret at a UTF-8 byte offset in the active buffer.
    fn jump_to_byte(&mut self, byte: usize) {
        let at = self.active_tab().editor.buffer().byte_to_char_clamped(byte);
        self.move_active(|e| e.set_selection(Selection::caret(at)));
    }

    /// Places a caret at the start of 1-based `line` (clamped).
    fn jump_to_line(&mut self, line: usize) {
        let buffer = self.active_tab().editor.buffer();
        let idx = line
            .saturating_sub(1)
            .min(buffer.len_lines().saturating_sub(1));
        let at = buffer.line_to_char(idx);
        self.move_active(|e| e.set_selection(Selection::caret(at)));
    }

    /// Adjusts the focused pane's scroll so the primary caret's
    /// line is in view (the left/single pane normally, the right
    /// pane when the split's right pane is focused).
    fn ensure_caret_visible(&mut self) {
        let line_h = self.line_height();
        let (_, height) = self.size_phys;
        let viewport = (height as f32
            - TAB_BAR_H * self.scale as f32
            - self.find_bar_height()
            - self.picker_top_reserved()
            - self.find_files_height()
            - self.python_console_height()
            - line_h)
            .max(line_h);
        let (caret_line, caret_col) = {
            let editor = &self.active_tab().editor;
            let head = editor.primary_selection().map_or(0, |s| s.head);
            editor.buffer().char_to_line_col(head)
        };
        // Visual-row space (folds/wrap), not buffer lines.
        let tab_idx = self.active_idx().min(self.tabs.len().saturating_sub(1));
        let cols = self.focused_wrap_cols();
        let rows = self.display_rows_for(tab_idx, cols);
        let top = visual_row_of(&rows, caret_line, caret_col) as f32 * line_h;
        let scroll = &mut self.focused_pane_mut().scroll_y;
        if top < *scroll {
            *scroll = top;
        } else if top + line_h > *scroll + viewport {
            *scroll = top + line_h - viewport;
        }
        *scroll = scroll.max(0.0);
    }

    /// Sidebar width in physical px: the full logical width when
    /// the window can afford it, half the window when very narrow,
    /// 0 when closed. Used by every layout/mouse path so the text
    /// area offset is always consistent.
    fn sidebar_width_phys(&self) -> f32 {
        if self.zen || !self.sidebar.is_open() {
            return 0.0;
        }
        let (w, _) = self.size_phys;
        let scale = self.scale as f32;
        let window_logical = w as f32 / scale.max(0.01);
        let logical = if window_logical < MIN_WINDOW_LOGICAL_FOR_SIDEBAR {
            (window_logical * 0.5).max(0.0)
        } else {
            self.sidebar_width.min(window_logical)
        };
        logical * scale
    }

    /// Whether the minimap strip is currently shown (wide enough
    /// window after the sidebar; see `panels::minimap_visible`).
    fn minimap_is_visible(&self) -> bool {
        if self.zen {
            return false;
        }
        let (w, _) = self.size_phys;
        let scale = self.scale as f32;
        if scale <= 0.0 || w == 0 {
            return false;
        }
        minimap_visible(w as f32 / scale, self.sidebar_width_phys() / scale)
    }

    /// Minimap strip width in physical px.
    fn minimap_width_phys(&self) -> f32 {
        MINIMAP_W_LOGICAL * self.scale as f32
    }

    /// Toggles Distraction-Free (Zen) mode (`Shift+F11` / palette):
    /// borderless fullscreen, chrome hidden, focused pane centred
    /// (with a split on, only the focused pane shows, full column
    /// width). Entering closes the find bar/picker/find-files
    /// overlays; overlays opened while in Zen remain usable. If
    /// the platform ignores the fullscreen request the centred,
    /// chrome-hidden column still applies windowed.
    fn toggle_zen(&mut self) {
        self.zen = !self.zen;
        self.column_drag = None;
        self.drag_anchor = None;
        if self.zen {
            self.find_bar.close();
            self.picker.close();
            self.find_files.close();
            self.completion.close();
            self.hover.hide();
            self.preedit = None;
            self.chord_tracker.clear();
            self.notice = Some("Distraction Free - Shift+F11 or Esc to exit".to_string());
        }
        if let Some(window) = &self.window {
            window.set_fullscreen(if self.zen {
                Some(Fullscreen::Borderless(None))
            } else {
                None
            });
        }
        self.needs_redraw = true;
        self.request_redraw();
    }

    /// Toggles spell checking (palette). With no dictionary
    /// found, stays enabled but highlights nothing and shows a
    /// "no dictionary" notice (never a fake clean result).
    fn toggle_spellcheck(&mut self) {
        self.spell_enabled = !self.spell_enabled;
        if self.spell_enabled {
            if self.spell_dict.is_none() {
                self.notice = Some(
                    "Spellcheck: no dictionary found (looked in data/dict/en_US.dic, \
                     /usr/share/hunspell, /opt/homebrew/share/hunspell, .editor/dict/*.dic)"
                        .to_string(),
                );
            } else {
                for idx in 0..self.tabs.len() {
                    self.refresh_spell_tab(idx);
                }
            }
        } else {
            for tab in &mut self.tabs {
                tab.spell_misspellings.clear();
            }
        }
        self.needs_redraw = true;
    }

    /// Recomputes one tab's misspellings (capped synchronous
    /// pass): whole buffer for PlainText/Markdown, otherwise
    /// only comment/string highlight scopes (the documented
    /// approximation — tree-sitter spans, so prose inside those
    /// scopes is checked and identifiers elsewhere are not).
    fn refresh_spell_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        if !self.spell_enabled || self.spell_dict.is_none() {
            self.tabs[idx].spell_misspellings.clear();
            return;
        }
        let (text, scopes, over_cap) = {
            let tab = &self.tabs[idx];
            let text = tab.editor.text();
            if !crate::spell::within_check_cap(text.len()) {
                (String::new(), None, true)
            } else {
                let scopes = match tab.language {
                    LanguageId::PlainText | LanguageId::Markdown => None,
                    _ => Some(
                        tab.spans
                            .iter()
                            .filter(|s| s.scope.contains("comment") || s.scope.contains("string"))
                            .map(|s| {
                                let buffer = tab.editor.buffer();
                                buffer.byte_to_char_clamped(s.start)
                                    ..buffer.byte_to_char_clamped(s.end)
                            })
                            .collect::<Vec<_>>(),
                    ),
                };
                (text, scopes, false)
            }
        };
        if over_cap {
            self.tabs[idx].spell_misspellings.clear();
            return;
        }
        let found = match &self.spell_dict {
            Some(dict) => crate::spell::misspellings(&text, dict, scopes.as_deref()),
            None => Vec::new(),
        };
        self.tabs[idx].spell_misspellings = found;
    }

    /// Fixes the misspelling at the caret (or the next one after
    /// it, wrapping) with the best dictionary suggestion and the
    /// original word's casing. With no suggestion the word is
    /// selected and a notice says so.
    fn fix_spelling(&mut self) {
        if self.spell_dict.is_none() {
            self.notice = Some("Spellcheck: no dictionary found".to_string());
            self.needs_redraw = true;
            return;
        }
        self.spell_enabled = true;
        let active = self.active_idx().min(self.tabs.len().saturating_sub(1));
        self.refresh_spell_tab(active);
        let caret = self
            .active_tab()
            .editor
            .primary_selection()
            .map_or(0, |s| s.head);
        let list = self.tabs[active].spell_misspellings.clone();
        let target = list
            .iter()
            .find(|m| caret >= m.char_range.start && caret <= m.char_range.end)
            .or_else(|| list.iter().find(|m| m.char_range.start >= caret))
            .or_else(|| list.first());
        let Some(target) = target else {
            self.notice = Some("Spellcheck: no misspellings".to_string());
            self.needs_redraw = true;
            return;
        };
        let dict = self.spell_dict.clone().unwrap_or_default();
        let sugg = crate::spell::suggestions(&target.word, &dict)
            .into_iter()
            .next();
        let range = target.char_range.clone();
        let word = target.word.clone();
        match sugg {
            Some(sugg) => {
                let replacement = crate::spell::apply_case_pattern(&word, &sugg);
                self.active_tab_mut()
                    .editor
                    .set_selection(Selection::new(range.start, range.end));
                self.edit_active(|e| e.replace_selection(&replacement));
                self.notice = Some(format!("Fixed {word} -> {replacement}"));
            }
            None => {
                self.active_tab_mut()
                    .editor
                    .set_selection(Selection::new(range.start, range.end));
                self.notice = Some(format!("Spellcheck: no suggestion for {word}"));
            }
        }
        self.needs_redraw = true;
    }

    /// Toggles the sidebar (`Cmd+K, Cmd+B` / palette). Opening
    /// lazily walks the workspace root once.
    fn toggle_sidebar(&mut self) {
        let open = self.sidebar.toggle();
        if open {
            self.ensure_sidebar_entries();
            self.refresh_git();
        }
        self.needs_redraw = true;
    }

    /// Walks the workspace root once (ignore crate, caps in
    /// `panels`) and builds the sidebar tree rows.
    fn ensure_sidebar_entries(&mut self) {
        if self.sidebar_built {
            return;
        }
        self.sidebar_built = true;
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        let listing = collect_listing(&root, MAX_SIDEBAR_LISTING);
        self.sidebar_entries = build_sidebar_entries(&root, &listing, MAX_SIDEBAR_ENTRIES);
        // Fresh trees start with every folder collapsed.
        let entries = std::mem::take(&mut self.sidebar_entries);
        self.sidebar.collapse_all(&entries);
        self.sidebar_entries = entries;
    }

    /// Toggles the vertical split (`Cmd+Alt+Backslash` / palette).
    /// Opening shows the next distinct tab on the right; with only
    /// one tab open it is a no-op (same-file clones are deferred).
    /// Closing keeps the focused pane's tab active at its scroll.
    fn toggle_split(&mut self) {
        if self.pane_count() > 1 {
            // Collapse to the focused pane only.
            let focused = *self.focused_pane();
            self.panes = vec![vec![focused]];
            self.pane_focus = (0, 0);
            self.compare = None;
        } else {
            let Some(right) = other_tab_choice(self.tabs.len(), self.active_idx()) else {
                self.needs_redraw = true;
                return;
            };
            let id = self.alloc_pane_id();
            self.panes[0].push(Pane::new(id, right));
        }
        self.needs_redraw = true;
    }

    /// Splits the focused pane, duplicating its tab into a new
    /// pane to the right (`right`) or in a new row below
    /// (`down`). Focus moves to the new pane. This is also how
    /// the same file gets two panes (shared buffer/caret).
    fn split_focused_pane(&mut self, down: bool) {
        let (r, c) = self.pane_focus;
        let tab = self.panes[r][c].tab;
        let id = self.alloc_pane_id();
        if down {
            self.panes.insert(r + 1, vec![Pane::new(id, tab)]);
            self.pane_focus = (r + 1, 0);
        } else {
            self.panes[r].insert(c + 1, Pane::new(id, tab));
            self.pane_focus = (r, c + 1);
        }
        self.needs_redraw = true;
    }

    /// Closes the focused pane (no-op when it is the only pane).
    fn close_focused_pane(&mut self) {
        if self.pane_count() <= 1 {
            self.needs_redraw = true;
            return;
        }
        let (r, c) = self.pane_focus;
        self.panes[r].remove(c);
        if self.panes[r].is_empty() {
            self.panes.remove(r);
            let nr = r.min(self.panes.len() - 1);
            self.pane_focus = (nr, 0);
        } else {
            self.pane_focus = (r, c.min(self.panes[r].len() - 1));
        }
        if self.pane_count() < 2 {
            self.compare = None;
        }
        self.needs_redraw = true;
    }

    /// Focuses a pane by id (click routing): closes overlays
    /// tied to the previous pane's caret context and re-syncs
    /// find matches/title, like the old two-pane focus switch.
    fn focus_pane_id(&mut self, id: u64) {
        if self.focused_pane_id() == id {
            return;
        }
        self.focus_pane_id_raw(id);
        self.completion.close();
        self.preedit = None;
        self.last_click = None;
        self.drag_anchor = None;
        self.drag_tab = None;
        self.drag_pane = None;
        self.ensure_caret_visible();
        self.refresh_find_matches();
        self.needs_redraw = true;
        self.update_title();
    }

    /// Opens tab `idx` in the *other* pane (Cmd+click a tab):
    /// turns the split on when it was off (current tab stays on
    /// the left, focused), otherwise replaces the unfocused pane.
    /// Focus never moves.
    fn open_tab_in_other_pane(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        if self.pane_count() == 1 {
            if idx == self.focused_pane().tab {
                return;
            }
            let id = self.alloc_pane_id();
            self.panes[0].push(Pane::new(id, idx));
        } else {
            if self.panes.iter().flatten().any(|p| p.tab == idx) {
                return;
            }
            let fid = self.focused_pane_id();
            'outer: for row in &mut self.panes {
                for pane in row.iter_mut() {
                    if pane.id != fid {
                        pane.tab = idx;
                        pane.scroll_y = 0.0;
                        break 'outer;
                    }
                }
            }
        }
        self.needs_redraw = true;
    }

    /// Minimap click/drag: moves the focused pane's caret to the
    /// start of `line` and centers that line in the viewport.
    fn jump_minimap_to_line(&mut self, line: usize) {
        if self.tabs.is_empty() {
            return;
        }
        let line_h = self.line_height();
        let total = self.active_tab().editor.buffer().len_lines();
        let line = line.min(total.saturating_sub(1));
        let at = self.active_tab().editor.buffer().line_to_char(line);
        self.move_active(|e| {
            e.set_selection(Selection::caret(at));
        });
        let scroll = scroll_to_center_line(line, line_h, self.text_height, total);
        self.focused_pane_mut().scroll_y = scroll;
        self.needs_redraw = true;
    }

    /// Applies a minimap pointer position (physical px) as a jump.
    fn apply_minimap_point(&mut self, y: f32) {
        let Some((_, ry, _, rh)) = self.minimap_rect else {
            return;
        };
        let total = self.active_tab().editor.buffer().len_lines();
        let line = line_at_minimap_y(y - ry, rh, &self.minimap_sampling, total);
        self.jump_minimap_to_line(line);
    }

    /// Opens a fresh untitled tab and activates it in the focused
    /// pane (split-aware, like other opens), clearing any overlay.
    fn new_tab(&mut self) {
        self.snippet_session = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.drag_tab = None;
        self.drag_pane = None;
        self.column_drag = None;
        self.completion.close();
        self.hover.hide();
        self.picker.close();
        self.find_bar.close();
        self.find_files.close();
        self.close_python_console();
        self.chord_tracker.clear();
        self.tabs.push(Tab::new(None));
        self.set_active_tab(self.tabs.len() - 1);
        let idx = self.active_idx();
        let App { tabs, syntax, .. } = &mut *self;
        tabs[idx].sync_syntax(syntax, "");
        // New tab opens in the focused pane; other panes keep
        // their tabs and scrolls.
        self.focused_pane_mut().scroll_y = 0.0;
        self.refresh_find_matches();
        self.needs_redraw = true;
        self.update_title();
    }

    /// Spawns a new editor window as a separate process (see
    /// [`spawn_child_window`]). Spawn failure is a status notice,
    /// never a panic.
    fn new_window(&mut self) {
        match std::env::current_exe() {
            Ok(exe) => match spawn_child_window(&exe, self.data_dir.as_deref(), &[]) {
                Ok(mut child) => {
                    // Reap the child without blocking the UI thread
                    // so it cannot linger as a zombie.
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    self.notice = Some("Opened new window".to_string());
                }
                Err(e) => {
                    self.notice = Some(format!("Could not open new window: {e}"));
                }
            },
            Err(e) => {
                self.notice = Some(format!("Could not open new window: {e}"));
            }
        }
        self.needs_redraw = true;
    }

    /// Spawns a new editor window process opening `paths` (used
    /// when a folder arrives over IPC: folders always get their
    /// own window, mirroring the CLI routing in `editor-app`).
    /// Spawn failure is a status notice, never a panic.
    fn spawn_window_for_paths(&mut self, paths: &[PathBuf]) {
        match std::env::current_exe() {
            Ok(exe) => match spawn_child_window(&exe, self.data_dir.as_deref(), paths) {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    self.notice = Some("Opened new window".to_string());
                }
                Err(e) => {
                    self.notice = Some(format!("Could not open new window: {e}"));
                }
            },
            Err(e) => {
                self.notice = Some(format!("Could not open new window: {e}"));
            }
        }
        self.needs_redraw = true;
    }

    /// Handles paths forwarded by another `rustydit` invocation
    /// over the IPC socket: raises this window and opens each file
    /// as a permanent tab ([`Self::open_permanent`] — an already
    /// open file activates its tab instead of duplicating, and a
    /// preview tab for the same file is promoted). A folder in the
    /// batch spawns a new window for the whole batch (defensive:
    /// the CLI routes folders to a new window before forwarding).
    /// Requests arriving before the window finished starting are
    /// queued and drained in `resumed`.
    fn open_paths_from_ipc(&mut self, paths: Vec<PathBuf>) {
        if !self.started {
            self.pending_ipc_paths.extend(paths);
            return;
        }
        self.focus_window();
        if paths.iter().any(|p| p.is_dir()) {
            self.spawn_window_for_paths(&paths);
            return;
        }
        for path in &paths {
            self.open_permanent(path);
        }
        self.needs_redraw = true;
    }

    /// Saves the active tab. Untitled buffers go through the native
    /// save dialog; every outcome ends in a visible status notice.
    fn save_active(&mut self) {
        self.save_inner(false);
    }

    /// Saves the active tab under a new path, always via the native
    /// save dialog (even for pathed buffers).
    fn save_as_active(&mut self) {
        self.save_inner(true);
    }

    /// Shows the native save dialog for the active tab, titled with
    /// the buffer name and proposing its current directory/file name
    /// when it has a path. `None` = the user cancelled.
    fn pick_save_path(&self) -> Option<PathBuf> {
        self.pick_save_path_for(self.active_tab())
    }

    /// [`Self::pick_save_path`] for an arbitrary tab (close prompts
    /// save non-active tabs too).
    fn pick_save_path_for(&self, tab: &Tab) -> Option<PathBuf> {
        self.focus_window();
        let mut dialog = rfd::FileDialog::new().set_title(tab.title());
        if let Some(window) = &self.window {
            dialog = dialog.set_parent(window.as_ref());
        }
        if let Some(existing) = &tab.path {
            if let Some(parent) = existing.parent()
                && !parent.as_os_str().is_empty()
            {
                dialog = dialog.set_directory(parent);
            }
            if let Some(name) = existing.file_name() {
                dialog = dialog.set_file_name(name.to_string_lossy().into_owned());
            }
        }
        dialog.save_file()
    }

    /// Opens a file via the native picker (File > Open… /
    /// `Cmd+O` / palette), switching to its tab when already
    /// open. Selecting a folder instead adopts it as the
    /// workspace (like Open Folder). Picker is window-parented
    /// so it opens foreground.
    fn open_file_dialog(&mut self) {
        self.focus_window();
        let mut dialog = rfd::FileDialog::new().set_title("Open File");
        if let Some(window) = &self.window {
            dialog = dialog.set_parent(window.as_ref());
        }
        if let Some(path) = dialog.pick_file_or_folder() {
            if path.is_dir() {
                self.open_workspace_folder(path);
            } else {
                self.open_or_switch(&path);
            }
        }
    }

    /// Opens a folder via the native picker (File > Open
    /// Folder…) and adopts it as the workspace: sidebar tree,
    /// project index, and git status repoint at it and the
    /// sidebar is shown. Open tabs are kept.
    /// Folder button in the Find-in-Files panel: picks the
    /// folder subsequent searches walk (instead of the
    /// workspace root) and re-runs the search.
    fn choose_find_folder(&mut self) {
        self.focus_window();
        let mut dialog = rfd::FileDialog::new().set_title("Choose Folder to Search");
        if let Some(window) = &self.window {
            dialog = dialog.set_parent(window.as_ref());
        }
        if let Some(path) = dialog.pick_folder() {
            self.find_files.set_folder(Some(path));
            self.refresh_find_files_search();
        }
        self.needs_redraw = true;
    }

    fn open_folder_dialog(&mut self) {
        self.focus_window();
        let mut dialog = rfd::FileDialog::new().set_title("Open Folder");
        if let Some(window) = &self.window {
            dialog = dialog.set_parent(window.as_ref());
        }
        if let Some(path) = dialog.pick_folder() {
            self.open_workspace_folder(path);
        }
    }

    /// Adopts `root` as the workspace root (see
    /// [`Self::open_folder_dialog`]) and shows the sidebar tree.
    fn open_workspace_folder(&mut self, root: PathBuf) {
        self.workspace_root = Some(root.clone());
        self.root_explicit = true;
        self.find_files.set_folder(None);
        self.sidebar_built = false;
        self.sidebar_entries.clear();
        self.workspace_walked = false;
        self.index = None;
        self.index_cache_generation = 0;
        self.index_symbols_cache.clear();
        if !self.sidebar.is_open() {
            self.sidebar.set_open(true);
        }
        self.ensure_sidebar_entries();
        self.ensure_workspace_files();
        self.refresh_git();
        self.notice = Some(format!("Opened folder: {}", root.display()));
        self.needs_redraw = true;
    }

    /// Shared save implementation. `force_dialog` (Save As) opens
    /// the dialog even for pathed buffers; otherwise only untitled
    /// buffers need it. Cancelling leaves the buffer untouched
    /// (the trailing-whitespace trim runs only once a path exists).
    /// A successful write to a new path adopts the path, re-detects
    /// the language from it, and re-parses. Every outcome — saved,
    /// cancelled, failed — posts its notice via
    /// [`save_outcome_notice`].
    fn save_inner(&mut self, force_dialog: bool) {
        let current_path = self.active_tab().path.clone();
        let path = if force_dialog || current_path.is_none() {
            match self.pick_save_path() {
                Some(chosen) => chosen,
                None => {
                    self.notice = Some(save_outcome_notice(&SaveOutcome::Cancelled));
                    self.needs_redraw = true;
                    return;
                }
            }
        } else {
            current_path
                .clone()
                .expect("pathed when no dialog is forced")
        };
        let is_new_path = current_path.as_ref() != Some(&path);
        let edits = trailing_whitespace_edits(&self.active_tab().editor);
        if !edits.is_empty() {
            self.edit_active(|e| e.apply_edits(edits, None));
        }
        let text = self.active_tab().editor.text();
        let bytes = self.active_tab().encoding.encode(&text);
        match std::fs::write(&path, &bytes) {
            Ok(()) => {
                // Incremental index: re-parse this file on the
                // worker from the just-saved buffer text.
                if let Some(handle) = &self.index {
                    handle.mark_dirty(&path, &text);
                }
                if is_new_path {
                    // Adopt the chosen path and the language it
                    // implies; drop the parse tree so the next sync
                    // is a full parse under the new language.
                    let idx = self.active_idx().min(self.tabs.len() - 1);
                    let App { tabs, syntax, .. } = &mut *self;
                    tabs[idx].path = Some(path.clone());
                    tabs[idx].language = LanguageId::from_path(&path);
                    tabs[idx].parsed = None;
                    tabs[idx].spans.clear();
                    let text_now = tabs[idx].editor.text();
                    tabs[idx].sync_syntax_text(syntax, &text_now, "");
                    if self.spell_enabled {
                        self.refresh_spell_tab(idx);
                    }
                }
                self.active_tab_mut().editor.mark_saved();
                self.notice = Some(save_outcome_notice(&SaveOutcome::Saved(path)));
                self.needs_redraw = true;
                self.update_title();
            }
            Err(e) => {
                eprintln!("editor-ui: could not save {}: {e}", path.display());
                self.notice = Some(save_outcome_notice(&SaveOutcome::Failed(
                    path,
                    e.to_string(),
                )));
                self.needs_redraw = true;
            }
        }
    }

    /// Saves tab `idx` (used by the unsaved-changes close prompt,
    /// including for tabs that are not active) and returns the
    /// outcome; the status notice is posted here as in
    /// [`Self::save_inner`]. Direct tab edits are used instead of
    /// `edit_active` so a non-active tab can be saved in place.
    /// Converts every line ending in the active buffer to LF
    /// or CRLF as one edit, preserving the caret's line/column.
    fn convert_line_endings_active(&mut self, crlf: bool) {
        let (text, caret) = {
            let tab = self.active_tab();
            let caret = tab
                .editor
                .primary_selection()
                .map_or((0, 0), |s| tab.editor.buffer().char_to_line_col(s.head));
            (tab.editor.text(), caret)
        };
        let converted = convert_line_endings(&text, crlf);
        let target = if crlf { "CRLF" } else { "LF" };
        if converted == text {
            self.notice = Some(format!("Line endings already {target}"));
            self.needs_redraw = true;
            return;
        }
        let len = text.chars().count();
        let (line, col) = caret;
        self.edit_active(|e| {
            e.apply_edits(vec![(0..len, converted)], None);
            let buffer = e.buffer();
            let line = line.min(buffer.len_lines().saturating_sub(1));
            let pos =
                buffer.line_to_char(line) + col.min(buffer.line_content(line).chars().count());
            e.set_selection(Selection::caret(pos));
            true
        });
        self.notice = Some(format!("Converted line endings to {target}"));
        self.needs_redraw = true;
    }

    /// Reindents the primary selection's lines (or the whole
    /// buffer when the selection is a caret) to the computed
    /// bracket/colon depth, using the tab's effective indent
    /// unit. The caret's line/column is preserved.
    fn reindent_active(&mut self) {
        let tab = self.active_tab();
        let python = tab.language == LanguageId::Python;
        let unit = self.indent_unit_for(tab);
        let editor = &tab.editor;
        let buffer = editor.buffer();
        let total = buffer.len_lines();
        let lines: Vec<String> = (0..total)
            .map(|i| buffer.line_content(i).to_string())
            .collect();
        let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
        let levels = reindent_levels(&line_refs, python);
        let primary = editor.primary_selection();
        let (scope, caret) = match primary {
            Some(sel) if !sel.is_caret() => {
                let a = buffer.char_to_line(sel.start().min(sel.end()));
                let b = buffer.char_to_line(sel.end().max(sel.start()));
                let head = sel.head;
                (
                    (a..=b).collect::<Vec<usize>>(),
                    buffer.char_to_line_col(head),
                )
            }
            Some(sel) => (
                (0..total).collect::<Vec<usize>>(),
                buffer.char_to_line_col(sel.head),
            ),
            None => ((0..total).collect::<Vec<usize>>(), (0, 0)),
        };
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for line in scope {
            let text = &lines[line];
            let ws_len = text.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            let replacement = if text.trim().is_empty() {
                String::new()
            } else {
                unit.repeat(levels[line])
            };
            let ws_end = text
                .char_indices()
                .nth(ws_len)
                .map_or(text.len(), |(b, _)| b);
            if &text[..ws_end] != replacement.as_str() {
                let start = buffer.line_to_char(line);
                edits.push((start..start + ws_len, replacement));
            }
        }
        if edits.is_empty() {
            self.notice = Some("Nothing to reindent".to_string());
            self.needs_redraw = true;
            return;
        }
        let (caret_line, caret_col) = caret;
        self.edit_active(|e| {
            e.apply_edits(edits, None);
            let buffer = e.buffer();
            let line = caret_line.min(buffer.len_lines().saturating_sub(1));
            let line_len = buffer.line_content(line).chars().count();
            let pos = buffer.line_to_char(line) + caret_col.min(line_len);
            e.set_selection(Selection::caret(pos));
            true
        });
        self.notice = Some("Reindented".to_string());
        self.needs_redraw = true;
    }

    /// Compare Two Files command: pick two files, open them
    /// in the split panes, and shade lines that differ.
    fn compare_files_dialog(&mut self) {
        let pick = |title: &str, app: &App| -> Option<PathBuf> {
            app.focus_window();
            let mut dialog = rfd::FileDialog::new().set_title(title);
            if let Some(window) = &app.window {
                dialog = dialog.set_parent(window.as_ref());
            }
            dialog.pick_file()
        };
        let Some(left) = pick("Compare: First File", self) else {
            return;
        };
        if left.is_dir() {
            self.notice = Some("Compare needs two files, not folders".to_string());
            self.needs_redraw = true;
            return;
        }
        let Some(right) = pick("Compare: Second File", self) else {
            return;
        };
        if right.is_dir() {
            self.notice = Some("Compare needs two files, not folders".to_string());
            self.needs_redraw = true;
            return;
        }
        if Self::paths_same_file(&left, &right) {
            self.notice = Some("Pick two different files to compare".to_string());
            self.needs_redraw = true;
            return;
        }
        self.start_compare(left, right);
    }

    /// Opens `left`/`right` in the two panes and computes the
    /// initial diff shading.
    fn start_compare(&mut self, left: PathBuf, right: PathBuf) {
        if looks_binary_path(&left) || looks_binary_path(&right) {
            self.notice = Some("Binary file — not compared".to_string());
            self.needs_redraw = true;
            return;
        }
        let left_idx = self.ensure_tab(&left);
        let right_idx = self.ensure_tab(&right);
        self.tabs[left_idx].preview = false;
        self.tabs[right_idx].preview = false;
        let lid = self.alloc_pane_id();
        let rid = self.alloc_pane_id();
        self.panes = vec![vec![Pane::new(lid, left_idx), Pane::new(rid, right_idx)]];
        self.pane_focus = (0, 0);
        self.set_active_tab(left_idx);
        self.compare = Some(CompareState {
            left,
            right,
            left_changed: std::collections::BTreeSet::new(),
            right_changed: std::collections::BTreeSet::new(),
        });
        self.refresh_compare();
        self.notice = Some(format!(
            "Comparing {} ↔ {}",
            self.tabs[left_idx].title(),
            self.tabs[right_idx].title()
        ));
        self.update_title();
        self.needs_redraw = true;
    }

    /// Recomputes the diff shading from the current buffers of
    /// the two compared files (called on open and after edits).
    fn refresh_compare(&mut self) {
        let Some(cmp) = &self.compare else {
            return;
        };
        let (left_path, right_path) = (cmp.left.clone(), cmp.right.clone());
        let Some(left_idx) = self.find_tab_for_path(&left_path) else {
            return;
        };
        let Some(right_idx) = self.find_tab_for_path(&right_path) else {
            return;
        };
        let collect = |tabs: &[Tab], idx: usize| -> Vec<String> {
            let buffer = tabs[idx].editor.buffer();
            (0..buffer.len_lines())
                .map(|i| buffer.line_content(i).to_string())
                .collect()
        };
        let left_lines = collect(&self.tabs, left_idx);
        let right_lines = collect(&self.tabs, right_idx);
        let left_refs: Vec<&str> = left_lines.iter().map(|s| s.as_str()).collect();
        let right_refs: Vec<&str> = right_lines.iter().map(|s| s.as_str()).collect();
        let (left_changed, right_changed) = diff_changed_lines(&left_refs, &right_refs);
        if let Some(cmp) = &mut self.compare {
            cmp.left_changed = left_changed;
            cmp.right_changed = right_changed;
        }
    }

    /// Saves every dirty tab in order. Pathed tabs write
    /// directly; untitled tabs prompt for a path (cancelling
    /// one stops the sweep). The final notice summarises.
    fn save_all_tabs(&mut self) {
        let dirty: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.editor.is_dirty())
            .map(|(idx, _)| idx)
            .collect();
        if dirty.is_empty() {
            self.notice = Some("Nothing to save".to_string());
            self.needs_redraw = true;
            return;
        }
        let mut saved = 0usize;
        let mut failed = 0usize;
        for idx in dirty {
            match self.save_tab_idx(idx, false) {
                SaveOutcome::Saved(_) => saved += 1,
                SaveOutcome::Cancelled => break,
                SaveOutcome::Failed(_, _) => failed += 1,
            }
        }
        self.notice = Some(if failed == 0 && saved == 1 {
            "Saved 1 file".to_string()
        } else if failed == 0 {
            format!("Saved {saved} files")
        } else {
            format!("Saved {saved} file(s), {failed} failed")
        });
        self.needs_redraw = true;
    }

    fn save_tab_idx(&mut self, idx: usize, force_dialog: bool) -> SaveOutcome {
        let current_path = self.tabs[idx].path.clone();
        let path = if force_dialog || current_path.is_none() {
            match self.pick_save_path_for(&self.tabs[idx]) {
                Some(chosen) => chosen,
                None => {
                    self.notice = Some(save_outcome_notice(&SaveOutcome::Cancelled));
                    self.needs_redraw = true;
                    return SaveOutcome::Cancelled;
                }
            }
        } else {
            current_path
                .clone()
                .expect("pathed when no dialog is forced")
        };
        let is_new_path = current_path.as_ref() != Some(&path);
        let edits = trailing_whitespace_edits(&self.tabs[idx].editor);
        if !edits.is_empty() {
            self.tabs[idx].editor.apply_edits(edits, None);
        }
        let text = self.tabs[idx].editor.text();
        let bytes = self.tabs[idx].encoding.encode(&text);
        let outcome = match std::fs::write(&path, &bytes) {
            Ok(()) => {
                if let Some(handle) = &self.index {
                    handle.mark_dirty(&path, &text);
                }
                if is_new_path {
                    let App { tabs, syntax, .. } = &mut *self;
                    tabs[idx].path = Some(path.clone());
                    tabs[idx].language = LanguageId::from_path(&path);
                    tabs[idx].parsed = None;
                    tabs[idx].spans.clear();
                    let text_now = tabs[idx].editor.text();
                    tabs[idx].sync_syntax_text(syntax, &text_now, "");
                    if self.spell_enabled {
                        self.refresh_spell_tab(idx);
                    }
                }
                self.tabs[idx].editor.mark_saved();
                SaveOutcome::Saved(path)
            }
            Err(e) => {
                eprintln!("editor-ui: could not save {}: {e}", path.display());
                SaveOutcome::Failed(path, e.to_string())
            }
        };
        let saved = matches!(outcome, SaveOutcome::Saved(_));
        self.notice = Some(save_outcome_notice(&outcome));
        self.needs_redraw = true;
        if saved {
            self.update_title();
        }
        outcome
    }

    /// Brings the editor window to the front. Native dialogs
    /// (close prompt, save picker) do not steal activation on
    /// their own under rfd's macOS backend, so without this —
    /// and without parenting the dialog to the window — they can
    /// open behind other windows and only arrive on click.
    fn focus_window(&self) {
        if let Some(window) = &self.window {
            window.focus_window();
        }
    }

    /// Asks whether unsaved changes to `name` should be saved,
    /// discarded, or abort the operation (native dialog,
    /// parented to the editor window so it opens in the
    /// foreground as an attached sheet).
    fn prompt_close_choice(&self, name: &str) -> CloseChoice {
        self.focus_window();
        let mut dialog = rfd::MessageDialog::new()
            .set_title("Save changes?")
            .set_description(format!(
                "{name} has unsaved changes.\n\nSave before closing?"
            ))
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .set_level(rfd::MessageLevel::Warning);
        if let Some(window) = &self.window {
            dialog = dialog.set_parent(window.as_ref());
        }
        map_dialog_result(dialog.show())
    }

    /// Decides whether tab `idx` may close: clean tabs close
    /// immediately; dirty tabs prompt (Save via [`Self::save_tab_idx`],
    /// Discard, or Cancel). A cancelled/failed save keeps the tab.
    fn confirm_close_tab(&mut self, idx: usize) -> bool {
        if idx >= self.tabs.len() || !self.tabs[idx].editor.is_dirty() {
            return true;
        }
        let name = self.tabs[idx].title();
        let choice = self.prompt_close_choice(&name);
        let save_outcome = if choice == CloseChoice::Save {
            Some(self.save_tab_idx(idx, false))
        } else {
            None
        };
        let proceed = should_proceed_close(choice, save_outcome.as_ref());
        if choice == CloseChoice::Discard {
            // Honour the discard in the persisted session too: a
            // discarded tab's contents must not be written back as
            // dirty session state (matters on the quit path, where
            // the tab itself stays in the vec). On the close path
            // the tab is removed right after, so this is a no-op.
            self.tabs[idx].editor.mark_saved();
        }
        if !proceed {
            self.notice = Some("Close cancelled".to_string());
            self.needs_redraw = true;
        }
        proceed
    }

    /// Confirms quitting with every dirty tab in turn. Any Cancel
    /// (or failed/cancelled save) aborts the quit; discarded tabs
    /// are left unsaved in their buffers (the app is exiting).
    fn confirm_quit(&mut self) -> bool {
        let flags: Vec<bool> = self.tabs.iter().map(|t| t.editor.is_dirty()).collect();
        for idx in dirty_tab_indices(&flags) {
            if !self.confirm_close_tab(idx) {
                return false;
            }
        }
        true
    }

    /// Opens the Select Language picker (status-bar language click /
    /// palette command): an Intel-kind fixed list of every language,
    /// pre-selected on the active tab's current language.
    /// Opens the Encoding picker at the bottom of the window
    /// (status-bar-originated, like Language).
    fn open_encoding_picker(&mut self) {
        self.snippet_session = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.find_files.close();
        self.close_python_console();
        self.chord_tracker.clear();
        self.hover.hide();
        self.completion.close();
        let current = self.active_tab().encoding;
        self.picker.open_encoding();
        self.picker
            .set_items(crate::goto::encoding_picker_items(current));
        self.picker_wheel_acc = 0.0;
        self.needs_redraw = true;
    }

    fn open_line_ending_picker(&mut self) {
        self.snippet_session = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.find_files.close();
        self.close_python_console();
        self.chord_tracker.clear();
        self.hover.hide();
        self.completion.close();
        let current = dominant_line_ending(self.active_tab().editor.buffer()) == "CRLF";
        self.picker.open_line_ending();
        self.picker
            .set_items(crate::goto::line_ending_picker_items(current));
        self.picker_wheel_acc = 0.0;
        self.needs_redraw = true;
    }

    /// Applies an encoding choice to the active tab (used on
    /// the next save; the buffer text itself is unaffected).
    fn set_active_encoding(&mut self, encoding: crate::encoding::Encoding) {
        let idx = self.active_idx().min(self.tabs.len() - 1);
        self.tabs[idx].encoding = encoding;
        self.notice = Some(format!("Encoding: {}", encoding.label()));
        self.needs_redraw = true;
    }

    fn open_language_picker(&mut self) {
        self.snippet_session = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.find_files.close();
        self.close_python_console();
        self.chord_tracker.clear();
        self.hover.hide();
        self.completion.close();
        let current = self.active_tab().language;
        self.picker.open_language();
        self.picker.set_items(language_picker_items(current));
        if let Some(pos) = crate::goto::ALL_LANGUAGES
            .iter()
            .position(|&l| l == current)
        {
            self.picker.select(pos);
        }
        self.needs_redraw = true;
    }

    /// Applies a language override to the active tab: sets its
    /// language, re-parses the buffer under it (refreshing spans
    /// and spellcheck state), and posts the notice.
    fn set_active_language(&mut self, language: LanguageId) {
        let idx = self.active_idx().min(self.tabs.len() - 1);
        let text = self.tabs[idx].editor.text();
        let App { tabs, syntax, .. } = &mut *self;
        tabs[idx].language = language;
        tabs[idx].parsed = None;
        tabs[idx].spans.clear();
        tabs[idx].sync_syntax_text(syntax, &text, "");
        if self.spell_enabled {
            self.refresh_spell_tab(idx);
        }
        self.refresh_find_matches();
        self.notice = Some(format!("Language: {}", language_name(language)));
        self.needs_redraw = true;
        self.update_title();
    }

    /// Opens the Select Theme picker (palette command): an
    /// Intel-kind fixed list of Auto/Dark/Light, the bundled
    /// Sublime themes, and any user themes found in `themes/`,
    /// pre-selected on the current theme setting.
    fn open_theme_picker(&mut self) {
        self.snippet_session = None;
        self.preedit = None;
        self.drag_anchor = None;
        self.find_bar.close();
        self.find_files.close();
        self.close_python_console();
        self.chord_tracker.clear();
        self.hover.hide();
        self.completion.close();
        let choices =
            crate::theme::theme_choices(self.data_dir.as_deref(), self.workspace_root.as_deref());
        let items = crate::goto::theme_picker_items(&choices, &self.theme_name);
        let selected = choices
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(self.theme_name.trim()));
        self.picker.open_theme();
        self.picker.set_items(items);
        if let Some(pos) = selected {
            self.picker.select(pos);
        }
        self.needs_redraw = true;
    }

    /// Applies a theme setting chosen in the theme picker:
    /// resolves it live (`"auto"` against the current window
    /// appearance), then persists the setting name into
    /// `settings.json`. A persistence failure still leaves the
    /// theme applied for the session, with the failure folded
    /// into the status-bar notice.
    fn apply_theme_setting(&mut self, theme_name: &str, label: &str) {
        let name = theme_name.trim();
        self.theme_auto = name.eq_ignore_ascii_case("auto");
        let (theme, notice) = if self.theme_auto {
            let from_window = self.window.as_ref().map(|window| match window.theme() {
                Some(winit::window::Theme::Light) => Theme::light(),
                _ => Theme::dark(),
            });
            (from_window.unwrap_or_else(Theme::dark), None)
        } else {
            resolve_theme(
                name,
                self.data_dir.as_deref(),
                self.workspace_root.as_deref(),
            )
        };
        self.theme = theme;
        self.theme_name = name.to_string();
        let save_error = match &self.data_dir {
            Some(dir) => crate::theme::persist_settings(
                dir,
                name,
                self.font_size,
                &self.font_family,
                self.sidebar_font_size,
                &self.sidebar_font_family,
                self.tab_size,
                self.translate_tabs_to_spaces,
                self.show_whitespaces,
            )
            .err(),
            None => None,
        };
        let mut text = notice.unwrap_or_else(|| format!("Theme: {label}"));
        if let Some(err) = save_error {
            text.push_str(&format!(" (theme not saved: {err})"));
        }
        self.notice = Some(text);
        self.needs_redraw = true;
    }

    /// Persists theme + font size + font family to
    /// `settings.json` (no-op without a data dir). Failures
    /// surface as a status-bar notice; the change still applies
    /// for the session.
    fn persist_all_settings(&mut self) {
        let Some(dir) = self.data_dir.clone() else {
            return;
        };
        if let Err(err) = crate::theme::persist_settings(
            &dir,
            &self.theme_name,
            self.font_size,
            &self.font_family,
            self.sidebar_font_size,
            &self.sidebar_font_family,
            self.tab_size,
            self.translate_tabs_to_spaces,
            self.show_whitespaces,
        ) {
            self.notice = Some(format!("Settings not saved: {err}"));
        }
    }

    /// Switches the editor font family live: reloads the font
    /// system (full scan for non-Menlo families), resets the
    /// glyph atlas (at an event boundary, never mid-frame), and
    /// re-probes the monospace advance. An unknown family falls
    /// back to Menlo; the persisted setting then names the family
    /// that actually loaded.
    fn set_font_family(&mut self, family: &str) {
        let family = crate::sanitize_font_family(family);
        if family == self.font_family && self.named_family.is_some() {
            return;
        }
        let sidebar_requested = self.sidebar_font_family.clone();
        let (font_system, named, named_sidebar) =
            load_font_system_for_two(&family, &sidebar_requested);
        self.font_system = font_system;
        self.named_family = named.map(leak_family_name);
        self.sidebar_named_family = named_sidebar.map(leak_family_name);
        self.font_family = self.named_family.map(|n| n.to_string()).unwrap_or(family);
        self.sidebar_font_family = self
            .sidebar_named_family
            .map(|n| n.to_string())
            .unwrap_or(sidebar_requested);
        self.atlas.reset();
        self.icon_rects.clear();
        self.char_width = self.probe_char_width();
        self.needs_redraw = true;
    }

    /// Sidebar counterpart of [`Self::set_font_family`]: reloads
    /// the shared font system with the new sidebar family (the
    /// editor family is re-resolved against the same database),
    /// resets the glyph atlas, and re-probes both advances. An
    /// unknown family falls back to Menlo.
    fn set_sidebar_font_family(&mut self, family: &str) {
        let family = crate::sanitize_font_family(family);
        if family == self.sidebar_font_family && self.sidebar_named_family.is_some() {
            return;
        }
        let editor_requested = self.font_family.clone();
        let (font_system, named, named_sidebar) =
            load_font_system_for_two(&editor_requested, &family);
        self.font_system = font_system;
        self.named_family = named.map(leak_family_name);
        self.sidebar_named_family = named_sidebar.map(leak_family_name);
        self.font_family = self
            .named_family
            .map(|n| n.to_string())
            .unwrap_or(editor_requested);
        self.sidebar_font_family = self
            .sidebar_named_family
            .map(|n| n.to_string())
            .unwrap_or(family);
        self.atlas.reset();
        self.icon_rects.clear();
        self.char_width = self.probe_char_width();
        self.needs_redraw = true;
    }

    /// Sets the editor font size (clamped to the accepted range),
    /// re-probing the monospace advance. No-op when unchanged.
    fn set_font_size(&mut self, size: f32) {
        let size = size.clamp(crate::prefs::MIN_FONT_SIZE, crate::prefs::MAX_FONT_SIZE);
        if (size - self.font_size).abs() < f32::EPSILON {
            return;
        }
        self.font_size = size;
        self.char_width = self.probe_char_width();
        self.needs_redraw = true;
    }

    /// Sidebar counterpart of [`Self::set_font_size`]: sets the
    /// sidebar tree's own size and re-probes its advance. The
    /// editor size/advance are untouched.
    fn set_sidebar_font_size(&mut self, size: f32) {
        let size = size.clamp(crate::prefs::MIN_FONT_SIZE, crate::prefs::MAX_FONT_SIZE);
        if (size - self.sidebar_font_size).abs() < f32::EPSILON {
            return;
        }
        self.sidebar_font_size = size;
        self.sidebar_char_width = self.probe_sidebar_char_width();
        self.needs_redraw = true;
    }

    /// Opens the preferences panel (`Cmd+,`), syncing the list
    /// positions to the current theme/font selections and running
    /// the one-time font-family scan. Other overlays close.
    fn open_prefs(&mut self) {
        let choices =
            crate::theme::theme_choices(self.data_dir.as_deref(), self.workspace_root.as_deref());
        let theme_index = choices
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(self.theme_name.trim()))
            .unwrap_or(0);
        self.prefs_theme_choices = choices.into_iter().map(|c| (c.name, c.label)).collect();
        if self.font_families.is_none() {
            self.font_families = Some(scan_font_families());
        }
        if let Some(families) = &mut self.font_families
            && !families
                .iter()
                .any(|f| f.eq_ignore_ascii_case(&self.font_family))
        {
            families.insert(0, self.font_family.clone());
        }
        if let Some(families) = &mut self.font_families
            && !families
                .iter()
                .any(|f| f.eq_ignore_ascii_case(&self.sidebar_font_family))
        {
            families.insert(0, self.sidebar_font_family.clone());
        }
        let font_index = self
            .font_families
            .as_ref()
            .and_then(|families| {
                families
                    .iter()
                    .position(|f| f.eq_ignore_ascii_case(&self.font_family))
            })
            .unwrap_or(0);
        let sidebar_font_index = self
            .font_families
            .as_ref()
            .and_then(|families| {
                families
                    .iter()
                    .position(|f| f.eq_ignore_ascii_case(&self.sidebar_font_family))
            })
            .unwrap_or(0);
        self.prefs = crate::prefs::PrefsState::new(theme_index, font_index, sidebar_font_index);
        // The Terminal row shows whether the command is already
        // installed (recomputed each open; cheap metadata checks).
        self.terminal_cmd_status = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .and_then(|home| {
                std::env::current_exe()
                    .ok()
                    .map(|exe| crate::prefs::terminal_command_status(&home, &exe))
            });
        self.prefs_open = true;
        self.picker.close();
        self.find_files.close();
        self.find_bar.close();
        self.completion.close();
        self.needs_redraw = true;
    }

    /// Toggles the preferences panel (`Cmd+,`): open when closed,
    /// close when open.
    fn toggle_prefs(&mut self) {
        if self.prefs_open {
            self.prefs_open = false;
            self.needs_redraw = true;
        } else {
            self.open_prefs();
        }
    }

    /// Installs the `rustydit` terminal command (the preferences
    /// "Terminal" row): symlinks this executable into
    /// `~/.local/bin/rustydit` and makes sure `~/.zshrc` puts
    /// `~/.local/bin` on `PATH` (appended only when missing — see
    /// [`crate::prefs::install_terminal_command`]). The outcome is
    /// shown in the row itself; failures never panic.
    fn install_terminal_command(&mut self) {
        let outcome = (|| -> Result<String, String> {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
                .ok_or_else(|| "no HOME directory".to_string())?;
            let exe = std::env::current_exe()
                .map_err(|e| format!("cannot locate own executable: {e}"))?;
            crate::prefs::install_terminal_command(&home, &exe).map(|report| report.message())
        })();
        self.terminal_cmd_status = Some(match outcome {
            Ok(message) => message,
            Err(error) => format!("Install failed: {error}"),
        });
        self.needs_redraw = true;
    }

    /// Applies a +/- step to the focused preferences row (theme
    /// and font cycle with wraparound; font size zooms) and
    /// persists the full settings triple.
    fn apply_pref_delta(&mut self, delta: i32) {
        use crate::prefs::PrefRow;
        match self.prefs.row {
            PrefRow::Theme => {
                let theme_len = self.prefs_theme_choices.len();
                let font_len = self.font_families.as_ref().map_or(0, Vec::len);
                self.prefs.cycle_focused(delta, theme_len, font_len);
                if let Some((name, label)) = self
                    .prefs_theme_choices
                    .get(self.prefs.theme_index)
                    .cloned()
                {
                    self.apply_theme_setting(&name, &label);
                }
            }
            PrefRow::FontFamily => {
                let families = self.font_families.clone().unwrap_or_default();
                self.prefs
                    .cycle_focused(delta, self.prefs_theme_choices.len(), families.len());
                if let Some(family) = families.get(self.prefs.font_index).cloned() {
                    self.set_font_family(&family);
                }
            }
            PrefRow::FontSize => {
                self.set_font_size(crate::prefs::zoom_step(self.font_size, delta));
            }
            PrefRow::SidebarFontFamily => {
                let families = self.font_families.clone().unwrap_or_default();
                self.prefs
                    .cycle_focused(delta, self.prefs_theme_choices.len(), families.len());
                if let Some(family) = families.get(self.prefs.sidebar_font_index).cloned() {
                    self.set_sidebar_font_family(&family);
                }
            }
            PrefRow::SidebarFontSize => {
                self.set_sidebar_font_size(crate::prefs::zoom_step(self.sidebar_font_size, delta));
            }
            PrefRow::TabSize => {
                let next = (self.tab_size as i32 + delta)
                    .clamp(crate::MIN_TAB_SIZE as i32, crate::MAX_TAB_SIZE as i32);
                self.tab_size = next as u32;
            }
            PrefRow::Indentation => {
                self.translate_tabs_to_spaces = delta > 0;
            }
            PrefRow::Whitespace => {
                self.show_whitespaces = delta > 0;
            }
            PrefRow::TerminalCommand => {
                // Action row, not a setting: activating it (Enter,
                // Left/Right, or a click on the focused row)
                // installs the terminal command. Nothing persists
                // to settings.json.
                self.install_terminal_command();
                return;
            }
        }
        self.persist_all_settings();
        self.needs_redraw = true;
    }

    /// Activates the next tab, wrapping around (`Ctrl+Tab`).
    fn next_tab(&mut self) {
        if !self.tabs.is_empty() {
            let next = (self.active_idx() + 1) % self.tabs.len();
            self.switch_tab(next);
        }
    }

    /// Activates the previous tab, wrapping around
    /// (`Ctrl+Shift+Tab`).
    fn prev_tab(&mut self) {
        if !self.tabs.is_empty() {
            let n = self.tabs.len();
            let prev = (self.active_idx() + n - 1) % n;
            self.switch_tab(prev);
        }
    }

    /// Keyboard handling while the preferences panel is open:
    /// Esc closes, Up/Down/Tab move rows, Left/Right/Enter change
    /// the focused row (Shift reverses), `+`/`-` zoom the font
    /// size from any row. Everything else is swallowed so plain
    /// typing never leaks into the editor behind the panel.
    fn on_prefs_key(&mut self, chord: &KeyChord) -> KeyOutcome {
        match chord.key {
            KeyKind::Escape => {
                self.prefs_open = false;
                self.needs_redraw = true;
            }
            KeyKind::ArrowUp => {
                self.prefs.move_row(false);
                self.needs_redraw = true;
            }
            KeyKind::ArrowDown => {
                self.prefs.move_row(true);
                self.needs_redraw = true;
            }
            KeyKind::Tab => {
                self.prefs.move_row(!chord.shift);
                self.needs_redraw = true;
            }
            KeyKind::ArrowLeft => self.apply_pref_delta(-1),
            KeyKind::ArrowRight => self.apply_pref_delta(1),
            KeyKind::Enter => {
                if self.prefs.row == crate::prefs::PrefRow::TerminalCommand {
                    self.install_terminal_command();
                } else if self.prefs.row == crate::prefs::PrefRow::Indentation
                    || self.prefs.row == crate::prefs::PrefRow::Whitespace
                {
                    // Enter toggles the boolean on these rows.
                    if self.prefs.row == crate::prefs::PrefRow::Indentation {
                        self.translate_tabs_to_spaces = !self.translate_tabs_to_spaces;
                    } else {
                        self.show_whitespaces = !self.show_whitespaces;
                    }
                    self.persist_all_settings();
                    self.needs_redraw = true;
                } else {
                    self.apply_pref_delta(if chord.shift { -1 } else { 1 });
                }
            }
            KeyKind::Character('+') | KeyKind::Character('=') => {
                // `+`/`-` zoom the focused size row's surface:
                // the sidebar size row zooms the sidebar, every
                // other row zooms the editor.
                if self.prefs.row == crate::prefs::PrefRow::SidebarFontSize {
                    self.set_sidebar_font_size(crate::prefs::zoom_step(self.sidebar_font_size, 1));
                } else {
                    self.set_font_size(crate::prefs::zoom_step(self.font_size, 1));
                }
                self.persist_all_settings();
            }
            KeyKind::Character('-') | KeyKind::Character('_') => {
                if self.prefs.row == crate::prefs::PrefRow::SidebarFontSize {
                    self.set_sidebar_font_size(crate::prefs::zoom_step(self.sidebar_font_size, -1));
                } else {
                    self.set_font_size(crate::prefs::zoom_step(self.font_size, -1));
                }
                self.persist_all_settings();
            }
            _ => {}
        }
        KeyOutcome::Handled
    }

    /// Mouse handling for the preferences panel: `[-]`/`[+]`
    /// zoom, a row click focuses it (a second click on the
    /// focused row cycles forward; Shift cycles backward), and a
    /// click anywhere else closes the panel. Always consumed
    /// while the panel is open.
    fn on_prefs_mouse_down(&mut self, x: f64, y: f64) {
        let (xf, yf) = (x as f32, y as f32);
        let shift = self.modifiers.shift_key();
        let inside =
            |r: (f32, f32, f32, f32)| xf >= r.0 && xf < r.0 + r.2 && yf >= r.1 && yf < r.1 + r.3;
        if self.prefs_size_minus_rect.is_some_and(inside) {
            self.set_font_size(crate::prefs::zoom_step(self.font_size, -1));
            self.persist_all_settings();
            return;
        }
        if self.prefs_size_plus_rect.is_some_and(inside) {
            self.set_font_size(crate::prefs::zoom_step(self.font_size, 1));
            self.persist_all_settings();
            return;
        }
        if self.prefs_sidebar_size_minus_rect.is_some_and(inside) {
            self.set_sidebar_font_size(crate::prefs::zoom_step(self.sidebar_font_size, -1));
            self.persist_all_settings();
            return;
        }
        if self.prefs_sidebar_size_plus_rect.is_some_and(inside) {
            self.set_sidebar_font_size(crate::prefs::zoom_step(self.sidebar_font_size, 1));
            self.persist_all_settings();
            return;
        }
        let hit_row = self
            .prefs_row_rects
            .iter()
            .find(|(rx, ry, rw, rh, _)| xf >= *rx && xf < rx + rw && yf >= *ry && yf < ry + rh)
            .map(|rect| rect.4);
        if let Some(row) = hit_row {
            if self.prefs.row == row {
                self.apply_pref_delta(if shift { -1 } else { 1 });
            } else {
                self.prefs.row = row;
                self.needs_redraw = true;
            }
            return;
        }
        if self.prefs_panel_rect.is_some_and(inside) {
            return;
        }
        self.prefs_open = false;
        self.needs_redraw = true;
    }

    /// Closes tab `idx`; closing the last tab leaves a fresh untitled
    /// buffer so the window never has zero tabs. Split pane
    /// indices are remapped; the split ends when it can no longer
    /// show two distinct tabs.
    /// Closes tab `idx` after the unsaved-changes prompt
    /// ([`Self::confirm_close_tab`]); a Cancel (or cancelled/failed
    /// save) keeps the tab open. All close paths (Cmd+W, menu,
    /// palette, tab × click) funnel through here.
    fn close_tab(&mut self, idx: usize) {
        if self.confirm_close_tab(idx) {
            self.close_tab_inner(idx);
        }
    }

    fn close_tab_inner(&mut self, idx: usize) {
        if let (Some(cmp), Some(path)) = (
            &self.compare,
            self.tabs.get(idx).and_then(|t| t.path.as_deref()),
        ) && (Self::paths_same_file(path, &cmp.left) || Self::paths_same_file(path, &cmp.right))
        {
            self.compare = None;
        }
        self.snippet_session = None;
        if idx >= self.tabs.len() {
            return;
        }
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.tabs.push(Tab::new(None));
        }
        if self.active_idx() >= self.tabs.len() {
            self.set_active_tab(self.tabs.len() - 1);
        } else if idx < self.active_idx() {
            self.set_active_tab(self.active_idx() - 1);
        }
        // Remap pane tab indices after the removal; panes that
        // showed the closed tab fall back to the tab that took
        // its place (or the last tab).
        let fallback = idx.min(self.tabs.len() - 1);
        for row in &mut self.panes {
            for pane in row.iter_mut() {
                if pane.tab == idx {
                    pane.tab = fallback;
                } else if pane.tab > idx {
                    pane.tab -= 1;
                }
            }
        }
        self.preedit = None;
        self.picker.close();
        self.find_files.close();
        self.chord_tracker.clear();
        self.drag_anchor = None;
        self.drag_tab = None;
        self.drag_pane = None;
        self.column_drag = None;
        self.minimap_drag = false;
        self.refresh_find_matches();
        self.needs_redraw = true;
        self.update_title();
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

impl App {
    /// Draws the bottom Python console panel above the status bar:
    /// output lines (tail that fits) over a `>>>` input row reusing
    /// the find-bar field rendering. No-op while closed (and in
    /// Zen / no-`python` builds).
    #[cfg(feature = "python")]
    fn draw_python_console(
        &mut self,
        quads: &mut Quads,
        line_buffer: &mut Buffer,
        width: f32,
        height: f32,
        status_h: f32,
    ) {
        self.py_console_rect = None;
        self.py_console_input_rect = None;
        if !self.py_console.is_open() || self.zen {
            return;
        }
        let console_h = self.python_console_height();
        if console_h <= 0.0 || width <= 0.0 {
            return;
        }
        let theme = self.theme;
        let line_h = self.line_height();
        let pad = self.padding();
        let scale = self.scale as f32;
        let cw = self.char_width.max(1.0);
        let top = height - status_h - console_h;
        self.py_console_rect = Some((0.0, top, width, console_h));
        quads.rect(
            0.0,
            top,
            width,
            console_h,
            theme.rgba(theme.chrome_background),
        );
        quads.rect(0.0, top, width, scale.max(1.0), theme.rgba(theme.accent));
        let default_attrs = self.default_attrs();
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        let total_rows = (console_h / line_h) as usize;
        let output_rows = total_rows.saturating_sub(1);
        let visible: Vec<String> = self.py_console.visible_output(output_rows).to_vec();
        for (i, line) in visible.iter().enumerate() {
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(line.clone(), fg)],
                &default_attrs,
                pad,
                top + i as f32 * line_h,
                width - pad * 2.0,
                line_h,
                None,
            );
        }
        let input = self.py_console.input().clone();
        let input_y = top + console_h - line_h;
        let prompt = ">>>";
        let prompt_w = prompt.chars().count() as f32 * cw + pad * 0.4;
        let field_x = pad * 0.5 + prompt_w;
        draw_segments(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &[(prompt.to_string(), fg)],
            &default_attrs,
            pad * 0.5,
            input_y,
            prompt_w,
            line_h,
            None,
        );
        let field_w = (width - field_x - pad * 0.5).max(cw * 6.0);
        self.py_console_window_start = bar_field(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &theme,
            field_x,
            input_y,
            field_w,
            line_h,
            pad,
            cw,
            scale,
            &input,
            true,
            "rustedit expression — Enter evaluates, Esc closes",
        );
        self.py_console_input_rect = Some((field_x, input_y, field_w, line_h));
    }

    #[cfg(not(feature = "python"))]
    fn draw_python_console(
        &mut self,
        _quads: &mut Quads,
        _line_buffer: &mut Buffer,
        _width: f32,
        _height: f32,
        _status_h: f32,
    ) {
    }

    /// Clicks in the console panel: the input row focuses + places
    /// its caret by x; output rows are inert. Always consumed.
    #[cfg(feature = "python")]
    fn on_py_console_mouse_down(&mut self, x: f64, y: f64) {
        self.preedit = None;
        self.drag_anchor = None;
        let (xf, yf) = (x as f32, y as f32);
        if let Some((rx, ry, rw, rh)) = self.py_console_input_rect {
            if xf >= rx && xf < rx + rw && yf >= ry && yf < ry + rh {
                let text_x = rx + self.padding() * 0.4;
                let offset = ((xf - text_x) / self.char_width.max(1.0)).round();
                let caret = if offset <= 0.0 {
                    self.py_console_window_start
                } else {
                    self.py_console_window_start + offset as usize
                };
                let len = self.py_console.input().text().chars().count();
                self.py_console.input_mut().set_caret(caret.min(len));
            }
        }
        self.needs_redraw = true;
    }

    #[cfg(not(feature = "python"))]
    fn on_py_console_mouse_down(&mut self, _x: f64, _y: f64) {}

    /// Draws the find & replace bar rows between the tab bar and the
    /// text area, registering click hitboxes for the next mouse event.
    /// No-op (and no hitboxes) while closed.
    /// Draws the preferences panel below the tab bar (Theme /
    /// Font / Font size rows + a hint line) and records its
    /// hitboxes for [`Self::on_prefs_mouse_down`].
    fn draw_prefs(&mut self, quads: &mut Quads, line_buffer: &mut Buffer, width: f32, y0: f32) {
        self.prefs_row_rects.clear();
        self.prefs_size_minus_rect = None;
        self.prefs_size_plus_rect = None;
        self.prefs_sidebar_size_minus_rect = None;
        self.prefs_sidebar_size_plus_rect = None;
        if !self.prefs_open {
            self.prefs_panel_rect = None;
            return;
        }
        let theme = self.theme;
        let line_h = self.line_height();
        let pad = self.padding();
        let scale = self.scale as f32;
        let cw = self.char_width.max(1.0);
        let px = pad * 0.5;
        let pw = (width - pad).min(680.0 * scale).max(240.0 * scale);
        let top_pad = pad * 0.35;
        let row_count = crate::prefs::PrefRow::ALL.len();
        let panel_h = top_pad * 2.0 + line_h * (row_count + 1) as f32;
        quads.rect(px, y0, pw, panel_h, theme.rgba(theme.chrome_background));
        self.prefs_panel_rect = Some((px, y0, pw, panel_h));
        // Snapshot the row values before drawing (the draw calls
        // borrow the font system mutably).
        let focused = self.prefs.row;
        let theme_value = self
            .prefs_theme_choices
            .get(self.prefs.theme_index)
            .map_or_else(String::new, |(_, label)| label.clone());
        let font_value = self.font_family.clone();
        let sidebar_font_value = self.sidebar_font_family.clone();
        let size_value = format!("{} pt", self.font_size.round() as i32);
        let sidebar_size_value = format!("{} pt", self.sidebar_font_size.round() as i32);
        let tab_value = format!("{}", self.tab_size);
        let indent_value = if self.translate_tabs_to_spaces {
            "Spaces".to_string()
        } else {
            "Tabs".to_string()
        };
        let ws_value = if self.show_whitespaces {
            "Visible"
        } else {
            "Hidden"
        };
        let terminal_value = self
            .terminal_cmd_status
            .clone()
            .unwrap_or_else(|| "Press Enter to install `rustydit`".to_string());
        let default_attrs = self.default_attrs();
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        let dim = Color::rgb(
            theme.gutter_foreground[0],
            theme.gutter_foreground[1],
            theme.gutter_foreground[2],
        );
        let accent = Color::rgb(theme.accent[0], theme.accent[1], theme.accent[2]);
        let label_x = px + pad * 0.5;
        let value_x = label_x + cw * 16.0;
        let mut dummy_rects: Vec<(BarClickTarget, f32, f32, f32, f32)> = Vec::new();
        for (i, row) in crate::prefs::PrefRow::ALL.iter().enumerate() {
            let ry = y0 + top_pad + line_h * i as f32;
            let is_focused = *row == focused;
            if is_focused {
                quads.rect(px, ry, pw, line_h, rgba(theme.accent, 0.25));
            }
            self.prefs_row_rects.push((px, ry, pw, line_h, *row));
            let marker = if is_focused { ">" } else { " " };
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(marker.to_string(), accent)],
                &default_attrs,
                label_x,
                ry,
                pw,
                line_h,
                None,
            );
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(format!("{:<14}", row.label()), dim)],
                &default_attrs,
                label_x + cw * 2.0,
                ry,
                pw,
                line_h,
                None,
            );
            if *row == crate::prefs::PrefRow::FontSize
                || *row == crate::prefs::PrefRow::SidebarFontSize
            {
                let is_sidebar_size = *row == crate::prefs::PrefRow::SidebarFontSize;
                let current_size_value = if is_sidebar_size {
                    &sidebar_size_value
                } else {
                    &size_value
                };
                let minus_x = value_x;
                let after_minus = bar_segment(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &default_attrs,
                    &mut dummy_rects,
                    minus_x,
                    ry,
                    "[-]",
                    fg,
                    Some(theme.rgba(theme.tab_background)),
                    None,
                    pad,
                    cw,
                    line_h,
                    scale,
                );
                if is_sidebar_size {
                    self.prefs_sidebar_size_minus_rect =
                        Some((minus_x, ry, after_minus - minus_x, line_h));
                } else {
                    self.prefs_size_minus_rect = Some((minus_x, ry, after_minus - minus_x, line_h));
                }
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &[(current_size_value.clone(), fg)],
                    &default_attrs,
                    after_minus + cw,
                    ry,
                    pw,
                    line_h,
                    None,
                );
                let plus_x = after_minus + cw + current_size_value.chars().count() as f32 * cw + cw;
                let after_plus = bar_segment(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &default_attrs,
                    &mut dummy_rects,
                    plus_x,
                    ry,
                    "[+]",
                    fg,
                    Some(theme.rgba(theme.tab_background)),
                    None,
                    pad,
                    cw,
                    line_h,
                    scale,
                );
                if is_sidebar_size {
                    self.prefs_sidebar_size_plus_rect =
                        Some((plus_x, ry, after_plus - plus_x, line_h));
                } else {
                    self.prefs_size_plus_rect = Some((plus_x, ry, after_plus - plus_x, line_h));
                }
            } else if *row == crate::prefs::PrefRow::TerminalCommand {
                // Action row: plain status text (no `< cycle >`
                // chrome); Enter/click installs the command.
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &[(terminal_value.clone(), fg)],
                    &default_attrs,
                    value_x,
                    ry,
                    pw,
                    line_h,
                    None,
                );
            } else {
                let value = format!(
                    "< {} >",
                    match *row {
                        crate::prefs::PrefRow::Theme => theme_value.as_str(),
                        crate::prefs::PrefRow::FontFamily => font_value.as_str(),
                        crate::prefs::PrefRow::SidebarFontFamily => sidebar_font_value.as_str(),
                        crate::prefs::PrefRow::TabSize => tab_value.as_str(),
                        crate::prefs::PrefRow::Indentation => indent_value.as_str(),
                        crate::prefs::PrefRow::Whitespace => ws_value,
                        crate::prefs::PrefRow::FontSize => size_value.as_str(),
                        crate::prefs::PrefRow::SidebarFontSize => sidebar_size_value.as_str(),
                        crate::prefs::PrefRow::TerminalCommand => terminal_value.as_str(),
                    }
                );
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &[(value, fg)],
                    &default_attrs,
                    value_x,
                    ry,
                    pw,
                    line_h,
                    None,
                );
            }
        }
        let hint_y = y0 + top_pad + line_h * row_count as f32;
        draw_segments(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &[(
                "Up/Down: row   Left/Right, Enter: change   +/-: size   Esc: close".to_string(),
                dim,
            )],
            &default_attrs,
            label_x,
            hint_y,
            pw,
            line_h,
            None,
        );
    }

    fn draw_find_bar(
        &mut self,
        quads: &mut Quads,
        line_buffer: &mut Buffer,
        width: f32,
        tab_h: f32,
    ) {
        self.bar_rects.clear();
        if !self.find_bar.is_open() {
            return;
        }
        let theme = self.theme;
        let line_h = self.line_height();
        let pad = self.padding();
        let scale = self.scale as f32;
        let cw = self.char_width.max(1.0);
        let replace_visible = self.find_bar.replace_visible();
        let rows = if replace_visible { 2.0 } else { 1.0 };
        quads.rect(
            0.0,
            tab_h,
            width,
            line_h * rows,
            theme.rgba(theme.chrome_background),
        );
        let default_attrs = self.default_attrs();
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        let dim = Color::rgb(
            theme.gutter_foreground[0],
            theme.gutter_foreground[1],
            theme.gutter_foreground[2],
        );
        let accent = Color::rgb(theme.accent[0], theme.accent[1], theme.accent[2]);
        let active_bg = rgba(theme.accent, 0.35);
        let button_bg = theme.rgba(theme.tab_background);
        let (case_on, word_on, regex_on, focus) = (
            self.find_bar.case_sensitive(),
            self.find_bar.whole_word(),
            self.find_bar.is_regex(),
            self.find_bar.focus(),
        );
        let find_input = self.find_bar.find_input().clone();
        let replace_input = self.find_bar.replace_input().clone();
        // Status text resolved before any &mut self draws.
        let (status, status_color) = if let Some(err) = self.find_bar.error() {
            (format!("Invalid regex: {err}"), accent)
        } else if let Some(message) = self.find_bar.message() {
            (message.to_string(), fg)
        } else if find_input.text().is_empty() {
            (String::new(), dim)
        } else if self.find_bar.matches().is_empty() {
            ("No results".to_string(), dim)
        } else {
            let total = self.find_bar.matches().len();
            let shown = self
                .find_bar
                .current_index()
                .map_or_else(|| "-".to_string(), |i| (i + 1).to_string());
            (format!("{shown}/{total}"), dim)
        };

        let y = tab_h;
        let mut x = pad * 0.5;
        let toggle = |on: bool| if on { fg } else { dim };
        let on_bg = |on: bool| if on { Some(active_bg) } else { None };
        x = bar_segment(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &mut self.bar_rects,
            x,
            y,
            "Aa",
            toggle(case_on),
            on_bg(case_on),
            Some(BarClickTarget::ToggleCase),
            pad,
            cw,
            line_h,
            scale,
        );
        x = bar_segment(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &mut self.bar_rects,
            x,
            y,
            "W",
            toggle(word_on),
            on_bg(word_on),
            Some(BarClickTarget::ToggleWholeWord),
            pad,
            cw,
            line_h,
            scale,
        );
        x = bar_segment(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &mut self.bar_rects,
            x,
            y,
            ".*",
            toggle(regex_on),
            on_bg(regex_on),
            Some(BarClickTarget::ToggleRegex),
            pad,
            cw,
            line_h,
            scale,
        );
        let field_x = x + pad * 0.2;
        let field_w = (width * 0.36).clamp(cw * 6.0, (width - field_x).max(cw * 6.0));
        self.bar_rects
            .push((BarClickTarget::FindField, field_x, y, field_w, line_h));
        self.find_window_start = bar_field(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &theme,
            field_x,
            y,
            field_w,
            line_h,
            pad,
            cw,
            scale,
            &find_input,
            focus == FindFocus::Find,
            "Find",
        );
        let mut bx = field_x + field_w + pad * 0.6;
        for (label, target) in [
            ("Prev", BarClickTarget::PreviousButton),
            ("Next", BarClickTarget::NextButton),
            ("All", BarClickTarget::SelectAllButton),
        ] {
            bx = bar_segment(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &default_attrs,
                &mut self.bar_rects,
                bx,
                y,
                label,
                fg,
                Some(button_bg),
                Some(target),
                pad,
                cw,
                line_h,
                scale,
            );
        }
        // Status (match count / message / regex error), then hints.
        let mut end_x = bx;
        if !status.is_empty() {
            let status_w = status.chars().count() as f32 * cw;
            let (text, color) = if status_w > width - bx - pad && status.starts_with("Invalid") {
                ("Invalid regex".to_string(), status_color)
            } else {
                (status.clone(), status_color)
            };
            let text_w = text.chars().count() as f32 * cw;
            if bx + text_w <= width - pad {
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &[(text, color)],
                    &default_attrs,
                    bx,
                    y,
                    width - bx,
                    line_h,
                    None,
                );
                end_x = bx + text_w + pad;
            }
        }
        let hint = if replace_visible {
            "Enter next  Alt+Enter all  Cmd+Alt+Enter replace all  Esc close"
        } else {
            "Enter next  Alt+Enter all  Esc close"
        };
        let hint_w = hint.chars().count() as f32 * cw;
        let hint_x = width - pad - hint_w;
        if hint_x > end_x && hint_x > field_x + field_w {
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(hint.to_string(), dim)],
                &default_attrs,
                hint_x,
                y,
                hint_w + pad,
                line_h,
                None,
            );
        }

        if replace_visible {
            let y2 = tab_h + line_h;
            self.bar_rects
                .push((BarClickTarget::ReplaceField, field_x, y2, field_w, line_h));
            self.replace_window_start = bar_field(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &default_attrs,
                &theme,
                field_x,
                y2,
                field_w,
                line_h,
                pad,
                cw,
                scale,
                &replace_input,
                focus == FindFocus::Replace,
                "Replace",
            );
            let bx2 = bar_segment(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &default_attrs,
                &mut self.bar_rects,
                field_x + field_w + pad * 0.6,
                y2,
                "Replace All",
                fg,
                Some(button_bg),
                Some(BarClickTarget::ReplaceAllButton),
                pad,
                cw,
                line_h,
                scale,
            );
            let hint2 = "Cmd+Alt+Enter";
            let hint2_w = hint2.chars().count() as f32 * cw;
            if bx2 + hint2_w <= width - pad {
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &[(hint2.to_string(), dim)],
                    &default_attrs,
                    bx2,
                    y2,
                    hint2_w + pad,
                    line_h,
                    None,
                );
            }
        }
    }

    /// Draws the goto/palette picker rows (input + up to
    /// `PICKER_RENDERED` items) below the find bar, registering
    /// click hitboxes. No-op (and no hitboxes) while closed.
    /// Draws the right-click context menu (topmost overlay at
    /// its anchor, clamped into the window).
    fn draw_context_menu(
        &mut self,
        quads: &mut Quads,
        line_buffer: &mut Buffer,
        width: f32,
        height: f32,
    ) {
        self.context_rects.clear();
        let Some(menu) = self.context_menu.as_ref() else {
            return;
        };
        let (ox, oy, rows) = (menu.x, menu.y, menu.rows.clone());
        let theme = self.theme;
        let line_h = self.line_height();
        let pad = self.padding();
        let cw = self.char_width.max(1.0);
        let scale = self.scale as f32;
        let longest = rows
            .iter()
            .map(|r| r.label.chars().count())
            .max()
            .unwrap_or(0) as f32;
        let mw = longest * cw + pad * 2.0;
        let mh = rows.len() as f32 * line_h + pad;
        let x = ox.min((width - mw).max(0.0));
        let y = oy.min((height - mh).max(0.0));
        quads.rect(x, y, mw, mh, theme.rgba(theme.chrome_background));
        let mut border = theme.rgba(theme.foreground);
        border[3] = 0.35;
        let bw = (1.0 * scale).max(1.0);
        quads.rect(x, y, mw, bw, border);
        quads.rect(x, y + mh - bw, mw, bw, border);
        quads.rect(x, y, bw, mh, border);
        quads.rect(x + mw - bw, y, bw, mh, border);
        let (mx, my) = (self.mouse_pos.0 as f32, self.mouse_pos.1 as f32);
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        let dim = Color::rgba(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
            120,
        );
        let attrs = self.default_attrs();
        for (i, row) in rows.iter().enumerate() {
            let ry = y + pad * 0.5 + i as f32 * line_h;
            self.context_rects
                .push((row.action, row.enabled, x, ry, mw, line_h));
            let hovered = row.enabled && mx >= x && mx < x + mw && my >= ry && my < ry + line_h;
            if hovered {
                quads.rect(
                    x + bw,
                    ry,
                    mw - 2.0 * bw,
                    line_h,
                    theme.rgba(theme.selection),
                );
            }
            let color = if row.enabled { fg } else { dim };
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(row.label.to_string(), color)],
                &attrs,
                x + pad,
                ry,
                mw - pad * 2.0,
                line_h,
                None,
            );
        }
    }

    fn draw_picker(&mut self, quads: &mut Quads, line_buffer: &mut Buffer, width: f32, y0: f32) {
        self.picker_rects.clear();
        if !self.picker.is_open() {
            return;
        }
        let theme = self.theme;
        let line_h = self.line_height();
        let pad = self.padding();
        let scale = self.scale as f32;
        let cw = self.char_width.max(1.0);
        let height = self.picker_height();
        quads.rect(0.0, y0, width, height, theme.rgba(theme.chrome_background));
        let default_attrs = self.default_attrs();
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        let dim = Color::rgb(
            theme.gutter_foreground[0],
            theme.gutter_foreground[1],
            theme.gutter_foreground[2],
        );
        let prompt = match self.picker.kind() {
            PickerKind::Goto => "Go to:",
            PickerKind::Palette => "Command:",
            PickerKind::Intel => "Jump to:",
            PickerKind::Language => "Language:",
            PickerKind::Theme => "Theme:",
            PickerKind::Snippet => "Snippet:",
            PickerKind::GitBranch => "Branch:",
            PickerKind::Encoding => "Encoding:",
            PickerKind::LineEnding => "Line endings:",
        };
        let prompt_w = prompt.chars().count() as f32 * cw + pad * 0.5;
        draw_segments(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &[(prompt.to_string(), dim)],
            &default_attrs,
            pad * 0.5,
            y0,
            prompt_w + pad,
            line_h,
            None,
        );
        let input = self.picker.input().clone();
        let field_x = pad * 0.5 + prompt_w;
        let field_w = (width * 0.5).clamp(cw * 8.0, (width - field_x).max(cw * 8.0));
        self.picker_rects
            .push((PickerHit::Input, field_x, y0, field_w, line_h));
        self.picker_window_start = bar_field(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &theme,
            field_x,
            y0,
            field_w,
            line_h,
            pad,
            cw,
            scale,
            &input,
            true,
            match self.picker.kind() {
                PickerKind::Goto => "type to search files, @symbols, :line, #word",
                PickerKind::Palette => "type a command name",
                PickerKind::Intel => "choose a definition / reference (Cmd+click = side-by-side)",
                PickerKind::Language => "type to filter languages",
                PickerKind::Theme => "type to filter themes",
                PickerKind::Snippet => "type to filter snippets",
                PickerKind::GitBranch => "type to filter, or name a new branch",
                PickerKind::Encoding => "type to filter encodings",
                PickerKind::LineEnding => "choose LF or CRLF",
            },
        );
        let hint = "↑↓ navigate  Enter open  Esc close";
        let hint_w = hint.chars().count() as f32 * cw;
        let hint_x = width - pad - hint_w;
        if hint_x > field_x + field_w {
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(hint.to_string(), dim)],
                &default_attrs,
                hint_x,
                y0,
                hint_w + pad,
                line_h,
                None,
            );
        }
        let items = self.picker.items().to_vec();
        let selected = self.picker.selected();
        if items.is_empty() {
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[("No results".to_string(), dim)],
                &default_attrs,
                pad * 0.5,
                y0 + line_h,
                width - pad,
                line_h,
                None,
            );
            return;
        }
        let start = selected
            .saturating_sub(PICKER_RENDERED - 1)
            .min(items.len().saturating_sub(PICKER_RENDERED));
        let end = (start + PICKER_RENDERED).min(items.len());
        let max_chars = ((width - pad) / cw).floor().max(1.0) as usize;
        for (row, idx) in (start..end).enumerate() {
            let y = y0 + line_h * (1.0 + row as f32);
            if idx == selected {
                quads.rect(
                    0.0,
                    y + 2.0 * scale,
                    width,
                    line_h - 4.0 * self.scale as f32,
                    theme.rgba(theme.selection),
                );
            }
            self.picker_rects
                .push((PickerHit::Row(idx), 0.0, y, width, line_h));
            let item = &items[idx];
            let mut text = item.label().to_string();
            if !item.detail().is_empty() {
                text = format!("{text}  ·  {}", item.detail());
            }
            let truncated: String = text.chars().take(max_chars).collect();
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(truncated, fg)],
                &default_attrs,
                pad * 0.5,
                y,
                width - pad,
                line_h,
                None,
            );
        }
    }

    /// Draws the Find-in-Files panel below the find-bar/picker
    /// stack: toggles + Find field + status, Replace field +
    /// Replace All button, include/exclude glob fields, a hints
    /// row, then grouped results (file header + match rows; the
    /// list itself is the replace preview). No-op while closed.
    fn draw_find_files(
        &mut self,
        quads: &mut Quads,
        line_buffer: &mut Buffer,
        width: f32,
        y0: f32,
    ) {
        self.ff_rects.clear();
        self.ff_row_rects.clear();
        if !self.find_files.is_open() {
            return;
        }
        let theme = self.theme;
        let line_h = self.line_height();
        let pad = self.padding();
        let scale = self.scale as f32;
        let cw = self.char_width.max(1.0);
        quads.rect(
            0.0,
            y0,
            width,
            self.find_files_height(),
            theme.rgba(theme.chrome_background),
        );
        let default_attrs = self.default_attrs();
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        let dim = Color::rgb(
            theme.gutter_foreground[0],
            theme.gutter_foreground[1],
            theme.gutter_foreground[2],
        );
        let accent = Color::rgb(theme.accent[0], theme.accent[1], theme.accent[2]);
        let active_bg = rgba(theme.accent, 0.35);
        let button_bg = theme.rgba(theme.tab_background);
        let (case_on, word_on, regex_on, focus) = (
            self.find_files.case_sensitive(),
            self.find_files.whole_word(),
            self.find_files.is_regex(),
            self.find_files.focus(),
        );
        let find_input = self.find_files.find_input().clone();
        let replace_input = self.find_files.replace_input().clone();
        let include_input = self.find_files.include_input().clone();
        let exclude_input = self.find_files.exclude_input().clone();
        let rows = self.find_files.display_rows();
        let selected = self.find_files.selected();
        let win_start = self.find_files.window_start(FIND_FILES_RENDERED, &rows);
        let (status, status_color) = {
            let results = self.find_files.results();
            if let Some(err) = &results.error {
                (format!("Invalid regex: {err}"), accent)
            } else if let Some(message) = self.find_files.message() {
                (message.to_string(), fg)
            } else if self.find_files.is_searching() {
                ("Searching…".to_string(), dim)
            } else if find_input.text().is_empty() {
                (String::new(), dim)
            } else {
                (
                    format!(
                        "{} match(es) in {} file(s) of {} searched{}",
                        results.total_matches,
                        results.matched_files(),
                        results.files_searched,
                        if results.truncated {
                            " (more — caps hit)"
                        } else {
                            ""
                        },
                    ),
                    dim,
                )
            }
        };
        // Row 0: toggles + Find field + status.
        let y = y0;
        let mut x = pad * 0.5;
        for (label, on, target) in [
            ("Aa", case_on, FindFilesClick::ToggleCase),
            ("W", word_on, FindFilesClick::ToggleWholeWord),
            (".*", regex_on, FindFilesClick::ToggleRegex),
        ] {
            let w = label.chars().count() as f32 * cw + pad * 0.8;
            if on {
                quads.rect(x, y + 2.0 * scale, w, line_h - 4.0 * scale, active_bg);
            }
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(label.to_string(), if on { fg } else { dim })],
                &default_attrs,
                x + pad * 0.4,
                y,
                w,
                line_h,
                None,
            );
            self.ff_rects.push((target, x, y, w, line_h));
            x += w + pad * 0.3;
        }
        let field_x = x + pad * 0.2;
        let field_w = (width * 0.36).clamp(cw * 6.0, (width - field_x).max(cw * 6.0));
        self.ff_rects
            .push((FindFilesClick::FindField, field_x, y, field_w, line_h));
        self.ff_find_window_start = bar_field(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &theme,
            field_x,
            y,
            field_w,
            line_h,
            pad,
            cw,
            scale,
            &find_input,
            focus == FindFilesFocus::Find,
            "Find in files",
        );
        let status_x = field_x + field_w + pad * 0.6;
        if !status.is_empty() && status_x < width - pad {
            let avail = ((width - pad - status_x) / cw).floor().max(1.0) as usize;
            let text: String = status.chars().take(avail).collect();
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(text, status_color)],
                &default_attrs,
                status_x,
                y,
                width - status_x,
                line_h,
                None,
            );
        }
        // Row 1: Replace field (aligned with Find) + Replace All.
        let y1 = y0 + line_h;
        self.ff_rects
            .push((FindFilesClick::ReplaceField, field_x, y1, field_w, line_h));
        self.ff_replace_window_start = bar_field(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &theme,
            field_x,
            y1,
            field_w,
            line_h,
            pad,
            cw,
            scale,
            &replace_input,
            focus == FindFilesFocus::Replace,
            "Replace",
        );
        let btn_x = field_x + field_w + pad * 0.6;
        let btn_label = "Replace All";
        let btn_w = btn_label.chars().count() as f32 * cw + pad * 0.8;
        if btn_x + btn_w <= width {
            quads.rect(
                btn_x,
                y1 + 2.0 * scale,
                btn_w,
                line_h - 4.0 * scale,
                button_bg,
            );
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(btn_label.to_string(), fg)],
                &default_attrs,
                btn_x + pad * 0.4,
                y1,
                btn_w,
                line_h,
                None,
            );
            self.ff_rects
                .push((FindFilesClick::ReplaceAllButton, btn_x, y1, btn_w, line_h));
            // Folder button: explicit search root override.
            let folder_label = match self.find_files.folder() {
                Some(path) => {
                    let name = path.file_name().map_or_else(
                        || path.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    );
                    format!("Folder: {name}")
                }
                None => "Folder: Workspace".to_string(),
            };
            let folder_w = folder_label.chars().count().min(34) as f32 * cw + pad * 0.8;
            let folder_x = btn_x + btn_w + pad * 0.5;
            if folder_x + folder_w <= width {
                quads.rect(
                    folder_x,
                    y1 + 2.0 * scale,
                    folder_w,
                    line_h - 4.0 * scale,
                    button_bg,
                );
                let shown: String = folder_label.chars().take(34).collect();
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &[(shown, fg)],
                    &default_attrs,
                    folder_x + pad * 0.4,
                    y1,
                    folder_w,
                    line_h,
                    None,
                );
                self.ff_rects
                    .push((FindFilesClick::ChooseFolder, folder_x, y1, folder_w, line_h));
            }
        }
        // Row 2: include / exclude glob fields.
        let y2 = y0 + line_h * 2.0;
        let label_w = 2.0 * cw + pad * 0.5;
        draw_segments(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &[("In:".to_string(), dim)],
            &default_attrs,
            pad * 0.5,
            y2,
            label_w + pad,
            line_h,
            None,
        );
        let inc_x = pad * 0.5 + label_w;
        let inc_w = (width * 0.30).clamp(cw * 6.0, (width - inc_x).max(cw * 6.0));
        self.ff_rects
            .push((FindFilesClick::IncludeField, inc_x, y2, inc_w, line_h));
        self.ff_include_window_start = bar_field(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &theme,
            inc_x,
            y2,
            inc_w,
            line_h,
            pad,
            cw,
            scale,
            &include_input,
            focus == FindFilesFocus::Include,
            "include globs, e.g. *.rs",
        );
        let exc_label_x = inc_x + inc_w + pad * 0.6;
        draw_segments(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &[("Ex:".to_string(), dim)],
            &default_attrs,
            exc_label_x,
            y2,
            label_w + pad,
            line_h,
            None,
        );
        let exc_x = exc_label_x + label_w;
        let exc_w = (width * 0.30).clamp(cw * 6.0, (width - exc_x).max(cw * 6.0));
        self.ff_rects
            .push((FindFilesClick::ExcludeField, exc_x, y2, exc_w, line_h));
        self.ff_exclude_window_start = bar_field(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &default_attrs,
            &theme,
            exc_x,
            y2,
            exc_w,
            line_h,
            pad,
            cw,
            scale,
            &exclude_input,
            focus == FindFilesFocus::Exclude,
            "exclude globs",
        );
        // Row 3: hints (the toggle/key legend).
        let hint = "Enter jump  ↑↓ select  Cmd+Enter replace all  Tab fields  Esc close";
        draw_segments(
            &mut self.font_system,
            &mut self.swash,
            line_buffer,
            &mut self.atlas,
            quads,
            &[(hint.to_string(), dim)],
            &default_attrs,
            pad * 0.5,
            y0 + line_h * 3.0,
            width - pad,
            line_h,
            None,
        );
        // Results rows (the replace preview: each row shows its
        // line's match snippet).
        let results_y = y0 + line_h * FIND_FILES_FIXED_ROWS;
        let max_chars = ((width - pad) / cw).floor().max(1.0) as usize;
        if rows.is_empty() {
            let (text, color) = if self.find_files.results().error.is_some() {
                (
                    format!(
                        "Invalid regex: {}",
                        self.find_files
                            .results()
                            .error
                            .as_deref()
                            .unwrap_or_default()
                    ),
                    accent,
                )
            } else if self.find_files.is_searching() {
                ("Searching…".to_string(), dim)
            } else if find_input.text().is_empty() {
                ("Type to search the workspace folder".to_string(), dim)
            } else {
                ("No results".to_string(), dim)
            };
            let truncated: String = text.chars().take(max_chars).collect();
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(truncated, color)],
                &default_attrs,
                pad * 0.5,
                results_y,
                width - pad,
                line_h,
                None,
            );
            return;
        }
        let end = (win_start + FIND_FILES_RENDERED).min(rows.len());
        for (row_idx, row) in rows[win_start..end].iter().enumerate() {
            let y = results_y + line_h * row_idx as f32;
            let is_selected = matches!(row, DisplayRow::Match { flat } if Some(*flat) == selected);
            if is_selected {
                quads.rect(
                    0.0,
                    y + 2.0 * scale,
                    width,
                    line_h - 4.0 * scale,
                    theme.rgba(theme.selection),
                );
            }
            self.ff_row_rects.push((row.clone(), 0.0, y, width, line_h));
            let text = match row {
                DisplayRow::Header { path, count, .. } => format!(
                    "{}  ·  {} match{}",
                    self.display_path(path),
                    count,
                    if *count == 1 { "" } else { "es" }
                ),
                DisplayRow::Match { flat } => match self.find_files.results().flat_match(*flat) {
                    Some(m) => format!(
                        "  {}:{}  {}",
                        m.line + 1,
                        m.col_char + 1,
                        m.snippet.replace('\t', "    ")
                    ),
                    None => String::new(),
                },
            };
            let truncated: String = text.chars().take(max_chars).collect();
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(truncated, fg)],
                &default_attrs,
                pad * 0.5,
                y,
                width - pad,
                line_h,
                None,
            );
        }
    }

    /// Draws the autocomplete popup anchored at the caret (from
    /// the last frame's caret position), clamped into the window:
    /// kind-label prefix + name per row, dim definition path for
    /// symbol candidates, selected row highlighted. Registers row
    /// hitboxes for mouse accept. No-op when closed / overlay open
    /// / computed for a different tab.
    fn draw_completion(
        &mut self,
        quads: &mut Quads,
        line_buffer: &mut Buffer,
        width: f32,
        height: f32,
    ) {
        self.completion_rects.clear();
        if self.overlay_open() || self.preedit.is_some() || !self.completion.is_open() {
            return;
        }
        let idx = self.active_idx().min(self.tabs.len().saturating_sub(1));
        if self.completion.tab() != Some(idx) {
            return;
        }
        let Some((caret_x, caret_y)) = self.caret_px else {
            return;
        };
        let theme = self.theme;
        let line_h = self.line_height();
        let pad = self.padding();
        let cw = self.char_width.max(1.0);
        let candidates = self.completion.candidates().to_vec();
        let selected = self.completion.selected_index();
        let rows: Vec<(String, String, String)> = candidates
            .iter()
            .map(|c| {
                let detail = match &c.definition {
                    Some(def) if !def.path.as_os_str().is_empty() => {
                        format!("{}:{}", self.display_path(&def.path), def.line + 1)
                    }
                    Some(_) => "current file".to_string(),
                    None => String::new(),
                };
                (c.kind_label.clone(), c.name.clone(), detail)
            })
            .collect();
        let longest = rows
            .iter()
            .map(|(kind, name, detail)| {
                kind.chars().count() + 1 + name.chars().count() + 2 + detail.chars().count()
            })
            .max()
            .unwrap_or(8);
        let popup_w =
            ((longest as f32 * cw + pad * 1.6).min((width - pad).max(cw * 4.0))).max(cw * 8.0);
        let popup_h = rows.len() as f32 * line_h + pad;
        let mut x = caret_x.max(0.0);
        if x + popup_w > width {
            x = (width - popup_w).max(0.0);
        }
        let mut y = caret_y + line_h;
        if y + popup_h > height {
            y = (caret_y - popup_h).max(0.0);
        }
        quads.rect(x, y, popup_w, popup_h, theme.rgba(theme.chrome_background));
        quads.rect(
            x,
            y,
            popup_w,
            (2.0 * self.scale as f32).max(1.0),
            theme.rgba(theme.accent),
        );
        let default_attrs = self.default_attrs();
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        let dim = Color::rgb(
            theme.gutter_foreground[0],
            theme.gutter_foreground[1],
            theme.gutter_foreground[2],
        );
        let max_chars = (((popup_w - pad * 1.6) / cw).floor().max(1.0)) as usize;
        let chip_text_color = Color::rgb(
            theme.background[0],
            theme.background[1],
            theme.background[2],
        );
        for (i, (kind, name, detail)) in rows.iter().enumerate() {
            let ry = y + pad * 0.5 + i as f32 * line_h;
            self.completion_rects.push((i, x, ry, popup_w, line_h));
            if i == selected {
                quads.rect(x, ry, popup_w, line_h, theme.rgba(theme.selection));
            }
            // Kind chip: small coloured tag with the kind label.
            let chip_chars = kind.chars().count();
            let chip_w = chip_chars as f32 * cw + pad * 0.4;
            let chip_x = x + pad * 0.8;
            quads.rect(
                chip_x,
                ry + 2.0 * (self.scale as f32),
                chip_w,
                line_h - 4.0 * (self.scale as f32),
                theme.rgba(kind_chip_rgb(kind, &theme)),
            );
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(kind.clone(), chip_text_color)],
                &default_attrs,
                chip_x + pad * 0.2,
                ry,
                chip_w,
                line_h,
                None,
            );
            let name_x = chip_x + chip_w + cw * 0.5;
            let name_room = max_chars.saturating_sub(chip_chars + 1);
            let name_shown: String = name.chars().take(name_room).collect();
            let main_len = chip_chars + 1 + name_shown.chars().count();
            let main_w = chip_w + cw * 0.5 + name_shown.chars().count() as f32 * cw;
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(name_shown, fg)],
                &default_attrs,
                name_x,
                ry,
                popup_w - pad,
                line_h,
                None,
            );
            if !detail.is_empty() {
                let room = max_chars.saturating_sub(main_len);
                let detail_shown: String = format!(" {detail}").chars().take(room).collect();
                if !detail_shown.trim().is_empty() {
                    draw_segments(
                        &mut self.font_system,
                        &mut self.swash,
                        line_buffer,
                        &mut self.atlas,
                        quads,
                        &[(detail_shown, dim)],
                        &default_attrs,
                        chip_x + main_w,
                        ry,
                        popup_w - pad,
                        line_h,
                        None,
                    );
                }
            }
        }
    }

    /// Draws the hover definition popup (title + up to 3 context
    /// lines) near the pointer that dwelled, clamped into the
    /// window. No-op without a visible popup. Minimal by design:
    /// a flat chrome rect + accent top edge over plain mono text.
    fn draw_hover(&mut self, quads: &mut Quads, line_buffer: &mut Buffer, width: f32, height: f32) {
        let Some(popup) = self.hover.popup().cloned() else {
            return;
        };
        let theme = self.theme;
        let line_h = self.line_height();
        let pad = self.padding();
        let scale = self.scale as f32;
        let cw = self.char_width.max(1.0);
        let mut lines: Vec<String> = Vec::with_capacity(popup.lines.len() + 1);
        lines.push(popup.title.clone());
        lines.extend(popup.lines.iter().cloned());
        if lines.len() <= 1 && popup.lines.is_empty() {
            lines.push("(no definition context)".to_string());
        }
        let longest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        let popup_w =
            ((longest as f32 * cw + pad * 1.6).min((width - pad).max(cw * 4.0))).max(cw * 8.0);
        let popup_h = lines.len() as f32 * line_h + pad;
        let mut x = (popup.x as f32 + pad).max(0.0);
        if x + popup_w > width {
            x = (width - popup_w).max(0.0);
        }
        let mut y = popup.y as f32 + line_h * 1.25;
        if y + popup_h > height {
            y = (popup.y as f32 - popup_h - line_h * 0.25).max(0.0);
        }
        quads.rect(x, y, popup_w, popup_h, theme.rgba(theme.chrome_background));
        quads.rect(
            x,
            y,
            popup_w,
            (2.0 * scale).max(1.0),
            theme.rgba(theme.accent),
        );
        let default_attrs = self.default_attrs();
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        let dim = Color::rgb(
            theme.gutter_foreground[0],
            theme.gutter_foreground[1],
            theme.gutter_foreground[2],
        );
        let max_chars = (((popup_w - pad * 1.6) / cw).floor().max(1.0)) as usize;
        for (i, line) in lines.iter().enumerate() {
            let text: String = line.chars().take(max_chars).collect();
            // Expand leading tabs for display stability.
            let text = text.replace('\t', "    ");
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                &[(text, if i == 0 { fg } else { dim })],
                &default_attrs,
                x + pad * 0.8,
                y + pad * 0.5 + i as f32 * line_h,
                popup_w - pad,
                line_h,
                None,
            );
        }
    }

    /// Draws one pane's gutter + visible lines for tab `tab_idx`
    /// into the region starting at `pane_x` with width `pane_w`.
    /// `focused` panes (the active tab's pane) additionally get
    /// preedit splicing, find highlights, bracket matching, and
    /// the IME caret position. Returns the primary caret's
    /// (line, col) for the status bar.
    #[allow(clippy::too_many_arguments)]
    /// Visual rows for a tab at `cols` wrap columns, served
    /// from the per-tab cache when revision/cols/fold-version/
    /// wrap match (rebuilds are O(file), so they only happen
    /// on edits and layout changes).
    fn display_rows_for(&mut self, tab_idx: usize, cols: usize) -> std::rc::Rc<Vec<VisualRow>> {
        let (rev, fold_version, tab_size, lines, folded_ranges) = {
            let tab = &self.tabs[tab_idx];
            let (ts, _) = self.effective_indent(tab);
            let buffer = tab.editor.buffer();
            let lines: Vec<String> = (0..buffer.len_lines())
                .map(|i| buffer.line_content(i).to_string())
                .collect();
            let folded_ranges: Vec<(usize, usize)> = tab
                .fold_ranges
                .iter()
                .filter(|r| tab.folded.contains(&r.start_row))
                .map(|r| (r.start_row, r.end_row))
                .collect();
            (
                tab.editor.revision(),
                tab.fold_version,
                ts.max(1) as usize,
                lines,
                folded_ranges,
            )
        };
        if let Some((crev, ccols, cfv, cwrap, rows)) = &self.tabs[tab_idx].rows_cache
            && *crev == rev
            && *ccols == cols
            && *cfv == fold_version
            && *cwrap == self.word_wrap
        {
            return rows.clone();
        }
        let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
        let rows = std::rc::Rc::new(display_rows(
            &refs,
            &folded_ranges,
            cols,
            self.word_wrap,
            tab_size,
        ));
        self.tabs[tab_idx].rows_cache =
            Some((rev, cols, fold_version, self.word_wrap, rows.clone()));
        rows
    }

    /// Toggles folding of the range starting at `line` in a tab.
    fn toggle_fold(&mut self, tab_idx: usize, line: usize) {
        let mut changed = false;
        {
            let tab = &mut self.tabs[tab_idx];
            if tab.folded.remove(&line) {
                changed = true;
            } else if tab.fold_ranges.iter().any(|r| r.start_row == line) {
                tab.folded.insert(line);
                changed = true;
            }
            if changed {
                tab.fold_version += 1;
            }
        }
        if changed {
            self.needs_redraw = true;
        }
    }

    /// Wrap columns for the currently focused pane (mirrors
    /// `draw_pane`'s width math for caret-visibility use).
    fn focused_wrap_cols(&self) -> usize {
        let tab_idx = self.active_idx().min(self.tabs.len().saturating_sub(1));
        let fid = self.focused_pane_id();
        let pane_w = self
            .pane_rects
            .iter()
            .find(|(pid, _, _, _, _)| *pid == fid)
            .map_or(0.0, |r| r.3);
        let tab = &self.tabs[tab_idx];
        let digits = tab.editor.buffer().len_lines().to_string().len() as f32;
        let gutter_w = digits * self.char_width + self.padding() * 2.0;
        let reserve = if self.minimap_is_visible() {
            self.minimap_width_phys()
        } else {
            0.0
        };
        let text_w = (pane_w - gutter_w - self.padding() * 2.0 - reserve).max(self.line_height());
        ((text_w / self.char_width.max(1.0)).floor() as usize).max(1)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pane(
        &mut self,
        quads: &mut Quads,
        line_buffer: &mut Buffer,
        tab_idx: usize,
        pane_x: f32,
        pane_w: f32,
        text_top: f32,
        text_height: f32,
        focused: bool,
        reserve_right: f32,
        scroll_y: &mut f32,
        infos: &mut Vec<LineInfo>,
        caret_out: &mut Option<(f32, f32)>,
        caret_rects: &mut Vec<(f32, f32)>,
    ) -> (usize, usize) {
        let theme = self.theme;
        let line_h = self.line_height();
        let pad = self.padding();
        // Visual rows (built before the immutable tab borrow
        // below because the cache needs &mut self on misses).
        let vrows = {
            let digits0 = self.tabs[tab_idx]
                .editor
                .buffer()
                .len_lines()
                .to_string()
                .len() as f32;
            let gutter0 = digits0 * self.char_width + pad * 2.0;
            let origin0 = pane_x + gutter0 + pad;
            let tw = (pane_x + pane_w - origin0 - pad - reserve_right).max(line_h);
            let cols0 = ((tw / self.char_width.max(1.0)).floor() as usize).max(1);
            self.display_rows_for(tab_idx, cols0)
        };
        let tab = &self.tabs[tab_idx];
        let editor = &tab.editor;
        let buffer = editor.buffer();
        let total_lines = buffer.len_lines();
        let digits = total_lines.to_string().len() as f32;
        let gutter_w = digits * self.char_width + pad * 2.0;
        let origin_x = pane_x + gutter_w + pad;
        let pane_right = pane_x + pane_w;
        if focused {
            self.origin_x = origin_x;
        }
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        quads.rect(
            pane_x,
            text_top,
            gutter_w,
            text_height,
            theme.rgba(theme.gutter_background),
        );
        let default_attrs = self.default_attrs();

        // --- Visible window (visual rows: folding + wrap) -----
        let total_rows = vrows.len();
        let max_scroll = ((total_rows as f32 * line_h) - text_height).max(0.0);
        *scroll_y = (*scroll_y).clamp(0.0, max_scroll);
        let first_row = (*scroll_y / line_h).floor() as usize;
        let visible_count = (text_height / line_h).ceil() as usize + 1;
        let last_row = (first_row + visible_count).min(total_rows);

        let primary = editor.primary_selection();
        let (primary_line, primary_col) =
            primary.map_or((0, 0), |s| buffer.char_to_line_col(s.head));

        // Bracket pair touching the primary caret (char indices).
        let bracket_pair = {
            let head = primary.map_or(0, |s| s.head);
            let touches = [head.checked_sub(1), Some(head)].iter().any(|&i| {
                i.and_then(|i| {
                    if i < buffer.len_chars() {
                        Some(buffer.char_at(i))
                    } else {
                        None
                    }
                })
                .is_some_and(|c| matches!(c, '(' | ')' | '[' | ']' | '{' | '}'))
            });
            if touches {
                let chars: Vec<char> = editor.text().chars().collect();
                matching_bracket(&chars, head)
            } else {
                None
            }
        };

        let bracket_pair = if focused { bracket_pair } else { None };

        // Indent-guide colour (gutter foreground blended
        // toward the background) and the effective tab size.
        let (guide_tab_size, _) = self.effective_indent(tab);
        let guide_tab_size = guide_tab_size.max(1) as usize;
        let guide_rgb: [u8; 3] = [
            (theme.background[0] as f32 * 0.7 + theme.gutter_foreground[0] as f32 * 0.3) as u8,
            (theme.background[1] as f32 * 0.7 + theme.gutter_foreground[1] as f32 * 0.3) as u8,
            (theme.background[2] as f32 * 0.7 + theme.gutter_foreground[2] as f32 * 0.3) as u8,
        ];
        let guide_color = theme.rgba(guide_rgb);
        let diff_left_color = rgba(theme.spell_error, 0.30);
        let diff_right_color = rgba(theme.scope_string, 0.30);

        for row_idx in first_row..last_row {
            let vrow = vrows[row_idx];
            let line_idx = vrow.line;
            let y_top = text_top + row_idx as f32 * line_h - *scroll_y;
            if y_top + line_h < text_top || y_top > text_top + text_height {
                continue;
            }
            let line_start_char = buffer.line_to_char(line_idx);
            let line_text = buffer.line_content(line_idx);
            let line_byte_start = buffer.char_to_byte(line_start_char);

            // Display text + segments (preedit spliced at the caret
            // on its line; syntax colours yield there while composing).
            let preedit_here = match (&self.preedit, primary) {
                (Some(text), Some(sel))
                    if sel.is_caret() && buffer.char_to_line(sel.head) == line_idx =>
                {
                    Some(text.clone())
                }
                _ => None,
            };
            let preedit_here = preedit_here.filter(|_| focused);
            // Visual-row segment of this line. IME preedit
            // composition forces the full-line row (the splice
            // math is line-based; other segments are skipped).
            let line_char_count = line_text.chars().count();
            let cs = vrow.col_start;
            let mut ce = vrow.col_end;
            if preedit_here.is_some() {
                if cs > 0 {
                    continue;
                }
                ce = line_char_count;
            }
            let seg_start_char = line_start_char + cs;
            let seg_end_char = line_start_char + ce;
            let seg_byte_start = line_byte_start + char_to_byte_in(&line_text, cs);
            let seg_text: String = if cs == 0 && ce >= line_char_count {
                line_text.to_string()
            } else {
                line_text[char_to_byte_in(&line_text, cs)..char_to_byte_in(&line_text, ce)]
                    .to_string()
            };
            let is_last_seg = ce >= line_char_count;
            let local_primary_col = if cs == 0 {
                primary_col
            } else {
                primary_col.saturating_sub(cs)
            };
            let (display_text, segments, preedit_range) = if let Some(pre) = &preedit_here {
                let col = primary_col;
                let split = char_to_byte_in(&line_text, col);
                let (before, after) = line_text.split_at(split);
                let accent = Color::rgb(theme.accent[0], theme.accent[1], theme.accent[2]);
                let display = format!("{before}{pre}{after}");
                let range = (split, split + pre.len());
                (
                    display,
                    vec![
                        (before.to_string(), fg),
                        (pre.clone(), accent),
                        (after.to_string(), fg),
                    ],
                    Some(range),
                )
            } else {
                (
                    seg_text.clone(),
                    line_segments(&seg_text, seg_byte_start, &tab.spans, &theme),
                    None,
                )
            };

            let mut bounds: Vec<GlyphBound> = Vec::new();
            shape_segments(
                &mut self.font_system,
                line_buffer,
                &segments,
                &default_attrs,
                (pane_right - origin_x - pad - reserve_right).max(line_h),
                line_h,
                &mut bounds,
            );

            // Current-line highlight.
            if line_idx == primary_line {
                quads.rect(
                    pane_x + gutter_w,
                    y_top,
                    pane_w - gutter_w,
                    line_h,
                    theme.rgba(theme.current_line),
                );
            }

            // Compare diff shading (lines unique to this side).
            if let (Some(cmp), Some(path)) = (&self.compare, tab.path.as_deref()) {
                let color = if Self::paths_same_file(path, &cmp.left)
                    && cmp.left_changed.contains(&line_idx)
                {
                    Some(diff_left_color)
                } else if Self::paths_same_file(path, &cmp.right)
                    && cmp.right_changed.contains(&line_idx)
                {
                    Some(diff_right_color)
                } else {
                    None
                };
                if let Some(color) = color {
                    quads.rect(pane_x + gutter_w, y_top, pane_w - gutter_w, line_h, color);
                }
            }

            // Selection rects on this segment.
            for sel in editor.selections().selections() {
                if sel.is_caret() {
                    continue;
                }
                let a = sel.start().max(seg_start_char);
                let b = sel.end().min(seg_end_char);
                if a >= b {
                    continue;
                }
                // Map document chars to display bytes on this segment.
                let (da, db) = char_range_to_display_bytes(
                    a - seg_start_char,
                    b - seg_start_char,
                    &display_text,
                    preedit_range,
                    local_primary_col,
                );
                let x0 = x_for_byte(&bounds, da);
                let x1 = x_for_byte(&bounds, db);
                quads.rect(
                    origin_x + x0,
                    y_top,
                    (x1 - x0).max(0.0),
                    line_h,
                    theme.rgba(theme.selection),
                );
            }

            // Find-bar match highlights (live while the bar is open).
            if focused && self.find_bar.is_open() {
                let current = self.find_bar.current_match();
                for m in self.find_bar.matches() {
                    let a = m.start.max(seg_start_char);
                    let b = m.end.min(seg_end_char);
                    if a >= b {
                        continue;
                    }
                    let (da, db) = char_range_to_display_bytes(
                        a - seg_start_char,
                        b - seg_start_char,
                        &display_text,
                        preedit_range,
                        local_primary_col,
                    );
                    let x0 = x_for_byte(&bounds, da);
                    let x1 = x_for_byte(&bounds, db);
                    let color = if Some(m.clone()) == current {
                        theme.rgba(theme.find_current_highlight)
                    } else {
                        rgba(theme.find_highlight, 0.65)
                    };
                    quads.rect(origin_x + x0, y_top, (x1 - x0).max(0.0), line_h, color);
                }
            }

            // Bracket-match highlight rects (one char each).
            if let Some((ba, bb)) = bracket_pair {
                for pos in [ba, bb] {
                    if pos >= seg_start_char && pos < seg_end_char {
                        let col = pos - seg_start_char;
                        let (da, db) = char_range_to_display_bytes(
                            col,
                            col + 1,
                            &display_text,
                            preedit_range,
                            local_primary_col,
                        );
                        let x0 = x_for_byte(&bounds, da);
                        let x1 = x_for_byte(&bounds, db);
                        quads.rect(
                            origin_x + x0,
                            y_top,
                            (x1 - x0).max(self.char_width * 0.5),
                            line_h,
                            theme.rgba(theme.bracket_highlight),
                        );
                    }
                }
            }

            // Record caret positions on this line (drawn after glyphs).
            for sel in editor.selections().selections() {
                if buffer.char_to_line(sel.head) == line_idx {
                    let col = sel.head - line_start_char;
                    if !((col >= cs && col < ce) || (is_last_seg && col == ce)) {
                        continue;
                    }
                    let local_col = col - cs;
                    let dbyte = char_range_to_display_bytes(
                        local_col,
                        local_col,
                        &display_text,
                        preedit_range,
                        local_primary_col,
                    )
                    .0;
                    let cx = origin_x + x_for_byte(&bounds, dbyte);
                    caret_rects.push((cx, y_top));
                    if focused && Some(sel.head) == primary.map(|p| p.head) {
                        *caret_out = Some((cx, y_top));
                    }
                }
            }

            // Indent guides: one faint vertical line per
            // indent level inside this line's leading
            // whitespace (tabs expanded to tab stops).
            if cs == 0 {
                let mut indent_cols = 0usize;
                for ch in display_text.chars() {
                    match ch {
                        ' ' => indent_cols += 1,
                        '\t' => {
                            indent_cols = (indent_cols / guide_tab_size + 1) * guide_tab_size;
                        }
                        _ => break,
                    }
                }
                let mut col = 0usize;
                while col < indent_cols {
                    quads.rect(
                        origin_x + col as f32 * self.char_width,
                        y_top,
                        self.scale as f32,
                        line_h,
                        guide_color,
                    );
                    col += guide_tab_size;
                }
            }

            render_shaped(
                &mut self.font_system,
                &mut self.swash,
                line_buffer,
                &mut self.atlas,
                quads,
                origin_x,
                y_top,
            );

            // Whitespace markers (when enabled): a dot per
            // space (runs batched into one shaping call), an
            // arrow per tab, and a return glyph at the line
            // ending — positioned from the laid-out glyph
            // bounds so they track shaping exactly.
            if self.show_whitespaces {
                let marker_color = Color::rgb(
                    theme.gutter_foreground[0],
                    theme.gutter_foreground[1],
                    theme.gutter_foreground[2],
                );
                let mut runs: Vec<(f32, String)> = Vec::new();
                let mut prev_was_space = false;
                for glyph in &bounds {
                    let Some(ch) = display_text
                        .get(glyph.start_byte..)
                        .and_then(|s| s.chars().next())
                    else {
                        prev_was_space = false;
                        continue;
                    };
                    match ch {
                        ' ' => {
                            if prev_was_space {
                                if let Some((_, text)) = runs.last_mut() {
                                    text.push('·');
                                }
                            } else {
                                runs.push((origin_x + glyph.x, "·".to_string()));
                            }
                            prev_was_space = true;
                        }
                        '\t' => {
                            runs.push((origin_x + glyph.x, "→".to_string()));
                            prev_was_space = false;
                        }
                        _ => prev_was_space = false,
                    }
                }
                if is_last_seg && !buffer.line_ending(line_idx).is_empty() {
                    let end_x = bounds.last().map_or(origin_x, |g| origin_x + g.x + g.w);
                    runs.push((end_x, "↵".to_string()));
                }
                for (mx, text) in runs {
                    draw_segments(
                        &mut self.font_system,
                        &mut self.swash,
                        line_buffer,
                        &mut self.atlas,
                        quads,
                        &[(text, marker_color)],
                        &default_attrs,
                        mx,
                        y_top,
                        (pane_right - mx - pad).max(line_h),
                        line_h,
                        None,
                    );
                }
            }

            // Spellcheck underlines (dashed red segments under
            // misspelled words on this line).
            if self.spell_enabled {
                let thick = (2.0 * self.scale as f32).max(1.5);
                let uy = y_top + line_h - thick - (1.0 * self.scale as f32).max(1.0);
                let seg_w = (self.char_width * 0.55).max(1.0);
                let step = (self.char_width * 1.0).max(seg_w + 1.0);
                for m in &tab.spell_misspellings {
                    let a = m.char_range.start.max(seg_start_char);
                    let b = m.char_range.end.min(seg_end_char);
                    if a >= b {
                        continue;
                    }
                    let (da, db) = char_range_to_display_bytes(
                        a - seg_start_char,
                        b - seg_start_char,
                        &display_text,
                        preedit_range,
                        local_primary_col,
                    );
                    let x0 = origin_x + x_for_byte(&bounds, da);
                    let x1 = origin_x + x_for_byte(&bounds, db);
                    let color = theme.rgba(theme.spell_error);
                    let mut x = x0;
                    while x < x1 {
                        let w = seg_w.min(x1 - x);
                        quads.rect(x, uy, w, thick, color);
                        x += step;
                    }
                }
            }

            // Preedit underline.
            if let Some((pa, pb)) = preedit_range {
                let x0 = x_for_byte(&bounds, pa);
                let x1 = x_for_byte(&bounds, pb);
                let uy = y_top + line_h - (2.0 * self.scale as f32).max(1.5);
                quads.rect(
                    origin_x + x0,
                    uy,
                    (x1 - x0).max(0.0),
                    (2.0 * self.scale as f32).max(1.5),
                    theme.rgba(theme.accent),
                );
            }

            // Fold marker in the gutter (first segment only).
            if cs == 0 && tab.fold_ranges.iter().any(|r| r.start_row == line_idx) {
                let folded = tab.folded.contains(&line_idx);
                let glyph = if folded { "▸" } else { "▾" };
                let fx = pane_x + pad * 0.5;
                let fw = self.char_width * 1.5;
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &[(
                        glyph.to_string(),
                        Color::rgb(
                            theme.gutter_foreground[0],
                            theme.gutter_foreground[1],
                            theme.gutter_foreground[2],
                        ),
                    )],
                    &default_attrs,
                    fx,
                    y_top,
                    fw,
                    line_h,
                    None,
                );
                self.fold_rects
                    .push((tab_idx, line_idx, fx, y_top, fw, line_h));
            }

            // Line number (right-aligned in the gutter, first
            // segment of the line only).
            if cs == 0 {
                let num = (line_idx + 1).to_string();
                let num_color = if line_idx == primary_line {
                    Color::rgb(
                        theme.current_line_number[0],
                        theme.current_line_number[1],
                        theme.current_line_number[2],
                    )
                } else {
                    Color::rgb(
                        theme.gutter_foreground[0],
                        theme.gutter_foreground[1],
                        theme.gutter_foreground[2],
                    )
                };
                let num_x = pane_x + gutter_w - pad - num.chars().count() as f32 * self.char_width;
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    line_buffer,
                    &mut self.atlas,
                    quads,
                    &[(num, num_color)],
                    &default_attrs,
                    num_x.max(pad * 0.5),
                    y_top,
                    gutter_w,
                    line_h,
                    None,
                );
            }

            infos.push(LineInfo {
                line_idx,
                top: y_top,
                height: line_h,
                origin_x,
                glyphs: bounds,
                line_start_char,
                display_text,
                preedit_range,
                col_start: cs,
            });
        }

        (primary_line, primary_col)
    }

    /// Draws the minimap strip at the focused pane's right edge:
    /// one bar per (sampled) line scaled by line length, a
    /// viewport indicator, and the caret-line bar in accent.
    /// Hidden entirely when the window is too narrow. Stores the
    /// strip rect + sampling for mouse hit-testing.
    fn draw_minimap(
        &mut self,
        quads: &mut Quads,
        pane_right_edge: f32,
        text_top: f32,
        text_height: f32,
    ) {
        if !self.minimap_is_visible() || self.tabs.is_empty() {
            self.minimap_rect = None;
            self.minimap_sampling = crate::panels::MinimapSampling::default();
            return;
        }
        let theme = self.theme;
        let scale = self.scale as f32;
        let strip_w = self.minimap_width_phys();
        let x = (pane_right_edge - strip_w).max(0.0);
        self.minimap_rect = Some((x, text_top, strip_w, text_height));
        quads.rect(
            x,
            text_top,
            strip_w,
            text_height,
            theme.rgba(theme.gutter_background),
        );
        let idx = self.active_idx().min(self.tabs.len() - 1);
        let (lens, primary_line, focused_scroll) = {
            let editor = &self.tabs[idx].editor;
            let buffer = editor.buffer();
            let head = editor.primary_selection().map_or(0, |s| s.head);
            (
                line_char_lens(buffer),
                buffer.char_to_line(head),
                self.focused_pane().scroll_y,
            )
        };
        let min_row_h = (MINIMAP_MIN_ROW_H * scale).max(1.0);
        let max_row_h = (MINIMAP_MAX_ROW_H * scale).max(min_row_h);
        let (bars, sampling) = minimap_bars(&lens, strip_w, text_height, min_row_h, max_row_h);
        self.minimap_sampling = sampling;
        // Viewport indicator under the bars, mapped onto the height
        // the bars occupy (thin slice at the top for short files).
        let (vy, vh) = viewport_indicator(
            focused_scroll,
            text_height,
            sampling.content_h,
            lens.len(),
            self.line_height(),
        );
        quads.rect(
            x + 1.0,
            text_top + vy,
            strip_w - 2.0,
            vh,
            rgba(theme.accent, 0.15),
        );
        let bar_h = (sampling.row_h * 0.6).max(1.0);
        for bar in &bars {
            let covers_caret = primary_line >= bar.line && primary_line < bar.line + sampling.step;
            let color = if covers_caret {
                theme.rgba(theme.accent)
            } else {
                theme.rgba(theme.minimap_bar)
            };
            quads.rect(x + 4.0, text_top + bar.y, bar.width, bar_h, color);
        }
    }

    /// Draws the sidebar file tree in its offset region:
    /// directories as accent headers indented by depth, files
    /// clickable (the active file highlighted). Registers row
    /// hitboxes for the next mouse event.
    fn draw_sidebar(&mut self, quads: &mut Quads, _line_buffer: &mut Buffer) {
        self.sidebar_rects.clear();
        let Some((sx, sy, sw, sh)) = self.sidebar_rect else {
            return;
        };
        let theme = self.theme;
        // The tree uses its own font metrics throughout: row
        // height, advances, and shaped glyph sizes all follow the
        // sidebar font settings, not the editor's.
        let line_h = self.sidebar_line_height();
        let pad = self.padding();
        let cw = if self.sidebar_char_width > 0.0 {
            self.sidebar_char_width
        } else {
            self.char_width.max(1.0)
        };
        quads.rect(sx, sy, sw, sh, theme.rgba(theme.sidebar_background));
        // Divider line on the right edge (the drag target).
        let mut sep = theme.rgba(theme.foreground);
        sep[3] = 0.25;
        let bw = (1.0 * self.scale as f32).max(1.0);
        quads.rect(sx + sw - bw, sy, bw, sh, sep);
        let default_attrs = self.sidebar_attrs();
        // Shaping buffer at the sidebar metrics (the frame's
        // shared buffer carries the editor metrics).
        let mut sidebar_buffer = Buffer::new_empty(self.sidebar_metrics());
        sidebar_buffer.set_wrap(Wrap::None);
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );
        let dim = Color::rgb(
            theme.gutter_foreground[0],
            theme.gutter_foreground[1],
            theme.gutter_foreground[2],
        );
        let accent = Color::rgb(theme.accent[0], theme.accent[1], theme.accent[2]);
        if self.workspace_root.is_none() {
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                &mut sidebar_buffer,
                &mut self.atlas,
                quads,
                &[(NO_FOLDER_TEXT.to_string(), dim)],
                &default_attrs,
                sx + pad * 0.5,
                sy,
                sw - pad,
                line_h,
                None,
            );
            return;
        }
        if self.sidebar_entries.is_empty() {
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                &mut sidebar_buffer,
                &mut self.atlas,
                quads,
                &[("No files".to_string(), dim)],
                &default_attrs,
                sx + pad * 0.5,
                sy,
                sw - pad,
                line_h,
                None,
            );
            return;
        }
        let active_path = self
            .tabs
            .get(self.active_idx())
            .and_then(|t| t.path.clone());
        let scroll = self.sidebar.scroll_y();
        let entries = self.sidebar_entries.clone();
        let mut row = 0usize;
        for (idx, entry) in entries.iter().enumerate() {
            if self.sidebar.is_hidden(entry) {
                continue;
            }
            let y = sy + row as f32 * line_h - scroll;
            row += 1;
            if y >= sy + sh {
                break;
            }
            if y + line_h <= sy {
                continue;
            }
            let indent = pad * 0.5 + entry.depth as f32 * cw * 2.0;
            let is_active = active_path.as_deref() == Some(entry.path.as_path());
            if is_active {
                quads.rect(
                    sx,
                    y + 2.0 * self.scale as f32,
                    sw,
                    line_h - 4.0 * self.scale as f32,
                    theme.rgba(theme.selection),
                );
            }
            self.sidebar_rects.push((idx, sx, y, sw, line_h));
            let chevron = if entry.is_dir && entry.has_children {
                if self.sidebar.is_collapsed(&entry.path) {
                    "▸ "
                } else {
                    "▾ "
                }
            } else {
                "  "
            };
            // Material icon artwork between the chevron and the
            // name (see `crate::fileicons`): files by type,
            // folders by name, light variants on light themes.
            let bg = theme.background;
            let light_theme =
                (0.299 * bg[0] as f32 + 0.587 * bg[1] as f32 + 0.114 * bg[2] as f32) > 127.0;
            let icon_stem = if entry.is_dir {
                crate::fileicons::folder_icon_stem(&entry.name, light_theme)
            } else {
                crate::fileicons::file_icon_stem(&entry.path, light_theme)
            };
            let icon_px = (18.0 * self.scale as f32).min(line_h * 0.86).max(1.0);
            let chip_y = y + (line_h - icon_px) / 2.0;
            let icon_x = sx + indent + cw * 2.0;
            let icon_w = icon_px;
            let name_x = icon_x + icon_w + cw * 0.8;
            let name = if entry.is_dir {
                format!("{}/", entry.name)
            } else {
                entry.name.clone()
            };
            // Git marker (files only): right-aligned status letter.
            let git_status = if entry.is_dir {
                None
            } else {
                self.git_status_for(&entry.path)
            };
            let reserve = if git_status.is_some() { cw * 2.0 } else { 0.0 };
            let max_chars = ((sw - (name_x - sx) - pad * 0.5 - reserve) / cw)
                .floor()
                .max(1.0) as usize;
            let truncated: String = name.chars().take(max_chars).collect();
            let color = if entry.is_dir { accent } else { fg };
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                &mut sidebar_buffer,
                &mut self.atlas,
                quads,
                &[(chevron.to_string(), color)],
                &default_attrs,
                sx + indent,
                y,
                cw * 2.0,
                line_h,
                None,
            );
            if let Some((uv_min, uv_max)) =
                icon_uv_rect(&mut self.atlas, &mut self.icon_rects, &icon_stem)
            {
                quads.textured(
                    icon_x,
                    chip_y,
                    icon_px,
                    icon_px,
                    uv_min,
                    uv_max,
                    [1.0, 1.0, 1.0, 1.0],
                );
            }
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                &mut sidebar_buffer,
                &mut self.atlas,
                quads,
                &[(truncated, color)],
                &default_attrs,
                name_x,
                y,
                sw - (name_x - sx),
                line_h,
                None,
            );
            if let Some(st) = git_status {
                let rgb = st.rgb();
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    &mut sidebar_buffer,
                    &mut self.atlas,
                    quads,
                    &[(st.letter().to_string(), Color::rgb(rgb[0], rgb[1], rgb[2]))],
                    &default_attrs,
                    sx + sw - cw * 1.5 - pad * 0.5,
                    y,
                    cw * 2.0,
                    line_h,
                    None,
                );
            }
        }
    }

    /// Builds one frame: shapes only visible lines (viewport
    /// culling), queues chrome/selection/caret/bracket rects under
    /// the glyphs, and records line layouts for hit-testing.
    fn build_frame(&mut self) -> Quads {
        // Persistent atlas: only a previous frame that filled the
        // atlas resets it (at this frame boundary, before any quad
        // references entries). Ordinary frames reuse all glyphs.
        if self.atlas.take_needs_reset() {
            self.atlas.reset();
            self.icon_rects.clear();
        }
        let mut quads = Quads::new();
        let theme = self.theme;
        let (width_u, height_u) = self.size_phys;
        let (width, height) = (width_u as f32, height_u as f32);
        if width <= 0.0 || height <= 0.0 {
            return quads;
        }
        let line_h = self.line_height();
        let pad = self.padding();
        let tab_h_full = TAB_BAR_H * self.scale as f32;
        let status_h_full = line_h;
        // Zen: tab bar and status bar take no vertical space.
        // Find/picker/find-files overlays opened in Zen still
        // take their rows so they remain usable.
        let tab_h = if self.zen { 0.0 } else { tab_h_full };
        let status_h = if self.zen { 0.0 } else { status_h_full };
        let find_h = self.find_bar_height();
        let console_h = self.python_console_height();
        let text_top = tab_h + find_h + self.picker_top_reserved() + self.find_files_height();
        let text_height = (height - tab_h - status_h - console_h).max(line_h);
        self.text_top = text_top;
        self.text_height = text_height;

        if self.tabs.is_empty() {
            return quads;
        }
        // Layout: the sidebar (when open) offsets the text area;
        // a split divides the remaining area in half. With both
        // closed this is exactly the Phase 1 layout.
        let sidebar_w = self.sidebar_width_phys();
        let sidebar_count = self.sidebar.visible_count(&self.sidebar_entries);
        self.sidebar.clamp_scroll(
            text_height,
            self.sidebar_line_height(),
            sidebar_count.max(1),
        );
        self.sidebar_rect = if sidebar_w > 0.0 {
            Some((0.0, text_top, sidebar_w, text_height))
        } else {
            None
        };
        let (area_x0, area_w) = if self.zen {
            // Centred column (see zen.rs); the offset is baked
            // into pane origins/LineInfos, so mouse mapping in
            // char_in_infos needs no zen-specific adjustment.
            crate::zen::zen_column(width, self.scale as f32)
        } else {
            (sidebar_w, (width - sidebar_w).max(line_h))
        };
        let minimap_show = self.minimap_is_visible();
        let reserve_right = if minimap_show {
            self.minimap_width_phys()
        } else {
            0.0
        };

        // --- Chrome backgrounds -------------------------------------
        quads.rect(0.0, 0.0, width, height, theme.rgba(theme.background));
        if !self.zen {
            quads.rect(0.0, 0.0, width, tab_h, theme.rgba(theme.chrome_background));
            quads.rect(
                0.0,
                height - status_h,
                width,
                status_h,
                theme.rgba(theme.chrome_background),
            );
        }

        let metrics = self.metrics();
        let mut line_buffer = Buffer::new_empty(metrics);
        line_buffer.set_wrap(Wrap::None);
        let default_attrs = self.default_attrs();
        let fg = Color::rgb(
            theme.foreground[0],
            theme.foreground[1],
            theme.foreground[2],
        );

        // --- Tabs ----------------------------------------------------
        self.tab_rects.clear();
        if !self.zen {
            let mut x = pad * 0.5;
            let tab_y = (tab_h - line_h) / 2.0;
            for (i, t) in self.tabs.iter().enumerate() {
                let dirty = if t.editor.is_dirty() { "● " } else { "" };
                let close = if self.tabs.len() > 1 { " ×" } else { "" };
                let label = format!("{}{}{}", dirty, t.title(), close);
                let label_w = label.chars().count() as f32 * self.char_width;
                // Material file icon before the title (pathed
                // tabs only; untitled buffers keep the plain label).
                let tab_bg_rgb = theme.background;
                let light_theme = (0.299 * tab_bg_rgb[0] as f32
                    + 0.587 * tab_bg_rgb[1] as f32
                    + 0.114 * tab_bg_rgb[2] as f32)
                    > 127.0;
                let icon_stem = t
                    .path
                    .as_deref()
                    .map(|p| crate::fileicons::file_icon_stem(p, light_theme));
                let icon_px = (18.0 * self.scale as f32).min(line_h * 0.72).max(1.0);
                let icon_extra = if icon_stem.is_some() {
                    icon_px + self.char_width.max(1.0) * 0.7
                } else {
                    0.0
                };
                let tab_w = label_w + pad * 1.6 + icon_extra;
                let bg = if i == self.active_idx() {
                    theme.active_tab_background
                } else {
                    theme.tab_background
                };
                quads.rect(
                    x,
                    2.0 * self.scale as f32,
                    tab_w,
                    tab_h - 4.0 * self.scale as f32,
                    theme.rgba(bg),
                );
                self.tab_rects.push((x, tab_w));
                let color = if i == self.active_idx() {
                    fg
                } else {
                    Color::rgb(
                        theme.gutter_foreground[0],
                        theme.gutter_foreground[1],
                        theme.gutter_foreground[2],
                    )
                };
                let mut tab_attrs = default_attrs.clone();
                if t.preview {
                    tab_attrs.style = Style::Italic;
                }
                let mut label_x = x + pad * 0.8;
                if let Some(stem) = &icon_stem {
                    let chip_y = 2.0 * self.scale as f32
                        + ((tab_h - 4.0 * self.scale as f32) - icon_px) / 2.0;
                    if let Some((uv_min, uv_max)) =
                        icon_uv_rect(&mut self.atlas, &mut self.icon_rects, stem)
                    {
                        quads.textured(
                            label_x,
                            chip_y,
                            icon_px,
                            icon_px,
                            uv_min,
                            uv_max,
                            [1.0, 1.0, 1.0, 1.0],
                        );
                    }
                    label_x += icon_px + self.char_width.max(1.0) * 0.7;
                }
                draw_segments(
                    &mut self.font_system,
                    &mut self.swash,
                    &mut line_buffer,
                    &mut self.atlas,
                    &mut quads,
                    &[(label, color)],
                    &tab_attrs,
                    label_x,
                    tab_y,
                    tab_w,
                    line_h,
                    None,
                );
                x += tab_w + pad * 0.4;
                if x > width {
                    break;
                }
            }
        }

        // --- Panes (grid: rows of equal-width columns) -------
        self.fold_rects.clear();
        self.pane_rects.clear();
        let focused_id = self.focused_pane_id();
        let mut caret_rects: Vec<(f32, f32)> = Vec::new();
        let mut caret_out: Option<(f32, f32)> = None;
        let mut focused_fl = (0usize, 0usize);
        let scale = self.scale as f32;
        if self.zen {
            // Zen draws only the focused pane, centred at full
            // column width (documented), even when split.
            let (r, c) = self.pane_focus;
            let pane = self.panes[r][c];
            let mut scroll = pane.scroll_y;
            let mut infos: Vec<LineInfo> = Vec::new();
            let f = self.draw_pane(
                &mut quads,
                &mut line_buffer,
                pane.tab,
                area_x0,
                area_w,
                text_top,
                text_height,
                true,
                reserve_right,
                &mut scroll,
                &mut infos,
                &mut caret_out,
                &mut caret_rects,
            );
            self.panes[r][c].scroll_y = scroll;
            self.pane_rects
                .push((pane.id, area_x0, text_top, area_w, text_height));
            self.line_infos = infos;
            focused_fl = f;
        } else {
            let snapshot: Vec<Vec<(u64, usize, f32)>> = self
                .panes
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|pane| (pane.id, pane.tab, pane.scroll_y))
                        .collect()
                })
                .collect();
            let n_rows = snapshot.len().max(1) as f32;
            let row_h = text_height / n_rows;
            let mut focused_infos: Vec<LineInfo> = Vec::new();
            for (r, row) in snapshot.iter().enumerate() {
                let col_w = area_w / (row.len().max(1) as f32);
                let y0 = text_top + r as f32 * row_h;
                for (c, &(pid, tab_idx, sy0)) in row.iter().enumerate() {
                    let x0 = area_x0 + c as f32 * col_w;
                    let focused = pid == focused_id;
                    let mut scroll = sy0;
                    let mut infos: Vec<LineInfo> = Vec::new();
                    let f = self.draw_pane(
                        &mut quads,
                        &mut line_buffer,
                        tab_idx,
                        x0,
                        col_w,
                        y0,
                        row_h,
                        focused,
                        if focused { reserve_right } else { 0.0 },
                        &mut scroll,
                        &mut infos,
                        &mut caret_out,
                        &mut caret_rects,
                    );
                    self.panes[r][c].scroll_y = scroll;
                    self.pane_rects.push((pid, x0, y0, col_w, row_h));
                    if focused {
                        focused_fl = f;
                        focused_infos = infos;
                    } else {
                        self.infos_by_pane.insert(pid, infos);
                    }
                }
                for ci in 1..row.len() {
                    let dx = area_x0 + ci as f32 * col_w;
                    quads.rect(
                        dx - scale,
                        y0,
                        (2.0 * scale).max(1.0),
                        row_h,
                        theme.rgba(theme.chrome_background),
                    );
                }
            }
            for r in 1..snapshot.len() {
                let dy = text_top + r as f32 * row_h;
                quads.rect(
                    area_x0,
                    dy - scale,
                    area_w,
                    (2.0 * scale).max(1.0),
                    theme.rgba(theme.chrome_background),
                );
            }
            self.line_infos = focused_infos;
        }
        let (focus_line, focus_col) = focused_fl;
        self.caret_px = caret_out;

        // Carets over the text.
        let caret_w = (1.5 * self.scale as f32).max(2.0);
        for (cx, cy) in caret_rects {
            quads.rect(cx, cy, caret_w, line_h, theme.rgba(theme.cursor));
        }

        // Minimap (focused pane's right edge) + sidebar, drawn
        // over their regions; both are disjoint from the bars.
        let minimap_edge = self
            .pane_rects
            .iter()
            .find(|(pid, _, _, _, _)| *pid == focused_id)
            .map_or(width, |(_, rx, _, rw, _)| rx + rw);
        self.draw_minimap(&mut quads, minimap_edge, text_top, text_height);
        self.draw_sidebar(&mut quads, &mut line_buffer);

        // --- Status bar ----------------------------------------------
        let (status_language, status_encoding, status_ending) = {
            let t = &self.tabs[self.active_idx()];
            (
                t.language,
                t.encoding,
                dominant_line_ending(t.editor.buffer()),
            )
        };
        let spell_status = if self.spell_enabled {
            if self.spell_dict.is_none() {
                "    spell: no dictionary".to_string()
            } else {
                format!(
                    "    spell:{}",
                    self.tabs[self.active_idx()].spell_misspellings.len()
                )
            }
        } else {
            String::new()
        };
        let git_segment = match &self.git_info.branch {
            Some(branch) => format!("    git:{branch}"),
            None => String::new(),
        };
        let status_prefix = format!("Ln {}, Col {}    ", focus_line + 1, focus_col + 1);
        let status = format!(
            "{}{}    {}    {}{}{}{}",
            status_prefix,
            language_name(status_language),
            status_encoding.label(),
            status_ending,
            git_segment,
            spell_status,
            match &self.notice {
                Some(n) => format!("    {n}"),
                None => String::new(),
            }
        );
        if !self.zen {
            // Record the language-name hitbox for the status-bar
            // language picker (mouse-down inside it opens it).
            self.status_language_rect = Some(status_language_rect(
                pad,
                self.char_width,
                &status_prefix,
                language_name(status_language),
                height - status_h,
                status_h,
            ));
            // Encoding hitbox: after the language name.
            let before_encoding =
                format!("{}{}    ", status_prefix, language_name(status_language));
            self.status_encoding_rect = Some(status_language_rect(
                pad,
                self.char_width,
                &before_encoding,
                status_encoding.label(),
                height - status_h,
                status_h,
            ));
            // Line-ending hitbox: after the encoding label.
            let before_ending = format!("{before_encoding}{}    ", status_encoding.label());
            self.status_ending_rect = Some(status_language_rect(
                pad,
                self.char_width,
                &before_ending,
                status_ending,
                height - status_h,
                status_h,
            ));
            // Branch hitbox: everything before the git segment
            // is the prefix for the same rect helper.
            self.status_branch_rect = if self.git_info.branch.is_some() {
                let before_git = format!(
                    "{}{}    {}",
                    before_encoding,
                    status_encoding.label(),
                    status_ending
                );
                Some(status_language_rect(
                    pad,
                    self.char_width,
                    &before_git,
                    &git_segment,
                    height - status_h,
                    status_h,
                ))
            } else {
                None
            };
            // Opaque status-bar background, drawn late (over
            // panes/sidebar/minimap) so nothing paints through
            // it, plus a hairline separator on its top edge.
            quads.rect(
                0.0,
                height - status_h,
                width,
                status_h,
                theme.rgba(theme.chrome_background),
            );
            let mut sep = theme.rgba(theme.foreground);
            sep[3] = 0.35;
            quads.rect(
                0.0,
                height - status_h,
                width,
                (1.0 * self.scale as f32).max(1.0),
                sep,
            );
            draw_segments(
                &mut self.font_system,
                &mut self.swash,
                &mut line_buffer,
                &mut self.atlas,
                &mut quads,
                &[(status, fg)],
                &default_attrs,
                pad,
                height - status_h + (status_h - line_h) / 2.0,
                width - pad * 2.0,
                line_h,
                None,
            );
        } else {
            self.status_language_rect = None;
            self.status_branch_rect = None;
            self.status_encoding_rect = None;
            self.status_ending_rect = None;
        }

        // --- Find & replace bar (rows above the text area) ----------
        // Drawn last: its rects are disjoint from the text area, and
        // `tab` (borrowed above) is no longer live here.
        self.draw_find_bar(&mut quads, &mut line_buffer, width, tab_h);
        // Status-bar-originated pickers (Language) anchor above
        // the status bar; the rest hang below the tab bar.
        let picker_y0 = if self.picker_at_bottom() {
            height - status_h - self.picker_height()
        } else {
            tab_h + find_h
        };
        self.draw_picker(&mut quads, &mut line_buffer, width, picker_y0);
        self.draw_find_files(
            &mut quads,
            &mut line_buffer,
            width,
            tab_h + find_h + self.picker_top_reserved(),
        );
        self.draw_prefs(
            &mut quads,
            &mut line_buffer,
            width,
            tab_h + find_h + self.picker_top_reserved(),
        );
        self.draw_hover(&mut quads, &mut line_buffer, width, height);
        self.draw_completion(&mut quads, &mut line_buffer, width, height);
        self.draw_context_menu(&mut quads, &mut line_buffer, width, height);
        // Bottom Python console panel (above the status bar;
        // disjoint from the text area by the height reserve).
        self.draw_python_console(&mut quads, &mut line_buffer, width, height, status_h);

        quads
    }
}

/// One labelled segment of the find bar (a toggle hint or a button):
/// optional background, text, and a registered hitbox. Returns the
/// x just past the segment.
#[allow(clippy::too_many_arguments)]
fn bar_segment(
    font_system: &mut FontSystem,
    cache: &mut SwashCache,
    line_buffer: &mut Buffer,
    atlas: &mut Atlas,
    quads: &mut Quads,
    default_attrs: &Attrs,
    rects: &mut Vec<(BarClickTarget, f32, f32, f32, f32)>,
    x: f32,
    y: f32,
    label: &str,
    color: Color,
    bg: Option<[f32; 4]>,
    target: Option<BarClickTarget>,
    pad: f32,
    cw: f32,
    line_h: f32,
    scale: f32,
) -> f32 {
    let w = label.chars().count() as f32 * cw + pad * 0.8;
    if let Some(bg) = bg {
        quads.rect(x, y + 2.0 * scale, w, line_h - 4.0 * scale, bg);
    }
    draw_segments(
        font_system,
        cache,
        line_buffer,
        atlas,
        quads,
        &[(label.to_string(), color)],
        default_attrs,
        x + pad * 0.4,
        y,
        w,
        line_h,
        None,
    );
    if let Some(target) = target {
        rects.push((target, x, y, w, line_h));
    }
    x + w + pad * 0.3
}

/// One text field of the find bar: background, selection, visible
/// text window, and (when focused) the caret. Returns the char index
/// where the visible window starts.
#[allow(clippy::too_many_arguments)]
fn bar_field(
    font_system: &mut FontSystem,
    cache: &mut SwashCache,
    line_buffer: &mut Buffer,
    atlas: &mut Atlas,
    quads: &mut Quads,
    default_attrs: &Attrs,
    theme: &Theme,
    x: f32,
    y: f32,
    field_w: f32,
    line_h: f32,
    pad: f32,
    cw: f32,
    scale: f32,
    input: &crate::overlay::LineInput,
    focused: bool,
    placeholder: &str,
) -> usize {
    let bg = if focused {
        theme.active_tab_background
    } else {
        theme.tab_background
    };
    quads.rect(
        x,
        y + 2.0 * scale,
        field_w,
        line_h - 4.0 * scale,
        theme.rgba(bg),
    );
    let text_x = x + pad * 0.4;
    let max_chars = ((field_w - pad * 0.8) / cw).floor().max(1.0) as usize;
    let window = crate::overlay::field_window(input.text(), input.caret(), max_chars);
    let fg = Color::rgb(
        theme.foreground[0],
        theme.foreground[1],
        theme.foreground[2],
    );
    let sel = input.selection_range();
    if !sel.is_empty() {
        let a = sel.start.max(window.start);
        let b = sel.end.min(window.end);
        if a < b {
            quads.rect(
                text_x + (a - window.start) as f32 * cw,
                y + 2.0 * scale,
                (b - a) as f32 * cw,
                line_h - 4.0 * scale,
                theme.rgba(theme.selection),
            );
        }
    }
    if input.text().is_empty() {
        let dim = Color::rgb(
            theme.gutter_foreground[0],
            theme.gutter_foreground[1],
            theme.gutter_foreground[2],
        );
        draw_segments(
            font_system,
            cache,
            line_buffer,
            atlas,
            quads,
            &[(placeholder.to_string(), dim)],
            default_attrs,
            text_x,
            y,
            field_w,
            line_h,
            None,
        );
    } else {
        let visible: String = input
            .text()
            .chars()
            .skip(window.start)
            .take(window.end - window.start)
            .collect();
        draw_segments(
            font_system,
            cache,
            line_buffer,
            atlas,
            quads,
            &[(visible, fg)],
            default_attrs,
            text_x,
            y,
            field_w,
            line_h,
            None,
        );
    }
    if focused {
        let cx = text_x + (input.caret() - window.start) as f32 * cw;
        let caret_w = (1.5 * scale).max(2.0);
        quads.rect(
            cx,
            y + line_h * 0.15,
            caret_w,
            line_h * 0.7,
            theme.rgba(theme.cursor),
        );
    }
    window.start
}

/// Converts a char range within a line to display byte offsets,
/// shifting by the preedit insertion when present (the preedit sits
/// at `caret_col` and affects positions at/after it).
fn char_range_to_display_bytes(
    start_char: usize,
    end_char: usize,
    line_text: &str,
    preedit_range: Option<(usize, usize)>,
    caret_col: usize,
) -> (usize, usize) {
    let to_display = |char_idx: usize| -> usize {
        let mut byte = char_to_byte_in(line_text, char_idx);
        if let Some((pstart, pend)) = preedit_range {
            let preedit_chars = pend - pstart; // byte len == char len for mapping below
            let _ = preedit_chars;
            if char_idx > caret_col {
                // Display bytes after the insertion point shift by
                // the preedit byte length; the caller only uses this
                // for committed-text positions, so add the byte len.
                byte += pend - pstart;
            } else if char_idx == caret_col {
                byte = pstart;
            }
        }
        byte
    };
    (to_display(start_char), to_display(end_char))
}

impl App {
    /// Maps a physical point to a document char index using the last
    /// frame's glyph hitboxes. Clicks below/above the laid-out lines
    /// clamp to the nearest line.
    /// Maps a point to `(tab_idx, char_idx)` using whichever pane
    /// contains it (the single pane when no split). Clicks
    /// above/below the laid-out lines clamp to the nearest line.
    /// Id of the pane whose rect contains `(x, y)`; the focused
    /// pane in zen mode and as the fallback outside all rects.
    fn pane_at_point(&self, x: f64, y: f64) -> u64 {
        let focused = self.focused_pane_id();
        if self.zen {
            return focused;
        }
        let (xf, yf) = (x as f32, y as f32);
        for row in &self.panes {
            for pane in row {
                if let Some(&(_, rx, ry, rw, rh)) = self
                    .pane_rects
                    .iter()
                    .find(|(pid, _, _, _, _)| *pid == pane.id)
                    && xf >= rx
                    && xf < rx + rw
                    && yf >= ry
                    && yf < ry + rh
                {
                    return pane.id;
                }
            }
        }
        focused
    }

    /// Laid-out lines for a pane id: the focused pane's live
    /// `line_infos`, or the cached set for an unfocused pane.
    fn infos_for_pane(&self, pid: u64) -> Option<&[LineInfo]> {
        if self.zen || pid == self.focused_pane_id() {
            return Some(&self.line_infos);
        }
        self.infos_by_pane.get(&pid).map(|v| v.as_slice())
    }

    /// Pane showing `tab_idx`, preferring the focused pane when
    /// the same file is open in several panes.
    fn pane_showing(&self, tab_idx: usize) -> Option<u64> {
        let focused = self.focused_pane();
        if focused.tab == tab_idx {
            return Some(focused.id);
        }
        self.panes
            .iter()
            .flatten()
            .find(|pane| pane.tab == tab_idx)
            .map(|pane| pane.id)
    }

    /// Maps a point to `(pane_id, tab_idx, char_idx)` using the
    /// pane containing it (the focused pane in zen/outside).
    /// Clicks above/below the laid-out lines clamp to the
    /// nearest line.
    fn char_at_point_pane(&self, x: f64, y: f64) -> Option<(u64, usize, usize)> {
        let pid = self.pane_at_point(x, y);
        let tab_idx = self.pane_tab_of_id(pid)?;
        let infos = self.infos_for_pane(pid)?;
        let ch = self.char_in_infos(infos, tab_idx, x, y)?;
        Some((pid, tab_idx, ch))
    }

    /// Maps a point to a char in a specific pane (drag
    /// continuation stays in the pane the drag started in).
    fn char_at_point_in_pane(&self, pid: u64, x: f64, y: f64) -> Option<usize> {
        let tab_idx = self.pane_tab_of_id(pid)?;
        let infos = self.infos_for_pane(pid)?;
        self.char_in_infos(infos, tab_idx, x, y)
    }

    /// Maps a point to a char in a specific tab's pane.
    fn char_at_point_for_tab(&self, tab_idx: usize, x: f64, y: f64) -> Option<usize> {
        let (infos, _) = self.pane_infos_for_tab(tab_idx)?;
        self.char_in_infos(infos, tab_idx, x, y)
    }

    fn pane_infos_for_tab(&self, tab_idx: usize) -> Option<(&[LineInfo], usize)> {
        let pid = self.pane_showing(tab_idx)?;
        if self.zen && pid != self.focused_pane_id() {
            return None;
        }
        Some((self.infos_for_pane(pid)?, tab_idx))
    }

    /// Core hit-test over one pane's laid-out lines against
    /// `tab_idx`'s buffer.
    fn char_in_infos(&self, infos: &[LineInfo], tab_idx: usize, x: f64, y: f64) -> Option<usize> {
        let (x, y) = (x as f32, y as f32);
        let info = infos
            .iter()
            .find(|i| y >= i.top && y < i.top + i.height)
            .or_else(|| {
                if y < infos.first().map_or(0.0, |i| i.top) {
                    infos.first()
                } else {
                    infos.last()
                }
            })?;
        let rel = x - info.origin_x;
        let display_byte = byte_at_x(&info.glyphs, rel, info.display_text.len());
        let mut col = byte_to_char_in(&info.display_text, display_byte);
        if let Some((pa, pb)) = info.preedit_range
            && display_byte > pa
        {
            let pre_chars = byte_to_char_in(&info.display_text[..pb], pb)
                - byte_to_char_in(&info.display_text[..pa], pa);
            let inside = display_byte.min(pb);
            let inside_chars = byte_to_char_in(&info.display_text[..inside], inside)
                - byte_to_char_in(&info.display_text[..pa], pa);
            col = col.saturating_sub(inside_chars.min(pre_chars));
        }
        // `infos` come from the last drawn frame and can be
        // stale for a frame after a tab switch / layout change
        // (e.g. a drag that starts before the redraw lands):
        // the tab or its line may no longer exist. Bail out
        // instead of indexing — `line_content_range` panics on
        // an out-of-bounds line, and a panic inside winit's
        // mouse callback aborts the process.
        let tab = self.tabs.get(tab_idx)?;
        let buffer = tab.editor.buffer();
        if info.line_idx >= buffer.len_lines() {
            return None;
        }
        let content_len = buffer.line_content_range(info.line_idx).len();
        Some(info.line_start_char + (info.col_start + col).min(content_len))
    }

    /// Clicks/drags in the tab bar or text area. Handles tab switch,
    /// tab close (the × zone), single/double/triple-click selection,
    /// shift-extend, and Alt-click add-caret.
    /// Clicks in the find-bar rows: toggles and buttons act at once,
    /// field clicks focus the field and place its caret by x. The
    /// click is always consumed (the editor never sees it).
    /// Char index in the focused find-bar field for a physical
    /// x (mirrors the click caret math in on_bar_mouse_down).
    fn find_field_char_at(&self, x: f64) -> Option<usize> {
        let target = match self.find_bar.focus() {
            FindFocus::Find => BarClickTarget::FindField,
            FindFocus::Replace => BarClickTarget::ReplaceField,
        };
        let rect_x = self
            .bar_rects
            .iter()
            .find(|(t, ..)| *t == target)
            .map(|(_, rx, _, _, _)| *rx)?;
        let window_start = match self.find_bar.focus() {
            FindFocus::Find => self.find_window_start,
            FindFocus::Replace => self.replace_window_start,
        };
        let text_x = rect_x + self.padding() * 0.4;
        let offset = ((x as f32 - text_x) / self.char_width.max(1.0)).round();
        let caret = if offset <= 0.0 {
            window_start
        } else {
            window_start + offset as usize
        };
        let len = self.find_bar.focused_input().text().chars().count();
        Some(caret.min(len))
    }

    fn on_bar_mouse_down(&mut self, x: f64, y: f64) {
        self.preedit = None;
        self.drag_anchor = None;
        self.find_field_focused = true;
        let (xf, yf) = (x as f32, y as f32);
        let hit = self
            .bar_rects
            .iter()
            .find(|(_, rx, ry, rw, rh)| xf >= *rx && xf < rx + rw && yf >= *ry && yf < ry + rh)
            .map(|(target, rx, _, _, _)| (*target, *rx));
        let Some((target, rect_x)) = hit else {
            self.needs_redraw = true;
            return;
        };
        let action = self.find_bar.handle_click(target);
        if matches!(
            target,
            BarClickTarget::FindField | BarClickTarget::ReplaceField
        ) {
            let window_start = match self.find_bar.focus() {
                FindFocus::Find => self.find_window_start,
                FindFocus::Replace => self.replace_window_start,
            };
            let text_x = rect_x + self.padding() * 0.4;
            let offset = ((xf - text_x) / self.char_width.max(1.0)).round();
            let caret = if offset <= 0.0 {
                window_start
            } else {
                window_start + offset as usize
            };
            let len = self.find_bar.focused_input().text().chars().count();
            let caret = caret.min(len);
            self.find_bar.set_focused_caret(caret);
            self.find_drag_anchor = Some(caret);
        }
        self.execute_bar_action(action);
    }

    /// Clicks in the Find-in-Files panel: fields focus + place
    /// the caret by x, toggles/button act, result rows select and
    /// jump to the match (headers jump to the file's first match).
    /// Always consumed.
    fn on_ff_mouse_down(&mut self, x: f64, y: f64) {
        self.preedit = None;
        self.drag_anchor = None;
        let (xf, yf) = (x as f32, y as f32);
        let hit = self
            .ff_rects
            .iter()
            .find(|(_, rx, ry, rw, rh)| xf >= *rx && xf < rx + rw && yf >= *ry && yf < ry + rh)
            .map(|(target, rx, _, _, _)| (*target, *rx));
        if let Some((target, rect_x)) = hit {
            let action = self.find_files.handle_click(target);
            if matches!(
                target,
                FindFilesClick::FindField
                    | FindFilesClick::ReplaceField
                    | FindFilesClick::IncludeField
                    | FindFilesClick::ExcludeField
            ) {
                let window_start = match self.find_files.focus() {
                    FindFilesFocus::Find => self.ff_find_window_start,
                    FindFilesFocus::Replace => self.ff_replace_window_start,
                    FindFilesFocus::Include => self.ff_include_window_start,
                    FindFilesFocus::Exclude => self.ff_exclude_window_start,
                };
                let text_x = rect_x + self.padding() * 0.4;
                let offset = ((xf - text_x) / self.char_width.max(1.0)).round();
                let caret = if offset <= 0.0 {
                    window_start
                } else {
                    window_start + offset as usize
                };
                let len = self.find_files.focused_input().text().chars().count();
                self.find_files.set_focused_caret(caret.min(len));
            }
            self.execute_ff_action(action);
            return;
        }
        let row_hit = self
            .ff_row_rects
            .iter()
            .find(|(_, rx, ry, rw, rh)| xf >= *rx && xf < rx + rw && yf >= *ry && yf < ry + rh)
            .map(|(row, _, _, _, _)| row.clone());
        if let Some(row) = row_hit {
            let flat = match row {
                DisplayRow::Header { first_flat, .. } => first_flat,
                DisplayRow::Match { flat } => flat,
            };
            if self.find_files.select_flat(flat)
                && let Some(m) = self.find_files.results().flat_match(flat).cloned()
            {
                self.jump_to_file_match(&m);
            }
            return;
        }
        self.needs_redraw = true;
    }

    /// Clicks in the picker rows: a row click chooses it, an input
    /// click places the caret by x. Always consumed.
    fn on_picker_mouse_down(&mut self, x: f64, y: f64) {
        self.preedit = None;
        self.drag_anchor = None;
        let (xf, yf) = (x as f32, y as f32);
        let hit = self
            .picker_rects
            .iter()
            .find(|(_, rx, ry, rw, rh)| xf >= *rx && xf < rx + rw && yf >= *ry && yf < ry + rh)
            .map(|(hit, rx, _, _, _)| (*hit, *rx));
        match hit {
            Some((PickerHit::Row(idx), _)) => {
                self.picker.select(idx);
                // Cmd+click a definition/reference row: open it
                // side-by-side (other pane, split enabled).
                if self.modifiers.super_key() && self.picker.kind() == PickerKind::Intel {
                    self.accept_picker_side(idx, true);
                } else if self.modifiers.super_key() && self.picker.kind() == PickerKind::Goto {
                    self.accept_goto_side(idx);
                } else {
                    self.execute_picker_action(PickerAction::Accept(idx));
                }
            }
            Some((PickerHit::Input, rect_x)) => {
                let text_x = rect_x + self.padding() * 0.4;
                let offset = ((xf - text_x) / self.char_width.max(1.0)).round();
                let caret = if offset <= 0.0 {
                    self.picker_window_start
                } else {
                    self.picker_window_start + offset as usize
                };
                let len = self.picker.input().text().chars().count();
                self.picker.input_mut().set_caret(caret.min(len));
                self.needs_redraw = true;
            }
            None => {
                self.needs_redraw = true;
            }
        }
    }

    /// Middle-click on a tab closes it (Chrome/VS Code style),
    /// through the same dirty-confirmation path as the ×.
    fn on_tab_middle_click(&mut self) {
        if self.zen {
            return;
        }
        let (x, y) = self.mouse_pos;
        let tab_h = TAB_BAR_H * self.scale as f32;
        if (y as f32) >= tab_h {
            return;
        }
        for i in 0..self.tab_rects.len() {
            let (tx, tw) = self.tab_rects[i];
            if (x as f32) >= tx && (x as f32) < tx + tw {
                self.close_tab(i);
                return;
            }
        }
    }

    /// Right-press in the editor area: opens the context menu.
    /// A press inside the current selection keeps it; elsewhere
    /// the caret moves to the press point first.
    fn on_context_menu(&mut self, x: f64, y: f64) {
        if self.picker.is_open() || self.find_bar.is_open() || self.find_files.is_open() {
            return;
        }
        let Some((hit_pane, _hit_tab, hit)) = self.char_at_point_pane(x, y) else {
            return;
        };
        if self.focused_pane_id() != hit_pane {
            self.focus_pane_id(hit_pane);
        }
        let has_selection = {
            let editor = &mut self.active_tab_mut().editor;
            let inside = editor.primary_selection().is_some_and(|s| {
                let r = s.range();
                !s.is_caret() && hit >= r.start && hit < r.end
            });
            if !inside {
                editor.set_selection(Selection::caret(hit));
            }
            editor.primary_selection().is_some_and(|s| !s.is_caret())
        };
        self.drag_anchor = None;
        self.column_drag = None;
        let has_clipboard = !self.clipboard_text().is_empty();
        self.context_menu = Some(ContextMenu {
            x: x as f32,
            y: y as f32,
            rows: context_rows(has_selection, has_clipboard),
        });
        self.needs_redraw = true;
    }

    /// Runs a context-menu action on the active tab.
    fn execute_context_action(&mut self, action: ContextAction) {
        match action {
            ContextAction::Cut => {
                self.copy_selection();
                self.edit_active(|e| e.delete_selection());
            }
            ContextAction::Copy => self.copy_selection(),
            ContextAction::Paste => self.paste(),
            ContextAction::SelectAll => self.move_active(|e| e.select_all()),
        }
        self.needs_redraw = true;
    }

    fn on_mouse_down(&mut self, x: f64, y: f64) {
        // Any click ends a snippet field session.
        self.snippet_session = None;
        self.hover.hide();
        // Autocomplete row click accepts that candidate; any other
        // press closes the popup (no Esc-style suppression).
        if self.completion.is_open() {
            let hit = self.completion_rects.iter().find(|(_, rx, ry, rw, rh)| {
                (x as f32) >= *rx
                    && (x as f32) < rx + rw
                    && (y as f32) >= *ry
                    && (y as f32) < ry + rh
            });
            if let Some((idx, _, _, _, _)) = hit {
                let idx = *idx;
                self.accept_completion(idx);
                return;
            }
            self.completion.close();
        }
        // Context-menu row click executes; any other press
        // closes the menu and falls through to normal routing.
        if self.context_menu.is_some() {
            let (xf, yf) = (x as f32, y as f32);
            let hit = self
                .context_rects
                .iter()
                .find(|(_, _, rx, ry, rw, rh)| {
                    xf >= *rx && xf < rx + rw && yf >= *ry && yf < ry + rh
                })
                .map(|(action, enabled, ..)| (*action, *enabled));
            self.context_menu = None;
            if let Some((action, enabled)) = hit {
                if enabled {
                    self.execute_context_action(action);
                }
                self.needs_redraw = true;
                return;
            }
        }
        // Picker hitboxes win over every other region: the
        // bottom-anchored picker overlaps the sidebar and
        // minimap x-ranges, and its labels start at the left
        // edge. (Clicks missing every rect fall through to the
        // usual routing below.)
        if self.picker.is_open() {
            let (xf, yf) = (x as f32, y as f32);
            if self
                .picker_rects
                .iter()
                .any(|(_, rx, ry, rw, rh)| xf >= *rx && xf < rx + rw && yf >= *ry && yf < ry + rh)
            {
                self.on_picker_mouse_down(x, y);
                return;
            }
        }
        self.chord_tracker.clear();
        self.drag_tab = None;
        self.drag_pane = None;
        self.column_drag = None;
        self.minimap_drag = false;
        let tab_h = TAB_BAR_H * self.scale as f32;
        if !self.zen && (y as f32) < tab_h {
            self.find_field_focused = false;
            let cmd_click = self.modifiers.super_key();
            for i in 0..self.tab_rects.len() {
                let (tx, tw) = self.tab_rects[i];
                if (x as f32) >= tx && (x as f32) < tx + tw {
                    let close_zone = tx + tw - self.char_width * 1.6;
                    if self.tabs.len() > 1 && (x as f32) >= close_zone {
                        self.close_tab(i);
                    } else if cmd_click {
                        // Cmd+click tab: open it in the other pane
                        // (Tab Multi-Select lite); focus stays put.
                        self.open_tab_in_other_pane(i);
                    } else {
                        self.switch_tab(i);
                    }
                    return;
                }
            }
            return;
        }
        // Status-bar language name: opens the language picker.
        if let Some((lx, ly, lw, lh)) = self.status_language_rect {
            let (xf, yf) = (x as f32, y as f32);
            if xf >= lx && xf < lx + lw && yf >= ly && yf < ly + lh {
                self.open_language_picker();
                return;
            }
        }
        // Status-bar git branch: opens the branch picker.
        if let Some((bx, by, bw, bh)) = self.status_branch_rect {
            let (xf, yf) = (x as f32, y as f32);
            if xf >= bx && xf < bx + bw && yf >= by && yf < by + bh {
                self.open_git_branch_picker();
                return;
            }
        }
        // Status-bar encoding label: opens the Encoding picker.
        if let Some((ex, ey, ew, eh)) = self.status_encoding_rect {
            let (xf, yf) = (x as f32, y as f32);
            if xf >= ex && xf < ex + ew && yf >= ey && yf < ey + eh {
                self.open_encoding_picker();
                return;
            }
        }
        // Status-bar line-ending label: opens the LF/CRLF picker.
        if let Some((lx, ly, lw, lh)) = self.status_ending_rect {
            let (xf, yf) = (x as f32, y as f32);
            if xf >= lx && xf < lx + lw && yf >= ly && yf < ly + lh {
                self.open_line_ending_picker();
                return;
            }
        }
        // Sidebar divider: press starts a width drag (the
        // cursor turns into a column-resize grip here);
        // double-click resets to the default width.
        if self.sidebar.is_open() && !self.zen && self.sidebar_rect.is_some() {
            let sw = self.sidebar_width_phys();
            let (xf, yf) = (x as f32, y as f32);
            let hit = sw > 0.0
                && (xf - sw).abs() <= (5.0 * self.scale as f32).max(4.0)
                && yf >= self.text_top
                && yf < self.text_top + self.text_height;
            if hit {
                let now = Instant::now();
                let dbl = self.last_click.is_some_and(|(t, lx, ly)| {
                    now.duration_since(t).as_millis() < 500
                        && (lx - x).abs() < 6.0
                        && (ly - y).abs() < 6.0
                });
                self.last_click = Some((now, x, y));
                if dbl {
                    self.sidebar_width = SIDEBAR_W_LOGICAL;
                } else {
                    self.sidebar_drag = true;
                }
                self.needs_redraw = true;
                return;
            }
        }
        // Sidebar rows: directories toggle collapse; files
        // open as a preview on single click (clicking the
        // preview again or double-clicking makes it
        // permanent).
        if let Some((sx, sy, sw, sh)) = self.sidebar_rect {
            let (xf, yf) = (x as f32, y as f32);
            if xf >= sx && xf < sx + sw && yf >= sy && yf < sy + sh {
                let hit = self
                    .sidebar_rects
                    .iter()
                    .find(|(_, rx, ry, rw, rh)| {
                        xf >= *rx && xf < rx + rw && yf >= *ry && yf < ry + rh
                    })
                    .map(|(idx, _, _, _, _)| *idx);
                if let Some(idx) = hit {
                    self.find_field_focused = false;
                    let entry = self.sidebar_entries.get(idx).cloned();
                    if let Some(entry) = entry {
                        let now = Instant::now();
                        let is_double = self.last_click.is_some_and(|(t, lx, ly)| {
                            lx == x
                                && ly == y
                                && now.duration_since(t) < std::time::Duration::from_millis(500)
                        });
                        self.last_click = Some((now, x, y));
                        self.last_click_count = if is_double { 2 } else { 1 };
                        if entry.is_dir {
                            self.sidebar.toggle_collapsed(&entry.path);
                        } else if self.modifiers.super_key() {
                            self.open_file_in_other_pane(&entry.path);
                        } else if is_double {
                            self.open_permanent(&entry.path);
                        } else if let Some(tidx) = self.find_tab_for_path(&entry.path) {
                            if self.tabs[tidx].preview {
                                self.tabs[tidx].preview = false;
                            }
                            self.switch_tab(tidx);
                        } else {
                            self.open_preview(&entry.path);
                        }
                    }
                }
                self.needs_redraw = true;
                return;
            }
        }
        // Minimap strip: click/drag jumps the focused pane.
        if let Some((mx, my, mw, mh)) = self.minimap_rect {
            let (xf, yf) = (x as f32, y as f32);
            if xf >= mx && xf < mx + mw && yf >= my && yf < my + mh {
                self.minimap_drag = true;
                self.apply_minimap_point(yf);
                return;
            }
        }
        if let Some(console_top) = self.python_console_top()
            && (y as f32) >= console_top
        {
            self.on_py_console_mouse_down(x, y);
            return;
        }
        if self.prefs_open {
            self.on_prefs_mouse_down(x, y);
            return;
        }
        if self.find_files.is_open() && (y as f32) < self.text_top {
            self.on_ff_mouse_down(x, y);
            return;
        }
        if self.picker.is_open() && ((y as f32) < self.text_top || self.picker_at_bottom()) {
            self.on_picker_mouse_down(x, y);
            return;
        }
        if self.find_bar.is_open() && (y as f32) < self.text_top {
            self.on_bar_mouse_down(x, y);
            return;
        }
        // Fold gutter markers toggle folding.
        {
            let (xf, yf) = (x as f32, y as f32);
            let hit = self
                .fold_rects
                .iter()
                .find(|(_, _, rx, ry, rw, rh)| {
                    xf >= *rx && xf < rx + rw && yf >= *ry && yf < ry + rh
                })
                .map(|&(tab_idx, line, _, _, _, _)| (tab_idx, line));
            if let Some((tab_idx, line)) = hit {
                self.toggle_fold(tab_idx, line);
                return;
            }
        }
        let Some((hit_pane, hit_tab, hit)) = self.char_at_point_pane(x, y) else {
            return;
        };
        // Clicking an unfocused pane focuses it first (the
        // active tab mirrors the focused pane, so routing
        // below is unchanged).
        if self.focused_pane_id() != hit_pane {
            self.focus_pane_id(hit_pane);
        }
        // Clicking into the text returns keyboard focus to the
        // editor (the find bar may stay visible, unfocused).
        self.find_field_focused = false;
        // Cmd+click (or Ctrl+click) a word in the editor area =
        // Goto Definition (tab-bar Cmd+click keeps Phase 2 meaning).
        if self.modifiers.super_key() || self.modifiers.control_key() {
            self.goto_definition_at(hit_tab, hit, false);
            return;
        }
        self.drag_tab = Some(hit_tab);
        self.drag_pane = Some(hit_pane);
        // Click counting (winit does not provide it): same spot
        // within 500ms increments 1 -> 2 (word) -> 3 (line) -> cycles.
        let now = Instant::now();
        let count = match self.last_click {
            Some((t, lx, ly))
                if now.duration_since(t).as_millis() < 500
                    && (lx - x).abs() < 6.0
                    && (ly - y).abs() < 6.0 =>
            {
                (self.last_click_count % 3) + 1
            }
            _ => 1,
        };
        self.last_click = Some((now, x, y));
        self.last_click_count = count;

        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        let editor = &mut self.active_tab_mut().editor;
        if alt && count == 1 {
            let mut sels: Vec<Selection> = editor.selections().selections().to_vec();
            let new_idx = sels.len();
            sels.push(Selection::caret(hit));
            editor.set_selections(SelectionSet::from_selections_with_primary(sels, new_idx));
            self.drag_anchor = Some(hit);
            // Option+drag from here becomes a column selection
            // (live in CursorMoved); a plain Option+click with
            // no drag keeps the add-caret behaviour above.
            self.column_drag = Some((hit_tab, hit));
        } else if shift {
            let anchor = editor.primary_selection().map_or(hit, |s| s.anchor);
            editor.set_selection(Selection::new(anchor, hit));
            self.drag_anchor = Some(anchor);
        } else if count == 2 {
            let word = editor.buffer().word_range_at(hit);
            editor.set_selection(Selection::new(word.start, word.end));
            self.drag_anchor = Some(word.start);
        } else if count >= 3 {
            let buffer = editor.buffer();
            let line = buffer.char_to_line(hit);
            let range = buffer.line_content_range(line);
            editor.set_selection(Selection::new(range.start, range.end));
            self.drag_anchor = Some(range.start);
        } else {
            editor.set_selection(Selection::caret(hit));
            self.drag_anchor = Some(hit);
        }
        self.needs_redraw = true;
    }
}

/// Byte index in a line for an x offset relative to the line origin:
/// the boundary nearest to `rel_x` (glyph midpoint rule).
fn byte_at_x(bounds: &[GlyphBound], rel_x: f32, text_len_bytes: usize) -> usize {
    for b in bounds {
        if rel_x < b.x + b.w * 0.5 {
            return b.start_byte;
        }
    }
    bounds.last().map_or(text_len_bytes, |b| b.end_byte)
}

/// Lowercase letter for a physical A-Z key code, if any.
fn physical_letter(code: winit::keyboard::KeyCode) -> Option<char> {
    use winit::keyboard::KeyCode;
    Some(match code {
        KeyCode::KeyA => 'a',
        KeyCode::KeyB => 'b',
        KeyCode::KeyC => 'c',
        KeyCode::KeyD => 'd',
        KeyCode::KeyE => 'e',
        KeyCode::KeyF => 'f',
        KeyCode::KeyG => 'g',
        KeyCode::KeyH => 'h',
        KeyCode::KeyI => 'i',
        KeyCode::KeyJ => 'j',
        KeyCode::KeyK => 'k',
        KeyCode::KeyL => 'l',
        KeyCode::KeyM => 'm',
        KeyCode::KeyN => 'n',
        KeyCode::KeyO => 'o',
        KeyCode::KeyP => 'p',
        KeyCode::KeyQ => 'q',
        KeyCode::KeyR => 'r',
        KeyCode::KeyS => 's',
        KeyCode::KeyT => 't',
        KeyCode::KeyU => 'u',
        KeyCode::KeyV => 'v',
        KeyCode::KeyW => 'w',
        KeyCode::KeyX => 'x',
        KeyCode::KeyY => 'y',
        KeyCode::KeyZ => 'z',
        _ => return None,
    })
}

/// One action row in the editor-area context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextAction {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// A context-menu row: label, action, and whether it is
/// currently enabled (shown dimmed when not).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContextRow {
    label: &'static str,
    action: ContextAction,
    enabled: bool,
}

/// Builds the context-menu rows for the current selection /
/// clipboard state (pure, for testing).
fn context_rows(has_selection: bool, has_clipboard: bool) -> Vec<ContextRow> {
    vec![
        ContextRow {
            label: "Cut",
            action: ContextAction::Cut,
            enabled: has_selection,
        },
        ContextRow {
            label: "Copy",
            action: ContextAction::Copy,
            enabled: has_selection,
        },
        ContextRow {
            label: "Paste",
            action: ContextAction::Paste,
            enabled: has_clipboard,
        },
        ContextRow {
            label: "Select All",
            action: ContextAction::SelectAll,
            enabled: true,
        },
    ]
}

/// The selected slice of a line input (clipboard copy source
/// for overlay fields).
fn selected_text_of(input: &crate::overlay::LineInput) -> String {
    let sel = input.selection_range();
    input
        .text()
        .chars()
        .skip(sel.start)
        .take(sel.len())
        .collect()
}

/// Open context menu: anchor point (physical px, clamped at
/// draw time) plus its rows.
struct ContextMenu {
    x: f32,
    y: f32,
    rows: Vec<ContextRow>,
}

/// Outcome of a key press for the event loop.
enum KeyOutcome {
    Unhandled,
    Handled,
    Quit,
}

impl App {
    /// Movement/selection change (no text change): keep caret
    /// visible and schedule a redraw.
    fn move_active<F: FnOnce(&mut Editor)>(&mut self, f: F) {
        // Caret movement (arrows, jumps, mouse-set selections via
        // callers) closes the popup; typing reopens it through
        // `edit_active` -> `refresh_completion`. Movement also
        // ends any snippet field session (Esc/arrows cancel).
        self.snippet_session = None;
        self.completion.close();
        let editor = &mut self.active_tab_mut().editor;
        f(editor);
        self.ensure_caret_visible();
        self.sync_find_current();
        self.needs_redraw = true;
    }

    fn copy_selection(&mut self) {
        let editor = &self.active_tab().editor;
        let parts: Vec<String> = editor
            .selections()
            .selections()
            .iter()
            .filter(|s| !s.is_caret())
            .map(|s| editor.buffer().slice(s.range()))
            .collect();
        if parts.is_empty() {
            return;
        }
        let text = parts.join("\n");
        self.internal_clipboard = text.clone();
        if let Some(clipboard) = &mut self.clipboard {
            let _ = clipboard.set_text(text);
        }
    }

    /// Sets both clipboards (system + internal fallback).
    fn set_clipboard_text(&mut self, text: String) {
        self.internal_clipboard = text.clone();
        if let Some(clipboard) = &mut self.clipboard {
            let _ = clipboard.set_text(text);
        }
    }

    fn clipboard_text(&mut self) -> String {
        self.clipboard
            .as_mut()
            .and_then(|c| c.get_text().ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.internal_clipboard.clone())
    }

    /// Closes the completion popup and suppresses it for the
    /// current buffer revision. Used after paste-like inserts:
    /// auto-opening completion at the end of pasted text puts the
    /// popup over the lines above the caret, where clicks accept
    /// candidates instead of placing the caret — the user is
    /// trapped typing at the document end.
    fn suppress_completion(&mut self) {
        self.completion.close();
        if !self.tabs.is_empty() {
            let idx = self.active_idx().min(self.tabs.len() - 1);
            self.completion_blocked_revision = Some(self.tabs[idx].editor.revision());
        }
    }

    fn paste(&mut self) {
        let text = self.clipboard_text();
        if !text.is_empty() {
            self.edit_active(|e| e.insert(&text));
            self.suppress_completion();
        }
    }

    /// Enter: newline plus the current line's indent (plus one extra
    /// unit after a line ending in an opening bracket or `:`).
    /// Effective `(tab_size, translate_to_spaces)` for a tab:
    /// per-language `syntax_settings` override first, then
    /// buffer-detected indentation (when enabled), then the
    /// global settings.
    fn effective_indent(&self, tab: &Tab) -> (u32, bool) {
        let name = crate::goto::language_name(tab.language);
        if let Some(setting) = self
            .syntax_indent
            .iter()
            .find(|s| s.language.eq_ignore_ascii_case(name))
        {
            return (
                setting.tab_size.unwrap_or(self.tab_size),
                setting
                    .translate_tabs_to_spaces
                    .unwrap_or(self.translate_tabs_to_spaces),
            );
        }
        if self.detect_indentation
            && let Some(detected) = detect_indent(&tab.editor)
        {
            return detected;
        }
        (self.tab_size, self.translate_tabs_to_spaces)
    }

    /// The indent unit string for a tab (spaces of the effective
    /// tab size, or a single tab character).
    fn indent_unit_for(&self, tab: &Tab) -> String {
        let (size, spaces) = self.effective_indent(tab);
        if spaces {
            " ".repeat(size.max(1) as usize)
        } else {
            "\t".to_string()
        }
    }

    fn insert_enter(&mut self) {
        let unit = self.indent_unit_for(self.active_tab());
        let (indent, extra) = {
            let editor = &self.active_tab().editor;
            let head = editor.primary_selection().map_or(0, |s| s.head);
            let (line, _) = editor.buffer().char_to_line_col(head);
            let content = editor.buffer().line_content(line);
            let indent: String = content
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            let extra = if content.trim_end().ends_with(['{', '(', '[', ':']) {
                unit
            } else {
                String::new()
            };
            (indent, extra)
        };
        let text = format!("\n{indent}{extra}");
        self.edit_active(|e| e.insert(&text));
    }

    /// Indents lines touched by the selections, or inserts one indent
    /// unit at carets.
    fn indent_selection(&mut self) {
        let unit = self.indent_unit_for(self.active_tab());
        let editor = &self.active_tab().editor;
        let all_carets = editor
            .selections()
            .selections()
            .iter()
            .all(|s| s.is_caret());
        if all_carets {
            self.edit_active(|e| e.insert(unit.as_str()));
            return;
        }
        let lines = touched_lines(editor);
        let edits: Vec<(std::ops::Range<usize>, String)> = lines
            .iter()
            .map(|&line| {
                let at = editor.buffer().line_to_char(line);
                (at..at, unit.to_string())
            })
            .collect();
        self.edit_active(|e| e.apply_edits(edits, None));
    }

    /// Removes up to one indent unit from lines touched by the
    /// selections.
    fn dedent_selection(&mut self) {
        let (tab_size, _) = self.effective_indent(self.active_tab());
        let editor = &self.active_tab().editor;
        let lines = touched_lines(editor);
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for line in lines {
            let content = editor.buffer().line_content(line);
            let remove = if content.starts_with('\t') {
                1
            } else {
                content
                    .chars()
                    .take_while(|c| *c == ' ')
                    .take(tab_size.max(1) as usize)
                    .count()
            };
            if remove > 0 {
                let at = editor.buffer().line_to_char(line);
                edits.push((at..at + remove, String::new()));
            }
        }
        if !edits.is_empty() {
            self.edit_active(|e| e.apply_edits(edits, None));
        }
    }

    /// Maps a winit key event to the GUI-free [`KeyChord`] the overlay
    /// logic consumes. With Cmd/Alt/Ctrl held, letters come from the
    /// physical key so macOS Option-layer characters (Opt+C = "ç")
    /// cannot disguise the intended letter.
    /// (Named keys map via the free fn `key_kind_for_named`.)
    fn key_chord(&self, event: &winit::event::KeyEvent) -> KeyChord {
        let mut chord = KeyChord {
            cmd: self.modifiers.super_key(),
            alt: self.modifiers.alt_key(),
            shift: self.modifiers.shift_key(),
            ctrl: self.modifiers.control_key(),
            key: KeyKind::Other,
        };
        // Cmd+Alt+Backslash (split toggle): macOS Option-layer may
        // disguise the logical character, so map from the physical
        // key when Cmd+Alt are held. Plain `\` typing is untouched.
        if chord.cmd && chord.alt {
            let is_backslash = matches!(
                event.physical_key,
                winit::keyboard::PhysicalKey::Code(winit::keyboard::KeyCode::Backslash)
            );
            if is_backslash {
                chord.key = KeyKind::Backslash;
                return chord;
            }
        }
        chord.key = match &event.logical_key {
            Key::Character(text) => {
                let mut c = text.chars().next().unwrap_or('\0');
                if chord.cmd || chord.alt || chord.ctrl {
                    let physical = match event.physical_key {
                        winit::keyboard::PhysicalKey::Code(code) => physical_letter(code),
                        _ => None,
                    };
                    c = physical.unwrap_or_else(|| c.to_ascii_lowercase());
                }
                KeyKind::Character(c)
            }
            Key::Named(named) => key_kind_for_named(named),
            _ => KeyKind::Other,
        };
        chord
    }

    /// Arms the chord guard with this press's physical key (used
    /// when the press opens the picker via a chord, Phase 5).
    fn arm_chord_guard(&mut self, event: &winit::event::KeyEvent) {
        if let winit::keyboard::PhysicalKey::Code(code) = event.physical_key {
            self.chord_guard.arm(code);
        }
    }

    /// Handles one key press. Named keys and shortcuts first; plain
    /// text insertion last (suppressed under Cmd/Ctrl and while an
    /// IME preedit is composing — commits arrive via `Ime::Commit`).
    fn on_key(&mut self, event: &winit::event::KeyEvent) -> KeyOutcome {
        // Any key hides the hover popup and clears the notice
        // (actions below may set a fresh one).
        self.hover.hide();
        self.notice = None;
        // A guard left over from a picker that has since closed
        // (its opening key's release missed) must not suppress
        // fresh typing.
        if !self.picker.is_open() {
            self.chord_guard.clear();
        }
        let chord = self.key_chord(event);
        // User key bindings (keybindings.json) dispatch through
        // the commands registry BEFORE the built-in editor
        // shortcuts below, so a remap always wins. Scoped to
        // editor focus (no text overlay, no IME preedit) so the
        // find/picker fields keep their own keys, and the lookup
        // itself refuses plain typing chords.
        if !self.overlay_open()
            && self.preedit.is_none()
            && let Some(action) = self.keybindings.lookup(&chord)
        {
            self.dispatch_command(action);
            return KeyOutcome::Handled;
        }
        // Cmd+Shift+M toggles macro recording (start when idle,
        // stop + persist when recording; ignored during playback).
        // Checked after user keybindings, so a keybindings.json
        // remap of the same chord wins. Cmd+Q stays quit.
        if chord.cmd
            && chord.shift
            && !chord.alt
            && !chord.ctrl
            && matches!(chord.key, KeyKind::Character('m'))
        {
            if !self.macro_playing {
                self.toggle_macro_recording();
            }
            return KeyOutcome::Handled;
        }
        // Shift+F11 toggles Distraction-Free (Zen) from any
        // overlay state; checked after user keybindings so a
        // keybindings.json remap of the same chord wins. Esc
        // exits Zen in the editor Escape path below (overlays
        // and the completion popup keep their own Esc first).
        if chord.shift && !chord.cmd && !chord.alt && !chord.ctrl && chord.key == KeyKind::F11 {
            self.toggle_zen();
            return KeyOutcome::Handled;
        }
        // Cmd+Shift+F toggles Find in Files from any overlay state
        // (the panel's own Esc/`Cmd+Shift+F` close lives in its
        // handle_key below; this covers picker/find-bar focus).
        if chord.cmd
            && chord.shift
            && !chord.alt
            && !chord.ctrl
            && matches!(chord.key, KeyKind::Character('f'))
        {
            if self.find_files.is_open() {
                self.find_files.close();
                self.needs_redraw = true;
            } else {
                self.open_find_files(false);
            }
            return KeyOutcome::Handled;
        }
        // Preferences (Cmd+,), font zoom (Cmd++/Cmd+-/Cmd+0), and
        // quality-of-life editor chords (join/select/delete line,
        // insert line above/below, add cursor above/below, tab
        // cycling Ctrl+Tab, Cmd+1..9 focus): checked like
        // Cmd+Shift+F above (after user keybindings, from any
        // overlay state) and dispatched through the command
        // registry so palette/keybindings/macros share them.
        // Cmd+1..9 focus a tab directly (no palette command).
        if chord.cmd && !chord.alt && !chord.ctrl {
            match chord.key {
                KeyKind::Character(',') if !chord.shift => {
                    self.dispatch_command(CommandAction::Preferences);
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('+') | KeyKind::Character('=') => {
                    self.dispatch_command(CommandAction::ZoomIn);
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('-') | KeyKind::Character('_') => {
                    self.dispatch_command(CommandAction::ZoomOut);
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('0') if !chord.shift => {
                    self.dispatch_command(CommandAction::ZoomReset);
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('o') if !chord.shift => {
                    self.dispatch_command(CommandAction::OpenFile);
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('j') if !chord.shift => {
                    self.dispatch_command(CommandAction::JoinLines);
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('l') if !chord.shift => {
                    self.dispatch_command(CommandAction::SelectLine);
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('k') if chord.shift => {
                    self.dispatch_command(CommandAction::DeleteLine);
                    return KeyOutcome::Handled;
                }
                KeyKind::Character(d) if !chord.shift && ('1'..='9').contains(&d) => {
                    let idx = (d as usize).saturating_sub('1' as usize);
                    if idx < self.tabs.len() {
                        self.switch_tab(idx);
                    }
                    return KeyOutcome::Handled;
                }
                _ => {}
            }
        }
        if chord.cmd && chord.alt && !chord.ctrl && !chord.shift {
            match chord.key {
                KeyKind::ArrowUp => {
                    self.dispatch_command(CommandAction::AddCursorAbove);
                    return KeyOutcome::Handled;
                }
                KeyKind::ArrowDown => {
                    self.dispatch_command(CommandAction::AddCursorBelow);
                    return KeyOutcome::Handled;
                }
                _ => {}
            }
        }
        if chord.ctrl && !chord.cmd && !chord.alt && chord.key == KeyKind::Tab {
            if chord.shift {
                self.dispatch_command(CommandAction::PrevTab);
            } else {
                self.dispatch_command(CommandAction::NextTab);
            }
            return KeyOutcome::Handled;
        }
        if chord.key == KeyKind::Enter && chord.shift && !chord.alt {
            if chord.cmd && !chord.ctrl {
                self.dispatch_command(CommandAction::InsertLineBelow);
                return KeyOutcome::Handled;
            }
            if chord.ctrl && !chord.cmd {
                self.dispatch_command(CommandAction::InsertLineAbove);
                return KeyOutcome::Handled;
            }
        }
        // Cmd+T (new tab), Cmd+N (new window), Cmd+Shift+S (save as)
        // and Ctrl+S (save alias): winit fallback for the File-menu
        // accelerators (macOS menus normally consume these chords
        // before winit sees them, and dispatch through the menu ids
        // instead). Checked after user keybindings, from any overlay
        // state, like Cmd+Shift+F above; the dispatched actions
        // clear overlays themselves where needed. Ctrl+S is an alias
        // only — Cmd+S stays the primary/menu save chord.
        if chord.cmd && !chord.alt && !chord.ctrl && !chord.shift {
            match chord.key {
                KeyKind::Character('t') => {
                    self.dispatch_command(CommandAction::NewTab);
                    return KeyOutcome::Handled;
                }
                KeyKind::Character('n') => {
                    self.dispatch_command(CommandAction::NewWindow);
                    return KeyOutcome::Handled;
                }
                _ => {}
            }
        }
        if chord.cmd
            && chord.shift
            && !chord.alt
            && !chord.ctrl
            && matches!(chord.key, KeyKind::Character('s'))
        {
            self.dispatch_command(CommandAction::SaveAs);
            return KeyOutcome::Handled;
        }
        if chord.ctrl
            && !chord.cmd
            && !chord.alt
            && !chord.shift
            && matches!(chord.key, KeyKind::Character('s'))
        {
            self.dispatch_command(CommandAction::Save);
            return KeyOutcome::Handled;
        }
        // Autocomplete popup keys (editor focus only — no overlay,
        // popup computed for the active tab, plain keys only):
        // Up/Down move, Enter/Tab accept, Esc dismiss+suppress,
        // F12 definition peek. Everything else falls through to
        // the normal editor paths below (typing refreshes via
        // `edit_active`; caret moves close via `move_active`).
        if !self.overlay_open()
            && self.preedit.is_none()
            && self.completion.is_open()
            && self.completion.tab()
                == Some(self.active_idx().min(self.tabs.len().saturating_sub(1)))
            && !chord.cmd
            && !chord.alt
            && !chord.ctrl
        {
            match chord.key {
                KeyKind::ArrowUp if !chord.shift => {
                    self.completion.move_up();
                    self.needs_redraw = true;
                    return KeyOutcome::Handled;
                }
                KeyKind::ArrowDown if !chord.shift => {
                    self.completion.move_down();
                    self.needs_redraw = true;
                    return KeyOutcome::Handled;
                }
                KeyKind::Enter | KeyKind::Tab if !chord.shift => {
                    let idx = self.completion.selected_index();
                    self.accept_completion(idx);
                    return KeyOutcome::Handled;
                }
                KeyKind::Escape if !chord.shift => {
                    self.completion.dismiss();
                    self.needs_redraw = true;
                    return KeyOutcome::Handled;
                }
                KeyKind::F12 if !chord.shift => {
                    self.completion_definition_peek();
                    return KeyOutcome::Handled;
                }
                _ => {}
            }
        }
        // Phase 5 chord-leak guard: while the physical key that
        // opened the picker is still held, plain character presses
        // belong to that chord (key repeats / entangled synthetic
        // events) and must not land in the picker filter. Named
        // keys and Cmd/Alt/Ctrl chords are unaffected; genuine
        // typing resumes once the opening key is released (the
        // guard clears on its release in `window_event`).
        if self.picker.is_open()
            && !chord.cmd
            && !chord.alt
            && !chord.ctrl
            && matches!(chord.key, KeyKind::Character(_))
            && self.chord_guard.suppresses_press(&event.physical_key)
        {
            return KeyOutcome::Handled;
        }
        // With keyboard focus back in the editor (find bar
        // still visible), Esc closes the bar instead of
        // clearing the editor selection.
        if self.find_bar.is_open()
            && !self.find_field_focused
            && !chord.cmd
            && !chord.alt
            && !chord.ctrl
            && chord.key == KeyKind::Escape
        {
            self.find_bar.close();
            self.needs_redraw = true;
            return KeyOutcome::Handled;
        }
        // The preferences panel owns the keyboard while open
        // (Up/Down rows, Left/Right/Enter change, Esc closes).
        if self.prefs_open {
            return self.on_prefs_key(&chord);
        }
        if self.picker.is_open() {
            // Clipboard commands act on the picker input, not the
            // text (mirrors the find-bar scoping).
            if chord.cmd && !chord.alt && !chord.ctrl {
                match chord.key {
                    KeyKind::Character('v') => {
                        let text = self.clipboard_text();
                        if self.picker.insert_text(&text) {
                            self.refresh_picker();
                        }
                        self.needs_redraw = true;
                        return KeyOutcome::Handled;
                    }
                    KeyKind::Character('c') | KeyKind::Character('x') => {
                        let cut = chord.key == KeyKind::Character('x');
                        let input = self.picker.input().clone();
                        let sel = input.selection_range();
                        let text: String = input
                            .text()
                            .chars()
                            .skip(sel.start)
                            .take(sel.len())
                            .collect();
                        if !text.is_empty() {
                            self.internal_clipboard = text.clone();
                            if let Some(clipboard) = &mut self.clipboard {
                                let _ = clipboard.set_text(text);
                            }
                        }
                        if cut && self.picker.insert_text("") {
                            self.refresh_picker();
                        }
                        self.needs_redraw = true;
                        return KeyOutcome::Handled;
                    }
                    _ => {}
                }
            }
            // The picker takes the key unless it explicitly hands
            // it back (editor commands like Cmd+Z / Cmd+S).
            match self.picker.handle_key(&chord) {
                PickerAction::Unhandled => {}
                action => {
                    self.execute_picker_action(action);
                    return KeyOutcome::Handled;
                }
            }
        } else if self.find_files.is_open() {
            // Clipboard commands act on the focused panel field.
            if chord.cmd && !chord.alt && !chord.ctrl {
                match chord.key {
                    KeyKind::Character('v') => {
                        let text = self.clipboard_text();
                        if self.find_files.insert_focused_text(&text)
                            && self.find_files.focus() != FindFilesFocus::Replace
                        {
                            self.refresh_find_files_search();
                        }
                        self.needs_redraw = true;
                        return KeyOutcome::Handled;
                    }
                    KeyKind::Character('c') | KeyKind::Character('x') => {
                        let cut = chord.key == KeyKind::Character('x');
                        let input = self.find_files.focused_input();
                        let sel = input.selection_range();
                        let text: String = input
                            .text()
                            .chars()
                            .skip(sel.start)
                            .take(sel.len())
                            .collect();
                        if !text.is_empty() {
                            self.internal_clipboard = text.clone();
                            if let Some(clipboard) = &mut self.clipboard {
                                let _ = clipboard.set_text(text);
                            }
                        }
                        if cut
                            && self.find_files.insert_focused_text("")
                            && self.find_files.focus() != FindFilesFocus::Replace
                        {
                            self.refresh_find_files_search();
                        }
                        self.needs_redraw = true;
                        return KeyOutcome::Handled;
                    }
                    _ => {}
                }
            }
            // The panel takes the key unless it explicitly hands
            // it back (editor commands like Cmd+Z / Cmd+S).
            match self.find_files.handle_key(&chord) {
                FindFilesAction::Unhandled => {}
                action => {
                    self.execute_ff_action(action);
                    return KeyOutcome::Handled;
                }
            }
        } else if self.find_bar.is_open() && self.find_field_focused {
            // Clipboard commands act on the focused field, not the text.
            if chord.cmd && !chord.alt && !chord.ctrl {
                match chord.key {
                    KeyKind::Character('v') => {
                        let text = self.clipboard_text();
                        if self.find_bar.insert_focused_text(&text) {
                            self.refresh_find_matches();
                        }
                        self.needs_redraw = true;
                        return KeyOutcome::Handled;
                    }
                    KeyKind::Character('c') | KeyKind::Character('x') => {
                        let cut = chord.key == KeyKind::Character('x');
                        let input = self.find_bar.focused_input();
                        let sel = input.selection_range();
                        let text: String = input
                            .text()
                            .chars()
                            .skip(sel.start)
                            .take(sel.len())
                            .collect();
                        if !text.is_empty() {
                            self.internal_clipboard = text.clone();
                            if let Some(clipboard) = &mut self.clipboard {
                                let _ = clipboard.set_text(text);
                            }
                        }
                        if cut && self.find_bar.insert_focused_text("") {
                            self.refresh_find_matches();
                        }
                        self.needs_redraw = true;
                        return KeyOutcome::Handled;
                    }
                    _ => {}
                }
            }
            // The bar takes the key unless it explicitly hands it back
            // (editor commands like Cmd+Z / Cmd+S, text-area arrows).
            match self.find_bar.handle_key(&chord) {
                OverlayAction::Unhandled => {}
                action => {
                    self.execute_bar_action(action);
                    return KeyOutcome::Handled;
                }
            }
        } else if self.python_console_open() {
            // The console panel owns the keyboard while open
            // (Enter evaluates, Esc closes — see the helper).
            return self.on_python_console_key(&chord);
        } else {
            // Ctrl+G = goto line (opens Goto Anything at ':').
            if chord.ctrl
                && !chord.cmd
                && !chord.alt
                && matches!(chord.key, KeyKind::Character('g'))
            {
                self.arm_chord_guard(event);
                self.open_goto_picker(":");
                return KeyOutcome::Handled;
            }
            // Ctrl+Shift+R = Goto Symbol in Project (index-backed '@').
            if chord.ctrl
                && chord.shift
                && !chord.cmd
                && !chord.alt
                && matches!(chord.key, KeyKind::Character('r'))
            {
                self.arm_chord_guard(event);
                self.open_goto_picker("@");
                return KeyOutcome::Handled;
            }
            match self.chord_tracker.on_editor_key(&chord) {
                ChordStep::Pending => return KeyOutcome::Handled,
                ChordStep::SkipOccurrence => {
                    self.move_active(|e| {
                        crate::overlay::skip_occurrence(e);
                    });
                    return KeyOutcome::Handled;
                }
                ChordStep::ToggleSidebar => {
                    self.toggle_sidebar();
                    return KeyOutcome::Handled;
                }
                ChordStep::Normal => {}
            }
            // Cmd+Alt+Backslash = toggle the vertical split.
            if is_split_toggle_chord(&chord) {
                self.toggle_split();
                return KeyOutcome::Handled;
            }
            if chord.cmd && !chord.ctrl {
                match (chord.alt, chord.shift, chord.key) {
                    (false, false, KeyKind::Character('f')) => {
                        self.open_find_bar(false);
                        return KeyOutcome::Handled;
                    }
                    (true, false, KeyKind::Character('f')) => {
                        self.open_find_bar(true);
                        return KeyOutcome::Handled;
                    }
                    (false, true, KeyKind::Character('f')) => {
                        self.open_find_files(false);
                        return KeyOutcome::Handled;
                    }
                    (false, false, KeyKind::Character('d')) => {
                        self.move_active(|e| {
                            crate::overlay::add_next_occurrence(e);
                        });
                        return KeyOutcome::Handled;
                    }
                    (false, true, KeyKind::Character('l')) => {
                        self.move_active(|e| {
                            crate::overlay::split_selections_into_lines(e);
                        });
                        return KeyOutcome::Handled;
                    }
                    (false, false, KeyKind::Character('p')) => {
                        self.arm_chord_guard(event);
                        self.open_goto_picker("");
                        return KeyOutcome::Handled;
                    }
                    (false, true, KeyKind::Character('p')) => {
                        self.arm_chord_guard(event);
                        self.open_palette_picker();
                        return KeyOutcome::Handled;
                    }
                    (false, false, KeyKind::Character('r')) => {
                        self.arm_chord_guard(event);
                        self.open_goto_picker("@");
                        return KeyOutcome::Handled;
                    }
                    (false, false, KeyKind::Character('g')) => {
                        self.arm_chord_guard(event);
                        self.open_goto_picker(":");
                        return KeyOutcome::Handled;
                    }
                    _ => {}
                }
            }
        }
        // F12 = Goto Definition, Shift+F12 = Goto References
        // (also reached when a picker/bar handed the key back).
        if chord.key == KeyKind::F12 && !chord.cmd && !chord.alt && !chord.ctrl {
            if chord.shift {
                self.goto_references_at_caret();
            } else {
                self.goto_definition_at_caret(false);
            }
            return KeyOutcome::Handled;
        }
        let cmd = self.modifiers.super_key();
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();

        if let Key::Character(text) = &event.logical_key {
            if cmd {
                match text.to_lowercase().as_str() {
                    "z" if shift => {
                        self.edit_active(|e| e.redo());
                        return KeyOutcome::Handled;
                    }
                    "z" => {
                        self.edit_active(|e| e.undo());
                        return KeyOutcome::Handled;
                    }
                    "y" => {
                        self.edit_active(|e| e.redo());
                        return KeyOutcome::Handled;
                    }
                    "a" => {
                        self.move_active(|e| e.select_all());
                        return KeyOutcome::Handled;
                    }
                    "s" => {
                        self.save_active();
                        return KeyOutcome::Handled;
                    }
                    "c" => {
                        self.copy_selection();
                        return KeyOutcome::Handled;
                    }
                    "x" => {
                        self.copy_selection();
                        self.edit_active(|e| e.delete_selection());
                        return KeyOutcome::Handled;
                    }
                    "v" => {
                        self.paste();
                        return KeyOutcome::Handled;
                    }
                    "w" => {
                        let idx = self.active_idx();
                        self.close_tab(idx);
                        return KeyOutcome::Handled;
                    }
                    "q" => return KeyOutcome::Quit,
                    "/" => {
                        if let Some(tokens) = comment_tokens(self.active_tab().language) {
                            self.edit_active(|e| e.toggle_comment(&tokens));
                        }
                        return KeyOutcome::Handled;
                    }
                    "d" if shift => {
                        self.edit_active(|e| e.duplicate_lines());
                        return KeyOutcome::Handled;
                    }
                    _ => return KeyOutcome::Handled,
                }
            }
            if ctrl {
                match text.to_lowercase().as_str() {
                    "a" => self.move_active(|e| e.move_to_line_start(shift)),
                    "e" => self.move_active(|e| e.move_to_line_end(shift)),
                    "k" => {
                        self.edit_active(|e| e.delete_to_line_end());
                    }
                    "u" => {
                        self.edit_active(|e| e.delete_to_line_start());
                    }
                    "w" => {
                        self.edit_active(|e| e.delete_word_backward());
                    }
                    // Ctrl+S = save alias (also handled earlier in
                    // on_key, from any overlay state).
                    "s" => {
                        self.save_active();
                    }
                    _ => {}
                }
                return KeyOutcome::Handled;
            }
        }

        if let Key::Named(named) = &event.logical_key
            && should_handle_named_key(named)
        {
            let page = {
                let visible = (self.text_height / self.line_height().max(1.0)) as i32;
                visible.max(1)
            };
            match named {
                NamedKey::ArrowLeft if alt => self.move_active(|e| e.move_word_left(shift)),
                NamedKey::ArrowRight if alt => self.move_active(|e| e.move_word_right(shift)),
                NamedKey::ArrowLeft if cmd => self.move_active(|e| e.move_to_line_start(shift)),
                NamedKey::ArrowRight if cmd => self.move_active(|e| e.move_to_line_end(shift)),
                NamedKey::ArrowLeft => self.move_active(|e| e.move_left(shift)),
                NamedKey::ArrowRight => self.move_active(|e| e.move_right(shift)),
                NamedKey::ArrowUp if cmd => self.move_active(|e| e.move_to_document_start(shift)),
                NamedKey::ArrowDown if cmd => self.move_active(|e| e.move_to_document_end(shift)),
                NamedKey::ArrowUp if alt => {
                    self.edit_active(|e| e.move_lines_up());
                }
                NamedKey::ArrowDown if alt => {
                    self.edit_active(|e| e.move_lines_down());
                }
                NamedKey::ArrowUp => self.move_active(|e| e.move_line_up(shift)),
                NamedKey::ArrowDown => self.move_active(|e| e.move_line_down(shift)),
                NamedKey::PageUp => {
                    self.move_active(|e| e.move_selections(Movement::Lines(-page), shift))
                }
                NamedKey::PageDown => {
                    self.move_active(|e| e.move_selections(Movement::Lines(page), shift))
                }
                NamedKey::Home => self.move_active(|e| e.move_to_smart_home(shift)),
                NamedKey::End => self.move_active(|e| e.move_to_line_end(shift)),
                NamedKey::Backspace if alt => {
                    self.edit_active(|e| e.delete_word_backward());
                }
                NamedKey::Backspace if cmd => {
                    self.edit_active(|e| e.delete_to_line_start());
                }
                NamedKey::Backspace => {
                    self.edit_active(|e| e.delete_backward());
                }
                NamedKey::Delete if alt => {
                    self.edit_active(|e| e.delete_word_forward());
                }
                NamedKey::Delete if cmd => {
                    self.edit_active(|e| e.delete_to_line_end());
                }
                NamedKey::Delete => {
                    self.edit_active(|e| e.delete_forward());
                }
                NamedKey::Enter => self.insert_enter(),
                NamedKey::Tab if shift => {
                    self.snippet_session = None;
                    self.dedent_selection();
                }
                // Tab expands a snippet trigger / cycles snippet
                // fields when applicable; otherwise the Phase 1-3
                // indent behaviour below.
                NamedKey::Tab => {
                    if !self.snippet_tab() {
                        self.indent_selection();
                    }
                }
                NamedKey::Escape => {
                    self.preedit = None;
                    if self.zen {
                        self.toggle_zen();
                    } else {
                        self.move_active(|e| {
                            if let Some(sel) = e.primary_selection() {
                                e.set_selection(Selection::caret(sel.head));
                            }
                        });
                    }
                }
                _ => return KeyOutcome::Unhandled,
            }
            return KeyOutcome::Handled;
        }

        if self.preedit.is_some() {
            return KeyOutcome::Handled;
        }
        if self.find_bar.is_open()
            || self.picker.is_open()
            || self.find_files.is_open()
            || self.python_console_open()
        {
            // The bar/picker/panel/console owns typing while open; never leak
            // field-bound characters (e.g. Alt+letter) into the editor.
            return KeyOutcome::Handled;
        }
        if let Some(text) = &event.text {
            let text = text.as_str();
            if !text.is_empty() && !text.chars().any(char::is_control) {
                self.edit_active(|e| e.insert(text));
                return KeyOutcome::Handled;
            }
        }
        KeyOutcome::Unhandled
    }
}

/// The single char-range edit that turns `old` into `new`
/// (common prefix/suffix trimmed): the replaced range in `old`
/// plus the inserted char count. Used to keep snippet tab-stop
/// ranges in sync with arbitrary buffer edits.
fn text_diff_edit(old: &str, new: &str) -> (std::ops::Range<usize>, usize) {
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
    (
        prefix..old_chars.len() - suffix,
        new_chars.len() - prefix - suffix,
    )
}

/// Lines touched by any selection (a selection ending exactly at a
/// line start does not touch that last line, Sublime-style).
fn touched_lines(editor: &Editor) -> Vec<usize> {
    let buffer = editor.buffer();
    let mut lines: Vec<usize> = Vec::new();
    for sel in editor.selections().selections() {
        let start_line = buffer.char_to_line(sel.start());
        let mut end_line = buffer.char_to_line(sel.end());
        if sel.end() > sel.start() && buffer.char_to_line_col(sel.end()).1 == 0 {
            end_line = end_line.saturating_sub(1);
        }
        for line in start_line..=end_line {
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    lines.sort_unstable();
    lines
}

/// Maps a winit named (non-character) key to the GUI-free
/// [`KeyKind`] the overlay logic consumes. Space maps to
/// `Character(' ')`: winit reports the spacebar as
/// `NamedKey::Space`, not `Key::Character`, and treating it as a
/// character is what lets overlay text fields (find bar, picker,
/// ...) insert it.
fn key_kind_for_named(named: &NamedKey) -> KeyKind {
    match named {
        NamedKey::Enter => KeyKind::Enter,
        NamedKey::Escape => KeyKind::Escape,
        NamedKey::Backspace => KeyKind::Backspace,
        NamedKey::Delete => KeyKind::Delete,
        NamedKey::ArrowLeft => KeyKind::ArrowLeft,
        NamedKey::ArrowRight => KeyKind::ArrowRight,
        NamedKey::ArrowUp => KeyKind::ArrowUp,
        NamedKey::ArrowDown => KeyKind::ArrowDown,
        NamedKey::Home => KeyKind::Home,
        NamedKey::End => KeyKind::End,
        NamedKey::Tab => KeyKind::Tab,
        NamedKey::Space => KeyKind::Character(' '),
        NamedKey::F12 => KeyKind::F12,
        NamedKey::F11 => KeyKind::F11,
        _ => KeyKind::Other,
    }
}

/// Whether the editor's named-key match should handle `named`.
/// Space is excluded: it carries text (`" "`) and must fall
/// through to the plain-text insertion path below that match —
/// entering the match at all returns Unhandled for unhandled
/// named keys, which previously swallowed every spacebar press
/// in the editor (letters are `Key::Character` and never enter
/// the match, which is why only space was broken).
fn should_handle_named_key(named: &NamedKey) -> bool {
    !matches!(named, NamedKey::Space)
}

/// Line-level diff: indices of lines in `a`/`b` not matched by
/// the other side (longest-common-subsequence alignment). Falls
/// back to a multiset comparison when the DP table would be
/// huge (both files very large).
fn diff_changed_lines(
    a: &[&str],
    b: &[&str],
) -> (
    std::collections::BTreeSet<usize>,
    std::collections::BTreeSet<usize>,
) {
    let cap_ok = (a.len() + 1).saturating_mul(b.len() + 1) <= 4_000_000;
    if !cap_ok {
        let unmatched = |mine: &[&str], other: &[&str]| -> std::collections::BTreeSet<usize> {
            let mut counts: std::collections::HashMap<&str, usize> =
                std::collections::HashMap::new();
            for line in other {
                *counts.entry(line).or_insert(0) += 1;
            }
            mine.iter()
                .enumerate()
                .filter(|(_, line)| match counts.get_mut(*line) {
                    Some(n) if *n > 0 => {
                        *n -= 1;
                        false
                    }
                    _ => true,
                })
                .map(|(i, _)| i)
                .collect()
        };
        return (unmatched(a, b), unmatched(b, a));
    }
    let (n, m) = (a.len(), b.len());
    let cols = m + 1;
    let mut dp = vec![0u32; (n + 1) * cols];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * cols + j] = if a[i] == b[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }
    let (mut left_changed, mut right_changed) = (
        std::collections::BTreeSet::new(),
        std::collections::BTreeSet::new(),
    );
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            left_changed.insert(i);
            i += 1;
        } else {
            right_changed.insert(j);
            j += 1;
        }
    }
    for x in i..n {
        left_changed.insert(x);
    }
    for y in j..m {
        right_changed.insert(y);
    }
    (left_changed, right_changed)
}

/// Converts every line ending in `text` to LF or CRLF
/// (mixed endings and lone `\r` are normalized).
fn convert_line_endings(text: &str, crlf: bool) -> String {
    let normalized: String = text.replace("\r\n", "\n").replace('\r', "\n");
    if crlf {
        normalized.replace('\n', "\r\n")
    } else {
        normalized
    }
}

/// The dominant line ending label (`"CRLF"` if any sampled
/// line ends CRLF, else `"LF"`).
fn dominant_line_ending(buffer: &editor_core::Buffer) -> &'static str {
    let sample = buffer.len_lines().min(200);
    for i in 0..sample {
        if buffer.line_ending(i) == "\r\n" {
            return "CRLF";
        }
    }
    "LF"
}

/// Whether the first 8 KiB of `path` contain a NUL byte (the
/// usual binary-file heuristic). Unreadable files pass.
fn looks_binary_path(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 8192];
    let Ok(n) = file.read(&mut head) else {
        return false;
    };
    looks_binary(&head[..n])
}

/// Binary heuristic over a byte slice: any NUL in the sample.
fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

/// Visual width of one char at visual column `vis` for wrap
/// breaking (tabs advance to the next tab stop; everything
/// else counts as one column — the editor is monospace-first).
fn wrap_char_width(c: char, vis: usize, tab_size: usize) -> usize {
    if c == '\t' {
        let ts = tab_size.max(1);
        ts - (vis % ts)
    } else {
        1
    }
}

/// Greedy word-wrap breaks for one line: `(col_start, col_end)`
/// char ranges fitting `cols` visual columns each. Breaks
/// prefer the last whitespace; overlong words hard-break.
fn wrap_line_ranges(text: &str, cols: usize, tab_size: usize) -> Vec<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let cols = cols.max(1);
    let total: usize = {
        let mut v = 0;
        for c in &chars {
            v += wrap_char_width(*c, v, tab_size);
        }
        v
    };
    if total <= cols {
        return vec![(0, chars.len())];
    }
    let mut segs = Vec::new();
    let mut start = 0usize;
    let mut vis = 0usize;
    let mut last_break: Option<usize> = None;
    let mut i = 0usize;
    while i < chars.len() {
        let w = wrap_char_width(chars[i], vis, tab_size);
        if vis + w > cols && i > start {
            let mut br = last_break.filter(|b| *b > start).unwrap_or(i);
            if br <= start {
                br = i;
            }
            segs.push((start, br));
            start = br;
            vis = 0;
            for c in &chars[start..i] {
                vis += wrap_char_width(*c, vis, tab_size);
            }
            last_break = None;
            continue;
        }
        if chars[i] == ' ' {
            last_break = Some(i + 1);
        }
        vis += w;
        i += 1;
    }
    segs.push((start, chars.len()));
    segs
}

/// Builds the visual rows for a pane: one per visible line
/// segment, skipping lines hidden inside folded ranges
/// (`folded_ranges` = active `(start_row, end_row)` pairs).
/// With `wrap` off each visible line is exactly one row.
fn display_rows(
    lines: &[&str],
    folded_ranges: &[(usize, usize)],
    cols: usize,
    wrap: bool,
    tab_size: usize,
) -> Vec<VisualRow> {
    let mut ranges: Vec<(usize, usize)> = folded_ranges.to_vec();
    ranges.sort();
    let mut rows = Vec::new();
    let mut hidden_until: Option<usize> = None;
    for (line_idx, text) in lines.iter().enumerate() {
        if hidden_until.is_some_and(|end| line_idx <= end) {
            continue;
        }
        if wrap {
            for (col_start, col_end) in wrap_line_ranges(text, cols, tab_size) {
                rows.push(VisualRow {
                    line: line_idx,
                    col_start,
                    col_end,
                });
            }
        } else {
            rows.push(VisualRow {
                line: line_idx,
                col_start: 0,
                col_end: text.chars().count(),
            });
        }
        if let Some(&(_, end)) = ranges.iter().find(|&&(s, _)| s == line_idx) {
            hidden_until = Some(end);
        }
    }
    rows
}

/// The visual row index containing `(line, col)` in `rows`
/// (a caret at a segment boundary belongs to the segment that
/// starts there, or the line's last segment at end-of-line).
fn visual_row_of(rows: &[VisualRow], line: usize, col: usize) -> usize {
    for (i, row) in rows.iter().enumerate() {
        if row.line != line {
            continue;
        }
        let is_last_seg = rows.get(i + 1).is_none_or(|n| n.line != line);
        if col >= row.col_start && (col < row.col_end || (is_last_seg && col == row.col_end)) {
            return i;
        }
    }
    // Caret inside a folded range: land on the fold start row.
    if let Some(i) = rows.iter().position(|r| r.line > line) {
        return i.saturating_sub(1);
    }
    rows.len().saturating_sub(1)
}

/// Computes the reindent level (in indent units) for each line.
///
/// Brace mode (default): level comes from bracket depth at the
/// start of the line (a leading closer dedents one level),
/// ignoring brackets inside strings, `//` comments, and
/// `/* */` comments. Python mode: a line after a `:`-terminated
/// line indents one more; `elif`/`else`/`except`/`finally`
/// dedent one level from the previous line.
fn reindent_levels(lines: &[&str], python: bool) -> Vec<usize> {
    if python {
        return reindent_levels_python(lines);
    }
    let mut levels = Vec::with_capacity(lines.len());
    let mut depth: i32 = 0;
    let mut in_block_comment = false;
    for line in lines {
        let chars: Vec<char> = line.chars().collect();
        // First significant char (outside strings/comments) for
        // the leading-closer dedent.
        let mut first: Option<char> = None;
        let mut delta: i32 = 0;
        let mut i = 0usize;
        let mut in_str: Option<char> = None;
        while i < chars.len() {
            let c = chars[i];
            if in_block_comment {
                if c == '*' && chars.get(i + 1) == Some(&'/') {
                    in_block_comment = false;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if let Some(q) = in_str {
                if c == '\\' {
                    i += 2;
                    continue;
                }
                if c == q {
                    in_str = None;
                }
                i += 1;
                continue;
            }
            match c {
                '/' if chars.get(i + 1) == Some(&'/') => break,
                '/' if chars.get(i + 1) == Some(&'*') => {
                    in_block_comment = true;
                    i += 2;
                }
                '"' | '`' => {
                    in_str = Some(c);
                    i += 1;
                }
                '\'' => {
                    // Char literal ('a', '\\n') vs lifetime: only
                    // a close quote one or two chars on counts as
                    // a literal; lifetimes ('a, 'static) pass by.
                    let simple = chars.get(i + 2) == Some(&'\'')
                        && chars.get(i + 1).is_some_and(|c| *c != '\\');
                    let escaped =
                        chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\'');
                    if simple || escaped {
                        in_str = Some('\'');
                    }
                    i += 1;
                }
                '{' | '(' | '[' => {
                    if first.is_none() {
                        first = Some(c);
                    }
                    delta += 1;
                    i += 1;
                }
                '}' | ')' | ']' => {
                    if first.is_none() {
                        first = Some(c);
                    }
                    delta -= 1;
                    i += 1;
                }
                _ => {
                    if first.is_none() && !c.is_whitespace() {
                        first = Some(c);
                    }
                    i += 1;
                }
            }
        }
        let leading_closer = matches!(first, Some('}' | ')' | ']'));
        let level = (depth - i32::from(leading_closer)).max(0);
        levels.push(level as usize);
        depth = (depth + delta).max(0);
    }
    levels
}

/// Python-mode levels for [`reindent_levels`].
fn reindent_levels_python(lines: &[&str]) -> Vec<usize> {
    let mut levels = Vec::with_capacity(lines.len());
    let mut prev_level = 0usize;
    let mut prev_opens = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            levels.push(prev_level);
            continue;
        }
        let word_end = trimmed
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(trimmed.len());
        let word = &trimmed[..word_end];
        let dedent_kw = matches!(word, "elif" | "else" | "except" | "finally");
        let level = if prev_opens {
            prev_level + 1
        } else if dedent_kw {
            prev_level.saturating_sub(1)
        } else {
            prev_level
        };
        levels.push(level);
        prev_level = level;
        // A trailing `:` (outside a trailing comment) opens a block.
        let code = trimmed.split(" #").next().unwrap_or(trimmed);
        prev_opens = code.trim_end().ends_with(':');
    }
    levels
}

/// The indent unit the buffer uses: a tab if any line is tab-indented,
/// otherwise four spaces.
/// Detects indentation from buffer content (Sublime-style):
/// any tab-indented line means tabs; otherwise the most common
/// leading-space run length (scan capped at the first 1000
/// lines). Returns `(tab_size, translate_to_spaces)`, or `None`
/// when the buffer shows no indentation to detect.
fn detect_indent(editor: &Editor) -> Option<(u32, bool)> {
    const MAX_SCAN_LINES: usize = 1000;
    let buffer = editor.buffer();
    let mut saw_tab = false;
    let mut counts = [0u32; 17];
    let scan = buffer.len_lines().min(MAX_SCAN_LINES);
    for line in 0..scan {
        let content = buffer.line_content(line);
        if content.starts_with('\t') {
            saw_tab = true;
        } else if content.starts_with(' ') {
            let run = content.chars().take_while(|c| *c == ' ').count();
            // Only count runs that actually indent non-blank text.
            let rest_is_text = content[run..]
                .chars()
                .next()
                .is_some_and(|c| c != ' ' && c != '\t');
            if rest_is_text && (1..=16).contains(&run) {
                counts[run] += 1;
            }
        }
    }
    if saw_tab {
        return Some((crate::DEFAULT_TAB_SIZE, false));
    }
    let mut best: Option<(u32, u32)> = None;
    for (run, count) in counts.iter().enumerate().skip(1) {
        if *count > 0 && best.is_none_or(|(_, best_count)| *count > best_count) {
            best = Some((run as u32, *count));
        }
    }
    best.map(|(run, _)| (run, true))
}

impl ApplicationHandler<AppUserEvent> for App {
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppUserEvent) {
        match event {
            AppUserEvent::Menu(event) => {
                // Native menu activations forwarded from muda's
                // global handler through the winit proxy (see
                // `run_editor`).
                if self.dispatch_menu_event(event.id.as_ref()) {
                    event_loop.exit();
                    return;
                }
            }
            AppUserEvent::OpenPaths(paths) => {
                // Another `rustydit` invocation forwarding files
                // to this (primary) window over the IPC socket,
                // or a Finder/Dock open via `application:openFiles:`.
                self.open_paths_from_ipc(paths);
            }
        }
        if self.needs_redraw {
            self.request_redraw();
        }
    }
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.started {
            return;
        }
        self.started = true;
        // Retry Finder-open handler registration now that the
        // NSApplication delegate certainly exists (idempotent).
        #[cfg(target_os = "macos")]
        crate::macos_open::install_open_files_handler();
        let attributes = WindowAttributes::default()
            .with_title("editor")
            .with_inner_size(winit::dpi::LogicalSize::new(1100.0, 750.0));
        let window = match event_loop.create_window(attributes) {
            Ok(w) => std::sync::Arc::new(w),
            Err(e) => {
                self.setup_error = Some(format!("could not create window: {e}"));
                event_loop.exit();
                return;
            }
        };
        self.scale = window.scale_factor();
        let size = window.inner_size();
        self.size_phys = (size.width, size.height);
        window.set_ime_allowed(true);
        self.char_width = self.probe_char_width();
        // Native menu bar (main thread here, as muda requires on
        // macOS). Failure is non-fatal: the editor runs menu-less.
        self.build_native_menu();

        // "auto" theme: resolve once against the live window's
        // macOS appearance (winit 0.30 reports it on macOS and
        // sends ThemeChanged on later switches).
        if self.theme_auto {
            self.theme = match window.theme() {
                Some(winit::window::Theme::Light) => Theme::light(),
                _ => Theme::dark(),
            };
        }

        // Directory arguments set the workspace root (see App::new)
        // instead of opening as (unreadable) file tabs. With no CLI
        // file args, the live session's tabs are restored instead
        // (dirty contents, carets, active tab, split pair).
        if !self.restore_tabs.is_empty() {
            let restored: Vec<Tab> = self.restore_tabs.iter().map(Tab::restored).collect();
            self.tabs = restored;
            self.set_active_tab(self.restore_active.min(self.tabs.len().saturating_sub(1)));
            if let Some(saved_split) = self.restore_split {
                let n = self.tabs.len();
                if saved_split.left < n
                    && saved_split.right < n
                    && saved_split.left != saved_split.right
                {
                    let lid = self.alloc_pane_id();
                    let rid = self.alloc_pane_id();
                    self.panes = vec![vec![
                        Pane::new(lid, saved_split.left),
                        Pane::new(rid, saved_split.right),
                    ]];
                    self.pane_focus = if saved_split.focus_right {
                        (0, 1)
                    } else {
                        (0, 0)
                    };
                    self.set_active_tab(self.focused_pane().tab);
                }
            }
            self.restore_tabs = Vec::new();
        } else {
            let file_paths: Vec<&PathBuf> =
                self.initial_paths.iter().filter(|p| !p.is_dir()).collect();
            if file_paths.is_empty() {
                self.tabs.push(Tab::new(None));
            } else {
                for path in file_paths {
                    self.tabs.push(Tab::new(Some(path.clone())));
                }
            }
        }
        for tab in &mut self.tabs {
            tab.sync_syntax(&mut self.syntax, "");
        }
        // The sidebar may start open (folder present): build
        // its tree now (toggle/open-folder do the same on theirs).
        if self.sidebar.is_open() {
            self.ensure_sidebar_entries();
            self.refresh_git();
        }
        // Paths forwarded by another invocation while the window
        // was still starting open as tabs now (before the session
        // latch below, so the snapshot includes them). Folder
        // batches spawn a new window process, exactly like the
        // warm path in `open_paths_from_ipc` — one semantics for
        // folders everywhere (cold LaunchServices opens usually
        // deliver after `started`, but this keeps both timings
        // identical).
        if !self.pending_ipc_paths.is_empty() {
            let pending = std::mem::take(&mut self.pending_ipc_paths);
            if pending.iter().any(|p| p.is_dir()) {
                self.spawn_window_for_paths(&pending);
            } else {
                for path in &pending {
                    self.open_permanent(path);
                }
            }
        }
        // Latch the startup snapshot so the debounce does not
        // rewrite an identical session file just for launching;
        // quit still writes, and any later change re-arms it.
        self.session_signature = Some(self.session_signature());

        match Gpu::new(window.clone()) {
            Ok(gpu) => self.gpu = Some(gpu),
            Err(e) => {
                self.setup_error = Some(format!("could not initialise GPU: {e}"));
                event_loop.exit();
                return;
            }
        }
        self.window = Some(window);
        crate::timing::milestone("window_created");
        self.refresh_git(); // branch in the status bar from the start
        self.needs_redraw = true;
        self.update_title();
        self.request_redraw();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Idle tick: collect background results / hover dwell and
        // schedule the next wakeup (index/search polling cadence
        // or the hover deadline) instead of busy-looping.
        self.poll_background();
        let now = Instant::now();
        let mut wake: Option<Instant> = None;
        if self.background_busy() {
            wake = Some(now + Duration::from_millis(BACKGROUND_POLL_MS));
        }
        // Live-session debounce: writes `session.json` once
        // changes settle (dirty flag = signature drift from the
        // last written snapshot) and schedules the wakeup.
        if let Some(deadline) = self.session_poll_deadline() {
            wake = Some(wake.map_or(deadline, |w| w.min(deadline)));
        }
        if let Some(deadline) = self.hover.deadline() {
            wake = Some(wake.map_or(deadline, |w| w.min(deadline)));
        }
        match wake {
            Some(t) => event_loop.set_control_flow(ControlFlow::WaitUntil(t)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
        if self.needs_redraw {
            self.request_redraw();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        self.poll_background();
        let Some(window) = self.window.clone() else {
            return;
        };
        match event {
            WindowEvent::Resized(size) => {
                self.size_phys = (size.width, size.height);
                if let Some(gpu) = &mut self.gpu {
                    gpu.resize(size.width, size.height);
                }
                self.needs_redraw = true;
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale = scale_factor;
                self.char_width = self.probe_char_width();
                let size = window.inner_size();
                self.size_phys = (size.width, size.height);
                if let Some(gpu) = &mut self.gpu {
                    gpu.resize(size.width, size.height);
                }
                self.needs_redraw = true;
            }
            WindowEvent::CloseRequested => {
                if self.confirm_quit() {
                    self.write_session();
                    event_loop.exit();
                } else if let Some(window) = &self.window {
                    // Quit was cancelled: keep the window alive.
                    window.set_visible(true);
                    window.focus_window();
                    self.request_redraw();
                }
            }
            WindowEvent::ThemeChanged(theme) => {
                // macOS appearance switch (winit 0.30 on macOS):
                // only the "auto" setting follows it.
                if self.theme_auto {
                    let (resolved, label) = match theme {
                        winit::window::Theme::Light => (Theme::light(), "Light"),
                        winit::window::Theme::Dark => (Theme::dark(), "Dark"),
                    };
                    self.theme = resolved;
                    self.notice = Some(format!("Theme: {label} (auto)"));
                    self.needs_redraw = true;
                }
            }
            WindowEvent::KeyboardInput { event: key, .. } => {
                if key.state == ElementState::Released {
                    // Phase 5: releasing the picker-opening chord key
                    // ends chord-leak suppression (genuine typing
                    // into the picker resumes from here).
                    self.chord_guard.on_release(&key.physical_key);
                } else if key.state == ElementState::Pressed {
                    // An open context menu is dismissed by any
                    // key; Escape is swallowed by the dismissal
                    // itself, other keys then run normally.
                    let menu_esc = self.context_menu.is_some()
                        && matches!(key.logical_key, Key::Named(NamedKey::Escape));
                    if self.context_menu.is_some() {
                        self.context_menu = None;
                        self.needs_redraw = true;
                    }
                    if !menu_esc {
                        let outcome = self.on_key(&key);
                        if matches!(outcome, KeyOutcome::Quit) && self.confirm_quit() {
                            self.write_session();
                            event_loop.exit();
                            return;
                        }
                    }
                }
            }
            WindowEvent::Ime(ime) => match ime {
                Ime::Preedit(text, _cursor) => {
                    // No preedit display inside the find bar / picker / panel
                    // (commits still land in the focused field below).
                    if !self.find_bar.is_open()
                        && !self.picker.is_open()
                        && !self.find_files.is_open()
                        && !self.python_console_open()
                    {
                        self.preedit = if text.is_empty() { None } else { Some(text) };
                        self.needs_redraw = true;
                    }
                }
                Ime::Commit(text) => {
                    self.preedit = None;
                    if self.picker.is_open() {
                        // Drop commits from the still-held opening
                        // chord key (Phase 5 chord-leak guard).
                        if !self.chord_guard.is_armed() && self.picker.insert_text(&text) {
                            self.refresh_picker();
                        }
                        self.needs_redraw = true;
                    } else if self.find_files.is_open() {
                        if self.find_files.insert_focused_text(&text)
                            && self.find_files.focus() != FindFilesFocus::Replace
                        {
                            self.refresh_find_files_search();
                        }
                        self.needs_redraw = true;
                    } else if self.find_bar.is_open() {
                        if self.find_bar.insert_focused_text(&text) {
                            self.refresh_find_matches();
                        }
                        self.needs_redraw = true;
                    } else if self.python_console_open() {
                        self.insert_python_console_text(&text);
                    } else if !text.is_empty() {
                        // Paste-sized commits (Cmd+V arrives as one
                        // IME commit on macOS) must not auto-open
                        // completion at the inserted end — same
                        // trap as an explicit paste (see
                        // `suppress_completion`).
                        let paste_like = text.contains('\n') || text.chars().count() > 40;
                        self.edit_active(|e| e.insert(&text));
                        if paste_like {
                            self.suppress_completion();
                        }
                    }
                }
                Ime::Enabled => {}
                Ime::Disabled => {
                    self.preedit = None;
                    self.needs_redraw = true;
                }
            },
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse_pos = (position.x, position.y);
                // Column-resize cursor over the sidebar divider.
                {
                    let want = if self.sidebar_drag {
                        winit::window::CursorIcon::ColResize
                    } else if self.sidebar.is_open() && !self.zen {
                        let sw = self.sidebar_width_phys();
                        let near = sw > 0.0
                            && ((position.x as f32) - sw).abs()
                                <= (5.0 * self.scale as f32).max(4.0)
                            && (position.y as f32) >= self.text_top
                            && (position.y as f32) < self.text_top + self.text_height;
                        if near {
                            winit::window::CursorIcon::ColResize
                        } else {
                            winit::window::CursorIcon::Default
                        }
                    } else {
                        winit::window::CursorIcon::Default
                    };
                    if want != self.cursor_icon {
                        self.cursor_icon = want;
                        window.set_cursor(want);
                    }
                }
                // Hover dwell tracking (no drag, no picker/bar):
                // record the word under the pointer; the popup
                // itself is built in about_to_wait after ~600ms.
                if !self.mouse_down && !self.minimap_drag {
                    let over_chrome = self.picker.is_open()
                        || self.find_bar.is_open()
                        || self.find_files.is_open()
                        || (position.y as f32) < self.text_top
                        || self.sidebar_rect.is_some_and(|(sx, sy, sw, sh)| {
                            let (xf, yf) = (position.x as f32, position.y as f32);
                            xf >= sx && xf < sx + sw && yf >= sy && yf < sy + sh
                        });
                    if over_chrome {
                        self.hover.hide();
                    } else if let Some((_, tab_idx, ch)) =
                        self.char_at_point_pane(position.x, position.y)
                    {
                        let word = self.tabs.get(tab_idx).and_then(|t| {
                            let range = t.editor.buffer().word_range_at(ch);
                            if range.is_empty() {
                                None
                            } else {
                                Some(t.editor.buffer().slice(range))
                            }
                        });
                        self.hover.on_motion(
                            word,
                            tab_idx,
                            ch,
                            position.x,
                            position.y,
                            Instant::now(),
                        );
                    } else {
                        self.hover.hide();
                    }
                }
                // Press jitter: a move within a few px of the
                // press point right after mouse-down must not
                // run drag continuation (it would shrink a
                // double-click word selection to anchor..hit).
                let drag_settled = self.mouse_down
                    && self.drag_start.is_some_and(|(sx, sy)| {
                        (position.x - sx).abs() < 4.0 && (position.y - sy).abs() < 4.0
                    });
                if self.sidebar_drag {
                    let scale = self.scale as f32;
                    let window_logical = (self.size_phys.0 as f32 / scale.max(0.01)).max(0.0);
                    self.sidebar_width = crate::panels::clamp_sidebar_width(
                        position.x as f32 / scale.max(0.01),
                        window_logical,
                    );
                    self.needs_redraw = true;
                } else if self.minimap_drag {
                    self.apply_minimap_point(position.y as f32);
                } else if drag_settled {
                    // Still settling: keep the click selection.
                } else if self.mouse_down && self.find_drag_anchor.is_some() {
                    // Click-drag selection inside the focused
                    // find-bar field.
                    if let (Some(anchor), Some(hit)) =
                        (self.find_drag_anchor, self.find_field_char_at(position.x))
                    {
                        self.find_bar.set_focused_selection(anchor, hit);
                        self.needs_redraw = true;
                    }
                } else if self.mouse_down {
                    if let Some((drag_tab, anchor)) = self.column_drag {
                        // Option+drag: live rectangular selection.
                        if let Some(hit) =
                            self.char_at_point_for_tab(drag_tab, position.x, position.y)
                            && hit != anchor
                        {
                            if let Some(tab) = self.tabs.get_mut(drag_tab) {
                                let set = crate::column::rect_selections(
                                    tab.editor.buffer(),
                                    anchor,
                                    hit,
                                );
                                tab.editor.set_selections(set);
                            }
                            self.needs_redraw = true;
                        }
                    } else {
                        let drag_tab = self.drag_tab.unwrap_or(self.active_idx());
                        let drag_pane = self.drag_pane.unwrap_or_else(|| self.focused_pane_id());
                        if let (Some(anchor), Some(hit)) = (
                            self.drag_anchor,
                            self.char_at_point_in_pane(drag_pane, position.x, position.y),
                        ) {
                            if let Some(tab) = self.tabs.get_mut(drag_tab) {
                                tab.editor.set_selection(Selection::new(anchor, hit));
                            }
                            self.needs_redraw = true;
                        }
                    }
                }
            }
            WindowEvent::DroppedFile(path) => {
                // Files dragged onto the window: same open path as
                // IPC forwards (tabs; folders spawn a new window).
                self.open_paths_from_ipc(vec![path]);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if button == MouseButton::Right && state == ElementState::Pressed {
                    let (x, y) = self.mouse_pos;
                    self.on_context_menu(x, y);
                }
                if button == MouseButton::Middle && state == ElementState::Pressed {
                    self.on_tab_middle_click();
                }
                if button == MouseButton::Left {
                    match state {
                        ElementState::Pressed => {
                            self.mouse_down = true;
                            self.drag_start = Some(self.mouse_pos);
                            let (x, y) = self.mouse_pos;
                            self.on_mouse_down(x, y);
                        }
                        ElementState::Released => {
                            self.mouse_down = false;
                            self.drag_start = None;
                            self.find_drag_anchor = None;
                            self.sidebar_drag = false;
                            self.drag_anchor = None;
                            self.drag_tab = None;
                            self.drag_pane = None;
                            self.column_drag = None;
                            self.minimap_drag = false;
                        }
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.hover.hide();
                self.needs_redraw = true;
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.context_menu = None;
                self.hover.hide();
                let line_h = self.line_height();
                let dy_px = match delta {
                    // Positive delta = scroll up (content moves down).
                    MouseScrollDelta::LineDelta(_, lines) => lines * line_h,
                    MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
                };
                let (mx, my) = (self.mouse_pos.0 as f32, self.mouse_pos.1 as f32);
                // Wheel over the open picker scrolls its
                // selection (rows move with the highlight);
                // fractional pixel deltas accumulate by row.
                let over_picker = self.picker.is_open()
                    && self.picker_rects.iter().any(|(_, rx, ry, rw, rh)| {
                        mx >= *rx && mx < rx + rw && my >= *ry && my < ry + rh
                    });
                if over_picker {
                    self.picker_wheel_acc -= dy_px;
                    let steps = (self.picker_wheel_acc / line_h).trunc() as i32;
                    if steps != 0 {
                        self.picker.scroll_by(steps);
                        self.picker_wheel_acc -= steps as f32 * line_h;
                    }
                    self.needs_redraw = true;
                    return;
                }
                let over_sidebar = self.sidebar_rect.is_some_and(|(sx, sy, sw, sh)| {
                    mx >= sx && mx < sx + sw && my >= sy && my < sy + sh
                });
                if over_sidebar {
                    let area_h = self.sidebar_rect.map_or(self.text_height, |r| r.3);
                    let count = self.sidebar.visible_count(&self.sidebar_entries).max(1);
                    self.sidebar
                        .scroll_by(-dy_px, area_h, self.sidebar_line_height(), count);
                } else {
                    // Scroll the pane under the pointer; outside
                    // every pane rect, the focused pane.
                    let pid = self.pane_at_point(mx as f64, my as f64);
                    if let Some((r, c)) = self.pane_pos_of_id(pid) {
                        self.panes[r][c].scroll_y = (self.panes[r][c].scroll_y - dy_px).max(0.0);
                    }
                }
                self.needs_redraw = true;
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::RedrawRequested => {
                if !self.needs_redraw || self.gpu.is_none() {
                    return;
                }
                self.needs_redraw = false;
                let quads = self.build_frame();
                if let Some((cx, cy)) = self.caret_px {
                    window.set_ime_cursor_area(
                        winit::dpi::PhysicalPosition::new(cx, cy),
                        winit::dpi::PhysicalSize::new(self.char_width, self.line_height()),
                    );
                }
                let clear = rgba(self.theme.background, 1.0);
                if let Some(gpu) = &mut self.gpu {
                    gpu.render(&quads, &mut self.atlas, clear);
                }
                if !self.first_frame_logged {
                    self.first_frame_logged = true;
                    crate::timing::milestone("first_frame");
                }
            }
            _ => {}
        }
        if self.needs_redraw {
            window.request_redraw();
        }
    }
}

/// Runs the editor event loop with `paths` opened as tabs (an empty
/// list opens one untitled buffer, or restores the live session
/// when the options carry a data directory) and `options` applied.
pub fn run_editor(
    paths: Vec<PathBuf>,
    options: crate::UiOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    crate::timing::init();
    let mut app = App::new(paths, options);
    // User-event loop for native-menu activations and IPC file
    // forwards: muda's global handler forwards each MenuEvent
    // through the proxy so the winit loop wakes and `user_event`
    // dispatches it; the IPC listener thread sends forwarded
    // paths the same way.
    let event_loop = EventLoop::<AppUserEvent>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    muda::MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event| {
        let _ = proxy.send_event(AppUserEvent::Menu(event));
    })));
    // Finder/Dock opens (`open -a Rustydit <path>`, double-click):
    // winit does not forward kAEOpenDocuments, so register an
    // `application:openFiles:` delegate method feeding the same
    // OpenPaths channel as IPC forwards.
    #[cfg(target_os = "macos")]
    {
        crate::macos_open::register_open_proxy(event_loop.create_proxy());
        crate::macos_open::register_initial_paths(&app.initial_paths);
        crate::macos_open::install_open_files_handler();
    }
    // Only the primary window listens for forwarded invocations:
    // child windows (Cmd+N / folder launches) skip the socket so
    // `rustydit <file>` always lands in the primary window. The
    // listener thread is detached when the handle drops; the
    // socket file it leaves behind is detected as stale (and
    // replaced) by the next primary start.
    if !app.child_window
        && let Some(data_dir) = app.data_dir.clone()
    {
        let ipc_proxy = event_loop.create_proxy();
        let _ipc_listener = crate::ipc::start_listener(&data_dir, move |paths| {
            let _ = ipc_proxy.send_event(AppUserEvent::OpenPaths(paths));
        });
    }
    event_loop.run_app(&mut app)?;
    match app.setup_error {
        Some(message) => Err(message.into()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_split_right_down_close_and_same_file() {
        let mut app = App::new(vec![], crate::UiOptions::default());
        // Single pane initially.
        assert_eq!(app.pane_count(), 1);
        assert_eq!(app.panes.len(), 1);
        // Split right duplicates the focused tab into a new pane.
        app.split_focused_pane(false);
        assert_eq!(app.pane_count(), 2);
        assert_eq!(app.panes[0].len(), 2);
        assert_eq!(app.panes[0][0].tab, app.panes[0][1].tab);
        assert_eq!(app.pane_focus, (0, 1));
        // Split down makes a second row; focus follows.
        app.split_focused_pane(true);
        assert_eq!(app.panes.len(), 2);
        assert_eq!(app.pane_count(), 3);
        assert_eq!(app.pane_focus, (1, 0));
        // Close focused pane: its row disappears.
        app.close_focused_pane();
        assert_eq!(app.panes.len(), 1);
        assert_eq!(app.pane_count(), 2);
        assert_eq!(app.pane_focus, (0, 0));
        // Toggle split collapses to the focused pane only.
        app.toggle_split();
        assert_eq!(app.pane_count(), 1);
        assert_eq!(app.panes[0][0].tab, app.active_idx());
        // Close on the only pane is a no-op.
        app.close_focused_pane();
        assert_eq!(app.pane_count(), 1);
    }

    #[test]
    fn pane_tab_of_id_returns_tab_not_grid_column() {
        // Regression: hit-testing destructured pane_pos_of_id
        // (row, col) as (_, tab), so with the active tab past
        // index 0 clicks/drags/word-selection ran against the
        // wrong buffer and often did nothing at all.
        let mut app = App::new(vec![], crate::UiOptions::default());
        app.tabs.push(Tab::new(None));
        app.tabs.push(Tab::new(None));
        app.panes = vec![vec![
            Pane::new(901, 2),
            Pane::new(902, 0),
            Pane::new(903, 1),
        ]];
        assert_eq!(app.pane_tab_of_id(901), Some(2));
        assert_eq!(app.pane_tab_of_id(902), Some(0));
        assert_eq!(app.pane_tab_of_id(903), Some(1));
        assert_eq!(app.pane_tab_of_id(999), None);
    }

    #[test]
    fn context_rows_enablement_follows_selection_and_clipboard() {
        assert!(context_rows(true, true).iter().all(|r| r.enabled));
        let rows = context_rows(false, false);
        let enabled = |label: &str| rows.iter().find(|r| r.label == label).unwrap().enabled;
        assert!(!enabled("Cut"));
        assert!(!enabled("Copy"));
        assert!(!enabled("Paste"));
        assert!(enabled("Select All"));
        let rows = context_rows(true, false);
        assert!(rows.iter().find(|r| r.label == "Copy").unwrap().enabled);
        assert!(!rows.iter().find(|r| r.label == "Paste").unwrap().enabled);
    }

    #[test]
    fn find_bar_seeds_from_single_line_selection() {
        let mut app = App::new(vec![], crate::UiOptions::default());
        app.tabs.push(Tab::new(None));
        app.active_tab_mut()
            .editor
            .insert("hello world\nsecond line\n");
        // Single-line selection seeds the find field (all selected).
        app.active_tab_mut()
            .editor
            .set_selection(Selection::new(0, 5));
        app.open_find_bar(false);
        assert_eq!(app.find_bar.find_input().text(), "hello");
        assert!(app.find_bar.find_input().is_all_selected());
        // Multiline selection does not reseed.
        app.active_tab_mut()
            .editor
            .set_selection(Selection::new(0, 12));
        app.open_find_bar(false);
        assert_eq!(app.find_bar.find_input().text(), "hello");
        // A bare caret does not reseed either.
        app.active_tab_mut()
            .editor
            .set_selection(Selection::caret(2));
        app.open_find_bar(false);
        assert_eq!(app.find_bar.find_input().text(), "hello");
    }

    #[test]
    fn menu_paste_and_copy_route_to_find_bar_not_editor() {
        // Regression: macOS menu accelerators bypass winit, so
        // dispatch_menu_event pasted into the buffer even with
        // the find bar focused. Clipboard text may come from the
        // system clipboard, so compare against clipboard_text().
        let mut app = App::new(vec![], crate::UiOptions::default());
        app.tabs.push(Tab::new(None));
        app.active_tab_mut().editor.insert("buffer text");
        app.open_find_bar(false);
        app.internal_clipboard = "needle".to_string();
        let expected = app.clipboard_text();
        app.dispatch_menu_event("menu.paste");
        assert_eq!(app.active_tab().editor.text(), "buffer text");
        assert_eq!(app.find_bar.find_input().text(), expected);
        // Copy routes the other way: field selection to clipboard.
        app.find_bar.set_find_text("haystack");
        app.dispatch_menu_event("menu.copy");
        assert_eq!(app.internal_clipboard, "haystack");
        assert_eq!(app.active_tab().editor.text(), "buffer text");
    }

    #[test]
    fn menu_paste_follows_focus_to_editor_when_bar_unfocused() {
        // The find bar can stay visible after the user clicks
        // back into the text; paste must then land in the
        // buffer at the caret, not in the (unfocused) field.
        let mut app = App::new(vec![], crate::UiOptions::default());
        app.tabs.push(Tab::new(None));
        app.active_tab_mut().editor.insert("buffer");
        app.open_find_bar(false);
        assert!(app.find_field_focused);
        app.find_field_focused = false; // clicked into the text
        app.internal_clipboard = "XY".to_string();
        let expected = app.clipboard_text();
        app.dispatch_menu_event("menu.paste");
        assert_eq!(app.active_tab().editor.text(), format!("buffer{expected}"));
        assert_eq!(app.find_bar.find_input().text(), "");
    }

    #[test]
    fn sidebar_font_is_independent_of_editor_font() {
        let options = crate::UiOptions {
            font_size: 20.0,
            font_family: "Menlo".to_string(),
            sidebar_font_size: Some(9.0),
            sidebar_font_family: Some("Menlo".to_string()),
            ..Default::default()
        };
        let mut app = App::new(vec![], options);
        assert_eq!(app.font_size, 20.0);
        assert_eq!(app.sidebar_font_size, 9.0);
        assert!(app.sidebar_line_height() < app.line_height());

        app.set_sidebar_font_size(30.0);
        assert_eq!(app.font_size, 20.0, "editor size untouched");
        assert_eq!(app.sidebar_font_size, 30.0);
        assert!(app.sidebar_char_width > 0.0, "sidebar advance re-probed");

        app.set_font_size(12.0);
        assert_eq!(app.sidebar_font_size, 30.0, "sidebar size untouched");
        assert!(app.char_width > 0.0, "editor advance re-probed");
    }

    #[test]
    fn material_icon_packs_into_atlas_and_caches() {
        let mut app = App::new(vec![], crate::UiOptions::default());
        let (uv_min, uv_max) =
            icon_uv_rect(&mut app.atlas, &mut app.icon_rects, "rust").expect("rust icon packs");
        assert!(uv_min[0] < uv_max[0] && uv_min[1] < uv_max[1]);
        assert!(uv_max[0] <= 1.0 && uv_max[1] <= 1.0);
        assert!(app.atlas.dirty_rect().is_some(), "packed texels upload");
        let again = icon_uv_rect(&mut app.atlas, &mut app.icon_rects, "rust").expect("cached");
        assert_eq!((uv_min, uv_max), again, "second call hits the cache");
        assert_eq!(app.icon_rects.len(), 1);
    }

    #[test]
    fn paste_does_not_open_completion_and_click_places_caret() {
        // Regression: pasting text auto-opened the completion popup
        // at the document-end caret; flipped above the caret it
        // covered the lines above, so clicks accepted candidates
        // there instead of placing the caret (typing stayed pinned
        // to the end, spaces included).
        let mut app = App::new(vec![], crate::UiOptions::default());
        app.tabs.push(Tab::new(None));
        app.size_phys = (1100, 260);
        app.scale = 1.0;
        app.char_width = app.probe_char_width();
        app.clipboard = None; // deterministic internal clipboard
        app.internal_clipboard = "alpha one\n\
            pine two\n\
            alpaca three\n\
            alps four\n\
            alpinist five\n\
            alpaca six\n\
            alpha seven\n\
            alpine eight\n\
            alp"
        .to_string();
        app.paste();
        assert_eq!(
            app.active_tab().editor.text(),
            app.internal_clipboard,
            "paste inserted the clipboard text"
        );
        assert!(
            !app.completion.is_open(),
            "paste must not auto-open completion (candidates={})",
            app.completion.candidates().len()
        );
        let _ = app.build_frame();
        let pid = app.focused_pane_id();
        let infos = app.infos_for_pane(pid).expect("pane infos laid out");
        let target = infos
            .iter()
            .find(|i| i.line_idx == 3)
            .expect("line 3 laid out")
            .clone();
        assert!(
            !target.glyphs.is_empty(),
            "laid-out lines carry glyph bounds for hit-testing"
        );
        let (x, y) = (target.origin_x + 5.0, target.top + 2.0);
        app.on_mouse_down(f64::from(x), f64::from(y));
        let caret = app.active_tab().editor.primary_selection().map(|s| s.head);
        assert!(
            matches!(caret, Some(c) if c < 40),
            "click on line 3 should move caret near line 3, got caret={caret:?}"
        );
        // Typing (incl. a space) now lands at the clicked caret.
        app.edit_active(|e| e.insert("XY Z"));
        let text = app.active_tab().editor.text();
        assert!(
            text.lines().nth(3).unwrap_or("").contains("XY Z"),
            "typed text incl. space landed on line 3: {text:?}"
        );
    }

    #[test]
    fn sidebar_defaults_open_with_folder_and_restores_session_state() {
        let base =
            std::env::temp_dir().join(format!("rustydit-sidebar-test-{}", std::process::id()));
        let root = base.join("proj");
        std::fs::create_dir_all(&root).unwrap();
        // Folder present, no session: sidebar open at default width.
        {
            let app = App::new(vec![root.clone()], crate::UiOptions::default());
            assert!(app.sidebar.is_open());
            assert_eq!(app.sidebar_width, SIDEBAR_W_LOGICAL);
        }
        // No folder: sidebar closed.
        {
            let app = App::new(vec![], crate::UiOptions::default());
            assert!(!app.sidebar.is_open());
        }
        // Explicit session state wins over the folder default.
        let data = base.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let mut session = crate::session::LiveSession {
            sidebar_open: Some(false),
            sidebar_width: Some(333.0),
            ..Default::default()
        };
        session.save(&data).unwrap();
        let options = crate::UiOptions {
            data_dir: Some(data.clone()),
            ..Default::default()
        };
        {
            let app = App::new(vec![root.clone()], options);
            assert!(!app.sidebar.is_open());
            assert_eq!(app.sidebar_width, 333.0);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn workspace_root_restored_from_session_not_tab_parent() {
        // Regression: the root was re-derived from the first
        // restored tab's parent, so after relaunch the tree
        // showed only that subfolder (e.g. src/) instead of
        // the opened project folder.
        let base = std::env::temp_dir().join(format!("rustydit-root-test-{}", std::process::id()));
        let root = base.join("proj");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("file.rs"), "fn main() {}\n").unwrap();
        let data = base.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let session = crate::session::LiveSession {
            workspace_root: Some(root.clone()),
            tabs: vec![crate::session::LiveTab {
                path: Some(src.join("file.rs")),
                name: "file.rs".to_string(),
                contents: None,
                caret: 0,
            }],
            ..Default::default()
        };
        let mut session = session;
        session.save(&data).unwrap();
        let options = crate::UiOptions {
            data_dir: Some(data.clone()),
            ..Default::default()
        };
        {
            let app = App::new(vec![], options);
            assert_eq!(app.workspace_root.as_deref(), Some(root.as_path()));
            assert_eq!(
                app.live_session().workspace_root.as_deref(),
                Some(root.as_path())
            );
        }
        // A tab-derived root is used this session but never
        // persisted (it must not lock itself in as the root).
        let data2 = base.join("data2");
        std::fs::create_dir_all(&data2).unwrap();
        let mut session2 = crate::session::LiveSession {
            tabs: vec![crate::session::LiveTab {
                path: Some(src.join("file.rs")),
                name: "file.rs".to_string(),
                contents: None,
                caret: 0,
            }],
            ..Default::default()
        };
        session2.save(&data2).unwrap();
        let options2 = crate::UiOptions {
            data_dir: Some(data2),
            ..Default::default()
        };
        {
            let app = App::new(vec![], options2);
            assert_eq!(app.workspace_root.as_deref(), Some(src.as_path()));
            assert_eq!(app.live_session().workspace_root, None);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn byte_diff_describes_insert_replace_delete() {
        assert_eq!(byte_diff("hello", "hello!"), (5, 5, "!".to_string()));
        assert_eq!(byte_diff("hello!", "hello"), (5, 6, String::new()));
        assert_eq!(byte_diff("abc", "aXc"), (1, 2, "X".to_string()));
        assert_eq!(byte_diff("", "new"), (0, 0, "new".to_string()));
        assert_eq!(byte_diff("same", "same"), (4, 4, String::new()));
    }

    #[test]
    fn bracket_matching_handles_nesting_and_both_sides() {
        let chars: Vec<char> = "fn f(x) { (a) }".chars().collect();
        // '(' at index 4 matches ')' at 6, from either side of the caret.
        assert_eq!(matching_bracket(&chars, 5), Some((4, 6)));
        assert_eq!(matching_bracket(&chars, 6), Some((4, 6)));
        // '(' at 10 matches ')' at 12; '{' at 8 matches the final '}'.
        assert_eq!(matching_bracket(&chars, 11), Some((10, 12)));
        assert_eq!(matching_bracket(&chars, 9), Some((8, chars.len() - 1)));
        assert_eq!(matching_bracket(&chars, 0), None);
        let unbalanced: Vec<char> = "(".chars().collect();
        assert_eq!(matching_bracket(&unbalanced, 1), None);
    }

    #[test]
    fn line_segments_split_on_span_boundaries() {
        let theme = Theme::dark();
        let spans = vec![
            HighlightSpan::new(0, 3, "keyword"),
            HighlightSpan::new(4, 8, "string"),
        ];
        let segments = line_segments("let \"hi\"", 0, &spans, &theme);
        let texts: Vec<&str> = segments.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(texts, ["let", " ", "\"hi\""]);
        assert_ne!(segments[0].1, segments[2].1);
    }

    #[test]
    fn trailing_edits_skip_clean_lines() {
        let editor = Editor::from_text("a  \nb\t\nc\n");
        let edits = trailing_whitespace_edits(&editor);
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0].0, 1..3);
        assert_eq!(edits[1].0, 5..6);
    }

    #[test]
    fn touched_lines_excludes_line_start_endings() {
        let mut editor = Editor::from_text("one\ntwo\nthree\n");
        // Select "one\n" (0..4): ends at line 1 start, touches only line 0.
        editor.set_selection(Selection::new(0, 4));
        assert_eq!(touched_lines(&editor), [0]);
        editor.set_selection(Selection::new(0, 6));
        assert_eq!(touched_lines(&editor), [0, 1]);
    }

    #[test]
    fn byte_at_x_uses_glyph_midpoints() {
        let bounds = vec![
            GlyphBound {
                start_byte: 0,
                end_byte: 1,
                x: 0.0,
                w: 10.0,
            },
            GlyphBound {
                start_byte: 1,
                end_byte: 2,
                x: 10.0,
                w: 10.0,
            },
            GlyphBound {
                start_byte: 2,
                end_byte: 3,
                x: 20.0,
                w: 10.0,
            },
        ];
        assert_eq!(byte_at_x(&bounds, -5.0, 3), 0);
        assert_eq!(byte_at_x(&bounds, 4.0, 3), 0);
        assert_eq!(byte_at_x(&bounds, 6.0, 3), 1);
        assert_eq!(byte_at_x(&bounds, 24.0, 3), 2);
        assert_eq!(byte_at_x(&bounds, 99.0, 3), 3);
        assert_eq!(byte_at_x(&[], 10.0, 0), 0);
    }

    #[test]
    fn save_outcome_notice_covers_saved_cancelled_and_failed() {
        assert_eq!(
            save_outcome_notice(&SaveOutcome::Saved(PathBuf::from("/tmp/notes.rs"))),
            "Saved notes.rs"
        );
        assert_eq!(
            save_outcome_notice(&SaveOutcome::Cancelled),
            "Save cancelled"
        );
        assert_eq!(
            save_outcome_notice(&SaveOutcome::Failed(
                PathBuf::from("/tmp/notes.rs"),
                "Permission denied (os error 13)".to_string(),
            )),
            "Could not save notes.rs: Permission denied (os error 13)"
        );
        // A path with no file name falls back to the whole path.
        assert_eq!(save_display_name(Path::new("/")), "/");
    }

    #[test]
    fn spacebar_maps_to_character_and_falls_through_to_text_insert() {
        // Regression: winit reports spacebar as NamedKey::Space.
        // It must map to Character(' ') for overlay fields, and the
        // editor's named-key match must not intercept it (that
        // match returns Unhandled for unhandled named keys, which
        // swallowed every space press before the text-insert path).
        assert_eq!(
            key_kind_for_named(&NamedKey::Space),
            KeyKind::Character(' ')
        );
        assert!(!should_handle_named_key(&NamedKey::Space));
        assert!(should_handle_named_key(&NamedKey::Enter));
        assert_eq!(key_kind_for_named(&NamedKey::Enter), KeyKind::Enter);
        assert_eq!(key_kind_for_named(&NamedKey::ArrowUp), KeyKind::ArrowUp);
    }

    #[test]
    fn wrap_line_ranges_cases() {
        // Fits: single segment.
        assert_eq!(wrap_line_ranges("hello", 10, 4), vec![(0, 5)]);
        assert_eq!(wrap_line_ranges("", 10, 4), vec![(0, 0)]);
        // Greedy word break at the last space.
        assert_eq!(wrap_line_ranges("aaa bbb ccc", 7, 4), vec![(0, 4), (4, 11)]);
        // Overlong word hard-breaks at the column limit.
        assert_eq!(
            wrap_line_ranges("abcdefghij", 4, 4),
            vec![(0, 4), (4, 8), (8, 10)]
        );
        // A space exactly at the boundary breaks after it.
        assert_eq!(wrap_line_ranges("abcd efgh", 5, 4), vec![(0, 5), (5, 9)]);
        // Tabs expand to tab stops (tab_size 4): "\txy" is 6 wide.
        assert_eq!(wrap_line_ranges("\txy", 6, 4), vec![(0, 3)]);
        assert_eq!(wrap_line_ranges("\txy zw", 6, 4), vec![(0, 3), (3, 6)]);
    }

    #[test]
    fn display_rows_fold_and_wrap_cases() {
        let lines = ["fn a() {", "x();", "y();", "}", "z();"];
        // No folds, no wrap: identity rows.
        let rows = display_rows(&lines, &[], 80, false, 4);
        assert_eq!(rows.len(), 5);
        assert!(
            rows.iter()
                .enumerate()
                .all(|(i, r)| r.line == i && r.col_start == 0)
        );
        // Fold lines 0..=3: start row stays, interior hides.
        let rows = display_rows(&lines, &[(0, 3)], 80, false, 4);
        let got: Vec<(usize, usize, usize)> = rows
            .iter()
            .map(|r| (r.line, r.col_start, r.col_end))
            .collect();
        assert_eq!(got, vec![(0, 0, 8), (4, 0, 4)]);
        // Nested fold inside a folded range stays hidden; when
        // only the inner is folded the outer lines show.
        let nested = ["a {", "b {", "c();", "}", "}"];
        let rows = display_rows(&nested, &[(1, 3)], 80, false, 4);
        let got: Vec<usize> = rows.iter().map(|r| r.line).collect();
        assert_eq!(got, vec![0, 1, 4]);
        // Wrap splits long lines into segments of one line.
        let rows = display_rows(&["abcdefgh"], &[], 3, true, 4);
        let got: Vec<(usize, usize, usize)> = rows
            .iter()
            .map(|r| (r.line, r.col_start, r.col_end))
            .collect();
        assert_eq!(got, vec![(0, 0, 3), (0, 3, 6), (0, 6, 8)]);
        // visual_row_of: segment boundaries and folded carets.
        assert_eq!(visual_row_of(&rows, 0, 2), 0);
        assert_eq!(visual_row_of(&rows, 0, 3), 1);
        assert_eq!(visual_row_of(&rows, 0, 8), 2);
        let folded = display_rows(&lines, &[(0, 3)], 80, false, 4);
        assert_eq!(visual_row_of(&folded, 2, 0), 0); // inside fold -> fold start row
        assert_eq!(visual_row_of(&folded, 4, 1), 1);
    }

    #[test]
    fn diff_changed_lines_cases() {
        use std::collections::BTreeSet;
        let set = |v: &[usize]| v.iter().copied().collect::<BTreeSet<_>>();
        // Identical files: nothing changed.
        assert_eq!(
            diff_changed_lines(&["a", "b"], &["a", "b"]),
            (set(&[]), set(&[]))
        );
        // Insertion on the right only.
        assert_eq!(
            diff_changed_lines(&["a", "c"], &["a", "b", "c"]),
            (set(&[]), set(&[1]))
        );
        // Deletion on the left only.
        assert_eq!(
            diff_changed_lines(&["a", "b", "c"], &["a", "c"]),
            (set(&[1]), set(&[]))
        );
        // A changed line shows on both sides.
        assert_eq!(
            diff_changed_lines(&["a", "x"], &["a", "y"]),
            (set(&[1]), set(&[1]))
        );
        // Empty sides.
        assert_eq!(diff_changed_lines(&[], &["a"]), (set(&[]), set(&[0])));
        assert_eq!(diff_changed_lines(&["a"], &[]), (set(&[0]), set(&[])));
        assert_eq!(diff_changed_lines(&[], &[]), (set(&[]), set(&[])));
        // Repeated lines align by LCS, not greedily.
        assert_eq!(
            diff_changed_lines(&["a", "a", "b"], &["a", "b", "b"]),
            (set(&[1]), set(&[2]))
        );
    }

    #[test]
    fn convert_line_endings_cases() {
        assert_eq!(convert_line_endings("a\nb\n", true), "a\r\nb\r\n");
        assert_eq!(convert_line_endings("a\r\nb\r\n", false), "a\nb\n");
        // Mixed endings and lone CR normalize to the target.
        assert_eq!(
            convert_line_endings("a\r\nb\nc\rd", true),
            "a\r\nb\r\nc\r\nd"
        );
        assert_eq!(convert_line_endings("a\r\nb\nc\rd", false), "a\nb\nc\nd");
        // No trailing newline stays without one; empty stays empty.
        assert_eq!(convert_line_endings("a", true), "a");
        assert_eq!(convert_line_endings("", true), "");
        // Already-converted text is unchanged (idempotent).
        assert_eq!(convert_line_endings("a\nb", false), "a\nb");
    }

    #[test]
    fn looks_binary_cases() {
        assert!(looks_binary(b"PK\x03\x04\x00binary"));
        assert!(!looks_binary(b"plain text\nwith lines\n"));
        assert!(!looks_binary(&[]));
        // NUL beyond the 8 KiB sample does not count.
        let mut big = vec![b'a'; 9000];
        big.push(0);
        assert!(!looks_binary(&big));
    }

    #[test]
    fn reindent_levels_brace_and_python_cases() {
        // Brace languages: nesting, leading-closer dedent.
        let brace = [
            "fn main() {",
            "if x {",
            "work();",
            "}",
            "other();",
            "}",
            "after();",
        ];
        assert_eq!(reindent_levels(&brace, false), vec![0, 1, 2, 1, 1, 0, 0]);
        // Brackets in strings and comments do not count.
        let tricky = [
            "let s = \"}\";",
            "// { comment",
            "let t = '{';",
            "/* } */ f();",
            "g();",
        ];
        assert_eq!(reindent_levels(&tricky, false), vec![0, 0, 0, 0, 0]);
        // Unbalanced closers saturate at 0, never negative.
        assert_eq!(reindent_levels(&["}", "x();"], false), vec![0, 0]);
        // Python: `:` opens, elif/else/except dedent.
        let py = ["if x:", "a()", "elif y:", "b()", "else:", "c()", "d()"];
        assert_eq!(reindent_levels(&py, true), vec![0, 1, 0, 1, 0, 1, 1]);
        // Nested Python blocks.
        let nested = ["def f():", "if x:", "return 1", "return 2"];
        assert_eq!(reindent_levels(&nested, true), vec![0, 1, 2, 2]);
    }

    #[test]
    fn detect_indent_cases() {
        use editor_core::Editor;
        // Any tab-indented line means tabs.
        assert_eq!(
            detect_indent(&Editor::from_text("\tfoo\nbar\n\tbaz")),
            Some((crate::DEFAULT_TAB_SIZE, false))
        );
        // Most common space run wins (2-space file).
        assert_eq!(
            detect_indent(&Editor::from_text("  a\n  b\n    c\nplain")),
            Some((2, true))
        );
        // 4-space file (deeper levels do not outvote level 1).
        assert_eq!(
            detect_indent(&Editor::from_text("    a\n        b\n    c")),
            Some((4, true))
        );
        // No indentation anywhere: nothing to detect.
        assert_eq!(detect_indent(&Editor::from_text("abc\ndef")), None);
        // Whitespace-only lines do not count.
        assert_eq!(detect_indent(&Editor::from_text("   \nabc")), None);
    }

    #[test]
    fn close_dialog_result_mapping_and_proceed_rules() {
        use rfd::MessageDialogResult;
        assert_eq!(
            map_dialog_result(MessageDialogResult::Yes),
            CloseChoice::Save
        );
        assert_eq!(
            map_dialog_result(MessageDialogResult::No),
            CloseChoice::Discard
        );
        assert_eq!(
            map_dialog_result(MessageDialogResult::Cancel),
            CloseChoice::Cancel
        );
        // Discard always proceeds; Cancel never does.
        assert!(should_proceed_close(CloseChoice::Discard, None));
        assert!(!should_proceed_close(CloseChoice::Cancel, None));
        // Save proceeds only on an actual successful write.
        let saved = SaveOutcome::Saved(PathBuf::from("/tmp/x.rs"));
        assert!(should_proceed_close(CloseChoice::Save, Some(&saved)));
        assert!(!should_proceed_close(
            CloseChoice::Save,
            Some(&SaveOutcome::Cancelled)
        ));
        assert!(!should_proceed_close(
            CloseChoice::Save,
            Some(&SaveOutcome::Failed(
                PathBuf::from("/tmp/x.rs"),
                "nope".into()
            ))
        ));
        assert!(!should_proceed_close(CloseChoice::Save, None));
    }

    #[test]
    fn dirty_tab_indices_picks_dirty_in_order() {
        assert_eq!(dirty_tab_indices(&[]), Vec::<usize>::new());
        assert_eq!(dirty_tab_indices(&[false, false]), Vec::<usize>::new());
        assert_eq!(dirty_tab_indices(&[true]), vec![0]);
        assert_eq!(dirty_tab_indices(&[false, true, false, true]), vec![1, 3]);
    }

    #[test]
    fn child_window_env_and_args() {
        assert!(!is_child_window_env(None));
        assert!(is_child_window_env(Some(std::ffi::OsStr::new("1"))));
        assert!(is_child_window_env(Some(std::ffi::OsStr::new(""))));

        assert!(child_window_args(None).is_empty());
        let args = child_window_args(Some(Path::new("/tmp/data dir")));
        assert_eq!(
            args,
            vec![
                std::ffi::OsString::from("--config-dir"),
                std::ffi::OsString::from("/tmp/data dir"),
            ]
        );
    }

    #[test]
    fn menu_action_for_id_covers_every_command_menu_item() {
        // Every id menu_action_for_id handles must dispatch an
        // action; the clipboard/quit ids are handled in
        // dispatch_menu_event itself and return None here.
        for (id, action) in [
            (MENU_NEW_TAB, CommandAction::NewTab),
            (MENU_NEW_WINDOW, CommandAction::NewWindow),
            (MENU_OPEN_FILE, CommandAction::OpenFile),
            (MENU_OPEN_FOLDER, CommandAction::OpenFolder),
            (MENU_SAVE_AS, CommandAction::SaveAs),
            ("menu.save", CommandAction::Save),
            ("menu.close_tab", CommandAction::CloseTab),
            ("menu.undo", CommandAction::Undo),
            ("menu.redo", CommandAction::Redo),
            ("menu.find", CommandAction::Find),
            ("menu.find_in_files", CommandAction::FindInFiles),
            ("menu.toggle_sidebar", CommandAction::ToggleSidebar),
            ("menu.toggle_split", CommandAction::ToggleSplit),
            ("menu.goto_anything", CommandAction::GotoAnything),
            ("menu.python_console", CommandAction::PythonConsole),
        ] {
            assert_eq!(menu_action_for_id(id), Some(action), "{id}");
        }
        for id in [
            "menu.cut",
            "menu.copy",
            "menu.paste",
            "menu.quit",
            "menu.nope",
            "",
        ] {
            assert_eq!(menu_action_for_id(id), None, "{id}");
        }
    }

    #[test]
    fn status_language_rect_follows_the_status_prefix() {
        // "Ln 12, Col 3    " is 16 chars at 8px from pad 4: x = 132.
        let (x, y, w, h) = status_language_rect(4.0, 8.0, "Ln 12, Col 3    ", "Rust", 700.0, 20.0);
        assert_eq!((x, y, w, h), (132.0, 700.0, 34.0, 20.0));
    }
}

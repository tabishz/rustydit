//! Phase 3 Find in Files (`Cmd+Shift+F`): pure search/replace core
//! plus the overlay panel state machine (project-wide, and in a
//! folder = the workspace root for v1; a directory launch arg
//! already sets that root, see `workspace_root_for_paths`).
//!
//! Everything here is GUI-free. The heavy work (ignore-crate walk,
//! per-file reads, replace writes) runs on worker threads spawned
//! by [`spawn_search`] / [`spawn_replace`]; the UI thread only
//! polls the channels and renders the published results. Caps
//! bound every walk/scan: at most [`MAX_SEARCH_FILES`] files of at
//! most [`MAX_FILE_BYTES`] bytes, at most
//! [`MAX_MATCHES_PER_FILE`] matches per file and
//! [`MAX_TOTAL_MATCHES`] matches overall (truncation is reported
//! via [`SearchResults::truncated`], never silent). Binary files
//! (NUL byte) and non-UTF-8 files are skipped.
//!
//! Plain search reuses editor-core's find semantics exactly
//! ([`Buffer::find_all`](editor_core::Buffer::find_all) case /
//! whole-word options); regex search/replace use editor-core's
//! fancy-regex entry points (`$1` group expansion included).
//! Include/exclude globs are simple comma-separated patterns
//! matched on the workspace-relative path: `*` matches any run
//! except `/`, `**` (as a path segment) matches any number of
//! segments, `?` matches one non-`/` char. A pattern without `/`
//! also matches the file's basename, so `*.rs` hits at any depth.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use editor_core::{Buffer, Editor, FindOptions};

use crate::overlay::{KeyChord, KeyKind, LineInput};

/// Maximum files considered by one search walk.
pub const MAX_SEARCH_FILES: usize = 20_000;
/// Maximum bytes per file considered (search and replace alike).
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum matches kept per file.
pub const MAX_MATCHES_PER_FILE: usize = 200;
/// Maximum matches kept overall (further hits set `truncated`).
pub const MAX_TOTAL_MATCHES: usize = 5_000;
/// Trimmed snippet length cap (chars) for one result row.
pub const MAX_SNIPPET_CHARS: usize = 200;

// ---------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------

/// One Find-in-Files search/replace request (all plain data).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FindFilesOptions {
    /// Plain pattern, or a fancy-regex pattern when `regex`.
    pub pattern: String,
    /// Replacement text (`$1` expansion in regex mode).
    pub replacement: String,
    /// Plain-mode option (ignored by the regex engine, like the
    /// find bar).
    pub case_sensitive: bool,
    /// Plain-mode option (ignored by the regex engine).
    pub whole_word: bool,
    /// Use fancy-regex instead of plain-text find.
    pub regex: bool,
    /// Include globs (empty = every file). See the module docs.
    pub include_globs: Vec<String>,
    /// Exclude globs (win over the includes).
    pub exclude_globs: Vec<String>,
}

impl FindFilesOptions {
    /// Plain-text find options for this request's toggles.
    pub fn find_options(&self) -> FindOptions {
        FindOptions {
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
        }
    }
}

/// Splits a comma-separated glob field into trimmed, non-empty
/// patterns.
pub fn parse_globs(field: &str) -> Vec<String> {
    field
        .split(',')
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------------
// Glob matching (on the workspace-relative path)
// ---------------------------------------------------------------------

/// One path segment (`*`/`?` wildcards, no `/` inside).
fn segment_matches(pattern: &str, segment: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = segment.chars().collect();
    fn rec(pat: &[char], text: &[char]) -> bool {
        if pat.is_empty() {
            return text.is_empty();
        }
        match pat[0] {
            '*' => {
                // `*` (and a doubled `**` inside a segment) matches
                // any run within this segment.
                let mut rest = pat;
                while rest.first() == Some(&'*') {
                    rest = &rest[1..];
                }
                (0..=text.len()).any(|skip| rec(rest, &text[skip..]))
            }
            '?' => !text.is_empty() && rec(&pat[1..], &text[1..]),
            c => !text.is_empty() && text[0] == c && rec(&pat[1..], &text[1..]),
        }
    }
    rec(&pat, &text)
}

/// Matches `pattern` against the `/`-separated `rel_path`
/// segments; a `**` segment matches zero or more whole segments.
fn path_matches(pattern: &str, rel_path: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    let text_segs: Vec<&str> = rel_path.split('/').collect();
    fn rec(pat: &[&str], text: &[&str]) -> bool {
        if pat.is_empty() {
            return text.is_empty();
        }
        if pat[0] == "**" {
            return (0..=text.len()).any(|skip| rec(&pat[1..], &text[skip..]));
        }
        !text.is_empty() && segment_matches(pat[0], text[0]) && rec(&pat[1..], &text[1..])
    }
    rec(&pat_segs, &text_segs)
}

/// Whether `pattern` matches `rel_path`: against the whole
/// relative path, or (for slash-free patterns) its basename.
pub fn glob_matches(pattern: &str, rel_path: &str) -> bool {
    let pattern = pattern.trim().trim_matches('/');
    if pattern.is_empty() {
        return false;
    }
    if path_matches(pattern, rel_path) {
        return true;
    }
    if !pattern.contains('/') {
        let base = rel_path.rsplit('/').next().unwrap_or(rel_path);
        return segment_matches(pattern, base);
    }
    false
}

/// Whether a workspace-relative path passes the include/exclude
/// globs: excludes veto; a non-empty include list must match.
pub fn path_included(rel_path: &Path, include: &[String], exclude: &[String]) -> bool {
    let rel = rel_path.to_string_lossy().replace('\\', "/");
    if exclude.iter().any(|g| glob_matches(g, &rel)) {
        return false;
    }
    include.is_empty() || include.iter().any(|g| glob_matches(g, &rel))
}

// ---------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------

/// One match: where it lives, plus the trimmed line for display.
/// `line`/`col_char` are 0-based; `byte..byte_end` is the match
/// extent in the file (editor jump targets convert it back to
/// char indices in the open buffer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMatch {
    pub path: PathBuf,
    pub line: usize,
    pub col_char: usize,
    pub byte: usize,
    pub byte_end: usize,
    pub snippet: String,
}

/// All matches in one file, in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileGroup {
    pub path: PathBuf,
    pub matches: Vec<FileMatch>,
}

/// One search run's outcome, groups sorted by path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchResults {
    pub groups: Vec<FileGroup>,
    /// Files actually read and searched (size/binary/UTF-8 gates).
    pub files_searched: usize,
    /// Total matches kept (capped at [`MAX_TOTAL_MATCHES`]).
    pub total_matches: usize,
    /// True when a cap (per-file or total) dropped further hits.
    pub truncated: bool,
    /// Non-fatal error (e.g. an invalid regex), match-free.
    pub error: Option<String>,
}

impl SearchResults {
    /// Files with at least one kept match.
    pub fn matched_files(&self) -> usize {
        self.groups.len()
    }

    /// Paths of the matched files, in group order (replace input).
    pub fn paths(&self) -> Vec<PathBuf> {
        self.groups.iter().map(|g| g.path.clone()).collect()
    }

    /// The `flat`-th match across all groups (panel selection),
    /// in group order.
    pub fn flat_match(&self, flat: usize) -> Option<&FileMatch> {
        let mut seen = 0usize;
        for group in &self.groups {
            if flat < seen + group.matches.len() {
                return group.matches.get(flat - seen);
            }
            seen += group.matches.len();
        }
        None
    }
}

/// One replace run's outcome.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReplaceResults {
    /// Matches replaced across all files (even when the
    /// replacement text happened to equal the match).
    pub replacements: usize,
    /// Files actually rewritten on disk.
    pub changed_files: Vec<PathBuf>,
    /// Per-file problems (skipped/unwritable), human-readable.
    pub errors: Vec<String>,
}

// ---------------------------------------------------------------------
// Pure per-text search / replace (editor-core semantics)
// ---------------------------------------------------------------------

fn trimmed_snippet(buffer: &Buffer, line: usize) -> String {
    let raw = buffer.line_content(line);
    let trimmed = raw.trim();
    trimmed.chars().take(MAX_SNIPPET_CHARS).collect()
}

/// All matches of `options.pattern` in `text` (as if it lived at
/// `path`), capped at [`MAX_MATCHES_PER_FILE`]. Empty pattern =
/// no matches; an invalid regex is an `Err` string.
pub fn search_in_text(
    path: &Path,
    text: &str,
    options: &FindFilesOptions,
) -> Result<Vec<FileMatch>, String> {
    if options.pattern.is_empty() {
        return Ok(Vec::new());
    }
    let buffer = Buffer::from_text(text);
    let ranges: Vec<Range<usize>> = if options.regex {
        buffer
            .regex_find_all(&options.pattern)
            .map_err(|e| e.to_string())?
    } else {
        buffer.find_all(&options.pattern, &options.find_options())
    };
    let mut out = Vec::new();
    for range in ranges {
        let (line, col_char) = buffer.char_to_line_col(range.start);
        out.push(FileMatch {
            path: path.to_path_buf(),
            line,
            col_char,
            byte: buffer.char_to_byte(range.start),
            byte_end: buffer.char_to_byte(range.end),
            snippet: trimmed_snippet(&buffer, line),
        });
        if out.len() >= MAX_MATCHES_PER_FILE {
            break;
        }
    }
    Ok(out)
}

/// Replaces every match in `text` via editor-core (one undo
/// transaction, discarded here), returning `(new_text, count)`.
/// Regex mode expands `$1` groups fancy-regex-style.
pub fn replace_in_text(text: &str, options: &FindFilesOptions) -> Result<(String, usize), String> {
    if options.pattern.is_empty() {
        return Ok((text.to_string(), 0));
    }
    let mut editor = Editor::from_text(text);
    let count = if options.regex {
        editor
            .regex_replace_all(&options.pattern, &options.replacement)
            .map_err(|e| e.to_string())?
    } else {
        editor.replace_all(
            &options.pattern,
            &options.replacement,
            &options.find_options(),
        )
    };
    Ok((editor.text(), count))
}

// ---------------------------------------------------------------------
// Whole-tree search / replace (runs on a worker thread)
// ---------------------------------------------------------------------

/// Reads `path` as searchable text: a regular file of at most
/// [`MAX_FILE_BYTES`], valid UTF-8, no NUL byte. `Err` explains
/// each skip (oversize / binary / unreadable / not UTF-8).
fn read_searchable(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a file", path.display()));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{}: larger than {} bytes (skipped)",
            path.display(),
            MAX_FILE_BYTES
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.contains(&0) {
        return Err(format!("{}: binary file (skipped)", path.display()));
    }
    String::from_utf8(bytes).map_err(|_| format!("{}: not UTF-8 (skipped)", path.display()))
}

/// Files under `root` passing the include/exclude globs: the
/// ignore-crate walk (standard filters: `.gitignore`, hidden,
/// …), sorted, capped at [`MAX_SEARCH_FILES`] *matching* files.
pub fn collect_search_files(root: &Path, options: &FindFilesOptions) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .standard_filters(true)
        .build();
    for entry in walker {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.into_path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if !path_included(rel, &options.include_globs, &options.exclude_globs) {
            continue;
        }
        files.push(path);
        if files.len() >= MAX_SEARCH_FILES {
            break;
        }
    }
    files.sort();
    files
}

/// Searches the tree at `root` for `options.pattern`. Synchronous
/// (call from a worker thread — see [`spawn_search`]); an invalid
/// regex or everything-capped result is reported in the returned
/// struct, never panicked.
pub fn search_files(root: &Path, options: &FindFilesOptions) -> SearchResults {
    let mut results = SearchResults::default();
    if options.pattern.is_empty() {
        results.files_searched = 0;
        return results;
    }
    // Validate the regex once, up front (empty-buffer probe).
    if options.regex {
        if let Err(e) = Buffer::from_text("").regex_find_all(&options.pattern) {
            results.error = Some(e.to_string());
            return results;
        }
    }
    for path in collect_search_files(root, options) {
        if results.total_matches >= MAX_TOTAL_MATCHES {
            results.truncated = true;
            break;
        }
        let Ok(text) = read_searchable(&path) else {
            continue;
        };
        results.files_searched += 1;
        let mut matches = match search_in_text(&path, &text, options) {
            Ok(m) => m,
            Err(e) => {
                results.error = Some(e);
                return results;
            }
        };
        if matches.len() >= MAX_MATCHES_PER_FILE {
            results.truncated = true;
        }
        let room = MAX_TOTAL_MATCHES - results.total_matches;
        if matches.len() > room {
            matches.truncate(room);
            results.truncated = true;
        }
        if !matches.is_empty() {
            results.total_matches += matches.len();
            results.groups.push(FileGroup { path, matches });
        }
    }
    results
}

/// Rewrites each file in `files` with [`replace_in_text`],
/// writing only files whose content actually changes.
/// Synchronous (call from a worker thread — see
/// [`spawn_replace`]).
pub fn apply_replace(files: &[PathBuf], options: &FindFilesOptions) -> ReplaceResults {
    let mut out = ReplaceResults::default();
    if options.pattern.is_empty() {
        return out;
    }
    for path in files {
        let text = match read_searchable(path) {
            Ok(t) => t,
            Err(e) => {
                out.errors.push(e);
                continue;
            }
        };
        match replace_in_text(&text, options) {
            Ok((new_text, count)) => {
                out.replacements += count;
                if count > 0 && new_text != text {
                    match std::fs::write(path, &new_text) {
                        Ok(()) => out.changed_files.push(path.clone()),
                        Err(e) => {
                            out.errors.push(format!("{}: {e}", path.display()));
                        }
                    }
                }
            }
            Err(e) => out.errors.push(format!("{}: {e}", path.display())),
        }
    }
    out
}

/// Applies the replacement to exactly the files in `results`.
pub fn apply_replace_to_results(
    results: &SearchResults,
    options: &FindFilesOptions,
) -> ReplaceResults {
    apply_replace(&results.paths(), options)
}

/// Spawns a one-shot tree search on a worker thread. The
/// receiver yields the results exactly once; the UI polls it
/// non-blockingly and may drop it to abandon a stale search.
pub fn spawn_search(root: PathBuf, options: FindFilesOptions) -> Receiver<SearchResults> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let results = search_files(&root, &options);
        let _ = tx.send(results);
    });
    rx
}

/// Spawns a one-shot replace-all on a worker thread (file
/// writes happen there, never on the UI thread).
pub fn spawn_replace(files: Vec<PathBuf>, options: FindFilesOptions) -> Receiver<ReplaceResults> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let results = apply_replace(&files, &options);
        let _ = tx.send(results);
    });
    rx
}

// ---------------------------------------------------------------------
// Panel state machine (GUI-free; App draws + hit-tests it)
// ---------------------------------------------------------------------

/// Which panel field currently has keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindFilesFocus {
    Find,
    Replace,
    Include,
    Exclude,
}

/// Clickable parts of the rendered panel (hit-tested by App).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindFilesClick {
    FindField,
    ReplaceField,
    IncludeField,
    ExcludeField,
    ToggleCase,
    ToggleWholeWord,
    ToggleRegex,
    ReplaceAllButton,
    /// The "Folder…" button: search an arbitrary folder
    /// instead of the workspace root.
    ChooseFolder,
}

/// What the panel did with a key/click; App executes the search,
/// jump, and replace side effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindFilesAction {
    /// Not ours: App falls through to normal editor handling.
    Unhandled,
    /// Consumed, redraw only.
    Consumed,
    /// A field/toggle changed: App re-runs the search.
    TextChanged,
    /// A toggle flipped: App re-runs the search.
    Toggled,
    /// Focus moved between fields: redraw only.
    FocusChanged,
    /// Enter: jump to the selected (or first) match.
    JumpSelected,
    /// `Cmd+Enter` / Replace All button: replace in result files.
    ReplaceAll,
    /// Folder button: App opens a folder picker and re-searches.
    ChooseFolder,
    /// ArrowUp/Down moved the result selection: redraw only.
    SelectionMoved,
    /// Esc (or `Cmd+Shift+F` again): panel closed.
    Closed,
}

/// One rendered result row: a file header or one match line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayRow {
    /// File header; `first_flat` is its first match's flat index.
    Header {
        path: PathBuf,
        count: usize,
        first_flat: usize,
    },
    /// One match line; `flat` is its index across all groups.
    Match { flat: usize },
}

/// The Find-in-Files panel: four single-line fields, the three
/// toggles, the last search results, and the flat selection.
/// Field contents and results survive a close (next open keeps
/// them, Sublime-style).
#[derive(Debug, Clone)]
pub struct FindFilesState {
    open: bool,
    focus: FindFilesFocus,
    find: LineInput,
    replace: LineInput,
    include: LineInput,
    exclude: LineInput,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    results: SearchResults,
    selected: Option<usize>,
    searching: bool,
    message: Option<String>,
    /// Explicit search folder; `None` searches the workspace
    /// root (App supplies it).
    folder: Option<PathBuf>,
}

impl Default for FindFilesState {
    fn default() -> Self {
        Self::new()
    }
}

impl FindFilesState {
    /// Creates a closed panel (case-insensitive plain search).
    pub fn new() -> Self {
        Self {
            open: false,
            focus: FindFilesFocus::Find,
            find: LineInput::new(),
            replace: LineInput::new(),
            include: LineInput::new(),
            exclude: LineInput::new(),
            case_sensitive: false,
            whole_word: false,
            regex: false,
            results: SearchResults::default(),
            selected: None,
            searching: false,
            message: None,
            folder: None,
        }
    }

    /// Whether the panel is currently shown.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The explicit search folder, if one was chosen.
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    /// Sets (or clears, with `None`) the explicit search folder.
    pub fn set_folder(&mut self, folder: Option<PathBuf>) {
        self.folder = folder;
    }

    /// The field with keyboard focus.
    pub fn focus(&self) -> FindFilesFocus {
        self.focus
    }

    pub fn find_input(&self) -> &LineInput {
        &self.find
    }

    pub fn replace_input(&self) -> &LineInput {
        &self.replace
    }

    pub fn include_input(&self) -> &LineInput {
        &self.include
    }

    pub fn exclude_input(&self) -> &LineInput {
        &self.exclude
    }

    /// The input that receives typed text.
    pub fn focused_input(&self) -> &LineInput {
        match self.focus {
            FindFilesFocus::Find => &self.find,
            FindFilesFocus::Replace => &self.replace,
            FindFilesFocus::Include => &self.include,
            FindFilesFocus::Exclude => &self.exclude,
        }
    }

    fn focused_input_mut(&mut self) -> &mut LineInput {
        match self.focus {
            FindFilesFocus::Find => &mut self.find,
            FindFilesFocus::Replace => &mut self.replace,
            FindFilesFocus::Include => &mut self.include,
            FindFilesFocus::Exclude => &mut self.exclude,
        }
    }

    /// Places the focused field's caret (mouse click in a field).
    pub fn set_focused_caret(&mut self, at: usize) {
        self.focused_input_mut().set_caret(at);
    }

    /// Gives keyboard focus to a field (mouse click / Tab cycle).
    pub fn focus_field(&mut self, focus: FindFilesFocus) {
        self.focus = focus;
    }

    pub fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    pub fn whole_word(&self) -> bool {
        self.whole_word
    }

    pub fn is_regex(&self) -> bool {
        self.regex
    }

    /// The current search request built from the fields.
    pub fn options(&self) -> FindFilesOptions {
        FindFilesOptions {
            pattern: self.find.text().to_string(),
            replacement: self.replace.text().to_string(),
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            regex: self.regex,
            include_globs: parse_globs(self.include.text()),
            exclude_globs: parse_globs(self.exclude.text()),
        }
    }

    /// The last completed search results.
    pub fn results(&self) -> &SearchResults {
        &self.results
    }

    /// Flat index of the selected match, if any.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// The selected match (or the first, when nothing is selected
    /// yet but results exist) — Enter's jump target.
    pub fn selected_match(&self) -> Option<&FileMatch> {
        let flat = self.selected.or(Some(0))?;
        self.results
            .flat_match(flat.min(self.results.total_matches.saturating_sub(1)))
    }

    /// Whether a worker search is in flight.
    pub fn is_searching(&self) -> bool {
        self.searching
    }

    /// Marks whether a worker search is in flight (App-owned).
    pub fn set_searching(&mut self, searching: bool) {
        self.searching = searching;
    }

    /// A transient status line (counts, replace report, errors).
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Sets the transient status line.
    pub fn set_message(&mut self, message: Option<String>) {
        self.message = message;
    }

    /// Opens the panel: focus to the find field, or the replace
    /// field (select-all, for quick retyping) when
    /// `replace_focused` (the Replace in Files command).
    pub fn open_panel(&mut self, replace_focused: bool) {
        self.open = true;
        self.focus = if replace_focused {
            FindFilesFocus::Replace
        } else {
            FindFilesFocus::Find
        };
        self.focused_input_mut().select_all();
    }

    /// Closes the panel (Esc); contents/results are kept.
    pub fn close(&mut self) {
        self.open = false;
        self.focus = FindFilesFocus::Find;
    }

    /// Installs fresh results (worker completion): selection
    /// resets to the first match; a status message survives (the
    /// post-replace re-search reports through it).
    pub fn set_results(&mut self, results: SearchResults) {
        self.selected = if results.total_matches > 0 {
            Some(0)
        } else {
            None
        };
        self.results = results;
        self.searching = false;
    }

    /// Drops the results (empty pattern): selection clears.
    pub fn clear_results(&mut self) {
        self.results = SearchResults::default();
        self.selected = None;
        self.searching = false;
    }

    /// Selects flat match `flat` (clamped); false when no results.
    pub fn select_flat(&mut self, flat: usize) -> bool {
        if self.results.total_matches == 0 {
            self.selected = None;
            return false;
        }
        self.selected = Some(flat.min(self.results.total_matches - 1));
        true
    }

    /// Moves the selection by `delta` matches, wrapping around
    /// (picker-style). Returns whether a selection exists.
    pub fn move_selection(&mut self, delta: i32) -> bool {
        let total = self.results.total_matches;
        if total == 0 {
            self.selected = None;
            return false;
        }
        let cur = self.selected.unwrap_or(0) as i32;
        let next = (cur + delta).rem_euclid(total as i32);
        self.selected = Some(next as usize);
        true
    }

    /// Flattens the results into rendered rows (header + match
    /// lines per file).
    pub fn display_rows(&self) -> Vec<DisplayRow> {
        let mut rows = Vec::new();
        let mut flat = 0usize;
        for group in &self.results.groups {
            rows.push(DisplayRow::Header {
                path: group.path.clone(),
                count: group.matches.len(),
                first_flat: flat,
            });
            for _ in &group.matches {
                rows.push(DisplayRow::Match { flat });
                flat += 1;
            }
        }
        rows
    }

    /// First rendered row of the window keeping the selected
    /// match visible (same rule as the picker window).
    pub fn window_start(&self, rendered: usize, rows: &[DisplayRow]) -> usize {
        if rendered == 0 || rows.len() <= rendered {
            return 0;
        }
        let selected_row = self.selected.and_then(|flat| {
            rows.iter()
                .position(|r| matches!(r, DisplayRow::Match { flat: f } if *f == flat))
        });
        selected_row.map_or(0, |row| {
            row.saturating_sub(rendered - 1).min(rows.len() - rendered)
        })
    }

    /// Flips case-sensitive matching (`Cmd+Alt+C` / the `Aa` hint).
    pub fn toggle_case(&mut self) {
        self.case_sensitive = !self.case_sensitive;
        self.message = None;
    }

    /// Flips whole-word matching (`Cmd+Alt+W` / the `W` hint).
    pub fn toggle_whole_word(&mut self) {
        self.whole_word = !self.whole_word;
        self.message = None;
    }

    /// Flips regex mode (`Cmd+Alt+R` / the `.*` hint).
    pub fn toggle_regex(&mut self) {
        self.regex = !self.regex;
        self.message = None;
    }

    /// Handles a mouse click on a panel part (result rows are
    /// App's: they jump immediately). Field clicks only move
    /// focus here (App places the caret from the x position).
    pub fn handle_click(&mut self, target: FindFilesClick) -> FindFilesAction {
        match target {
            FindFilesClick::FindField => {
                self.focus_field(FindFilesFocus::Find);
                FindFilesAction::FocusChanged
            }
            FindFilesClick::ReplaceField => {
                self.focus_field(FindFilesFocus::Replace);
                FindFilesAction::FocusChanged
            }
            FindFilesClick::IncludeField => {
                self.focus_field(FindFilesFocus::Include);
                FindFilesAction::FocusChanged
            }
            FindFilesClick::ExcludeField => {
                self.focus_field(FindFilesFocus::Exclude);
                FindFilesAction::FocusChanged
            }
            FindFilesClick::ToggleCase => {
                self.toggle_case();
                FindFilesAction::Toggled
            }
            FindFilesClick::ToggleWholeWord => {
                self.toggle_whole_word();
                FindFilesAction::Toggled
            }
            FindFilesClick::ToggleRegex => {
                self.toggle_regex();
                FindFilesAction::Toggled
            }
            FindFilesClick::ReplaceAllButton => FindFilesAction::ReplaceAll,
            FindFilesClick::ChooseFolder => FindFilesAction::ChooseFolder,
        }
    }

    /// Inserts committed IME text into the focused field. Returns
    /// whether the text changed (App then re-runs the search).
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

    fn cycle_focus(&mut self, backwards: bool) {
        let order = [
            FindFilesFocus::Find,
            FindFilesFocus::Replace,
            FindFilesFocus::Include,
            FindFilesFocus::Exclude,
        ];
        let idx = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        let next = if backwards {
            (idx + order.len() - 1) % order.len()
        } else {
            (idx + 1) % order.len()
        };
        self.focus = order[next];
    }

    /// Routes one key press while the panel is open. Bindings:
    /// Enter jump to the match, `Cmd+Enter` replace in files,
    /// ArrowUp/Down move the result selection, Tab cycle fields,
    /// `Cmd+Shift+F` close, Esc close, `Cmd+Alt+C/W/R` toggles,
    /// `Cmd+A` select-all in the field. Plain editing keys act on
    /// the focused field. Anything else is `Unhandled` (App falls
    /// through to editor commands like undo/save).
    pub fn handle_key(&mut self, chord: &KeyChord) -> FindFilesAction {
        if !self.open {
            return FindFilesAction::Unhandled;
        }
        let extend = chord.shift;
        match chord.key {
            KeyKind::Escape if !chord.cmd && !chord.ctrl && !chord.alt => {
                self.close();
                FindFilesAction::Closed
            }
            KeyKind::Enter => {
                if chord.cmd && !chord.ctrl {
                    FindFilesAction::ReplaceAll
                } else if !chord.alt && !chord.ctrl {
                    FindFilesAction::JumpSelected
                } else {
                    FindFilesAction::Consumed
                }
            }
            KeyKind::Tab if !chord.cmd && !chord.ctrl && !chord.alt => {
                self.cycle_focus(extend);
                FindFilesAction::FocusChanged
            }
            KeyKind::ArrowUp if !chord.cmd && !chord.alt && !chord.ctrl && !extend => {
                if self.move_selection(-1) {
                    FindFilesAction::SelectionMoved
                } else {
                    FindFilesAction::Consumed
                }
            }
            KeyKind::ArrowDown if !chord.cmd && !chord.alt && !chord.ctrl && !extend => {
                if self.move_selection(1) {
                    FindFilesAction::SelectionMoved
                } else {
                    FindFilesAction::Consumed
                }
            }
            KeyKind::Backspace => {
                if chord.cmd && !chord.alt && !chord.ctrl {
                    self.focused_input_mut().delete_to_start();
                } else if chord.alt && !chord.cmd && !chord.ctrl {
                    self.focused_input_mut().delete_word_backward();
                } else if !chord.cmd && !chord.alt && !chord.ctrl {
                    self.focused_input_mut().backspace();
                } else {
                    return FindFilesAction::Consumed;
                }
                self.message = None;
                FindFilesAction::TextChanged
            }
            KeyKind::Delete => {
                if !chord.cmd && !chord.alt && !chord.ctrl {
                    self.focused_input_mut().delete_forward();
                    self.message = None;
                    FindFilesAction::TextChanged
                } else {
                    FindFilesAction::Consumed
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
                    return FindFilesAction::Consumed;
                }
                FindFilesAction::Consumed
            }
            KeyKind::ArrowRight => {
                if chord.alt && !chord.cmd && !chord.ctrl {
                    self.focused_input_mut().move_word_right(extend);
                } else if chord.cmd && !chord.alt && !chord.ctrl {
                    self.focused_input_mut().end(extend);
                } else if !chord.alt && !chord.ctrl {
                    self.focused_input_mut().move_right(extend);
                } else {
                    return FindFilesAction::Consumed;
                }
                FindFilesAction::Consumed
            }
            KeyKind::Home => {
                self.focused_input_mut().home(extend);
                FindFilesAction::Consumed
            }
            KeyKind::End => {
                self.focused_input_mut().end(extend);
                FindFilesAction::Consumed
            }
            KeyKind::Character(c) => self.handle_character(chord, c),
            _ => FindFilesAction::Unhandled,
        }
    }

    fn handle_character(&mut self, chord: &KeyChord, c: char) -> FindFilesAction {
        if chord.cmd && chord.shift && !chord.alt && !chord.ctrl && c.eq_ignore_ascii_case(&'f') {
            self.close();
            return FindFilesAction::Closed;
        }
        if chord.cmd && chord.alt && !chord.ctrl {
            match c.to_ascii_lowercase() {
                'c' => {
                    self.toggle_case();
                    FindFilesAction::Toggled
                }
                'w' => {
                    self.toggle_whole_word();
                    FindFilesAction::Toggled
                }
                'r' => {
                    self.toggle_regex();
                    FindFilesAction::Toggled
                }
                _ => FindFilesAction::Consumed,
            }
        } else if chord.cmd && !chord.alt && !chord.ctrl {
            match c.to_ascii_lowercase() {
                'a' => {
                    self.focused_input_mut().select_all();
                    FindFilesAction::Consumed
                }
                'f' => {
                    self.focus = FindFilesFocus::Find;
                    self.find.select_all();
                    FindFilesAction::FocusChanged
                }
                // Undo/save/copy/paste/... stay editor commands.
                _ => FindFilesAction::Unhandled,
            }
        } else if chord.ctrl && !chord.cmd && !chord.alt {
            match c.to_ascii_lowercase() {
                'a' => {
                    self.focused_input_mut().home(chord.shift);
                    FindFilesAction::Consumed
                }
                'e' => {
                    self.focused_input_mut().end(chord.shift);
                    FindFilesAction::Consumed
                }
                _ => FindFilesAction::Unhandled,
            }
        } else if chord.alt {
            FindFilesAction::Unhandled
        } else {
            let mut buf = [0u8; 4];
            self.focused_input_mut().insert_str(c.encode_utf8(&mut buf));
            self.message = None;
            FindFilesAction::TextChanged
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn opts(pattern: &str) -> FindFilesOptions {
        FindFilesOptions {
            pattern: pattern.to_string(),
            ..Default::default()
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rustedit-findfiles-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn glob_include_exclude_filtering() {
        assert_eq!(parse_globs(" *.rs , ,*.md,  "), ["*.rs", "*.md"]);
        assert!(parse_globs("").is_empty());
        // Slash-free patterns match the basename at any depth.
        assert!(glob_matches("*.rs", "a.rs"));
        assert!(glob_matches("*.rs", "src/deep/a.rs"));
        assert!(!glob_matches("*.rs", "src/a.md"));
        assert!(!glob_matches("*.rs", "a.rs.bak"));
        // Slashed patterns anchor at the relative root; `*` stays
        // inside one segment, `**` crosses segments.
        assert!(glob_matches("src/*.rs", "src/a.rs"));
        assert!(!glob_matches("src/*.rs", "src/sub/a.rs"));
        assert!(!glob_matches("src/*.rs", "other/a.rs"));
        assert!(glob_matches("**/*.rs", "a.rs"));
        assert!(glob_matches("**/*.rs", "src/sub/a.rs"));
        assert!(glob_matches("src/**", "src/sub/a.rs"));
        assert!(glob_matches("src/**/*.rs", "src/a.rs"));
        assert!(glob_matches("src/**/*.rs", "src/x/y/a.rs"));
        assert!(glob_matches("a?.txt", "ab.txt"));
        assert!(!glob_matches("a?.txt", "a/b.txt"));
        assert!(!glob_matches("", "a.rs"));
        // Exclude vetoes; empty include admits everything else.
        let inc = parse_globs("*.rs");
        let exc = parse_globs("src/gen/**, *_gen.rs");
        assert!(path_included(Path::new("src/a.rs"), &inc, &exc));
        assert!(!path_included(Path::new("src/gen/a.rs"), &inc, &exc));
        assert!(!path_included(Path::new("src/a_gen.rs"), &inc, &exc));
        assert!(!path_included(Path::new("README.md"), &inc, &[]));
        assert!(path_included(Path::new("anything.txt"), &[], &[]));
    }

    #[test]
    fn search_in_text_lines_cols_and_options() {
        let text = "fn render() {}\nlet Render = render_helper();\nrender();\n";
        let path = Path::new("a.rs");
        // Default: case-insensitive substring, `render_helper` too.
        let hits = search_in_text(path, text, &opts("render")).unwrap();
        assert_eq!(hits.len(), 4, "{hits:?}");
        assert_eq!((hits[0].line, hits[0].col_char, hits[0].byte), (0, 3, 3));
        assert_eq!((hits[1].line, hits[1].col_char), (1, 4));
        assert_eq!(&text[hits[0].byte..hits[0].byte_end], "render");
        assert_eq!(hits[2].snippet, "let Render = render_helper();");
        assert_eq!((hits[3].line, hits[3].col_char), (2, 0));
        // Case-sensitive: only the exact-case hits.
        let mut o = opts("render");
        o.case_sensitive = true;
        assert_eq!(search_in_text(path, text, &o).unwrap().len(), 3);
        // Whole word: `render_helper` drops out.
        let mut o = opts("render");
        o.case_sensitive = true;
        o.whole_word = true;
        let hits = search_in_text(path, text, &o).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].line, 2);
        // Empty pattern, and per-file cap.
        assert!(search_in_text(path, text, &opts("")).unwrap().is_empty());
        let many = "x ".repeat(300);
        let hits = search_in_text(path, &many, &opts("x")).unwrap();
        assert_eq!(hits.len(), MAX_MATCHES_PER_FILE);
    }

    #[test]
    fn search_in_text_regex_and_errors() {
        let text = "abc123 def\nabc456\n";
        let mut o = opts(r"abc\d+");
        o.regex = true;
        let hits = search_in_text(Path::new("a.txt"), text, &o).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(&text[hits[1].byte..hits[1].byte_end], "abc456");
        assert_eq!((hits[1].line, hits[1].col_char), (1, 0));
        // Regex ignores the plain case/whole-word toggles (the
        // find-bar semantics): `ABC` still doesn't match `abc`.
        let mut o = opts("ABC");
        o.regex = true;
        o.case_sensitive = false;
        assert!(
            search_in_text(Path::new("a.txt"), text, &o)
                .unwrap()
                .is_empty()
        );
        // Invalid regex is an Err, not a panic.
        let mut o = opts("(");
        o.regex = true;
        assert!(search_in_text(Path::new("a.txt"), text, &o).is_err());
        // Replace: plain whole-word and regex `$1` expansion.
        let mut o = opts("render");
        o.case_sensitive = true;
        o.whole_word = true;
        o.replacement = "draw".to_string();
        let (out, n) = replace_in_text("render render_helper render\n", &o).unwrap();
        assert_eq!((out.as_str(), n), ("draw render_helper draw\n", 2));
        let mut o = opts(r"([a-z]+)(\d+)");
        o.regex = true;
        o.replacement = "$2$1".to_string();
        let (out, n) = replace_in_text("abc123 x9\n", &o).unwrap();
        assert_eq!((out.as_str(), n), ("123abc 9x\n", 2));
        let mut o = opts("(");
        o.regex = true;
        assert!(replace_in_text("x", &o).is_err());
    }

    #[test]
    fn tree_search_and_replace_on_temp_fixture() {
        let dir = temp_dir("tree");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.rs"), "render();\nRender();\n").unwrap();
        std::fs::write(dir.join("sub/b.md"), "render docs\n").unwrap();
        std::fs::write(dir.join("c.rs"), "nothing here\n").unwrap();
        std::fs::write(dir.join("skip.rs"), "render();\n").unwrap();
        // Binary (NUL) and oversize files are skipped, not searched.
        std::fs::write(dir.join("bin.dat"), b"render\0bytes").unwrap();
        let mut big = vec![b'x'; (MAX_FILE_BYTES + 1) as usize];
        big.extend_from_slice(b"render");
        std::fs::write(dir.join("big.txt"), big).unwrap();

        let mut o = opts("render");
        o.exclude_globs = parse_globs("skip.rs");
        let results = search_files(&dir, &o);
        assert!(results.error.is_none(), "{results:?}");
        assert_eq!(results.total_matches, 3, "{results:?}");
        assert_eq!(results.matched_files(), 2);
        // Sorted by path: a.rs before sub/b.md.
        assert_eq!(results.groups[0].path, dir.join("a.rs"));
        assert_eq!(results.groups[1].path, dir.join("sub/b.md"));
        assert_eq!(results.flat_match(2).map(|m| m.line), Some(0));
        // Read and searched: a.rs, sub/b.md, c.rs (skip.rs is
        // glob-excluded pre-read; bin.dat/big.txt fail the gates).
        assert_eq!(results.files_searched, 3);

        // Include glob narrows to .md only.
        let mut o2 = opts("render");
        o2.include_globs = parse_globs("*.md");
        let md_only = search_files(&dir, &o2);
        assert_eq!(md_only.total_matches, 1);
        assert_eq!(md_only.groups[0].path, dir.join("sub/b.md"));

        // Invalid regex surfaces as results.error with no hits.
        let mut o3 = opts("(");
        o3.regex = true;
        let bad = search_files(&dir, &o3);
        assert!(bad.error.is_some() && bad.total_matches == 0);

        // Replace across the result files; assert exact contents.
        let mut rep = opts("render");
        rep.exclude_globs = parse_globs("skip.rs");
        rep.replacement = "draw".to_string();
        let out = apply_replace_to_results(&results, &rep);
        assert_eq!(out.replacements, 3, "{out:?}");
        assert_eq!(out.changed_files.len(), 2);
        assert!(out.errors.is_empty(), "{out:?}");
        assert_eq!(
            std::fs::read_to_string(dir.join("a.rs")).unwrap(),
            "draw();\ndraw();\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("sub/b.md")).unwrap(),
            "draw docs\n"
        );
        // Excluded and skipped files are untouched.
        assert_eq!(
            std::fs::read_to_string(dir.join("skip.rs")).unwrap(),
            "render();\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_worker_delivers_results() {
        let dir = temp_dir("worker");
        std::fs::write(dir.join("a.txt"), "find me\nfind me too\n").unwrap();
        let rx = spawn_search(dir.clone(), opts("find me"));
        let results = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("search completes");
        assert_eq!(results.total_matches, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_state_keys_selection_and_rows() {
        let mut st = FindFilesState::new();
        assert!(!st.is_open());
        assert_eq!(
            st.handle_key(&KeyChord::new(KeyKind::Enter)),
            FindFilesAction::Unhandled
        );
        st.open_panel(false);
        assert!(st.is_open() && st.focus() == FindFilesFocus::Find);
        // Typing into the find field.
        for c in "ab".chars() {
            assert_eq!(
                st.handle_key(&KeyChord::new(KeyKind::Character(c))),
                FindFilesAction::TextChanged
            );
        }
        assert_eq!(st.options().pattern, "ab");
        // Tab cycles Find -> Replace -> Include -> Exclude -> Find.
        for expected in [
            FindFilesFocus::Replace,
            FindFilesFocus::Include,
            FindFilesFocus::Exclude,
            FindFilesFocus::Find,
        ] {
            assert_eq!(
                st.handle_key(&KeyChord::new(KeyKind::Tab)),
                FindFilesAction::FocusChanged
            );
            assert_eq!(st.focus(), expected);
        }
        // Cmd+Alt+R toggles regex; Cmd+Enter = replace all.
        let chord = KeyChord::new(KeyKind::Character('r')).with_cmd().with_alt();
        assert_eq!(st.handle_key(&chord), FindFilesAction::Toggled);
        assert!(st.is_regex());
        let chord = KeyChord::new(KeyKind::Enter).with_cmd();
        assert_eq!(st.handle_key(&chord), FindFilesAction::ReplaceAll);
        // Results: headers + matches, selection wraps.
        let mut results = SearchResults::default();
        let m = |p: &str, line: usize| FileMatch {
            path: PathBuf::from(p),
            line,
            col_char: 0,
            byte: 0,
            byte_end: 2,
            snippet: "ab".to_string(),
        };
        results.groups = vec![
            FileGroup {
                path: PathBuf::from("a.rs"),
                matches: vec![m("a.rs", 0), m("a.rs", 3)],
            },
            FileGroup {
                path: PathBuf::from("b.rs"),
                matches: vec![m("b.rs", 1)],
            },
        ];
        results.total_matches = 3;
        st.set_results(results);
        assert_eq!(st.selected(), Some(0));
        assert_eq!(
            st.handle_key(&KeyChord::new(KeyKind::ArrowDown)),
            FindFilesAction::SelectionMoved
        );
        assert_eq!(st.selected(), Some(1));
        assert!(st.move_selection(1));
        assert!(st.move_selection(1)); // wraps to 0
        assert_eq!(st.selected(), Some(0));
        assert_eq!(
            st.handle_key(&KeyChord::new(KeyKind::Enter)),
            FindFilesAction::JumpSelected
        );
        let rows = st.display_rows();
        assert_eq!(rows.len(), 5);
        assert!(matches!(
            &rows[0],
            DisplayRow::Header { path, count: 2, first_flat: 0 } if path == &PathBuf::from("a.rs")
        ));
        assert_eq!(
            rows[3],
            DisplayRow::Header {
                path: PathBuf::from("b.rs"),
                count: 1,
                first_flat: 2,
            }
        );
        // Esc closes; Cmd+Shift+F also closes an open panel.
        assert_eq!(
            st.handle_key(&KeyChord::new(KeyKind::Escape)),
            FindFilesAction::Closed
        );
        assert!(!st.is_open());
        st.open_panel(true);
        assert_eq!(st.focus(), FindFilesFocus::Replace);
        let chord = KeyChord::new(KeyKind::Character('f'))
            .with_cmd()
            .with_shift();
        assert_eq!(st.handle_key(&chord), FindFilesAction::Closed);
    }
}

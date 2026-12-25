//! Pure Goto Anything (`Cmd+P`) logic: query-prefix parsing, fuzzy
//! ranking (nucleo-matcher over a snapshot list, synchronous), and
//! candidate building for the file / symbol / line / word modes.
//!
//! Everything here is GUI-free (file paths, symbol names with byte
//! offsets from editor-syntax, word ranges in char indices from
//! editor-core text). App walks the workspace, extracts symbols,
//! feeds snapshots in, and executes the chosen [`GotoTarget`].
//!
//! Query grammar (Sublime-style):
//! - plain text: fuzzy files (workspace files plus open tabs)
//! - `@query`: symbols — current file first, then workspace files
//! - `:123`: jump to line 123 of the current file (this is also
//!   what `Ctrl+G` / `Cmd+G` open, prefilled with `:`)
//! - `#query`: fuzzy words in the current file
//! - combined `name@symbol` / `name:line` / `name@symbol:line`:
//!   file part fuzzy-matches workspace files, then symbol/line
//!   applies in the matched file

use std::ops::Range;
use std::path::{Path, PathBuf};

use editor_core::is_word_char;
use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

/// Maximum candidates a picker search returns (rendering shows a
/// window of these; see `MAX_RENDERED` in app.rs usage).
pub const MAX_RESULTS: usize = 50;

/// The workspace root for a launch: the first directory argument if
/// any path is an existing directory, otherwise the parent of the
/// first file path. `None` when there is nothing to derive from.
pub fn workspace_root_for_paths(paths: &[PathBuf]) -> Option<PathBuf> {
    for p in paths {
        if p.is_dir() {
            return Some(p.clone());
        }
    }
    for p in paths {
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                return Some(parent.to_path_buf());
            }
        }
    }
    None
}

/// Ranks `labels` against `query` with nucleo-matcher: returns the
/// matching indices, best score first (ties keep snapshot order,
/// then shorter labels). An empty query matches everything in
/// snapshot order. Matching is synchronous over the snapshot.
pub fn fuzzy_rank(labels: &[String], query: &str) -> Vec<usize> {
    fuzzy_rank_scored(labels, query)
        .into_iter()
        .map(|(idx, _)| idx)
        .collect()
}

/// Filters picker rows by `query` (fuzzy rank over each row's
/// label — plus its detail when present, so e.g. a snippet's
/// trigger matches too). An empty query keeps every row in
/// order. Used by the fixed-list pickers (Language / Theme /
/// Snippet) whose input text filters the list.
pub fn filter_picker_items(items: Vec<PickerItem>, query: &str) -> Vec<PickerItem> {
    if query.is_empty() {
        return items;
    }
    let keys: Vec<String> = items
        .iter()
        .map(|item| {
            let detail = item.detail();
            if detail.is_empty() {
                item.label().to_string()
            } else {
                format!("{} {}", item.label(), detail)
            }
        })
        .collect();
    fuzzy_rank(&keys, query)
        .into_iter()
        .map(|idx| items[idx].clone())
        .collect()
}

fn fuzzy_rank_scored(labels: &[String], query: &str) -> Vec<(usize, u32)> {
    if query.is_empty() {
        return (0..labels.len()).map(|i| (i, 0)).collect();
    }
    let pattern = Pattern::new(
        query,
        CaseMatching::Smart,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut scored: Vec<(usize, u32, usize)> = Vec::new();
    let mut buf: Vec<char> = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        if let Some(score) = pattern.score(Utf32Str::new(label, &mut buf), &mut matcher) {
            scored.push((i, score, label.chars().count()));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)).then(a.0.cmp(&b.0)));
    scored.into_iter().map(|(i, s, _)| (i, s)).collect()
}

/// Which Goto Anything mode a query selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GotoMode {
    /// Fuzzy files.
    Files,
    /// Symbols (`@`).
    Symbols,
    /// Line number (`:`), optionally within a fuzzy-matched file.
    Line,
    /// Words in the current file (`#`).
    Word,
}

/// A parsed Goto Anything query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GotoQuery {
    /// Selected mode.
    pub mode: GotoMode,
    /// Text to fuzzy-match within the mode (for `:` mode: the digit
    /// text; for combined forms: the part after `@` / used as file
    /// text in `:` mode).
    pub query: String,
    /// Fuzzy file part of a combined form (`name@sym`, `name:12`).
    pub file_part: Option<String>,
    /// Parsed 1-based line number when present.
    pub line: Option<usize>,
}

fn parse_line_suffix(text: &str) -> Option<usize> {
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_digit()) {
        text.parse::<usize>().ok().map(|n| n.max(1))
    } else {
        None
    }
}

/// Parses one Goto Anything input line into mode + parts. See the
/// module docs for the grammar; leading `@`/`:`/`#` win, then the
/// combined `name@symbol[:line]` and `name:line` forms.
pub fn parse_goto_query(text: &str) -> GotoQuery {
    if let Some(rest) = text.strip_prefix('@') {
        return symbols_query(None, rest);
    }
    if let Some(rest) = text.strip_prefix(':') {
        return GotoQuery {
            mode: GotoMode::Line,
            query: rest.to_string(),
            file_part: None,
            line: parse_line_suffix(rest),
        };
    }
    if let Some(rest) = text.strip_prefix('#') {
        return GotoQuery {
            mode: GotoMode::Word,
            query: rest.to_string(),
            file_part: None,
            line: None,
        };
    }
    if let Some((file, sym)) = text.split_once('@') {
        return symbols_query(Some(file.to_string()), sym);
    }
    if let Some((file, tail)) = text.rsplit_once(':') {
        if let Some(line) = parse_line_suffix(tail) {
            return GotoQuery {
                mode: GotoMode::Line,
                query: file.to_string(),
                file_part: Some(file.to_string()),
                line: Some(line),
            };
        }
    }
    GotoQuery {
        mode: GotoMode::Files,
        query: text.to_string(),
        file_part: None,
        line: None,
    }
}

fn symbols_query(file_part: Option<String>, rest: &str) -> GotoQuery {
    // `name@symbol:line` bonus form: peel a trailing :digits line.
    if let Some((sym, tail)) = rest.rsplit_once(':') {
        if let Some(line) = parse_line_suffix(tail) {
            return GotoQuery {
                mode: GotoMode::Symbols,
                query: sym.to_string(),
                file_part,
                line: Some(line),
            };
        }
    }
    GotoQuery {
        mode: GotoMode::Symbols,
        query: rest.to_string(),
        file_part,
        line: None,
    }
}

/// What choosing a candidate does (App executes it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GotoTarget {
    /// Open (or switch to) this file.
    OpenFile(PathBuf),
    /// Switch to the open tab at this index.
    SwitchTab(usize),
    /// Jump to a symbol: `file` None = current file; `byte` is the
    /// UTF-8 byte offset of the symbol name in that file.
    Symbol {
        /// File containing the symbol, or None for the current tab.
        file: Option<PathBuf>,
        /// Byte offset of the symbol name.
        byte: usize,
    },
    /// Jump to a 1-based line: `file` None = current tab.
    Line {
        /// File to open first, or None for the current tab.
        file: Option<PathBuf>,
        /// 1-based line number.
        line: usize,
    },
    /// Select a word range (char indices) in the current file.
    Word {
        /// Char range of the word's first occurrence.
        range: Range<usize>,
    },
}

/// One picker row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GotoCandidate {
    /// Primary row text.
    pub label: String,
    /// Secondary row text (path / symbol kind), may be empty.
    pub detail: String,
    /// What choosing this row does.
    pub target: GotoTarget,
}

/// A symbol snapshot entry (from editor-syntax `SymbolInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolRef {
    /// Symbol name.
    pub name: String,
    /// Kind label for display (e.g. `"Function"`).
    pub kind: String,
    /// UTF-8 byte offset of the name.
    pub byte: usize,
}

/// A workspace symbol snapshot entry (symbol + its file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSymbol {
    /// File containing the symbol.
    pub path: PathBuf,
    /// Symbol name.
    pub name: String,
    /// Kind label for display.
    pub kind: String,
    /// UTF-8 byte offset of the name in `path`.
    pub byte: usize,
}

/// Snapshot inputs for candidate building (App owns the live data).
#[derive(Debug, Default)]
pub struct GotoContext<'a> {
    /// Workspace files from the ignore-crate walk (snapshot order).
    pub workspace_files: &'a [PathBuf],
    /// Workspace root, for relative display labels.
    pub workspace_root: Option<&'a Path>,
    /// Open tabs as (index, path, title).
    pub open_tabs: &'a [(usize, Option<PathBuf>, String)],
    /// Symbols of the current file, in source order.
    pub current_symbols: &'a [SymbolRef],
    /// Symbols across workspace files (lazily built, may be empty).
    pub workspace_symbols: &'a [WorkspaceSymbol],
    /// Words of the current file: (word, first char range).
    pub current_words: &'a [(String, Range<usize>)],
    /// Path of the current file, if it has one.
    pub current_file: Option<PathBuf>,
}

impl GotoContext<'_> {
    fn display_path(&self, path: &Path) -> String {
        match self.workspace_root {
            Some(root) => match path.strip_prefix(root) {
                Ok(rel) => rel.display().to_string(),
                Err(_) => path.display().to_string(),
            },
            None => path.display().to_string(),
        }
    }

    fn file_label(&self, path: &Path) -> String {
        self.display_path(path)
    }
}

/// Unique words of `text` with the char range of their first
/// occurrence, in first-occurrence order (the `#` mode snapshot).
pub fn word_candidates(text: &str) -> Vec<(String, Range<usize>)> {
    let mut out: Vec<(String, Range<usize>)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if is_word_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if seen.insert(word.clone()) {
                out.push((word, start..i));
            }
        } else {
            i += 1;
        }
    }
    out
}

fn truncate(mut items: Vec<GotoCandidate>) -> Vec<GotoCandidate> {
    items.truncate(MAX_RESULTS);
    items
}

/// Builds the file-mode candidate list: open tabs first (snapshot
/// order, fuzzy-filtered), then workspace files not already open.
/// An empty query lists tabs then files in snapshot order.
fn file_candidates(ctx: &GotoContext<'_>, query: &str) -> Vec<GotoCandidate> {
    let mut cands = Vec::new();
    let open_paths: Vec<&PathBuf> = ctx
        .open_tabs
        .iter()
        .filter_map(|(_, p, _)| p.as_ref())
        .collect();
    let tab_labels: Vec<String> = ctx
        .open_tabs
        .iter()
        .map(|(_, p, title)| match p {
            Some(path) => ctx.file_label(path),
            None => title.clone(),
        })
        .collect();
    for &i in &fuzzy_rank(&tab_labels, query) {
        let (idx, path, title) = &ctx.open_tabs[i];
        let label = match path {
            Some(p) => ctx.file_label(p),
            None => title.clone(),
        };
        let detail = match path {
            Some(p) => format!("open tab · {}", p.display()),
            None => "open tab".to_string(),
        };
        cands.push(GotoCandidate {
            label,
            detail,
            target: GotoTarget::SwitchTab(*idx),
        });
    }
    let file_labels: Vec<String> = ctx
        .workspace_files
        .iter()
        .map(|p| ctx.file_label(p))
        .collect();
    for &i in &fuzzy_rank(&file_labels, query) {
        let path = &ctx.workspace_files[i];
        if open_paths.contains(&path) {
            continue;
        }
        cands.push(GotoCandidate {
            label: file_labels[i].clone(),
            detail: path.display().to_string(),
            target: GotoTarget::OpenFile(path.clone()),
        });
        if cands.len() >= MAX_RESULTS {
            break;
        }
    }
    truncate(cands)
}

/// Fuzzy-matches a combined-form file part against workspace files
/// (plus the current file), returning ranked paths.
fn match_files(ctx: &GotoContext<'_>, file_part: &str, limit: usize) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(cur) = &ctx.current_file {
        paths.push(cur.clone());
    }
    for p in ctx.workspace_files {
        if !paths.contains(p) {
            paths.push(p.clone());
        }
    }
    let labels: Vec<String> = paths.iter().map(|p| ctx.file_label(p)).collect();
    fuzzy_rank(&labels, file_part)
        .into_iter()
        .take(limit)
        .map(|i| paths[i].clone())
        .collect()
}

fn symbol_candidates(ctx: &GotoContext<'_>, q: &GotoQuery) -> Vec<GotoCandidate> {
    let mut cands = Vec::new();
    let current_is_target = match &q.file_part {
        None => true,
        Some(part) => match &ctx.current_file {
            Some(cur) => {
                let label = ctx.file_label(cur);
                fuzzy_rank(std::slice::from_ref(&label), part) == [0]
            }
            None => false,
        },
    };
    if current_is_target {
        let labels: Vec<String> = ctx.current_symbols.iter().map(|s| s.name.clone()).collect();
        for &i in &fuzzy_rank(&labels, &q.query) {
            let s = &ctx.current_symbols[i];
            cands.push(GotoCandidate {
                label: s.name.clone(),
                detail: s.kind.clone(),
                target: GotoTarget::Symbol {
                    file: None,
                    byte: s.byte,
                },
            });
        }
    }
    // Workspace symbols: with a file part, only files it matches.
    // Ranked by symbol name alone so `tp@rf`-style queries hit names.
    let wanted_files: Option<Vec<PathBuf>> =
        q.file_part.as_ref().map(|part| match_files(ctx, part, 5));
    let name_labels: Vec<String> = ctx
        .workspace_symbols
        .iter()
        .map(|s| s.name.clone())
        .collect();
    for &i in &fuzzy_rank(&name_labels, &q.query) {
        let s = &ctx.workspace_symbols[i];
        if Some(&s.path) == ctx.current_file.as_ref() {
            continue; // already covered by the current-file group
        }
        if let Some(files) = &wanted_files {
            if !files.contains(&s.path) {
                continue;
            }
        }
        cands.push(GotoCandidate {
            label: s.name.clone(),
            detail: format!("{} · {}", s.kind, ctx.file_label(&s.path)),
            target: GotoTarget::Symbol {
                file: Some(s.path.clone()),
                byte: s.byte,
            },
        });
        if cands.len() >= MAX_RESULTS {
            break;
        }
    }
    truncate(cands)
}

/// Builds the candidate list for one parsed query from snapshots.
pub fn build_goto_candidates(ctx: &GotoContext<'_>, q: &GotoQuery) -> Vec<GotoCandidate> {
    match q.mode {
        GotoMode::Files => file_candidates(ctx, &q.query),
        GotoMode::Symbols => symbol_candidates(ctx, q),
        GotoMode::Line => match (&q.file_part, q.line) {
            (None, Some(line)) => vec![GotoCandidate {
                label: format!("Line {line}"),
                detail: "current file".to_string(),
                target: GotoTarget::Line { file: None, line },
            }],
            (None, None) => Vec::new(),
            (Some(part), Some(line)) => match_files(ctx, part, 5)
                .into_iter()
                .map(|p| GotoCandidate {
                    label: format!("{}:{line}", ctx.file_label(&p)),
                    detail: p.display().to_string(),
                    target: GotoTarget::Line {
                        file: Some(p),
                        line,
                    },
                })
                .collect(),
            (Some(part), None) => file_candidates(ctx, part),
        },
        GotoMode::Word => {
            let labels: Vec<String> = ctx.current_words.iter().map(|(w, _)| w.clone()).collect();
            truncate(
                fuzzy_rank(&labels, &q.query)
                    .into_iter()
                    .map(|i| {
                        let (word, range) = &ctx.current_words[i];
                        GotoCandidate {
                            label: word.clone(),
                            detail: "in current file".to_string(),
                            target: GotoTarget::Word {
                                range: range.clone(),
                            },
                        }
                    })
                    .collect(),
            )
        }
    }
}

// ---------------------------------------------------------------------
// Shared picker state (Goto Anything + Command Palette)
// ---------------------------------------------------------------------

use crate::commands::CommandAction;
use crate::overlay::{KeyChord, KeyKind, LineInput};
use editor_syntax::LanguageId;

/// Every [`LanguageId`] variant, in enum order. The language picker
/// lists all of these; a test pins the count against the enum.
pub const ALL_LANGUAGES: &[LanguageId] = &[
    LanguageId::Rust,
    LanguageId::TypeScript,
    LanguageId::Tsx,
    LanguageId::JavaScript,
    LanguageId::Python,
    LanguageId::Json,
    LanguageId::Markdown,
    LanguageId::C,
    LanguageId::Cpp,
    LanguageId::Go,
    LanguageId::Html,
    LanguageId::Css,
    LanguageId::Yaml,
    LanguageId::Toml,
    LanguageId::Bash,
    LanguageId::Sql,
    LanguageId::Php,
    LanguageId::Java,
    LanguageId::CSharp,
    LanguageId::Lua,
    LanguageId::Groovy,
    LanguageId::PowerShell,
    LanguageId::Ini,
    LanguageId::PlainText,
];

/// Display name for a language (status bar + language picker).
pub fn language_name(language: LanguageId) -> &'static str {
    match language {
        LanguageId::Rust => "Rust",
        LanguageId::TypeScript => "TypeScript",
        LanguageId::Tsx => "TSX",
        LanguageId::JavaScript => "JavaScript",
        LanguageId::Python => "Python",
        LanguageId::Json => "JSON",
        LanguageId::Markdown => "Markdown",
        LanguageId::C => "C",
        LanguageId::Cpp => "C++",
        LanguageId::Go => "Go",
        LanguageId::Html => "HTML",
        LanguageId::Css => "CSS",
        LanguageId::Yaml => "YAML",
        LanguageId::Toml => "TOML",
        LanguageId::Bash => "Shell",
        LanguageId::Sql => "SQL",
        LanguageId::Php => "PHP",
        LanguageId::Java => "Java",
        LanguageId::CSharp => "C#",
        LanguageId::Lua => "Lua",
        LanguageId::Groovy => "Groovy",
        LanguageId::PowerShell => "PowerShell",
        LanguageId::Ini => "INI",
        LanguageId::PlainText => "Plain Text",
    }
}

/// Builds the language-picker rows: every language in
/// [`ALL_LANGUAGES`] order, the `current` one marked with a
/// `"current"` detail.
/// Builds the Encoding picker rows (default UTF-8 first,
/// `current` marked).
pub fn encoding_picker_items(current: crate::encoding::Encoding) -> Vec<PickerItem> {
    crate::encoding::Encoding::ALL
        .iter()
        .map(|&encoding| PickerItem::Encoding {
            name: encoding.label().to_string(),
            detail: if encoding == current {
                "current".to_string()
            } else {
                String::new()
            },
            encoding,
        })
        .collect()
}

pub fn line_ending_picker_items(current_crlf: bool) -> Vec<PickerItem> {
    [("LF (Unix)", false), ("CRLF (Windows)", true)]
        .iter()
        .map(|&(name, crlf)| PickerItem::LineEnding {
            name: name.to_string(),
            detail: if crlf == current_crlf {
                "current".to_string()
            } else {
                String::new()
            },
            crlf,
        })
        .collect()
}

pub fn language_picker_items(current: LanguageId) -> Vec<PickerItem> {
    ALL_LANGUAGES
        .iter()
        .map(|&language| PickerItem::Language {
            name: language_name(language).to_string(),
            detail: if language == current {
                "current".to_string()
            } else {
                String::new()
            },
            language,
        })
        .collect()
}

/// Builds the theme-picker rows from [`crate::theme::theme_choices`]
/// output, the `current` setting name marked with a `"current"`
/// detail (matched case-insensitively).
pub fn theme_picker_items(choices: &[crate::theme::ThemeChoice], current: &str) -> Vec<PickerItem> {
    choices
        .iter()
        .map(|choice| PickerItem::Theme {
            name: choice.label.clone(),
            detail: if choice.name.eq_ignore_ascii_case(current.trim()) {
                "current".to_string()
            } else {
                String::new()
            },
            theme_name: choice.name.clone(),
        })
        .collect()
}

/// Builds the branch-picker rows: the current branch first,
/// then the rest, plus a create row when `query` is a non-empty
/// name that is not already a branch (so the user can create it
/// by simply accepting the row).
pub fn git_branch_items(
    branches: &[String],
    current: Option<&str>,
    query: &str,
) -> Vec<PickerItem> {
    let mut ordered: Vec<&String> = branches.iter().collect();
    ordered.sort_by(|a, b| {
        let a_cur = Some(a.as_str()) == current;
        let b_cur = Some(b.as_str()) == current;
        b_cur.cmp(&a_cur).then_with(|| a.cmp(b))
    });
    let mut items: Vec<PickerItem> = ordered
        .into_iter()
        .map(|name| PickerItem::GitBranch {
            current: Some(name.as_str()) == current,
            name: name.clone(),
        })
        .collect();
    let query = query.trim();
    if !query.is_empty() && !branches.iter().any(|b| b == query) {
        items.push(PickerItem::GitBranchCreate {
            name: query.to_string(),
        });
    }
    items
}

/// Which picker is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    /// Goto Anything (`Cmd+P`).
    Goto,
    /// Command Palette (`Cmd+Shift+P`).
    Palette,
    /// Fixed-result intelligence picker (Goto Definition with
    /// several matches, Goto References): items are set once by
    /// App and are not rebuilt from the input text.
    Intel,
    /// Select Language: the input filters the language list.
    Language,
    /// Select Theme: the input filters the theme list.
    Theme,
    /// Insert Snippet: the input filters the snippet list.
    Snippet,
    /// Git branch switcher: the input filters branches (and a
    /// non-matching query offers creating that branch).
    GitBranch,
    /// Encoding picker (status bar): the input filters the
    /// encoding list.
    Encoding,
    /// Line-ending picker (status bar): LF or CRLF for the
    /// active buffer.
    LineEnding,
}

/// One picker row: either a goto candidate or a palette command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerItem {
    /// A goto candidate.
    Goto(GotoCandidate),
    /// A palette command (name + action).
    Command {
        /// Display name.
        name: String,
        /// Action to dispatch.
        action: CommandAction,
    },
    /// A snippet offered by the Insert Snippet picker
    /// (`PickerKind::Intel` items, set once by App).
    Snippet {
        /// Display name.
        name: String,
        /// Tab trigger that expands the snippet.
        trigger: String,
    },
    /// A language offered by the Select Language picker
    /// (`PickerKind::Intel` items, set once by App).
    Language {
        /// Display name (`language_name(language)`).
        name: String,
        /// `"current"` for the active tab's language, else empty.
        detail: String,
        /// The language choosing this row applies as an override.
        language: LanguageId,
    },
    /// A theme offered by the Select Theme picker
    /// (`PickerKind::Intel` items, set once by App).
    Theme {
        /// Display name.
        name: String,
        /// `"current"` for the active theme, else empty.
        detail: String,
        /// The setting name choosing this row applies + persists.
        theme_name: String,
    },
    /// An existing git branch offered by the branch picker.
    GitBranch {
        /// Branch name.
        name: String,
        /// Whether this is the checked-out branch.
        current: bool,
    },
    /// Synthetic row: create a new branch named by the query.
    GitBranchCreate {
        /// New branch name (the typed query).
        name: String,
    },
    /// An encoding offered by the status-bar Encoding picker.
    Encoding {
        /// Display name (`Encoding::label`).
        name: String,
        /// `"current"` for the active tab's encoding, else empty.
        detail: String,
        /// The encoding choosing this row applies to the tab.
        encoding: crate::encoding::Encoding,
    },
    /// A line ending offered by the status-bar ending picker.
    LineEnding {
        /// Display name (`"LF (Unix)"` / `"CRLF (Windows)"`).
        name: String,
        /// `"current"` for the active buffer's dominant ending,
        /// else empty.
        detail: String,
        /// The ending choosing this row converts the buffer to.
        crlf: bool,
    },
}

impl PickerItem {
    /// Primary row text.
    pub fn label(&self) -> &str {
        match self {
            PickerItem::Goto(c) => &c.label,
            PickerItem::Command { name, .. } => name,
            PickerItem::Snippet { name, .. } => name,
            PickerItem::Language { name, .. } => name,
            PickerItem::Theme { name, .. } => name,
            PickerItem::GitBranch { name, .. } => name,
            PickerItem::GitBranchCreate { name } => name,
            PickerItem::Encoding { name, .. } => name,
            PickerItem::LineEnding { name, .. } => name,
        }
    }

    /// Secondary row text (empty for commands).
    pub fn detail(&self) -> &str {
        match self {
            PickerItem::Goto(c) => &c.detail,
            PickerItem::Command { .. } => "",
            PickerItem::Snippet { trigger, .. } => trigger,
            PickerItem::Language { detail, .. } => detail,
            PickerItem::Theme { detail, .. } => detail,
            PickerItem::GitBranch { current, .. } => {
                if *current {
                    "current"
                } else {
                    ""
                }
            }
            PickerItem::GitBranchCreate { .. } => "new branch",
            PickerItem::Encoding { detail, .. } => detail,
            PickerItem::LineEnding { detail, .. } => detail,
        }
    }
}

/// What the picker did with a key press; App executes accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerAction {
    /// Not ours: App falls through to normal handling.
    Unhandled,
    /// Consumed, redraw only.
    Consumed,
    /// Input text changed: App rebuilds the item list.
    TextChanged,
    /// Esc: the picker has closed.
    Closed,
    /// Enter (or a row click): accept the item at this index.
    Accept(usize),
}

/// Input + selection state shared by Goto Anything and the Command
/// Palette. App owns the candidate snapshots and rebuilds `items`
/// via [`PickerState::set_items`] after every text change.
#[derive(Debug, Clone)]
pub struct PickerState {
    open: bool,
    kind: PickerKind,
    input: LineInput,
    items: Vec<PickerItem>,
    selected: usize,
}

impl Default for PickerState {
    fn default() -> Self {
        Self {
            open: false,
            kind: PickerKind::Goto,
            input: LineInput::new(),
            items: Vec::new(),
            selected: 0,
        }
    }
}

impl PickerState {
    /// A closed picker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the picker is showing.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Which picker is showing.
    pub fn kind(&self) -> PickerKind {
        self.kind
    }

    /// The input field.
    pub fn input(&self) -> &LineInput {
        &self.input
    }

    /// Mutable input (caret placement from mouse clicks).
    pub fn input_mut(&mut self) -> &mut LineInput {
        &mut self.input
    }

    /// The input text.
    pub fn text(&self) -> &str {
        self.input.text()
    }

    /// Current items.
    pub fn items(&self) -> &[PickerItem] {
        &self.items
    }

    /// Selected item index (0 when empty).
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The selected item, if any.
    pub fn selected_item(&self) -> Option<&PickerItem> {
        self.items.get(self.selected)
    }

    /// Opens Goto Anything, prefilling the input with `preset`
    /// (e.g. `":"` for goto-line, `"@"` for goto-symbol).
    pub fn open_goto(&mut self, preset: &str) {
        self.open = true;
        self.kind = PickerKind::Goto;
        self.input.set_text(preset);
        self.items.clear();
        self.selected = 0;
    }

    /// Opens the fixed-result intelligence picker (definitions /
    /// references for `word`); App then calls `set_items`.
    pub fn open_intel(&mut self, word: &str) {
        self.open = true;
        self.kind = PickerKind::Intel;
        self.input.set_text(word);
        self.items.clear();
        self.selected = 0;
    }

    /// Opens the Insert Snippet picker: a filterable list
    /// (`PickerItem::Snippet` rows App sets via `set_items`;
    /// input edits re-filter them).
    pub fn open_snippets(&mut self) {
        self.open = true;
        self.kind = PickerKind::Snippet;
        self.input.set_text("");
        self.items.clear();
        self.selected = 0;
    }

    /// Opens the Select Language picker with an empty filter;
    /// App sets the rows via `set_items`.
    pub fn open_language(&mut self) {
        self.open = true;
        self.kind = PickerKind::Language;
        self.input.set_text("");
        self.items.clear();
        self.selected = 0;
    }

    /// Opens the Select Theme picker with an empty filter; App
    /// sets the rows via `set_items`.
    pub fn open_theme(&mut self) {
        self.open = true;
        self.kind = PickerKind::Theme;
        self.input.set_text("");
        self.items.clear();
        self.selected = 0;
    }

    /// Opens the Encoding picker with an empty filter; App
    /// sets the rows via `set_items`.
    pub fn open_encoding(&mut self) {
        self.open = true;
        self.kind = PickerKind::Encoding;
        self.input.set_text("");
        self.items.clear();
        self.selected = 0;
    }

    /// Opens the line-ending picker with an empty filter; App
    /// sets the items (it knows the buffer's dominant ending).
    pub fn open_line_ending(&mut self) {
        self.open = true;
        self.kind = PickerKind::LineEnding;
        self.input.set_text("");
        self.items.clear();
        self.selected = 0;
    }

    /// Opens the git branch picker with an empty filter; App
    /// sets the rows via `set_items`.
    pub fn open_git_branch(&mut self) {
        self.open = true;
        self.kind = PickerKind::GitBranch;
        self.input.set_text("");
        self.items.clear();
        self.selected = 0;
    }

    /// Opens the Command Palette with an empty input.
    pub fn open_palette(&mut self) {
        self.open = true;
        self.kind = PickerKind::Palette;
        self.input.set_text("");
        self.items.clear();
        self.selected = 0;
    }

    /// Closes the picker (Esc / after accept); contents are kept
    /// until the next open resets them.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Replaces the item list, keeping the selection in range
    /// (reset to 0 when it falls past the end).
    pub fn set_items(&mut self, items: Vec<PickerItem>) {
        self.items = items;
        if self.selected >= self.items.len() {
            self.selected = 0;
        }
    }

    /// Moves the selection one row down (clamped, no wrap).
    pub fn move_down(&mut self) {
        if !self.items.is_empty() && self.selected + 1 < self.items.len() {
            self.selected += 1;
        }
    }

    /// Moves the selection one row up (clamped, no wrap).
    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Scrolls the selection by `delta` rows (mouse wheel over
    /// the picker): positive moves down, clamped at both ends.
    pub fn scroll_by(&mut self, delta: i32) {
        if self.items.is_empty() {
            self.selected = 0;
            return;
        }
        let next = self.selected as i32 + delta;
        self.selected = next.clamp(0, self.items.len() as i32 - 1) as usize;
    }

    /// Selects a row (mouse hover/click positioning).
    pub fn select(&mut self, idx: usize) {
        if idx < self.items.len() {
            self.selected = idx;
        }
    }

    /// Inserts committed text (IME / clipboard paste). Returns
    /// whether the text changed.
    pub fn insert_text(&mut self, text: &str) -> bool {
        if !self.open {
            return false;
        }
        let before = self.input.text().to_string();
        self.input.insert_str(text);
        self.input.text() != before
    }

    /// Routes one key press while the picker is open. Enter accepts
    /// the selection, Esc closes, Up/Down move, plain editing keys
    /// act on the input. `Cmd+A` selects the input text; other
    /// Cmd/Ctrl chords are `Unhandled` (App falls through, e.g.
    /// undo/save) without leaking typed characters into the editor.
    pub fn handle_key(&mut self, chord: &KeyChord) -> PickerAction {
        if !self.open {
            return PickerAction::Unhandled;
        }
        let extend = chord.shift;
        match chord.key {
            KeyKind::Escape if !chord.cmd && !chord.ctrl && !chord.alt => {
                self.close();
                PickerAction::Closed
            }
            KeyKind::Enter if !chord.cmd && !chord.alt && !chord.ctrl => {
                if self.items.is_empty() {
                    PickerAction::Consumed
                } else {
                    PickerAction::Accept(self.selected.min(self.items.len() - 1))
                }
            }
            KeyKind::ArrowDown if !chord.cmd && !chord.alt && !chord.ctrl => {
                self.move_down();
                PickerAction::Consumed
            }
            KeyKind::ArrowUp if !chord.cmd && !chord.alt && !chord.ctrl => {
                self.move_up();
                PickerAction::Consumed
            }
            KeyKind::Backspace => {
                if chord.cmd && !chord.alt && !chord.ctrl {
                    self.input.delete_to_start();
                    PickerAction::TextChanged
                } else if chord.alt && !chord.cmd && !chord.ctrl {
                    self.input.delete_word_backward();
                    PickerAction::TextChanged
                } else if !chord.cmd && !chord.alt && !chord.ctrl {
                    self.input.backspace();
                    PickerAction::TextChanged
                } else {
                    PickerAction::Consumed
                }
            }
            KeyKind::Delete if !chord.cmd && !chord.alt && !chord.ctrl => {
                self.input.delete_forward();
                PickerAction::TextChanged
            }
            KeyKind::ArrowLeft => {
                if chord.alt && !chord.cmd && !chord.ctrl {
                    self.input.move_word_left(extend);
                } else if chord.cmd && !chord.alt && !chord.ctrl {
                    self.input.home(extend);
                } else if !chord.alt && !chord.ctrl {
                    self.input.move_left(extend);
                } else {
                    return PickerAction::Consumed;
                }
                PickerAction::Consumed
            }
            KeyKind::ArrowRight => {
                if chord.alt && !chord.cmd && !chord.ctrl {
                    self.input.move_word_right(extend);
                } else if chord.cmd && !chord.alt && !chord.ctrl {
                    self.input.end(extend);
                } else if !chord.alt && !chord.ctrl {
                    self.input.move_right(extend);
                } else {
                    return PickerAction::Consumed;
                }
                PickerAction::Consumed
            }
            KeyKind::Home => {
                self.input.home(extend);
                PickerAction::Consumed
            }
            KeyKind::End => {
                self.input.end(extend);
                PickerAction::Consumed
            }
            KeyKind::Tab => PickerAction::Consumed,
            KeyKind::Character(c) => self.handle_character(chord, c),
            _ => PickerAction::Unhandled,
        }
    }

    fn handle_character(&mut self, chord: &KeyChord, c: char) -> PickerAction {
        if chord.cmd && !chord.alt && !chord.ctrl {
            match c.to_ascii_lowercase() {
                'a' => {
                    self.input.select_all();
                    PickerAction::Consumed
                }
                _ => PickerAction::Unhandled,
            }
        } else if chord.ctrl && !chord.cmd && !chord.alt {
            match c.to_ascii_lowercase() {
                'a' => {
                    self.input.home(chord.shift);
                    PickerAction::Consumed
                }
                'e' => {
                    self.input.end(chord.shift);
                    PickerAction::Consumed
                }
                'g' => PickerAction::Consumed,
                _ => PickerAction::Unhandled,
            }
        } else if chord.alt {
            PickerAction::Consumed
        } else {
            self.input.insert_str(&c.to_string());
            PickerAction::TextChanged
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx_with<'a>(
        files: &'a [PathBuf],
        tabs: &'a [(usize, Option<PathBuf>, String)],
        symbols: &'a [SymbolRef],
        ws: &'a [WorkspaceSymbol],
        words: &'a [(String, Range<usize>)],
    ) -> GotoContext<'a> {
        GotoContext {
            workspace_files: files,
            workspace_root: Some(Path::new("/ws")),
            open_tabs: tabs,
            current_symbols: symbols,
            workspace_symbols: ws,
            current_words: words,
            current_file: Some(PathBuf::from("/ws/src/main.rs")),
        }
    }

    #[test]
    fn parses_all_prefix_modes() {
        let q = parse_goto_query("main");
        assert_eq!(q.mode, GotoMode::Files);
        assert_eq!(q.query, "main");
        let q = parse_goto_query("@render");
        assert_eq!(q.mode, GotoMode::Symbols);
        assert_eq!(q.query, "render");
        assert_eq!(q.file_part, None);
        let q = parse_goto_query(":42");
        assert_eq!(q.mode, GotoMode::Line);
        assert_eq!(q.line, Some(42));
        let q = parse_goto_query(":0");
        assert_eq!(q.line, Some(1));
        let q = parse_goto_query(":abc");
        assert_eq!(q.mode, GotoMode::Line);
        assert_eq!(q.line, None);
        let q = parse_goto_query("#token");
        assert_eq!(q.mode, GotoMode::Word);
        assert_eq!(q.query, "token");
    }

    #[test]
    fn parses_combined_forms() {
        let q = parse_goto_query("lib@render");
        assert_eq!(q.mode, GotoMode::Symbols);
        assert_eq!(q.file_part.as_deref(), Some("lib"));
        assert_eq!(q.query, "render");
        let q = parse_goto_query("main.rs:100");
        assert_eq!(q.mode, GotoMode::Line);
        assert_eq!(q.file_part.as_deref(), Some("main.rs"));
        assert_eq!(q.line, Some(100));
        let q = parse_goto_query("lib@render:7");
        assert_eq!(q.mode, GotoMode::Symbols);
        assert_eq!(q.query, "render");
        assert_eq!(q.line, Some(7));
        // A colon without digit tail is plain file text, not a line.
        let q = parse_goto_query("a:b");
        assert_eq!(q.mode, GotoMode::Files);
    }

    #[test]
    fn workspace_root_derivation() {
        assert_eq!(workspace_root_for_paths(&[]), None);
        assert_eq!(
            workspace_root_for_paths(&[PathBuf::from("/ws/src/main.rs")]),
            Some(PathBuf::from("/ws/src"))
        );
        // An existing directory argument wins over file parents.
        let dir = std::env::temp_dir();
        assert_eq!(
            workspace_root_for_paths(&[PathBuf::from("/ws/src/main.rs"), dir.clone()]),
            Some(dir)
        );
        // A bare filename has no parent directory to offer.
        assert_eq!(workspace_root_for_paths(&[PathBuf::from("main.rs")]), None);
    }

    #[test]
    fn fuzzy_rank_smoke_ordering() {
        let labels = vec![
            "src/main.rs".to_string(),
            "src/mailer.rs".to_string(),
            "docs/readme.md".to_string(),
        ];
        let ranked = fuzzy_rank(&labels, "main");
        assert_eq!(ranked.first(), Some(&0));
        assert!(fuzzy_rank(&labels, "zzzz").is_empty());
        assert_eq!(fuzzy_rank(&labels, ""), vec![0, 1, 2]);
    }

    #[test]
    fn filter_picker_items_filters_languages_by_query() {
        let items = language_picker_items(LanguageId::PlainText);
        // Empty query keeps everything, in order.
        assert_eq!(filter_picker_items(items.clone(), "").len(), items.len());
        // "java" narrows to JavaScript/Java rows only (fuzzy best
        // first), never e.g. Python.
        let java = filter_picker_items(items.clone(), "java");
        let labels: Vec<&str> = java.iter().map(|i| i.label()).collect();
        assert!(labels.contains(&"JavaScript"), "{labels:?}");
        assert!(labels.contains(&"Java"), "{labels:?}");
        assert!(!labels.contains(&"Python"), "{labels:?}");
        // Exact-length match outranks the longer JavaScript label.
        assert_eq!(labels.first(), Some(&"Java"));
        // No match at all -> empty list (picker shows nothing).
        assert!(filter_picker_items(items, "zzzzqq").is_empty());
    }

    #[test]
    fn picker_scroll_by_clamps_both_ends() {
        let mut p = PickerState::new();
        p.open_language();
        p.set_items(language_picker_items(LanguageId::PlainText));
        let len = p.items().len();
        assert_eq!(p.selected(), 0);
        p.scroll_by(3);
        assert_eq!(p.selected(), 3);
        p.scroll_by(10_000);
        assert_eq!(p.selected(), len - 1);
        p.scroll_by(-10_000);
        assert_eq!(p.selected(), 0);
        p.scroll_by(-1);
        assert_eq!(p.selected(), 0);
        // Empty picker: selection stays 0.
        let mut empty = PickerState::new();
        empty.scroll_by(5);
        assert_eq!(empty.selected(), 0);
    }

    #[test]
    fn encoding_picker_items_mark_current_and_filter() {
        use crate::encoding::Encoding;
        let items = encoding_picker_items(Encoding::Latin1);
        assert_eq!(items.len(), Encoding::ALL.len());
        assert_eq!(items[0].label(), "UTF-8"); // default first
        let current: Vec<&str> = items
            .iter()
            .filter(|i| i.detail() == "current")
            .map(|i| i.label())
            .collect();
        assert_eq!(current, vec!["ISO 8859-1"]);
        let filtered = filter_picker_items(items, "utf-16");
        let labels: Vec<&str> = filtered.iter().map(|i| i.label()).collect();
        assert!(labels.contains(&"UTF-16LE"), "{labels:?}");
        assert!(labels.contains(&"UTF-16BE"), "{labels:?}");
        assert!(!labels.contains(&"ASCII"), "{labels:?}");
    }

    #[test]
    fn line_ending_picker_items_mark_current() {
        let lf = line_ending_picker_items(false);
        assert_eq!(lf.len(), 2);
        assert_eq!(lf[0].label(), "LF (Unix)");
        assert_eq!(lf[0].detail(), "current");
        assert_eq!(lf[1].label(), "CRLF (Windows)");
        assert_eq!(lf[1].detail(), "");
        assert!(matches!(lf[0], PickerItem::LineEnding { crlf: false, .. }));
        assert!(matches!(lf[1], PickerItem::LineEnding { crlf: true, .. }));
        let crlf = line_ending_picker_items(true);
        assert_eq!(crlf[0].detail(), "");
        assert_eq!(crlf[1].detail(), "current");
    }

    #[test]
    fn file_mode_lists_tabs_then_workspace_files() {
        let files = vec![
            PathBuf::from("/ws/src/main.rs"),
            PathBuf::from("/ws/src/lib.rs"),
        ];
        let tabs = vec![(
            3usize,
            Some(PathBuf::from("/ws/src/main.rs")),
            "main.rs".into(),
        )];
        let ctx = ctx_with(&files, &tabs, &[], &[], &[]);
        let cands = build_goto_candidates(&ctx, &parse_goto_query(""));
        assert_eq!(cands[0].target, GotoTarget::SwitchTab(3));
        assert_eq!(
            cands[1].target,
            GotoTarget::OpenFile(PathBuf::from("/ws/src/lib.rs"))
        );
        assert_eq!(cands.len(), 2, "open file is not duplicated");
        let hits = build_goto_candidates(&ctx, &parse_goto_query("lib"));
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].target,
            GotoTarget::OpenFile(PathBuf::from("/ws/src/lib.rs"))
        );
    }

    #[test]
    fn symbol_mode_current_file_first_then_workspace() {
        let files = vec![PathBuf::from("/ws/src/other.rs")];
        let symbols = vec![
            SymbolRef {
                name: "render".into(),
                kind: "Function".into(),
                byte: 10,
            },
            SymbolRef {
                name: "main".into(),
                kind: "Function".into(),
                byte: 40,
            },
        ];
        let ws = vec![
            WorkspaceSymbol {
                path: PathBuf::from("/ws/src/other.rs"),
                name: "render_helper".into(),
                kind: "Function".into(),
                byte: 5,
            },
            WorkspaceSymbol {
                path: PathBuf::from("/ws/src/main.rs"),
                name: "render_dup".into(),
                kind: "Function".into(),
                byte: 9,
            },
        ];
        let ctx = ctx_with(&files, &[], &symbols, &ws, &[]);
        let cands = build_goto_candidates(&ctx, &parse_goto_query("@render"));
        assert_eq!(cands[0].label, "render");
        assert_eq!(
            cands[0].target,
            GotoTarget::Symbol {
                file: None,
                byte: 10
            }
        );
        assert!(cands.iter().any(|c| c.label == "render_helper"));
        assert!(
            !cands.iter().any(|c| c.label == "render_dup"),
            "current-file workspace dup is skipped"
        );
    }

    #[test]
    fn line_and_word_modes() {
        let words = word_candidates("fn tokenize(tokens: u32) {} token");
        assert_eq!(words[0].0, "fn");
        assert!(words.iter().any(|(w, _)| w == "tokenize"));
        let ctx = ctx_with(&[], &[], &[], &[], &words);
        let cands = build_goto_candidates(&ctx, &parse_goto_query(":12"));
        assert_eq!(
            cands[0].target,
            GotoTarget::Line {
                file: None,
                line: 12
            }
        );
        assert!(build_goto_candidates(&ctx, &parse_goto_query(":x")).is_empty());
        let hits = build_goto_candidates(&ctx, &parse_goto_query("#token"));
        // Exact word outranks the longer fuzzy hit.
        assert_eq!(hits[0].label, "token");
        assert!(hits.iter().any(|c| c.label == "tokenize"));
        let hits = build_goto_candidates(&ctx, &parse_goto_query("other.rs:3"));
        assert!(hits.is_empty(), "no matching workspace file");
    }

    #[test]
    fn combined_file_line_matches_workspace_file() {
        let files = vec![PathBuf::from("/ws/src/main.rs")];
        let ctx = ctx_with(&files, &[], &[], &[], &[]);
        let hits = build_goto_candidates(&ctx, &parse_goto_query("main:9"));
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].target,
            GotoTarget::Line {
                file: Some(PathBuf::from("/ws/src/main.rs")),
                line: 9
            }
        );
    }

    #[test]
    fn picker_key_handling_arrows_enter_esc_typing() {
        let mut p = PickerState::new();
        p.open_goto("");
        p.set_items(vec![
            PickerItem::Command {
                name: "One".into(),
                action: crate::commands::CommandAction::Undo,
            },
            PickerItem::Command {
                name: "Two".into(),
                action: crate::commands::CommandAction::Redo,
            },
        ]);
        assert_eq!(
            p.handle_key(&KeyChord::new(KeyKind::ArrowDown)),
            PickerAction::Consumed
        );
        assert_eq!(p.selected(), 1);
        assert_eq!(
            p.handle_key(&KeyChord::new(KeyKind::Enter)),
            PickerAction::Accept(1)
        );
        assert_eq!(
            p.handle_key(&KeyChord::new(KeyKind::Character('x'))),
            PickerAction::TextChanged
        );
        assert_eq!(p.text(), "x");
        assert_eq!(
            p.handle_key(&KeyChord::new(KeyKind::Escape)),
            PickerAction::Closed
        );
        assert!(!p.is_open());
        // Cmd chords other than Cmd+A fall through.
        p.open_goto("");
        assert_eq!(
            p.handle_key(&KeyChord::new(KeyKind::Character('z')).with_cmd()),
            PickerAction::Unhandled
        );
    }

    #[test]
    fn intel_picker_reuses_shared_picker_state() {
        let mut p = PickerState::new();
        p.open_intel("render");
        assert_eq!(p.kind(), PickerKind::Intel);
        assert_eq!(p.text(), "render");
        p.set_items(vec![PickerItem::Goto(GotoCandidate {
            label: "render".into(),
            detail: "src/lib.rs:12".into(),
            target: GotoTarget::Symbol {
                file: Some(PathBuf::from("/ws/src/lib.rs")),
                byte: 42,
            },
        })]);
        // Same Enter/arrow contract as Goto + Palette.
        assert_eq!(
            p.handle_key(&KeyChord::new(KeyKind::Enter)),
            PickerAction::Accept(0)
        );
        assert_eq!(
            p.handle_key(&KeyChord::new(KeyKind::Escape)),
            PickerAction::Closed
        );
    }

    #[test]
    fn language_picker_items_cover_every_language_and_mark_current() {
        // 24 variants on LanguageId today; the picker must list each.
        assert_eq!(ALL_LANGUAGES.len(), 24);
        assert!(ALL_LANGUAGES.contains(&LanguageId::JavaScript));
        let items = language_picker_items(LanguageId::Python);
        assert_eq!(items.len(), ALL_LANGUAGES.len());
        let mut langs = Vec::new();
        for (item, &lang) in items.iter().zip(ALL_LANGUAGES.iter()) {
            let PickerItem::Language {
                name,
                detail,
                language,
            } = item
            else {
                panic!("expected a language item, got {item:?}");
            };
            assert_eq!(*language, lang);
            assert_eq!(name.as_str(), language_name(lang));
            assert!(!name.is_empty());
            if lang == LanguageId::Python {
                assert_eq!(detail, "current");
            } else {
                assert!(detail.is_empty(), "{lang:?} must not be marked");
            }
            assert!(!langs.contains(language), "duplicate {language:?}");
            langs.push(*language);
        }
        assert!(langs.contains(&LanguageId::PlainText));
        assert!(langs.contains(&LanguageId::Rust));
    }

    #[test]
    fn theme_picker_items_mark_current_theme() {
        let choices = crate::theme::theme_choices(None, None);
        let items = theme_picker_items(&choices, "DRACULA");
        assert_eq!(items.len(), choices.len());
        for (item, choice) in items.iter().zip(choices.iter()) {
            let PickerItem::Theme {
                name,
                detail,
                theme_name,
            } = item
            else {
                panic!("expected a theme item, got {item:?}");
            };
            assert_eq!(name, &choice.label);
            assert_eq!(theme_name, &choice.name);
            if choice.name == "dracula" {
                assert_eq!(detail, "current");
            } else {
                assert!(detail.is_empty(), "{} must not be marked", choice.name);
            }
        }
    }
}

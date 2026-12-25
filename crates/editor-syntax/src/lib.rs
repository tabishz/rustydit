//! Syntax highlighting, symbol extraction, and folding ranges via tree-sitter.
//!
//! One incremental parse tree per [`ParsedDocument`] serves all three
//! queries: highlight spans (stable scope strings such as `"keyword"`),
//! symbol declarations, and folding ranges. All offsets are UTF-8 byte
//! offsets; conversion from ropey char indices is editor-core's job.
//! Parsing is meant to run off the UI thread (PLAN.md threading rule):
//! [`SyntaxEngine`] owns a reusable tree-sitter `Parser`, calls are `&mut`.
//!
//! Markdown is parsed with the block grammar only: headings, code blocks,
//! and quotes highlight, but inline markup inside paragraphs is not parsed
//! by the inline grammar yet.

mod queries;

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::Path;
use std::sync::OnceLock;

use tree_sitter::StreamingIterator;

use queries::LangQueries;

/// A language the editor knows how to highlight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LanguageId {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Json,
    Markdown,
    C,
    Cpp,
    Go,
    Html,
    Css,
    Yaml,
    Toml,
    Bash,
    Sql,
    Php,
    Java,
    CSharp,
    Lua,
    Groovy,
    PowerShell,
    Ini,
    PlainText,
}

impl LanguageId {
    /// Maps a file extension to a language. A leading `.` is optional and
    /// matching is case-insensitive. Unknown extensions map to
    /// [`LanguageId::PlainText`].
    ///
    /// Recognized extensions: `rs` (Rust), `ts`/`mts`/`cts` (TypeScript),
    /// `tsx`/`jsx` (Tsx), `js`/`mjs`/`cjs` (JavaScript; parsed with the
    /// TypeScript grammar, which accepts plain JavaScript),
    /// `py`/`pyw` (Python), `json` (Json),
    /// `md`/`markdown` (Markdown), `c`/`h` (C), `cpp`/`cc`/`cxx`/`hpp`/`hh`
    /// (Cpp; matching is case-insensitive, so `.C` also maps to C),
    /// `go` (Go), `html`/`htm` (Html), `css` (Css), `yaml`/`yml` (Yaml),
    /// `toml` (Toml), `sh`/`bash`/`zsh` (Bash -- Zsh reuses the Bash
    /// grammar), `sql` (Sql), `php` (Php), `java` (Java), `cs` (CSharp),
    /// `lua` (Lua), `groovy`/`gvy` (Groovy), `ps1`/`psm1`/`psd1`
    /// (PowerShell), `ini`/`conf`/`cfg` (Ini).
    pub fn from_extension(ext: &str) -> Self {
        let ext = ext.strip_prefix('.').unwrap_or(ext);
        if ext.eq_ignore_ascii_case("rs") {
            Self::Rust
        } else if ext.eq_ignore_ascii_case("ts")
            || ext.eq_ignore_ascii_case("mts")
            || ext.eq_ignore_ascii_case("cts")
        {
            Self::TypeScript
        } else if ext.eq_ignore_ascii_case("tsx") || ext.eq_ignore_ascii_case("jsx") {
            Self::Tsx
        } else if ext.eq_ignore_ascii_case("js")
            || ext.eq_ignore_ascii_case("mjs")
            || ext.eq_ignore_ascii_case("cjs")
        {
            Self::JavaScript
        } else if ext.eq_ignore_ascii_case("py") || ext.eq_ignore_ascii_case("pyw") {
            Self::Python
        } else if ext.eq_ignore_ascii_case("json") {
            Self::Json
        } else if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown") {
            Self::Markdown
        } else if ext.eq_ignore_ascii_case("c") || ext.eq_ignore_ascii_case("h") {
            Self::C
        } else if ext.eq_ignore_ascii_case("cpp")
            || ext.eq_ignore_ascii_case("cc")
            || ext.eq_ignore_ascii_case("cxx")
            || ext.eq_ignore_ascii_case("hpp")
            || ext.eq_ignore_ascii_case("hh")
            || ext.eq_ignore_ascii_case("hxx")
        {
            Self::Cpp
        } else if ext.eq_ignore_ascii_case("go") {
            Self::Go
        } else if ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm") {
            Self::Html
        } else if ext.eq_ignore_ascii_case("css") {
            Self::Css
        } else if ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml") {
            Self::Yaml
        } else if ext.eq_ignore_ascii_case("toml") {
            Self::Toml
        } else if ext.eq_ignore_ascii_case("sh")
            || ext.eq_ignore_ascii_case("bash")
            || ext.eq_ignore_ascii_case("zsh")
        {
            Self::Bash
        } else if ext.eq_ignore_ascii_case("sql") {
            Self::Sql
        } else if ext.eq_ignore_ascii_case("php") {
            Self::Php
        } else if ext.eq_ignore_ascii_case("java") {
            Self::Java
        } else if ext.eq_ignore_ascii_case("cs") {
            Self::CSharp
        } else if ext.eq_ignore_ascii_case("lua") {
            Self::Lua
        } else if ext.eq_ignore_ascii_case("groovy") || ext.eq_ignore_ascii_case("gvy") {
            Self::Groovy
        } else if ext.eq_ignore_ascii_case("ps1")
            || ext.eq_ignore_ascii_case("psm1")
            || ext.eq_ignore_ascii_case("psd1")
        {
            Self::PowerShell
        } else if ext.eq_ignore_ascii_case("ini")
            || ext.eq_ignore_ascii_case("conf")
            || ext.eq_ignore_ascii_case("cfg")
        {
            Self::Ini
        } else {
            Self::PlainText
        }
    }

    /// Maps a path's extension to a language; paths without a (UTF-8)
    /// extension map to [`LanguageId::PlainText`].
    pub fn from_path(path: &Path) -> Self {
        path.extension()
            .and_then(|ext| ext.to_str())
            .map_or(Self::PlainText, Self::from_extension)
    }

    /// The canonical extension for this language.
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Rust => "rs",
            Self::TypeScript => "ts",
            Self::Tsx => "tsx",
            Self::JavaScript => "js",
            Self::Python => "py",
            Self::Json => "json",
            Self::Markdown => "md",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Go => "go",
            Self::Html => "html",
            Self::Css => "css",
            Self::Yaml => "yaml",
            Self::Toml => "toml",
            Self::Bash => "sh",
            Self::Sql => "sql",
            Self::Php => "php",
            Self::Java => "java",
            Self::CSharp => "cs",
            Self::Lua => "lua",
            Self::Groovy => "groovy",
            Self::PowerShell => "ps1",
            Self::Ini => "ini",
            Self::PlainText => "txt",
        }
    }
}

/// A span of source text carrying a highlight `scope` (a stable scope
/// string from the vocabulary in the crate docs, resolved to a colour by
/// the UI layer). `start`/`end` are byte offsets into the parsed source.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HighlightSpan {
    pub start: usize,
    pub end: usize,
    pub scope: String,
}

impl HighlightSpan {
    /// Creates a span over byte range `start..end` with the given `scope`.
    pub fn new(start: usize, end: usize, scope: impl Into<String>) -> Self {
        Self {
            start,
            end,
            scope: scope.into(),
        }
    }
}

/// The kind of a [`SymbolInfo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Enum,
    Trait,
    Interface,
    TypeAlias,
    Variable,
    Constant,
    Module,
    Other,
}

fn symbol_kind_from_suffix(suffix: &str) -> SymbolKind {
    match suffix {
        "function" => SymbolKind::Function,
        "method" => SymbolKind::Method,
        "class" => SymbolKind::Class,
        "struct" => SymbolKind::Struct,
        "enum" => SymbolKind::Enum,
        "trait" => SymbolKind::Trait,
        "interface" => SymbolKind::Interface,
        "type" => SymbolKind::TypeAlias,
        "variable" => SymbolKind::Variable,
        "constant" => SymbolKind::Constant,
        "module" => SymbolKind::Module,
        _ => SymbolKind::Other,
    }
}

/// A named declaration found in a source file (powers Goto Symbol and,
/// in Phase 3, the project-wide symbol index).
///
/// `start_byte` / `end_byte` are the byte range of the declaration's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolInfo {
    pub name: String,
    pub kind: SymbolKind,
    pub start_byte: usize,
    pub end_byte: usize,
}

impl SymbolInfo {
    /// Creates a symbol record.
    pub fn new(
        name: impl Into<String>,
        kind: SymbolKind,
        start_byte: usize,
        end_byte: usize,
    ) -> Self {
        Self {
            name: name.into(),
            kind,
            start_byte,
            end_byte,
        }
    }
}

/// A collapsed region of source (code folding). Byte offsets plus the
/// 0-based start/end rows a folding UI needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FoldingRange {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_row: usize,
    pub end_row: usize,
}

impl FoldingRange {
    pub fn new(start_byte: usize, end_byte: usize, start_row: usize, end_row: usize) -> Self {
        Self {
            start_byte,
            end_byte,
            start_row,
            end_row,
        }
    }
}

/// A byte-range edit to a source text, in the shape tree-sitter's
/// incremental parser needs (byte offsets plus row/byte-column positions).
/// Build one from the pre-edit source with [`InputEdit::replace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InputEdit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_row: usize,
    pub start_col: usize,
    pub old_end_row: usize,
    pub old_end_col: usize,
    pub new_end_row: usize,
    pub new_end_col: usize,
}

impl InputEdit {
    /// Describes replacing `source[start_byte..old_end_byte]` (of the
    /// pre-edit `source`) with `replacement`, computing every position.
    ///
    /// # Panics
    /// Panics if the range is out of bounds, inverted, or not on char
    /// boundaries of `source`.
    pub fn replace(
        source: &str,
        start_byte: usize,
        old_end_byte: usize,
        replacement: &str,
    ) -> Self {
        assert!(start_byte <= old_end_byte && old_end_byte <= source.len());
        assert!(source.is_char_boundary(start_byte));
        assert!(source.is_char_boundary(old_end_byte));
        let (start_row, start_col) = point_at(source, start_byte);
        let (old_end_row, old_end_col) = point_at(source, old_end_byte);
        let newlines = replacement.bytes().filter(|b| *b == b'\n').count();
        let (new_end_row, new_end_col) = if newlines == 0 {
            (start_row, start_col + replacement.len())
        } else {
            let after_last = replacement.rsplit('\n').next().unwrap_or("");
            (start_row + newlines, after_last.len())
        };
        Self {
            start_byte,
            old_end_byte,
            new_end_byte: start_byte + replacement.len(),
            start_row,
            start_col,
            old_end_row,
            old_end_col,
            new_end_row,
            new_end_col,
        }
    }
}

/// (row, byte-column) of `byte` in `source`, the coordinate tree-sitter uses.
fn point_at(source: &str, byte: usize) -> (usize, usize) {
    let mut row = 0usize;
    let mut col = 0usize;
    for b in source.as_bytes()[..byte].iter() {
        if *b == b'\n' {
            row += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    (row, col)
}

/// The result of parsing one source text: the retained source plus its
/// tree-sitter parse tree (absent for [`LanguageId::PlainText`], and when a
/// parse produced no tree). The tree is what makes incremental reparsing
/// after an [`InputEdit`] cheap.
#[derive(Debug, Clone)]
pub struct ParsedDocument {
    language: LanguageId,
    source: String,
    tree: Option<tree_sitter::Tree>,
}

impl ParsedDocument {
    /// The language this document was parsed as.
    pub fn language(&self) -> LanguageId {
        self.language
    }

    /// The source text that was parsed (updated by [`Self::apply_edit`]).
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The source text as bytes (the coordinate space of
    /// [`HighlightSpan`] and [`SymbolInfo`]).
    pub fn source_bytes(&self) -> &[u8] {
        self.source.as_bytes()
    }

    /// Applies `edit` with `replacement` text: splices the retained source
    /// and updates the stored parse tree's positions, but does not reparse.
    /// Follow with [`SyntaxEngine::reparse`] (or use [`SyntaxEngine::edit`]
    /// to do both) before querying highlights/symbols.
    ///
    /// # Panics
    /// Panics if `edit` is not a well-formed replacement of this document's
    /// current source (bounds, ordering, char boundaries, or
    /// `new_end_byte != start_byte + replacement.len()`).
    pub fn apply_edit(&mut self, edit: InputEdit, replacement: &str) {
        assert_eq!(edit.new_end_byte, edit.start_byte + replacement.len());
        assert!(edit.start_byte <= edit.old_end_byte && edit.old_end_byte <= self.source.len());
        assert!(self.source.is_char_boundary(edit.start_byte));
        assert!(self.source.is_char_boundary(edit.old_end_byte));
        if let Some(tree) = &mut self.tree {
            tree.edit(&tree_sitter::InputEdit {
                start_byte: edit.start_byte,
                old_end_byte: edit.old_end_byte,
                new_end_byte: edit.new_end_byte,
                start_position: tree_sitter::Point {
                    row: edit.start_row,
                    column: edit.start_col,
                },
                old_end_position: tree_sitter::Point {
                    row: edit.old_end_row,
                    column: edit.old_end_col,
                },
                new_end_position: tree_sitter::Point {
                    row: edit.new_end_row,
                    column: edit.new_end_col,
                },
            });
        }
        let mut next = String::with_capacity(
            self.source.len() - (edit.old_end_byte - edit.start_byte) + replacement.len(),
        );
        next.push_str(&self.source[..edit.start_byte]);
        next.push_str(replacement);
        next.push_str(&self.source[edit.old_end_byte..]);
        self.source = next;
    }
}

fn language_for(id: LanguageId) -> Option<tree_sitter::Language> {
    Some(match id {
        LanguageId::Rust => tree_sitter_rust::LANGUAGE.into(),
        LanguageId::TypeScript | LanguageId::JavaScript => {
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
        }
        LanguageId::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        LanguageId::Python => tree_sitter_python::LANGUAGE.into(),
        LanguageId::Json => tree_sitter_json::LANGUAGE.into(),
        LanguageId::Markdown => tree_sitter_md::LANGUAGE.into(),
        LanguageId::C => tree_sitter_c::LANGUAGE.into(),
        LanguageId::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        LanguageId::Go => tree_sitter_go::LANGUAGE.into(),
        LanguageId::Html => tree_sitter_html::LANGUAGE.into(),
        LanguageId::Css => tree_sitter_css::LANGUAGE.into(),
        LanguageId::Yaml => tree_sitter_yaml::LANGUAGE.into(),
        LanguageId::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
        LanguageId::Bash => tree_sitter_bash::LANGUAGE.into(),
        LanguageId::Sql => tree_sitter_sequel::LANGUAGE.into(),
        LanguageId::Php => tree_sitter_php::LANGUAGE_PHP.into(),
        LanguageId::Java => tree_sitter_java::LANGUAGE.into(),
        LanguageId::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        LanguageId::Lua => tree_sitter_lua::LANGUAGE.into(),
        LanguageId::Groovy => tree_sitter_groovy::LANGUAGE.into(),
        LanguageId::PowerShell => tree_sitter_powershell::LANGUAGE.into(),
        LanguageId::Ini => tree_sitter_ini::LANGUAGE.into(),
        LanguageId::PlainText => return None,
    })
}

fn build_queries(id: LanguageId) -> Result<Option<LangQueries>, String> {
    let Some(language) = language_for(id) else {
        return Ok(None);
    };
    let (highlight, symbols, folding) = match id {
        LanguageId::Rust => (
            queries::rust_highlight(),
            queries::rust_symbols(),
            queries::rust_folding(),
        ),
        LanguageId::TypeScript | LanguageId::JavaScript | LanguageId::Tsx => (
            queries::typescript_highlight(),
            queries::typescript_symbols(),
            queries::typescript_folding(),
        ),
        LanguageId::Python => (
            queries::python_highlight(),
            queries::python_symbols(),
            queries::python_folding(),
        ),
        LanguageId::Json => (
            queries::json_highlight(),
            queries::json_symbols(),
            queries::json_folding(),
        ),
        LanguageId::Markdown => (
            queries::markdown_highlight(),
            queries::markdown_symbols(),
            queries::markdown_folding(),
        ),
        LanguageId::C => (
            queries::c_highlight(),
            queries::c_symbols(),
            queries::c_folding(),
        ),
        LanguageId::Cpp => (
            queries::cpp_highlight(),
            queries::cpp_symbols(),
            queries::cpp_folding(),
        ),
        LanguageId::Go => (
            queries::go_highlight(),
            queries::go_symbols(),
            queries::go_folding(),
        ),
        LanguageId::Html => (
            queries::html_highlight(),
            queries::html_symbols(),
            queries::html_folding(),
        ),
        LanguageId::Css => (
            queries::css_highlight(),
            queries::css_symbols(),
            queries::css_folding(),
        ),
        LanguageId::Yaml => (
            queries::yaml_highlight(),
            queries::yaml_symbols(),
            queries::yaml_folding(),
        ),
        LanguageId::Toml => (
            queries::toml_highlight(),
            queries::toml_symbols(),
            queries::toml_folding(),
        ),
        LanguageId::Bash => (
            queries::bash_highlight(),
            queries::bash_symbols(),
            queries::bash_folding(),
        ),
        LanguageId::Sql => (
            queries::sql_highlight(),
            queries::sql_symbols(),
            queries::sql_folding(),
        ),
        LanguageId::Php => (
            queries::php_highlight(),
            queries::php_symbols(),
            queries::php_folding(),
        ),
        LanguageId::Java => (
            queries::java_highlight(),
            queries::java_symbols(),
            queries::java_folding(),
        ),
        LanguageId::CSharp => (
            queries::csharp_highlight(),
            queries::csharp_symbols(),
            queries::csharp_folding(),
        ),
        LanguageId::Lua => (
            queries::lua_highlight(),
            queries::lua_symbols(),
            queries::lua_folding(),
        ),
        LanguageId::Groovy => (
            queries::groovy_highlight(),
            queries::groovy_symbols(),
            queries::groovy_folding(),
        ),
        LanguageId::PowerShell => (
            queries::powershell_highlight(),
            queries::powershell_symbols(),
            queries::powershell_folding(),
        ),
        LanguageId::Ini => (
            queries::ini_highlight(),
            queries::ini_symbols(),
            queries::ini_folding(),
        ),
        LanguageId::PlainText => return Ok(None),
    };
    queries::compile(&language, highlight, symbols, folding).map(Some)
}

/// Compiled queries per language, built once. A language whose queries fail
/// to compile (grammar node renames) yields `None` and empty results rather
/// than a crash; the compile test in this module guards the pinned set.
fn queries_for(id: LanguageId) -> Option<&'static LangQueries> {
    static RUST: OnceLock<Option<LangQueries>> = OnceLock::new();
    static TYPESCRIPT: OnceLock<Option<LangQueries>> = OnceLock::new();
    static TSX: OnceLock<Option<LangQueries>> = OnceLock::new();
    static PYTHON: OnceLock<Option<LangQueries>> = OnceLock::new();
    static JSON: OnceLock<Option<LangQueries>> = OnceLock::new();
    static MARKDOWN: OnceLock<Option<LangQueries>> = OnceLock::new();
    static C: OnceLock<Option<LangQueries>> = OnceLock::new();
    static CPP: OnceLock<Option<LangQueries>> = OnceLock::new();
    static GO: OnceLock<Option<LangQueries>> = OnceLock::new();
    static HTML: OnceLock<Option<LangQueries>> = OnceLock::new();
    static CSS: OnceLock<Option<LangQueries>> = OnceLock::new();
    static YAML: OnceLock<Option<LangQueries>> = OnceLock::new();
    static TOML: OnceLock<Option<LangQueries>> = OnceLock::new();
    static BASH: OnceLock<Option<LangQueries>> = OnceLock::new();
    static SQL: OnceLock<Option<LangQueries>> = OnceLock::new();
    static PHP: OnceLock<Option<LangQueries>> = OnceLock::new();
    static JAVA: OnceLock<Option<LangQueries>> = OnceLock::new();
    static CSHARP: OnceLock<Option<LangQueries>> = OnceLock::new();
    static LUA: OnceLock<Option<LangQueries>> = OnceLock::new();
    static GROOVY: OnceLock<Option<LangQueries>> = OnceLock::new();
    static POWERSHELL: OnceLock<Option<LangQueries>> = OnceLock::new();
    static INI: OnceLock<Option<LangQueries>> = OnceLock::new();
    let cell = match id {
        LanguageId::Rust => &RUST,
        LanguageId::TypeScript | LanguageId::JavaScript => &TYPESCRIPT,
        LanguageId::Tsx => &TSX,
        LanguageId::Python => &PYTHON,
        LanguageId::Json => &JSON,
        LanguageId::Markdown => &MARKDOWN,
        LanguageId::C => &C,
        LanguageId::Cpp => &CPP,
        LanguageId::Go => &GO,
        LanguageId::Html => &HTML,
        LanguageId::Css => &CSS,
        LanguageId::Yaml => &YAML,
        LanguageId::Toml => &TOML,
        LanguageId::Bash => &BASH,
        LanguageId::Sql => &SQL,
        LanguageId::Php => &PHP,
        LanguageId::Java => &JAVA,
        LanguageId::CSharp => &CSHARP,
        LanguageId::Lua => &LUA,
        LanguageId::Groovy => &GROOVY,
        LanguageId::PowerShell => &POWERSHELL,
        LanguageId::Ini => &INI,
        LanguageId::PlainText => return None,
    };
    cell.get_or_init(|| build_queries(id).ok().flatten())
        .as_ref()
}

/// Hosts a tree-sitter parser, one grammar per [`LanguageId`]. Parsing runs
/// off the UI thread per PLAN.md's threading rule; one engine should serve
/// one worker thread (the parser is reused across parses).
pub struct SyntaxEngine {
    parser: tree_sitter::Parser,
}

impl Default for SyntaxEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// One query capture, copied out of tree-sitter's streaming iterator.
struct Capture {
    pattern_index: usize,
    capture_index: u32,
    start_byte: usize,
    end_byte: usize,
    start_row: usize,
    end_row: usize,
}

fn run_query(query: &tree_sitter::Query, tree: &tree_sitter::Tree, bytes: &[u8]) -> Vec<Capture> {
    let mut cursor = tree_sitter::QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), bytes);
    let mut out = Vec::new();
    while let Some(m) = matches.next() {
        for cap in m.captures() {
            out.push(Capture {
                pattern_index: m.pattern_index,
                capture_index: cap.index,
                start_byte: cap.node.start_byte(),
                end_byte: cap.node.end_byte(),
                start_row: cap.node.start_position().row,
                end_row: cap.node.end_position().row,
            });
        }
    }
    out
}

impl std::fmt::Debug for SyntaxEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyntaxEngine").finish_non_exhaustive()
    }
}

impl SyntaxEngine {
    /// Creates an engine with no language loaded yet.
    pub fn new() -> Self {
        Self {
            parser: tree_sitter::Parser::new(),
        }
    }

    /// Parses `source` as `language`, returning the parsed document.
    /// (`&mut self`: tree-sitter reuses one `Parser` per engine.)
    pub fn parse(&mut self, language: LanguageId, source: &str) -> ParsedDocument {
        let mut doc = ParsedDocument {
            language,
            source: source.to_owned(),
            tree: None,
        };
        self.reparse(&mut doc);
        doc
    }

    /// Reparses `doc`'s current source, reusing its stored tree as the old
    /// tree when present (the incremental fast path after
    /// [`ParsedDocument::apply_edit`]). Plain-text documents stay treeless.
    pub fn reparse(&mut self, doc: &mut ParsedDocument) {
        let Some(language) = language_for(doc.language) else {
            doc.tree = None;
            return;
        };
        if self.parser.set_language(&language).is_err() {
            doc.tree = None;
            return;
        }
        let old_tree = doc.tree.as_ref();
        doc.tree = self.parser.parse(doc.source.as_bytes(), old_tree);
    }

    /// Convenience for the edit-then-reparse cycle: builds the [`InputEdit`]
    /// for replacing byte range `start_byte..old_end_byte` of `doc`'s source
    /// with `replacement`, applies it to the stored tree and source, and
    /// incrementally reparses.
    ///
    /// # Panics
    /// Panics on out-of-bounds, inverted, or non-char-boundary byte ranges
    /// (see [`InputEdit::replace`]).
    pub fn edit(
        &mut self,
        doc: &mut ParsedDocument,
        start_byte: usize,
        old_end_byte: usize,
        replacement: &str,
    ) {
        let edit = InputEdit::replace(doc.source(), start_byte, old_end_byte, replacement);
        doc.apply_edit(edit, replacement);
        self.reparse(doc);
    }

    /// Returns the highlight spans for a parsed document, in byte ranges,
    /// sorted by start offset. Where several patterns capture the same
    /// range, the later (more specific) pattern in the query wins.
    /// Plain-text documents and failed queries yield no spans.
    pub fn highlight(&self, doc: &ParsedDocument) -> Vec<HighlightSpan> {
        let (Some(qs), Some(tree)) = (queries_for(doc.language), &doc.tree) else {
            return Vec::new();
        };
        let mut by_range: BTreeMap<(usize, usize), (usize, HighlightSpan)> = BTreeMap::new();
        for cap in run_query(&qs.highlight, tree, doc.source_bytes()) {
            if cap.start_byte == cap.end_byte {
                continue;
            }
            let scope = qs.highlight.capture_names()[cap.capture_index as usize];
            let span = HighlightSpan::new(cap.start_byte, cap.end_byte, scope);
            match by_range.entry((cap.start_byte, cap.end_byte)) {
                Entry::Vacant(e) => {
                    e.insert((cap.pattern_index, span));
                }
                Entry::Occupied(mut o) => {
                    if cap.pattern_index >= o.get().0 {
                        o.insert((cap.pattern_index, span));
                    }
                }
            }
        }
        by_range.into_values().map(|(_, span)| span).collect()
    }

    /// Returns the symbols declared in a parsed document, sorted by name
    /// start offset. Overlapping captures of the same name range keep the
    /// later (more specific) pattern's kind.
    pub fn symbols(&self, doc: &ParsedDocument) -> Vec<SymbolInfo> {
        let (Some(qs), Some(tree)) = (queries_for(doc.language), &doc.tree) else {
            return Vec::new();
        };
        let mut by_range: BTreeMap<(usize, usize), (usize, SymbolInfo)> = BTreeMap::new();
        for cap in run_query(&qs.symbols, tree, doc.source_bytes()) {
            let capture = qs.symbols.capture_names()[cap.capture_index as usize];
            let Some(suffix) = capture.strip_prefix("name.") else {
                continue;
            };
            let (start, end) = (cap.start_byte, cap.end_byte);
            let text = &doc.source[start..end];
            // JSON symbol names are string literals; store the decoded
            // key text without the surrounding quotes.
            let name = if doc.language == LanguageId::Json {
                text.trim_matches('"').to_owned()
            } else {
                text.to_owned()
            };
            let info = SymbolInfo::new(name, symbol_kind_from_suffix(suffix), start, end);
            match by_range.entry((start, end)) {
                Entry::Vacant(e) => {
                    e.insert((cap.pattern_index, info));
                }
                Entry::Occupied(mut o) => {
                    if cap.pattern_index >= o.get().0 {
                        o.insert((cap.pattern_index, info));
                    }
                }
            }
        }
        let mut out: Vec<SymbolInfo> = by_range.into_values().map(|(_, s)| s).collect();
        out.sort_by_key(|s| s.start_byte);
        out
    }

    /// Returns folding ranges for a parsed document from its folding
    /// query, keeping only multi-line regions, sorted by start offset.
    /// Languages without a folding query (and plain text) yield none.
    pub fn folding_ranges(&self, doc: &ParsedDocument) -> Vec<FoldingRange> {
        let (Some(qs), Some(tree)) = (queries_for(doc.language), &doc.tree) else {
            return Vec::new();
        };
        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        for cap in run_query(&qs.folding, tree, doc.source_bytes()) {
            if qs.folding.capture_names()[cap.capture_index as usize] != "fold" {
                continue;
            }
            if cap.start_row == cap.end_row {
                continue;
            }
            let range = FoldingRange::new(cap.start_byte, cap.end_byte, cap.start_row, cap.end_row);
            if seen.insert((range.start_byte, range.end_byte)) {
                out.push(range);
            }
        }
        out.sort_by_key(|r| r.start_byte);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn text_of<'a>(source: &'a str, span: &HighlightSpan) -> &'a str {
        &source[span.start..span.end]
    }

    fn has_span(source: &str, spans: &[HighlightSpan], scope: &str, text: &str) -> bool {
        spans
            .iter()
            .any(|s| s.scope == scope && text_of(source, s) == text)
    }

    #[test]
    fn all_queries_compile_for_pinned_grammars() {
        for id in [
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
        ] {
            let built = build_queries(id)
                .unwrap_or_else(|e| panic!("queries for {id:?} must compile: {e}"));
            assert!(built.is_some(), "queries for {id:?} must exist");
        }
    }

    #[test]
    fn language_detection_from_path_and_extension() {
        assert_eq!(LanguageId::from_path(Path::new("a/b.rs")), LanguageId::Rust);
        assert_eq!(
            LanguageId::from_path(Path::new("x.ts")),
            LanguageId::TypeScript
        );
        assert_eq!(LanguageId::from_path(Path::new("x.tsx")), LanguageId::Tsx);
        assert_eq!(
            LanguageId::from_path(Path::new("x.js")),
            LanguageId::JavaScript
        );
        assert_eq!(
            LanguageId::from_path(Path::new("x.mjs")),
            LanguageId::JavaScript
        );
        assert_eq!(LanguageId::from_extension("cjs"), LanguageId::JavaScript);
        assert_eq!(LanguageId::from_path(Path::new("x.py")), LanguageId::Python);
        assert_eq!(LanguageId::from_path(Path::new("x.json")), LanguageId::Json);
        assert_eq!(
            LanguageId::from_path(Path::new("x.md")),
            LanguageId::Markdown
        );
        assert_eq!(
            LanguageId::from_path(Path::new("Makefile")),
            LanguageId::PlainText
        );
        assert_eq!(LanguageId::from_extension(".RS"), LanguageId::Rust);
        assert_eq!(LanguageId::from_extension("unknown"), LanguageId::PlainText);
        // Phase 4 onboarding round 2 extensions.
        for (ext, lang) in [
            ("c", LanguageId::C),
            ("h", LanguageId::C),
            ("cpp", LanguageId::Cpp),
            ("cc", LanguageId::Cpp),
            ("cxx", LanguageId::Cpp),
            ("hpp", LanguageId::Cpp),
            ("hh", LanguageId::Cpp),
            ("go", LanguageId::Go),
            ("html", LanguageId::Html),
            ("htm", LanguageId::Html),
            ("css", LanguageId::Css),
            ("yaml", LanguageId::Yaml),
            ("yml", LanguageId::Yaml),
            ("toml", LanguageId::Toml),
            ("sh", LanguageId::Bash),
            ("bash", LanguageId::Bash),
            ("zsh", LanguageId::Bash),
            ("sql", LanguageId::Sql),
            ("php", LanguageId::Php),
            ("java", LanguageId::Java),
            ("cs", LanguageId::CSharp),
            ("lua", LanguageId::Lua),
            ("groovy", LanguageId::Groovy),
            ("ps1", LanguageId::PowerShell),
            ("ini", LanguageId::Ini),
            ("conf", LanguageId::Ini),
            ("cfg", LanguageId::Ini),
        ] {
            assert_eq!(LanguageId::from_extension(ext), lang, "ext {ext}");
        }
    }

    #[test]
    #[allow(clippy::type_complexity)]
    fn phase4_languages_highlight_and_symbols() {
        // (language, source, expected (scope, text) spans, expected symbol)
        let cases: &[(
            LanguageId,
            &str,
            &[(&str, &str)],
            Option<(&str, SymbolKind)>,
        )] = &[
            (
                LanguageId::C,
                "#include <stdio.h>\nint add(int a) {\n    const char *s = \"hi\";\n    return a + 1;\n}\n",
                &[("keyword", "return"), ("string", "\"hi\"")],
                Some(("add", SymbolKind::Function)),
            ),
            (
                LanguageId::Cpp,
                "class Foo {\npublic:\n    int bar() {\n        return 42;\n    }\n};\n",
                &[("keyword", "class"), ("number", "42")],
                Some(("Foo", SymbolKind::Class)),
            ),
            (
                LanguageId::Go,
                "package main\n\nfunc Add(a int) int {\n    return a + 1\n}\n",
                &[("keyword", "func"), ("number", "1")],
                Some(("Add", SymbolKind::Function)),
            ),
            (
                LanguageId::Html,
                "<div class=\"x\">hi</div>\n",
                &[("type", "div"), ("property", "class")],
                Some(("class", SymbolKind::Other)),
            ),
            (
                LanguageId::Css,
                ".btn { color: red; margin: 4px; }\n",
                &[("property", "color"), ("label", "btn")],
                Some(("btn", SymbolKind::Other)),
            ),
            (
                LanguageId::Yaml,
                "name: test\ncount: 3\n",
                &[("property", "name"), ("string", "test")],
                Some(("name", SymbolKind::Other)),
            ),
            (
                LanguageId::Toml,
                "name = \"test\"\ncount = 3\n",
                &[("property", "name"), ("string", "\"test\"")],
                Some(("name", SymbolKind::Other)),
            ),
            (
                LanguageId::Bash,
                "greet() {\n    echo \"hi\"\n}\nif true; then\n    echo done\nfi\n",
                &[("keyword", "if"), ("string", "\"hi\"")],
                Some(("greet", SymbolKind::Function)),
            ),
            (
                LanguageId::Sql,
                "SELECT name FROM users WHERE id = 1;\n",
                &[("keyword", "SELECT"), ("keyword", "FROM")],
                Some(("users", SymbolKind::Other)),
            ),
            (
                LanguageId::Php,
                "<?php\nfunction greet(string $name): string {\n    return \"hi\";\n}\n",
                &[("keyword", "function"), ("string", "\"hi\"")],
                Some(("greet", SymbolKind::Function)),
            ),
            (
                LanguageId::Java,
                "class Greeter {\n    int add(int a) {\n        return a + 1;\n    }\n}\n",
                &[("keyword", "class"), ("number", "1")],
                Some(("Greeter", SymbolKind::Class)),
            ),
            (
                LanguageId::CSharp,
                "class Greeter {\n    int Add(int a) {\n        return a + 1;\n    }\n}\n",
                &[("keyword", "class"), ("number", "1")],
                Some(("Greeter", SymbolKind::Class)),
            ),
            (
                LanguageId::Lua,
                "local function greet(name)\n    return \"hi\" .. name\nend\n",
                &[("keyword", "local"), ("string", "\"hi\"")],
                Some(("greet", SymbolKind::Function)),
            ),
            (
                LanguageId::Groovy,
                "class Greeter {\n    def greet() {\n        return \"hi\"\n    }\n}\n",
                &[("keyword", "class"), ("string", "\"hi\"")],
                Some(("Greeter", SymbolKind::Class)),
            ),
            (
                LanguageId::PowerShell,
                "function Get-Thing {\n    return \"hi\"\n}\n",
                &[("keyword", "function"), ("string", "\"hi\"")],
                Some(("Get-Thing", SymbolKind::Function)),
            ),
            (
                LanguageId::Ini,
                "[server]\nhost = \"localhost\"\n",
                &[("label", "server"), ("property", "host")],
                Some(("server", SymbolKind::Module)),
            ),
        ];
        let mut engine = SyntaxEngine::new();
        for (lang, source, spans_want, symbol_want) in cases {
            let doc = engine.parse(*lang, source);
            let spans = engine.highlight(&doc);
            for (scope, text) in *spans_want {
                assert!(
                    has_span(source, &spans, scope, text),
                    "{lang:?}: missing ({scope}, {text:?}) in spans {spans:?}"
                );
            }
            if let Some((name, kind)) = symbol_want {
                let syms = engine.symbols(&doc);
                assert!(
                    syms.iter().any(|s| &s.name == name && s.kind == *kind),
                    "{lang:?}: missing symbol ({name:?}, {kind:?}) in {syms:?}"
                );
            }
        }
    }

    #[test]
    fn rust_highlight_and_symbols() {
        let source = "pub fn add(a: i32, b: i32) -> i32 {\n    let total = a + b;\n    total\n}\n";
        let mut engine = SyntaxEngine::new();
        let doc = engine.parse(LanguageId::Rust, source);
        let spans = engine.highlight(&doc);
        assert!(!spans.is_empty());
        assert!(
            has_span(source, &spans, "keyword", "fn"),
            "spans: {spans:?}"
        );
        assert!(
            has_span(source, &spans, "keyword", "let"),
            "spans: {spans:?}"
        );
        assert!(has_span(source, &spans, "type", "i32"), "spans: {spans:?}");
        assert!(
            has_span(source, &spans, "function", "add"),
            "spans: {spans:?}"
        );

        let symbols = engine.symbols(&doc);
        let add = symbols
            .iter()
            .find(|s| s.name == "add")
            .expect("function symbol `add`");
        assert_eq!(add.kind, SymbolKind::Function);
        assert_eq!(&source[add.start_byte..add.end_byte], "add");

        let folds = engine.folding_ranges(&doc);
        assert!(!folds.is_empty(), "rust block should fold");
        assert!(folds.iter().all(|f| f.start_row < f.end_row));
    }

    #[test]
    fn typescript_highlight_and_symbols() {
        let source =
            "export function greet(name: string): string {\n    return \"hi \" + name;\n}\n";
        let mut engine = SyntaxEngine::new();
        let doc = engine.parse(LanguageId::TypeScript, source);
        let spans = engine.highlight(&doc);
        assert!(!spans.is_empty());
        assert!(
            has_span(source, &spans, "keyword", "function"),
            "spans: {spans:?}"
        );
        assert!(
            has_span(source, &spans, "type", "string"),
            "spans: {spans:?}"
        );
        assert!(
            has_span(source, &spans, "function", "greet"),
            "spans: {spans:?}"
        );

        let symbols = engine.symbols(&doc);
        let greet = symbols
            .iter()
            .find(|s| s.name == "greet")
            .expect("function symbol `greet`");
        assert_eq!(greet.kind, SymbolKind::Function);
        assert_eq!(&source[greet.start_byte..greet.end_byte], "greet");
    }

    #[test]
    fn tsx_and_python_and_json_smoke() {
        let mut engine = SyntaxEngine::new();

        let tsx = "export const el = <div>Hello</div>;\n";
        let doc = engine.parse(LanguageId::Tsx, tsx);
        let spans = engine.highlight(&doc);
        assert!(
            has_span(tsx, &spans, "keyword", "export"),
            "tsx spans: {spans:?}"
        );
        assert!(
            has_span(tsx, &spans, "keyword", "const"),
            "tsx spans: {spans:?}"
        );

        let py = "def run(x):\n    return x + 1\n";
        let doc = engine.parse(LanguageId::Python, py);
        let spans = engine.highlight(&doc);
        assert!(
            has_span(py, &spans, "keyword", "def"),
            "py spans: {spans:?}"
        );
        assert!(has_span(py, &spans, "number", "1"), "py spans: {spans:?}");
        let syms = engine.symbols(&doc);
        assert!(
            syms.iter()
                .any(|s| s.name == "run" && s.kind == SymbolKind::Function)
        );

        let json = "{\"key\": 42}\n";
        let doc = engine.parse(LanguageId::Json, json);
        let spans = engine.highlight(&doc);
        assert!(
            has_span(json, &spans, "property", "\"key\""),
            "json spans: {spans:?}"
        );
        assert!(
            has_span(json, &spans, "number", "42"),
            "json spans: {spans:?}"
        );
        let syms = engine.symbols(&doc);
        assert!(syms.iter().any(|s| s.name == "key"), "json syms: {syms:?}");
    }

    #[test]
    fn markdown_heading_highlights_and_symbol() {
        let source = "# Title\n\nSome text.\n";
        let mut engine = SyntaxEngine::new();
        let doc = engine.parse(LanguageId::Markdown, source);
        let spans = engine.highlight(&doc);
        assert!(
            spans.iter().any(|s| s.scope == "label"),
            "md spans: {spans:?}"
        );
        let syms = engine.symbols(&doc);
        assert!(syms.iter().any(|s| s.name == "Title"), "md syms: {syms:?}");
    }

    #[test]
    fn incremental_reparse_after_byte_edit_yields_spans() {
        let source = "pub fn add(a: i32) -> i32 {\n    a\n}\n";
        let mut engine = SyntaxEngine::new();
        let mut doc = engine.parse(LanguageId::Rust, source);

        // Rename `add` to `add_numbers` via a byte-range replacement.
        let start = source.find("add").unwrap();
        engine.edit(&mut doc, start, start + 3, "add_numbers");
        assert!(
            doc.source().contains("fn add_numbers("),
            "src: {}",
            doc.source()
        );

        let spans = engine.highlight(&doc);
        assert!(!spans.is_empty());
        assert!(
            has_span(doc.source(), &spans, "function", "add_numbers"),
            "spans: {spans:?}"
        );
        let syms = engine.symbols(&doc);
        let sym = syms
            .iter()
            .find(|s| s.name == "add_numbers")
            .expect("renamed function symbol");
        assert_eq!(sym.kind, SymbolKind::Function);
        assert_eq!(&doc.source()[sym.start_byte..sym.end_byte], "add_numbers");

        // Insertion (empty old range) also works through apply_edit+reparse.
        let at = doc.source().find("a\n}").unwrap() + 1;
        let edit = InputEdit::replace(doc.source(), at, at, " + 1");
        doc.apply_edit(edit, " + 1");
        engine.reparse(&mut doc);
        assert!(doc.source().contains("a + 1"));
        let spans = engine.highlight(&doc);
        assert!(
            has_span(doc.source(), &spans, "number", "1"),
            "spans: {spans:?}"
        );
    }

    #[test]
    fn plain_text_yields_nothing() {
        let mut engine = SyntaxEngine::new();
        let doc = engine.parse(LanguageId::PlainText, "fn main() {}\n");
        assert!(engine.highlight(&doc).is_empty());
        assert!(engine.symbols(&doc).is_empty());
        assert!(engine.folding_ranges(&doc).is_empty());
    }
}

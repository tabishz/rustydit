//! Phase 3 context-aware autocomplete: pure candidate building and
//! popup state (GUI-free; App anchors/draws the popup and applies
//! accepts through `editor-core`).
//!
//! Candidates come from three sources, in priority order for
//! de-duplication by name: current-file symbols, project-index
//! symbols ([`crate::index::IndexSnapshot`]), then current-buffer
//! words. Ranking is [`crate::goto::fuzzy_rank`] over the pooled
//! names. Cost caps (documented because they bound the per-keystroke
//! scan on huge buffers): buffer-word segmentation scans at most
//! [`MAX_SCAN_CHARS`] chars and keeps at most [`MAX_BUFFER_WORDS`]
//! distinct words of length >= 2; index candidates are restricted
//! to case-insensitive prefix matches (found via the snapshot's
//! name map, not a full symbol clone).

use std::ops::Range;
use std::path::Path;

use editor_core::is_word_char;
use editor_syntax::SymbolKind;

use crate::goto::fuzzy_rank;
use crate::index::{IndexSnapshot, IndexedSymbol};

/// Rows shown in the popup at once.
pub const MAX_VISIBLE: usize = 8;
/// Minimum word-prefix length before the popup triggers.
pub const MIN_PREFIX: usize = 2;
/// Max chars of buffer text scanned for word candidates per refresh.
pub const MAX_SCAN_CHARS: usize = 200_000;
/// Max distinct buffer words pooled as candidates.
pub const MAX_BUFFER_WORDS: usize = 4_096;
/// Max project-index prefix matches pooled as candidates.
pub const MAX_INDEX_CANDIDATES: usize = 4_096;

/// Short text-prefix label for a symbol kind (`fn`, `struct`, `var`,
/// …), shown before the candidate name in the popup.
pub fn kind_label(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Function => "fn",
        SymbolKind::Method => "meth",
        SymbolKind::Class => "class",
        SymbolKind::Struct => "struct",
        SymbolKind::Enum => "enum",
        SymbolKind::Trait => "trait",
        SymbolKind::Interface => "iface",
        SymbolKind::TypeAlias => "type",
        SymbolKind::Variable => "var",
        SymbolKind::Constant => "const",
        SymbolKind::Module => "mod",
        SymbolKind::Other => "sym",
    }
}

/// Where a candidate came from (priority order for de-duplication).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionSource {
    /// Declared in the current file (freshest, wins ties).
    CurrentFile,
    /// Declared elsewhere in the workspace index.
    ProjectIndex,
    /// A word already present in the current buffer.
    BufferWord,
    /// A snippet trigger (accepting expands the snippet).
    Snippet,
}

/// One autocomplete candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionCandidate {
    /// Text inserted on accept (replaces the current word prefix).
    pub name: String,
    /// Kind label prefix (`fn`, `struct`, `var`, `word`, …).
    pub kind_label: String,
    /// Source pool.
    pub source: CompletionSource,
    /// Declaration to peek at with F12 (`None` for buffer words).
    pub definition: Option<IndexedSymbol>,
}

/// The word prefix ending at the caret: `range` is `start..caret`
/// in char indices (accept replaces exactly this range, leaving any
/// word suffix after the caret untouched). `None` when the caret is
/// not preceded by a word char.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordPrefix {
    pub range: Range<usize>,
    pub text: String,
}

/// Computes the [`WordPrefix`] at char `caret` in `text`.
pub fn word_prefix_at(text: &str, caret: usize) -> Option<WordPrefix> {
    let chars: Vec<char> = text.chars().collect();
    let pos = caret.min(chars.len());
    if pos == 0 || !is_word_char(chars[pos - 1]) {
        return None;
    }
    let mut start = pos - 1;
    while start > 0 && is_word_char(chars[start - 1]) {
        start -= 1;
    }
    Some(WordPrefix {
        text: chars[start..pos].iter().collect(),
        range: start..pos,
    })
}

/// Distinct words (runs of `is_word_char`, length >= 2) in `text`,
/// first-seen order. Scans at most `cap_chars` chars and returns at
/// most `cap_words` words — the documented scan-cost cap.
pub fn collect_buffer_words(text: &str, cap_chars: usize, cap_words: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut current: Vec<char> = Vec::new();
    let flush = |current: &mut Vec<char>,
                 out: &mut Vec<String>,
                 seen: &mut std::collections::HashSet<String>| {
        if current.len() >= MIN_PREFIX {
            let word: String = current.iter().collect();
            if seen.insert(word.clone()) {
                out.push(word);
            }
        }
        current.clear();
    };
    for c in text.chars().take(cap_chars) {
        if is_word_char(c) {
            current.push(c);
        } else {
            flush(&mut current, &mut out, &mut seen);
            if out.len() >= cap_words {
                return out;
            }
        }
    }
    flush(&mut current, &mut out, &mut seen);
    out.truncate(cap_words);
    out
}

fn symbol_candidate(sym: &IndexedSymbol, source: CompletionSource) -> CompletionCandidate {
    CompletionCandidate {
        name: sym.name.clone(),
        kind_label: kind_label(sym.kind).to_string(),
        source,
        definition: Some(sym.clone()),
    }
}

/// Builds ranked candidates for `prefix` (must be >= [`MIN_PREFIX`]
/// chars; shorter returns empty). Pool priority: current-file
/// symbols, index prefix matches, snippet triggers, buffer
/// words; de-duplicated by
/// name keeping the highest-priority entry; ranked by
/// [`fuzzy_rank`]; capped at [`MAX_VISIBLE`]. A candidate whose name
/// already equals `prefix` is excluded (accepting it is a no-op).
/// `current_path` is unused today (kept for future same-file
/// boosts); pass the active tab path when available.
pub fn build_candidates(
    prefix: &str,
    buffer_text: &str,
    current_symbols: &[IndexedSymbol],
    index: Option<&IndexSnapshot>,
    _current_path: Option<&Path>,
    snippets: &[(String, String)],
) -> Vec<CompletionCandidate> {
    if prefix.chars().count() < MIN_PREFIX {
        return Vec::new();
    }
    let mut pool: Vec<CompletionCandidate> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |cand: CompletionCandidate, pool: &mut Vec<CompletionCandidate>| {
        if cand.name != prefix && seen.insert(cand.name.clone()) {
            pool.push(cand);
        }
    };
    for sym in current_symbols {
        push(
            symbol_candidate(sym, CompletionSource::CurrentFile),
            &mut pool,
        );
    }
    if let Some(snap) = index {
        for sym in snap.prefix_symbols(prefix, MAX_INDEX_CANDIDATES) {
            push(
                symbol_candidate(&sym, CompletionSource::ProjectIndex),
                &mut pool,
            );
        }
    }
    for (trigger, _name) in snippets {
        push(
            CompletionCandidate {
                name: trigger.clone(),
                kind_label: "snippet".to_string(),
                source: CompletionSource::Snippet,
                definition: None,
            },
            &mut pool,
        );
    }
    for word in collect_buffer_words(buffer_text, MAX_SCAN_CHARS, MAX_BUFFER_WORDS) {
        push(
            CompletionCandidate {
                name: word,
                kind_label: "word".to_string(),
                source: CompletionSource::BufferWord,
                definition: None,
            },
            &mut pool,
        );
    }
    let labels: Vec<String> = pool.iter().map(|c| c.name.clone()).collect();
    fuzzy_rank(&labels, prefix)
        .into_iter()
        .take(MAX_VISIBLE)
        .map(|i| pool[i].clone())
        .collect()
}

/// Popup state machine (pure): open/closed, candidates, wrapping
/// selection, Esc-dismissal suppression until the next word
/// boundary (a different word-start char index), and accept-edit
/// computation. App owns recomputation triggers and drawing.
#[derive(Debug, Default)]
pub struct CompletionState {
    candidates: Vec<CompletionCandidate>,
    selected: usize,
    prefix_range: Option<Range<usize>>,
    tab: Option<usize>,
    dismissed_start: Option<usize>,
}

impl CompletionState {
    /// A closed, empty state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the popup is showing candidates.
    pub fn is_open(&self) -> bool {
        !self.candidates.is_empty()
    }

    /// Visible candidates (best first).
    pub fn candidates(&self) -> &[CompletionCandidate] {
        &self.candidates
    }

    /// Selected candidate index (valid while open).
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    /// The selected candidate, if open.
    pub fn selected(&self) -> Option<&CompletionCandidate> {
        self.candidates.get(self.selected)
    }

    /// Char range the current prefix occupies (accept replaces it).
    pub fn prefix_range(&self) -> Option<Range<usize>> {
        self.prefix_range.clone()
    }

    /// Tab index the popup was computed for.
    pub fn tab(&self) -> Option<usize> {
        self.tab
    }

    /// Whether Esc-dismissal suppresses `range` (same word start).
    pub fn is_dismissed_for(&self, range: &Range<usize>) -> bool {
        self.dismissed_start == Some(range.start)
    }

    /// Shows `candidates` for `range` in tab `tab` (selection reset
    /// to the best candidate). Empty candidates close the popup.
    /// A successful show clears any dismissal for other word starts.
    pub fn show(&mut self, tab: usize, range: Range<usize>, candidates: Vec<CompletionCandidate>) {
        if let Some(start) = self.dismissed_start {
            if start != range.start {
                self.dismissed_start = None;
            }
        }
        self.tab = Some(tab);
        self.prefix_range = Some(range);
        self.candidates = candidates;
        self.selected = 0;
        if self.candidates.is_empty() {
            self.prefix_range = None;
        }
    }

    /// Closes the popup (keeps Esc suppression, if any).
    pub fn close(&mut self) {
        self.candidates.clear();
        self.selected = 0;
        self.prefix_range = None;
    }

    /// Esc: close and suppress until the word boundary changes
    /// (caret leaves this word / a new word starts).
    pub fn dismiss(&mut self) {
        if let Some(range) = &self.prefix_range {
            self.dismissed_start = Some(range.start);
        }
        self.close();
    }

    /// Clears Esc suppression (word boundary crossed / no prefix).
    pub fn clear_dismissal(&mut self) {
        self.dismissed_start = None;
    }

    /// Moves the selection down (wraps). No-op while closed.
    pub fn move_down(&mut self) {
        if !self.candidates.is_empty() {
            self.selected = (self.selected + 1) % self.candidates.len();
        }
    }

    /// Moves the selection up (wraps). No-op while closed.
    pub fn move_up(&mut self) {
        if !self.candidates.is_empty() {
            self.selected = (self.selected + self.candidates.len() - 1) % self.candidates.len();
        }
    }

    /// Accept edit for candidate `idx`: `(char range to replace,
    /// replacement text, caret char after the completion)`.
    pub fn accept_edit(&self, idx: usize) -> Option<(Range<usize>, String, usize)> {
        let cand = self.candidates.get(idx)?;
        let range = self.prefix_range.clone()?;
        let caret_after = range.start + cand.name.chars().count();
        Some((range, cand.name.clone(), caret_after))
    }

    /// Accept edit for the selected candidate.
    pub fn selected_accept_edit(&self) -> Option<(Range<usize>, String, usize)> {
        self.accept_edit(self.selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor_syntax::SymbolKind;
    use std::path::PathBuf;

    fn sym(name: &str, kind: SymbolKind, path: &str) -> IndexedSymbol {
        IndexedSymbol {
            path: PathBuf::from(path),
            name: name.to_string(),
            kind,
            start_byte: 0,
            line: 0,
        }
    }

    #[test]
    fn kind_labels_are_short_text_prefixes() {
        assert_eq!(kind_label(SymbolKind::Function), "fn");
        assert_eq!(kind_label(SymbolKind::Struct), "struct");
        assert_eq!(kind_label(SymbolKind::Variable), "var");
        assert_eq!(kind_label(SymbolKind::Constant), "const");
    }

    #[test]
    fn word_prefix_cases() {
        // End of word.
        let p = word_prefix_at("let render = 1;", 10).unwrap();
        assert_eq!(p.text, "render");
        assert_eq!(p.range, 4..10);
        // Mid-word: prefix is only up to the caret.
        let p = word_prefix_at("render", 3).unwrap();
        assert_eq!(p.text, "ren");
        assert_eq!(p.range, 0..3);
        // Start of buffer / after whitespace or punctuation: none.
        assert!(word_prefix_at("abc", 0).is_none());
        assert!(word_prefix_at("a b", 2).is_none());
        assert!(word_prefix_at("foo.", 4).is_none());
        // Underscore/digits are word chars.
        let p = word_prefix_at("x=my_var2", 9).unwrap();
        assert_eq!(p.text, "my_var2");
    }

    #[test]
    fn buffer_words_segment_dedupe_and_cap() {
        let words = collect_buffer_words("foo bar foo baz42 x yy", 200_000, 4096);
        assert_eq!(words, vec!["foo", "bar", "baz42", "yy"]);
        // Char cap: words past the cap are not scanned.
        let capped = collect_buffer_words("aaaa bbbb cccc", 5, 4096);
        assert_eq!(capped, vec!["aaaa"]);
        // Word cap.
        let capped = collect_buffer_words("aa bb cc dd", 200_000, 2);
        assert_eq!(capped, vec!["aa", "bb"]);
    }

    #[test]
    fn candidates_rank_dedupe_and_sources() {
        let current = vec![sym("render", SymbolKind::Function, "a.rs")];
        let index = IndexSnapshot::from_symbols(
            vec![
                sym("render_widget", SymbolKind::Function, "b.rs"),
                sym("settings", SymbolKind::Struct, "c.rs"),
                sym("render", SymbolKind::Method, "d.rs"),
            ],
            vec![],
        );
        let buffer = "renamed renders rendering render_count value";
        let cands = build_candidates("ren", buffer, &current, Some(&index), None, &[]);
        let names: Vec<&str> = cands.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains(&"render"), "{names:?}");
        assert!(names.contains(&"render_widget"), "{names:?}");
        assert!(names.contains(&"renamed"), "{names:?}");
        // Current-file wins dedupe for "render": fn from a.rs.
        let render = cands.iter().find(|c| c.name == "render").unwrap();
        assert_eq!(render.source, CompletionSource::CurrentFile);
        assert_eq!(render.kind_label, "fn");
        assert_eq!(
            render.definition.as_ref().unwrap().path,
            PathBuf::from("a.rs")
        );
        // Index struct candidate carries its kind label + definition.
        let cands2 = build_candidates("set", buffer, &[], Some(&index), None, &[]);
        let settings = cands2.iter().find(|c| c.name == "settings").unwrap();
        assert_eq!(settings.kind_label, "struct");
        assert_eq!(settings.source, CompletionSource::ProjectIndex);
        assert!(settings.definition.is_some());
        // Buffer word candidates have no definition.
        let words = build_candidates("val", "value value", &[], None, None, &[]);
        assert_eq!(words[0].source, CompletionSource::BufferWord);
        assert!(words[0].definition.is_none());
        assert_eq!(words[0].kind_label, "word");
    }

    #[test]
    fn snippet_candidates_rank_and_dedupe() {
        let snippets = vec![
            ("fn".to_string(), "Function".to_string()),
            ("for".to_string(), "For Loop".to_string()),
        ];
        // Partial trigger matches as a snippet candidate first.
        let cands = build_candidates("fo", "", &[], None, None, &snippets);
        assert_eq!(cands[0].name, "for");
        assert_eq!(cands[0].kind_label, "snippet");
        assert_eq!(cands[0].source, CompletionSource::Snippet);
        // A buffer word equal to a trigger does not shadow the
        // snippet (de-duplicated by name, snippet inserted first).
        let cands = build_candidates("fo", "for fork", &[], None, None, &snippets);
        let fors: Vec<&CompletionCandidate> = cands.iter().filter(|c| c.name == "for").collect();
        assert_eq!(fors.len(), 1);
        assert_eq!(fors[0].source, CompletionSource::Snippet);
        // Fully typed trigger is excluded (exact-prefix rule),
        // so Tab expansion takes over from there.
        let cands = build_candidates("for", "", &[], None, None, &snippets);
        assert!(cands.iter().all(|c| c.name != "for"));
    }

    #[test]
    fn candidates_min_prefix_exact_and_cap() {
        // Below minimum prefix: nothing.
        assert!(build_candidates("r", "render", &[], None, None, &[]).is_empty());
        // Exact prefix name is excluded (accept would be a no-op).
        let current = vec![sym("render", SymbolKind::Function, "a.rs")];
        let cands = build_candidates("render", "", &current, None, None, &[]);
        assert!(cands.iter().all(|c| c.name != "render"));
        // At most MAX_VISIBLE rows.
        let buffer: String = (0..40).map(|i| format!("alpha{i} ")).collect();
        let cands = build_candidates("alp", &buffer, &[], None, None, &[]);
        assert!(cands.len() <= MAX_VISIBLE);
        assert_eq!(cands.len(), MAX_VISIBLE);
    }

    #[test]
    fn state_navigation_dismiss_and_accept() {
        let mut st = CompletionState::new();
        assert!(!st.is_open());
        let cand = |name: &str| CompletionCandidate {
            name: name.to_string(),
            kind_label: "fn".to_string(),
            source: CompletionSource::BufferWord,
            definition: None,
        };
        st.show(0, 4..7, vec![cand("render"), cand("rename")]);
        assert!(st.is_open());
        assert_eq!(st.selected_index(), 0);
        st.move_down();
        assert_eq!(st.selected().unwrap().name, "rename");
        st.move_down(); // wraps
        assert_eq!(st.selected().unwrap().name, "render");
        st.move_up(); // wraps back
        assert_eq!(st.selected().unwrap().name, "rename");
        // Accept replaces the prefix range; caret after insertion.
        let (range, text, caret) = st.selected_accept_edit().unwrap();
        assert_eq!(range, 4..7);
        assert_eq!(text, "rename");
        assert_eq!(caret, 4 + 6);
        // Esc dismisses and suppresses this word start only.
        st.dismiss();
        assert!(!st.is_open());
        assert!(st.is_dismissed_for(&(4..9)));
        assert!(!st.is_dismissed_for(&(10..13)));
        // Showing at a new word start clears the suppression.
        st.show(0, 10..13, vec![cand("value")]);
        assert!(!st.is_dismissed_for(&(4..9)));
        assert!(st.is_open());
        // Empty candidates keep it closed.
        st.show(0, 10..12, vec![]);
        assert!(!st.is_open());
    }
}

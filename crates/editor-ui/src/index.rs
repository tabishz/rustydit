//! Phase 3 project intelligence core: a background symbol index over
//! the workspace root, exact-name definition lookup, whole-word
//! reference collection, and the pure hover-dwell tracker.
//!
//! Everything here is GUI-free. The heavy work (ignore-crate walk,
//! per-file tree-sitter parses, reference scans) runs on worker
//! threads owned by [`IndexHandle`] / [`spawn_reference_search`];
//! the UI thread only polls channels non-blockingly and reads the
//! published [`IndexSnapshot`] (an `Arc` swapped on each update).
//! Caps bound every walk/scan: at most [`MAX_INDEX_FILES`] files of
//! at most [`MAX_INDEX_FILE_BYTES`] bytes are parsed, and reference
//! searches stop at [`MAX_REFERENCE_RESULTS`] hits.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use editor_core::is_word_char;
use editor_syntax::{LanguageId, SymbolKind, SyntaxEngine};

/// Maximum number of workspace files the index walks/parses.
pub const MAX_INDEX_FILES: usize = 20_000;
/// Maximum bytes per file considered for indexing/references.
pub const MAX_INDEX_FILE_BYTES: u64 = 256 * 1024;
/// Maximum reference hits one search returns.
pub const MAX_REFERENCE_RESULTS: usize = 200;
/// Files between incremental snapshots during the initial build.
const BUILD_SNAPSHOT_EVERY: usize = 500;
/// Default hover dwell before the definition popup appears.
pub const DEFAULT_HOVER_DWELL_MS: u64 = 600;

// ---------------------------------------------------------------------
// Indexed symbols + snapshot
// ---------------------------------------------------------------------

/// One indexed declaration. `line` is 0-based (add 1 for display);
/// `start_byte` is the UTF-8 byte offset of the name in `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedSymbol {
    /// File containing the declaration (empty path = current-buffer
    /// only, built by the UI for untitled tabs).
    pub path: PathBuf,
    /// Symbol name.
    pub name: String,
    /// Declaration kind.
    pub kind: SymbolKind,
    /// Byte offset of the name.
    pub start_byte: usize,
    /// 0-based line of the name.
    pub line: usize,
}

/// An immutable index snapshot: name -> declarations, plus the
/// walked file list. Published as `Arc<IndexSnapshot>`; the UI
/// swaps its pointer on each worker update and never blocks.
#[derive(Debug, Default)]
pub struct IndexSnapshot {
    by_name: HashMap<String, Vec<IndexedSymbol>>,
    files: Vec<PathBuf>,
    generation: u64,
    /// True for intermediate snapshots during the initial build
    /// (more files are coming); false for the final/reindex ones.
    building: bool,
}

impl IndexSnapshot {
    /// An empty snapshot (generation 0: nothing published yet).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Builds a snapshot from a flat symbol list + file list.
    /// Per-name lists are sorted by (path, start_byte) so lookups
    /// are deterministic regardless of walk order.
    pub fn from_symbols(symbols: Vec<IndexedSymbol>, files: Vec<PathBuf>) -> Self {
        Self::build(symbols, files, 0, false)
    }

    fn build(
        symbols: Vec<IndexedSymbol>,
        files: Vec<PathBuf>,
        generation: u64,
        building: bool,
    ) -> Self {
        let mut by_name: HashMap<String, Vec<IndexedSymbol>> = HashMap::new();
        for sym in symbols {
            by_name.entry(sym.name.clone()).or_default().push(sym);
        }
        for list in by_name.values_mut() {
            list.sort_by(|a, b| a.path.cmp(&b.path).then(a.start_byte.cmp(&b.start_byte)));
        }
        Self {
            by_name,
            files,
            generation,
            building,
        }
    }

    /// Whether this is an intermediate build snapshot.
    pub fn is_building(&self) -> bool {
        self.building
    }

    /// Monotonic publish counter (0 for a local/`empty` snapshot,
    /// >= 1 for worker-published ones). UI uses it to detect change.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Exact-name declarations (empty slice when unknown).
    pub fn lookup_exact(&self, name: &str) -> &[IndexedSymbol] {
        self.by_name.get(name).map_or(&[], Vec::as_slice)
    }

    /// One representative declaration (first by path/byte) per
    /// distinct name starting with `prefix` (case-insensitive),
    /// sorted by name, capped at `cap`. Powers autocomplete's
    /// project-index pool without cloning every symbol.
    pub fn prefix_symbols(&self, prefix: &str, cap: usize) -> Vec<IndexedSymbol> {
        let lower = prefix.to_lowercase();
        let mut reps: Vec<&IndexedSymbol> = self
            .by_name
            .iter()
            .filter(|(name, _)| name.to_lowercase().starts_with(&lower))
            .filter_map(|(_, list)| list.first())
            .collect();
        reps.sort_by(|a, b| a.name.cmp(&b.name).then(a.path.cmp(&b.path)));
        reps.truncate(cap);
        reps.into_iter().cloned().collect()
    }

    /// Every indexed symbol, sorted by (path, start_byte).
    pub fn all_symbols(&self) -> Vec<IndexedSymbol> {
        let mut out: Vec<IndexedSymbol> = self.by_name.values().flatten().cloned().collect();
        out.sort_by(|a, b| a.path.cmp(&b.path).then(a.start_byte.cmp(&b.start_byte)));
        out
    }

    /// Indexed file paths (walk order from the ignore crate).
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// Number of indexed symbols.
    pub fn symbol_count(&self) -> usize {
        self.by_name.values().map(Vec::len).sum()
    }

    /// Number of indexed files.
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Whether no symbols are indexed yet (still building / no root).
    pub fn is_empty(&self) -> bool {
        self.symbol_count() == 0
    }
}

/// 0-based line containing `byte` in `text` (byte floored to a char
/// boundary and clamped).
pub fn line_of_byte(text: &str, byte: usize) -> usize {
    let mut b = byte.min(text.len());
    while b > 0 && !text.is_char_boundary(b) {
        b -= 1;
    }
    text[..b].bytes().filter(|&c| c == b'\n').count()
}

/// Parses `text` as `path`'s language and returns its symbols as
/// [`IndexedSymbol`]s (source order from editor-syntax).
pub fn symbols_for_text(path: &Path, text: &str, engine: &mut SyntaxEngine) -> Vec<IndexedSymbol> {
    let language = LanguageId::from_path(path);
    let doc = engine.parse(language, text);
    engine
        .symbols(&doc)
        .into_iter()
        .map(|s| IndexedSymbol {
            path: path.to_path_buf(),
            name: s.name,
            kind: s.kind,
            start_byte: s.start_byte,
            line: line_of_byte(text, s.start_byte),
        })
        .collect()
}

/// Walks `root` with the ignore crate (standard filters:
/// `.gitignore`, hidden, etc.), capped at `cap` files, sorted.
pub fn collect_workspace_files(root: &Path, cap: usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .standard_filters(true)
        .build();
    for entry in walker {
        let Ok(entry) = entry else { continue };
        if entry.file_type().is_some_and(|t| t.is_file()) {
            files.push(entry.into_path());
            if files.len() >= cap {
                break;
            }
        }
    }
    files.sort();
    files
}

/// Reads one indexed file (see `read_capped`): used by the UI for
/// a single definition file's hover context (never a workspace walk).
pub fn read_indexed_file(path: &Path) -> Option<String> {
    read_capped(path)
}

/// Reads `path` if it is a regular file of at most
/// [`MAX_INDEX_FILE_BYTES`]; lossy-UTF8 text. `None` otherwise.
fn read_capped(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_INDEX_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Builds a snapshot by parsing each file in `files` (capped size,
/// unreadable files skipped). Runs on the caller's thread (worker).
pub fn build_snapshot(files: &[PathBuf], engine: &mut SyntaxEngine) -> IndexSnapshot {
    let mut symbols = Vec::new();
    for path in files {
        if let Some(text) = read_capped(path) {
            symbols.extend(symbols_for_text(path, &text, engine));
        }
    }
    IndexSnapshot::from_symbols(symbols, files.to_vec())
}

// ---------------------------------------------------------------------
// Word / definition / reference pure helpers
// ---------------------------------------------------------------------

/// The word at char index `char_idx` in `text`: maximal run of
/// [`is_word_char`] containing it (or ending just before it, like
/// editor-core's `word_range_at`). Returns `(word, char_range)`;
/// `None` when the position touches no word char.
pub fn word_at(text: &str, char_idx: usize) -> Option<(String, Range<usize>)> {
    let chars: Vec<char> = text.chars().collect();
    let pos = char_idx.min(chars.len());
    let seed = if pos < chars.len() && is_word_char(chars[pos]) {
        pos
    } else if pos > 0 && is_word_char(chars[pos - 1]) {
        pos - 1
    } else {
        return None;
    };
    let mut start = seed;
    while start > 0 && is_word_char(chars[start - 1]) {
        start -= 1;
    }
    let mut end = seed + 1;
    while end < chars.len() && is_word_char(chars[end]) {
        end += 1;
    }
    Some((chars[start..end].iter().collect(), start..end))
}

/// Up to `max_lines` lines of `text` starting at 0-based `line0`
/// (line endings stripped). Empty when `line0` is past the end.
pub fn definition_context(text: &str, line0: usize, max_lines: usize) -> Vec<String> {
    text.lines()
        .skip(line0)
        .take(max_lines)
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect()
}

/// Exact-name definition candidates for `word`: current-file
/// symbols first, then index matches, de-duplicated by
/// (path, start_byte). Either source may be empty/`None`.
pub fn definition_matches(
    word: &str,
    index: Option<&IndexSnapshot>,
    current_file: &[IndexedSymbol],
) -> Vec<IndexedSymbol> {
    let mut out: Vec<IndexedSymbol> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for sym in current_file.iter().filter(|s| s.name == word) {
        if seen.insert((sym.path.clone(), sym.start_byte)) {
            out.push(sym.clone());
        }
    }
    if let Some(snap) = index {
        for sym in snap.lookup_exact(word) {
            if seen.insert((sym.path.clone(), sym.start_byte)) {
                out.push(sym.clone());
            }
        }
    }
    out
}

/// One whole-word reference occurrence. `line` is 0-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceHit {
    /// File containing the occurrence.
    pub path: PathBuf,
    /// Byte offset of the occurrence.
    pub byte: usize,
    /// 0-based line of the occurrence.
    pub line: usize,
    /// Trimmed text of that line (for picker display).
    pub snippet: String,
}

/// Line text (no ending) containing byte `byte` in `text`.
fn line_text_at_byte(text: &str, byte: usize) -> String {
    let b = byte.min(text.len());
    let start = text[..b].rfind('\n').map_or(0, |i| i + 1);
    let end = text[b..].find('\n').map_or(text.len(), |i| b + i);
    text[start..end].trim_end_matches('\r').trim().to_string()
}

/// All whole-word occurrences of `word` in `text` (as if it lived
/// at `path`), in source order, capped at `cap`. A hit is a
/// substring match whose neighbouring chars (if any) are not word
/// chars, so `render` does not match inside `render_helper`.
pub fn collect_references_in_text(
    path: &Path,
    text: &str,
    word: &str,
    cap: usize,
) -> Vec<ReferenceHit> {
    if word.is_empty() || cap == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (start, _) in text.match_indices(word) {
        let end = start + word.len();
        let before_ok = text[..start]
            .chars()
            .last()
            .is_none_or(|c| !is_word_char(c));
        let after_ok = text[end..].chars().next().is_none_or(|c| !is_word_char(c));
        if before_ok && after_ok {
            out.push(ReferenceHit {
                path: path.to_path_buf(),
                byte: start,
                line: line_of_byte(text, start),
                snippet: line_text_at_byte(text, start),
            });
            if out.len() >= cap {
                break;
            }
        }
    }
    out
}

/// Whole-word references across `files` (capped-size readable
/// files only), source order per file, capped at `cap` total.
/// Runs on the caller's thread (worker).
pub fn collect_references(files: &[PathBuf], word: &str, cap: usize) -> Vec<ReferenceHit> {
    let mut out = Vec::new();
    for path in files {
        if out.len() >= cap {
            break;
        }
        if let Some(text) = read_capped(path) {
            out.extend(collect_references_in_text(
                path,
                &text,
                word,
                cap - out.len(),
            ));
        }
    }
    out
}

// ---------------------------------------------------------------------
// Worker thread: build + incremental reindex on save
// ---------------------------------------------------------------------

/// Requests from the UI thread to the index worker.
#[derive(Debug)]
pub enum IndexRequest {
    /// Walk + parse the workspace root (sent once at start).
    Build { root: PathBuf },
    /// Re-parse one saved file from its current buffer text
    /// (avoids a racy re-read; debounced by coalescing drains).
    Reindex { path: PathBuf, text: String },
    /// Stop the worker.
    Shutdown,
}

/// UI-side handle to the index worker. Poll with [`Self::poll`]
/// (non-blocking); the latest snapshot is kept here as an `Arc`.
pub struct IndexHandle {
    tx: Option<Sender<IndexRequest>>,
    rx: Receiver<Arc<IndexSnapshot>>,
    snapshot: Arc<IndexSnapshot>,
    building: bool,
}

impl IndexHandle {
    /// Spawns the worker and asks it to build the index for `root`.
    pub fn start(root: PathBuf) -> Self {
        let (tx, rx_req) = channel::<IndexRequest>();
        let (tx_snap, rx_snap) = channel::<Arc<IndexSnapshot>>();
        std::thread::spawn(move || worker_loop(rx_req, tx_snap));
        let handle = Self {
            tx: Some(tx),
            rx: rx_snap,
            snapshot: Arc::new(IndexSnapshot::empty()),
            building: true,
        };
        handle.send(IndexRequest::Build { root });
        handle
    }

    fn send(&self, req: IndexRequest) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(req);
        }
    }

    /// Marks a saved file dirty: the worker re-parses `text` for
    /// `path` and publishes a fresh snapshot. Simple debounce =
    /// the worker coalesces queued reindexes per path.
    pub fn mark_dirty(&self, path: &Path, text: &str) {
        self.send(IndexRequest::Reindex {
            path: path.to_path_buf(),
            text: text.to_string(),
        });
    }

    /// The latest published snapshot.
    pub fn snapshot(&self) -> &Arc<IndexSnapshot> {
        &self.snapshot
    }

    /// Whether the initial build is still publishing snapshots.
    pub fn is_building(&self) -> bool {
        self.building || self.snapshot.is_building()
    }

    /// Drains pending updates without blocking. Returns true when
    /// a newer snapshot was installed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.rx.try_recv() {
                Ok(snap) => {
                    self.building = snap.is_building();
                    if snap.generation() >= self.snapshot.generation() {
                        self.snapshot = snap;
                        changed = true;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.building = false;
                    break;
                }
            }
        }
        changed
    }

    /// Stops the worker (idempotent; also happens on drop via
    /// channel close once the receiver is dropped by the worker).
    pub fn shutdown(&mut self) {
        self.send(IndexRequest::Shutdown);
        self.tx = None;
    }
}

impl Drop for IndexHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(IndexRequest::Shutdown);
        }
    }
}

/// Worker body: owns the only `SyntaxEngine`, keeps per-file
/// symbol lists, publishes a fresh snapshot after the build
/// (incrementally every [`BUILD_SNAPSHOT_EVERY`] files) and after
/// each coalesced reindex batch.
fn worker_loop(rx: Receiver<IndexRequest>, tx_snap: Sender<Arc<IndexSnapshot>>) {
    let mut engine = SyntaxEngine::new();
    let mut by_file: HashMap<PathBuf, Vec<IndexedSymbol>> = HashMap::new();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut generation: u64 = 0;
    let publish = |by_file: &HashMap<PathBuf, Vec<IndexedSymbol>>,
                   files: &[PathBuf],
                   generation: u64,
                   building: bool,
                   tx: &Sender<Arc<IndexSnapshot>>| {
        let symbols: Vec<IndexedSymbol> = by_file.values().flatten().cloned().collect();
        let snap = IndexSnapshot::build(symbols, files.to_vec(), generation, building);
        let _ = tx.send(Arc::new(snap));
    };
    while let Ok(req) = rx.recv() {
        match req {
            IndexRequest::Shutdown => break,
            IndexRequest::Build { root } => {
                files = collect_workspace_files(&root, MAX_INDEX_FILES);
                by_file.clear();
                for (i, path) in files.iter().enumerate() {
                    let syms = read_capped(path)
                        .map_or_else(Vec::new, |text| symbols_for_text(path, &text, &mut engine));
                    by_file.insert(path.clone(), syms);
                    if (i + 1) % BUILD_SNAPSHOT_EVERY == 0 {
                        generation += 1;
                        publish(&by_file, &files, generation, true, &tx_snap);
                    }
                }
                generation += 1;
                publish(&by_file, &files, generation, false, &tx_snap);
            }
            IndexRequest::Reindex { path, text } => {
                // Coalesce: keep only the latest text per path.
                let mut pending: HashMap<PathBuf, String> = HashMap::new();
                pending.insert(path, text);
                loop {
                    match rx.try_recv() {
                        Ok(IndexRequest::Reindex { path, text }) => {
                            pending.insert(path, text);
                        }
                        Ok(IndexRequest::Shutdown) => {
                            for (p, t) in pending {
                                by_file.insert(p.clone(), symbols_for_text(&p, &t, &mut engine));
                                if !files.contains(&p) {
                                    files.push(p);
                                }
                            }
                            generation += 1;
                            publish(&by_file, &files, generation, false, &tx_snap);
                            return;
                        }
                        Ok(IndexRequest::Build { .. }) | Err(_) => break,
                    }
                }
                for (p, t) in pending {
                    by_file.insert(p.clone(), symbols_for_text(&p, &t, &mut engine));
                    if !files.contains(&p) {
                        files.push(p);
                    }
                }
                generation += 1;
                publish(&by_file, &files, generation, false, &tx_snap);
            }
        }
    }
}

/// Spawns a one-shot reference search over `files` for `word`
/// (whole-word, capped). The receiver yields the hits exactly
/// once; the UI polls it non-blockingly.
pub fn spawn_reference_search(
    files: Vec<PathBuf>,
    word: String,
    cap: usize,
) -> Receiver<Vec<ReferenceHit>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let hits = collect_references(&files, &word, cap);
        let _ = tx.send(hits);
    });
    rx
}

// ---------------------------------------------------------------------
// Hover dwell tracker (pure; App feeds motion + clocks in)
// ---------------------------------------------------------------------

/// A ready-to-draw hover definition popup (UI renders it near
/// `x`/`y`, physical px of the pointer when it appeared).
#[derive(Debug, Clone, PartialEq)]
pub struct HoverPopup {
    /// Hovered word.
    pub word: String,
    /// Title line, e.g. `"render · src/lib.rs:12"`.
    pub title: String,
    /// Definition context lines (first line = definition line).
    pub lines: Vec<String>,
    /// Pointer x (physical px).
    pub x: f64,
    /// Pointer y (physical px).
    pub y: f64,
    /// Tab the pointer was over.
    pub tab: usize,
}

/// Builds a popup for `word` from its first definition `def` and
/// the definition's context lines. `display_path` is the
/// workspace-relative (or absolute) path text for the title.
pub fn build_hover_popup(
    word: &str,
    def: &IndexedSymbol,
    display_path: &str,
    context: Vec<String>,
    x: f64,
    y: f64,
    tab: usize,
) -> HoverPopup {
    HoverPopup {
        word: word.to_string(),
        title: format!("{} · {}:{}", def.name, display_path, def.line + 1),
        lines: context,
        x,
        y,
        tab,
    }
}

/// Pending hover: pointer stationary over `word` since `since`.
#[derive(Debug, Clone)]
struct HoverPending {
    word: String,
    tab: usize,
    ch: usize,
    x: f64,
    y: f64,
    since: Instant,
}

/// Dwell state machine: motion records a pending word; after the
/// dwell it becomes "ready" and App builds + [`show`](Self::show)s
/// a popup; any motion to a different word, key, or hide clears.
#[derive(Debug, Clone)]
pub struct HoverTracker {
    dwell: Duration,
    pending: Option<HoverPending>,
    popup: Option<HoverPopup>,
}

impl Default for HoverTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl HoverTracker {
    /// Tracker with the default [600ms](DEFAULT_HOVER_DWELL_MS) dwell.
    pub fn new() -> Self {
        Self::with_dwell(Duration::from_millis(DEFAULT_HOVER_DWELL_MS))
    }

    /// Tracker with a custom dwell (tests).
    pub fn with_dwell(dwell: Duration) -> Self {
        Self {
            dwell,
            pending: None,
            popup: None,
        }
    }

    /// The dwell duration.
    pub fn dwell(&self) -> Duration {
        self.dwell
    }

    /// Pointer moved over `word` at char `ch` in tab `tab`
    /// (`None`/empty word = over no word: clears everything).
    /// Moving within the same word keeps the original dwell start
    /// but tracks the latest position; a different word restarts.
    pub fn on_motion(
        &mut self,
        word: Option<String>,
        tab: usize,
        ch: usize,
        x: f64,
        y: f64,
        now: Instant,
    ) {
        let Some(word) = word.filter(|w| !w.is_empty()) else {
            self.hide();
            return;
        };
        match &mut self.pending {
            Some(p) if p.word == word && p.tab == tab => {
                p.ch = ch;
                p.x = x;
                p.y = y;
            }
            _ => {
                self.pending = Some(HoverPending {
                    word,
                    tab,
                    ch,
                    x,
                    y,
                    since: now,
                });
                self.popup = None;
            }
        }
    }

    /// The pending word/tab/char/position, if dwelling.
    pub fn pending(&self) -> Option<(&str, usize, usize, f64, f64)> {
        self.pending
            .as_ref()
            .map(|p| (p.word.as_str(), p.tab, p.ch, p.x, p.y))
    }

    /// When the dwell completes (for scheduling a wakeup).
    pub fn deadline(&self) -> Option<Instant> {
        match (&self.pending, &self.popup) {
            (Some(p), None) => Some(p.since + self.dwell),
            _ => None,
        }
    }

    /// True once the dwell elapsed and no popup is built yet:
    /// App should look the word up and [`show`](Self::show) (or
    /// [`clear_pending`](Self::clear_pending) when nothing found).
    pub fn poll_ready(&self, now: Instant) -> bool {
        match (&self.pending, &self.popup) {
            (Some(p), None) => now.duration_since(p.since) >= self.dwell,
            _ => false,
        }
    }

    /// Drops the pending word without showing (lookup miss).
    pub fn clear_pending(&mut self) {
        self.pending = None;
    }

    /// Shows a built popup (replaces any pending dwell).
    pub fn show(&mut self, popup: HoverPopup) {
        self.pending = None;
        self.popup = Some(popup);
    }

    /// The visible popup, if any.
    pub fn popup(&self) -> Option<&HoverPopup> {
        self.popup.as_ref()
    }

    /// Whether a popup is visible.
    pub fn is_visible(&self) -> bool {
        self.popup.is_some()
    }

    /// Hides the popup and drops any pending dwell (keys, clicks,
    /// scroll, pointer leaving a word).
    pub fn hide(&mut self) {
        self.pending = None;
        self.popup = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym(path: &str, name: &str, byte: usize, line: usize) -> IndexedSymbol {
        IndexedSymbol {
            path: PathBuf::from(path),
            name: name.to_string(),
            kind: SymbolKind::Function,
            start_byte: byte,
            line,
        }
    }

    /// Unique temp dir per test (pid + a moving counter).
    fn temp_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rustedit-index-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn snapshot_exact_lookup_multiple_files() {
        let snap = IndexSnapshot::from_symbols(
            vec![
                sym("/ws/src/b.rs", "render", 30, 2),
                sym("/ws/src/a.rs", "render", 10, 0),
                sym("/ws/src/a.rs", "main", 50, 4),
            ],
            vec![PathBuf::from("/ws/src/a.rs"), PathBuf::from("/ws/src/b.rs")],
        );
        let hits = snap.lookup_exact("render");
        assert_eq!(hits.len(), 2);
        // Sorted by path regardless of insertion order.
        assert_eq!(hits[0].path, PathBuf::from("/ws/src/a.rs"));
        assert_eq!(hits[1].path, PathBuf::from("/ws/src/b.rs"));
        assert_eq!(snap.lookup_exact("main").len(), 1);
        assert!(snap.lookup_exact("missing").is_empty());
        assert_eq!(snap.symbol_count(), 3);
        assert_eq!(snap.file_count(), 2);
        assert!(!snap.is_empty());
        assert!(IndexSnapshot::empty().is_empty());
        let all = snap.all_symbols();
        assert_eq!(
            all.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["render", "main", "render"]
        );
    }

    #[test]
    fn symbols_for_text_parses_rust_and_lines() {
        let mut engine = SyntaxEngine::new();
        let text = "pub fn render() {}\nfn helper() {}\n";
        let syms = symbols_for_text(Path::new("x.rs"), text, &mut engine);
        let render = syms.iter().find(|s| s.name == "render").expect("render");
        assert_eq!(render.kind, SymbolKind::Function);
        assert_eq!(render.line, 0);
        assert_eq!(&text[render.start_byte..render.start_byte + 6], "render");
        let helper = syms.iter().find(|s| s.name == "helper").expect("helper");
        assert_eq!(helper.line, 1);
    }

    #[test]
    fn build_snapshot_over_temp_fixture() {
        let dir = temp_dir("build");
        let a = dir.join("a.rs");
        let b = dir.join("b.rs");
        std::fs::write(&a, "pub fn render() {}\n").unwrap();
        std::fs::write(&b, "pub fn render() {}\npub fn other() {}\n").unwrap();
        let mut engine = SyntaxEngine::new();
        let snap = build_snapshot(&[a.clone(), b.clone()], &mut engine);
        assert_eq!(snap.lookup_exact("render").len(), 2);
        assert_eq!(snap.lookup_exact("other").len(), 1);
        assert_eq!(snap.file_count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn references_whole_word_in_text_and_files() {
        let dir = temp_dir("refs");
        let a = dir.join("a.rs");
        let b = dir.join("b.rs");
        std::fs::write(&a, "render(); render_helper();\nlet render = 1;\n").unwrap();
        std::fs::write(&b, "fn call() { render(); }\n").unwrap();
        let hits = collect_references(&[a.clone(), b.clone()], "render", 200);
        // render_helper is not a whole-word hit; the binding and the
        // b.rs call are. a.rs has lines 0 (twice only once whole) + 1.
        assert_eq!(hits.len(), 3, "hits: {hits:?}");
        assert_eq!(hits[0].line, 0);
        assert_eq!(hits[1].line, 1);
        assert_eq!(hits[2].path, b);
        assert!(hits[0].snippet.contains("render();"));
        // In-text variant + cap.
        let one =
            collect_references_in_text(Path::new("a.rs"), "render render render", "render", 2);
        assert_eq!(one.len(), 2);
        assert!(collect_references_in_text(Path::new("a.rs"), "x", "", 5).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn word_at_and_context() {
        let text = "foo render_bar()";
        assert_eq!(word_at(text, 5), Some(("render_bar".into(), 4..14)));
        // Just past the word end still resolves (caret-after rule).
        assert_eq!(word_at(text, 14).map(|(w, _)| w), Some("render_bar".into()));
        // Caret just after `foo` (on the space) resolves to `foo`;
        // a space flanked by spaces touches no word.
        assert_eq!(word_at(text, 3).map(|(w, _)| w), Some("foo".into()));
        assert_eq!(word_at("a  b", 2), None);
        assert_eq!(word_at(text, 0).map(|(w, _)| w), Some("foo".into()));
        let ctx = definition_context("l0\nl1\nl2\nl3\n", 1, 2);
        assert_eq!(ctx, ["l1", "l2"]);
        assert!(definition_context("one\n", 9, 3).is_empty());
        assert_eq!(line_of_byte("a\nbc\nd", 3), 1);
        assert_eq!(line_of_byte("a\nbc\nd", 0), 0);
    }

    #[test]
    fn definition_matches_current_first_dedup() {
        let cur = vec![sym("/ws/a.rs", "render", 10, 0)];
        let snap = IndexSnapshot::from_symbols(
            vec![
                sym("/ws/a.rs", "render", 10, 0), // dup of current
                sym("/ws/b.rs", "render", 20, 1),
                sym("/ws/b.rs", "other", 30, 2),
            ],
            vec![],
        );
        let hits = definition_matches("render", Some(&snap), &cur);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, PathBuf::from("/ws/a.rs"));
        assert_eq!(hits[1].path, PathBuf::from("/ws/b.rs"));
        assert!(definition_matches("nope", Some(&snap), &cur).is_empty());
        assert_eq!(definition_matches("render", None, &cur).len(), 1);
    }

    #[test]
    fn hover_dwell_lifecycle() {
        let mut t = HoverTracker::with_dwell(Duration::from_millis(600));
        let t0 = Instant::now();
        assert!(!t.poll_ready(t0));
        t.on_motion(Some("render".into()), 0, 5, 100.0, 50.0, t0);
        assert!(!t.poll_ready(t0 + Duration::from_millis(599)));
        assert!(t.poll_ready(t0 + Duration::from_millis(600)));
        assert_eq!(t.deadline(), Some(t0 + Duration::from_millis(600)));
        // Moving within the same word keeps the dwell start.
        t.on_motion(
            Some("render".into()),
            0,
            7,
            110.0,
            50.0,
            t0 + Duration::from_millis(300),
        );
        assert!(t.poll_ready(t0 + Duration::from_millis(610)));
        assert_eq!(t.pending().map(|p| p.2), Some(7));
        // A different word restarts the dwell.
        t.on_motion(
            Some("other".into()),
            0,
            20,
            200.0,
            50.0,
            t0 + Duration::from_millis(610),
        );
        assert!(!t.poll_ready(t0 + Duration::from_millis(610)));
        assert!(t.poll_ready(t0 + Duration::from_millis(1210)));
        // Show + hide.
        let def = sym("/ws/a.rs", "other", 20, 2);
        t.show(build_hover_popup(
            "other",
            &def,
            "a.rs",
            vec!["fn other() {}".into()],
            200.0,
            50.0,
            0,
        ));
        assert!(t.is_visible());
        assert_eq!(t.popup().unwrap().title, "other · a.rs:3");
        assert!(!t.poll_ready(t0 + Duration::from_secs(5)));
        t.hide();
        assert!(!t.is_visible() && t.pending().is_none());
        // No word clears all.
        t.on_motion(Some("x".into()), 0, 0, 0.0, 0.0, t0);
        t.on_motion(None, 0, 0, 0.0, 0.0, t0);
        assert!(t.pending().is_none());
        // Default dwell is 600ms.
        assert_eq!(HoverTracker::new().dwell(), Duration::from_millis(600));
    }

    #[test]
    fn worker_builds_then_reindexes_on_save() {
        let dir = temp_dir("worker");
        std::fs::write(dir.join("a.rs"), "pub fn render() {}\n").unwrap();
        std::fs::write(dir.join("b.rs"), "pub fn other() {}\n").unwrap();
        let mut handle = IndexHandle::start(dir.clone());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            handle.poll();
            if handle.snapshot().symbol_count() >= 2 {
                break;
            }
            assert!(Instant::now() < deadline, "index never published");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(handle.snapshot().lookup_exact("render").len(), 1);
        assert_eq!(handle.snapshot().file_count(), 2);
        // Save with a renamed function -> reindex replaces it.
        handle.mark_dirty(&dir.join("a.rs"), "pub fn renamed() {}\n");
        loop {
            handle.poll();
            if !handle.snapshot().lookup_exact("renamed").is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "reindex never published");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(handle.snapshot().lookup_exact("render").is_empty());
        assert_eq!(handle.snapshot().lookup_exact("renamed").len(), 1);
        handle.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reference_search_worker_returns_hits() {
        let dir = temp_dir("refworker");
        let a = dir.join("a.rs");
        std::fs::write(&a, "render();\n").unwrap();
        let rx = spawn_reference_search(vec![a], "render".into(), 10);
        let hits = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("search completes");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].byte, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

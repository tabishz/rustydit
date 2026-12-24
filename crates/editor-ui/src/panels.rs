//! Pure, GUI-free logic for the Phase 2 layout panels: minimap
//! geometry, the sidebar file tree, and split-pane state.
//!
//! Everything here is deterministic arithmetic over plain values
//! (char counts, pixel sizes, paths) so it can be unit-tested
//! without a window, GPU, or event loop. `app.rs` owns the winit /
//! wgpu / cosmic-text side: it feeds line char-lengths and pixel
//! sizes in, and draws / hit-tests what these functions return.
//!
//! All sizes in this module are physical pixels unless a name says
//! `logical` (logical points are multiplied by the window scale
//! factor by the caller).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::overlay::{KeyChord, KeyKind};

// ---------------------------------------------------------------------
// Minimap
// ---------------------------------------------------------------------

/// Minimap strip width in logical points (~72px at scale 1).
pub const MINIMAP_W_LOGICAL: f32 = 72.0;
/// Minimum editor-area width (logical points, after subtracting an
/// open sidebar) for the minimap to be shown. Below this the strip
/// hides entirely (and takes no mouse input).
pub const MIN_EDITOR_LOGICAL_FOR_MINIMAP: f32 = 560.0;
/// Smallest row height (physical px) a sampled minimap row may
/// take; taller files sample every Nth line instead of squashing.
pub const MINIMAP_MIN_ROW_H: f32 = 1.0;
/// Largest row height (physical px) a sampled minimap row may
/// take. Rows never stretch to fill the strip: a short file gets
/// thin bars at the top with empty strip below (Sublime's
/// behaviour), instead of a few giant bars. ~3px reads as a thin
/// line at any density and keeps one bar per line legible without
/// dominating the strip. Scaled by the caller like
/// [`MINIMAP_MIN_ROW_H`].
pub const MINIMAP_MAX_ROW_H: f32 = 3.0;
/// Horizontal inset (physical px) between the strip edges and the
/// bars inside it.
const MINIMAP_BAR_INSET: f32 = 4.0;
/// Minimum bar width (physical px) so even an empty line is visible.
const MINIMAP_MIN_BAR_W: f32 = 2.0;

/// Whether the minimap strip should be drawn: the editor area
/// (window minus an open sidebar), in logical points, must be wide
/// enough that a 72pt strip still leaves a usable text column.
pub fn minimap_visible(window_logical_w: f32, sidebar_logical_w: f32) -> bool {
    (window_logical_w - sidebar_logical_w) >= MIN_EDITOR_LOGICAL_FOR_MINIMAP
}

/// How a minimap maps document lines onto strip rows: when the file
/// has more lines than fit at one row per line, every `step`-th line
/// gets a row. Rows are clamped to `[min_row_h, max_row_h]`, so a
/// short file's bars occupy only the top `content_h` px of the
/// strip; a long file samples down until the rows fill it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MinimapSampling {
    /// Lines per sampled row (1 = one bar per line).
    pub step: usize,
    /// Number of sampled rows drawn.
    pub sampled: usize,
    /// Height of one sampled row in physical px.
    pub row_h: f32,
    /// Total height (physical px) the bars occupy:
    /// `sampled * row_h`, capped at the strip height. `< area_h`
    /// exactly for short files whose rows clamped at the maximum.
    pub content_h: f32,
    /// Longest line length (chars) in the sampled set, for scaling.
    pub max_chars: usize,
}

/// Computes the sampling for `total_lines` lines in a strip
/// `area_h` px tall, keeping rows within `[min_row_h, max_row_h]`
/// px: tall files sample every Nth line (`step > 1`) so rows stay
/// at least `min_row_h`; short files keep one row per line at
/// `max_row_h` instead of stretching to fill the strip.
pub fn minimap_sampling(
    total_lines: usize,
    area_h: f32,
    min_row_h: f32,
    max_row_h: f32,
) -> MinimapSampling {
    if total_lines == 0 || area_h <= 0.0 {
        return MinimapSampling::default();
    }
    let min_h = min_row_h.max(0.1);
    // A caller passing max < min gets max = min, never a panic.
    let max_h = max_row_h.max(min_h);
    let max_rows = ((area_h / min_h).floor() as usize).max(1);
    let step = total_lines.div_ceil(max_rows).max(1);
    let sampled = total_lines.div_ceil(step);
    let row_h = (area_h / sampled as f32).clamp(min_h, max_h);
    MinimapSampling {
        step,
        sampled,
        row_h,
        content_h: (sampled as f32 * row_h).min(area_h),
        max_chars: 0,
    }
}

/// Width (physical px) of the bar for a line of `line_chars` chars,
/// scaled against the longest sampled line. The longest line fills
/// the strip minus insets; every bar is at least
/// [`MINIMAP_MIN_BAR_W`] wide so empty lines still show.
pub fn line_bar_width(line_chars: usize, max_chars: usize, strip_w: f32) -> f32 {
    let avail = (strip_w - MINIMAP_BAR_INSET * 2.0).max(1.0);
    if max_chars == 0 {
        return MINIMAP_MIN_BAR_W;
    }
    let scaled = line_chars as f32 / max_chars as f32 * avail;
    scaled.clamp(MINIMAP_MIN_BAR_W, avail)
}

/// One minimap bar: which document line it samples, its vertical
/// offset within the strip, and its width (all physical px except
/// `line`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinimapBar {
    /// Document line this bar represents (first of its sample).
    pub line: usize,
    /// Y offset of the bar within the strip.
    pub y: f32,
    /// Bar width.
    pub width: f32,
}

/// Builds the bars for `line_lens` (char length per document line,
/// in order) in a strip `strip_w` wide and `area_h` tall, returning
/// the bars plus the sampling used (callers keep the sampling to
/// invert clicks with [`line_at_minimap_y`]).
pub fn minimap_bars(
    line_lens: &[usize],
    strip_w: f32,
    area_h: f32,
    min_row_h: f32,
    max_row_h: f32,
) -> (Vec<MinimapBar>, MinimapSampling) {
    let mut sampling = minimap_sampling(line_lens.len(), area_h, min_row_h, max_row_h);
    if sampling.sampled == 0 {
        return (Vec::new(), sampling);
    }
    let mut sampled_lens: Vec<usize> = Vec::with_capacity(sampling.sampled);
    let mut line = 0;
    while line < line_lens.len() {
        sampled_lens.push(line_lens[line]);
        line += sampling.step;
    }
    sampling.max_chars = sampled_lens.iter().copied().max().unwrap_or(0);
    let bars = sampled_lens
        .iter()
        .enumerate()
        .map(|(row, &len)| MinimapBar {
            line: row * sampling.step,
            y: row as f32 * sampling.row_h,
            width: line_bar_width(len, sampling.max_chars, strip_w),
        })
        .collect();
    (bars, sampling)
}

/// Inverts a click/drag Y (relative to the strip top, physical px)
/// to a document line, using the sampling the bars were built with.
/// Clicks below the bars (`y` past `content_h`, possible for short
/// files) clamp to the last line. Clamped to the document.
pub fn line_at_minimap_y(
    y_rel: f32,
    area_h: f32,
    sampling: &MinimapSampling,
    total_lines: usize,
) -> usize {
    if total_lines == 0 || area_h <= 0.0 || sampling.sampled == 0 || sampling.row_h <= 0.0 {
        return 0;
    }
    let row = (y_rel / sampling.row_h).floor().max(0.0) as usize;
    (row * sampling.step).min(total_lines - 1)
}

/// Scroll offset (physical px) that centers `line` in a viewport
/// `area_h` tall, clamped to the scrollable range.
pub fn scroll_to_center_line(line: usize, line_h: f32, area_h: f32, total_lines: usize) -> f32 {
    let max_scroll = (total_lines as f32 * line_h - area_h).max(0.0);
    let centered = line as f32 * line_h + line_h * 0.5 - area_h * 0.5;
    centered.clamp(0.0, max_scroll)
}

/// The minimap viewport indicator as `(y, height)` within the strip
/// (physical px): the slice of the document currently visible,
/// mapped onto `content_h` (the height the bars actually occupy,
/// see [`MinimapSampling::content_h`]) rather than the full strip
/// height. For a short file the indicator is a thin slice inside
/// the bars at the top; for a long file `content_h == area_h` and
/// it behaves exactly as the old full-strip mapping. A
/// non-positive `content_h` (no sampling yet) falls back to
/// `area_h`.
pub fn viewport_indicator(
    scroll_y: f32,
    area_h: f32,
    content_h: f32,
    total_lines: usize,
    line_h: f32,
) -> (f32, f32) {
    let doc_h = total_lines as f32 * line_h;
    if doc_h <= 0.0 || area_h <= 0.0 {
        return (0.0, area_h.max(0.0));
    }
    let map_h = if content_h > 0.0 {
        content_h.min(area_h)
    } else {
        area_h
    };
    let y = (scroll_y / doc_h * map_h).clamp(0.0, map_h);
    let room = (map_h - y).max(0.0);
    let h = (area_h / doc_h * map_h).clamp(1.0, room.max(1.0));
    let h = if room > 0.0 && h > room { room } else { h };
    (y, h)
}

/// Char length of every line of `buffer`, in order, without copying
/// line text (each length is a rope range length).
pub fn line_char_lens(buffer: &editor_core::Buffer) -> Vec<usize> {
    (0..buffer.len_lines())
        .map(|line| buffer.line_content_range(line).len())
        .collect()
}

// ---------------------------------------------------------------------
// Sidebar file tree
// ---------------------------------------------------------------------

/// Sidebar width in logical points.
pub const SIDEBAR_W_LOGICAL: f32 = 240.0;
/// Cap on sidebar rows built from one walk (the tree stays
/// responsive on huge repos; the status is honest, not truncated
/// silently — see `app.rs` notes).
pub const MAX_SIDEBAR_ENTRIES: usize = 5000;
/// Placeholder row shown when no workspace folder is open.
pub const NO_FOLDER_TEXT: &str = "No folder open";

/// One row of the sidebar tree: an indent depth, a display name,
/// and whether it is a directory (header) or a file (clickable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarEntry {
    pub path: PathBuf,
    pub name: String,
    /// Indent level (0 = top level under the workspace root).
    pub depth: usize,
    pub is_dir: bool,
    /// Directory has children (shows an expand/collapse chevron).
    pub has_children: bool,
}

/// Flattened tree node used while building [`SidebarEntry`] rows.
struct TreeNode {
    path: PathBuf,
    is_dir: bool,
    children: BTreeMap<String, TreeNode>,
}

impl TreeNode {
    fn new(path: PathBuf, is_dir: bool) -> Self {
        Self {
            path,
            is_dir,
            children: BTreeMap::new(),
        }
    }
}

/// Builds the flattened, display-ordered sidebar rows for `root`
/// from a `(path, is_dir)` listing (as produced by
/// [`collect_listing`]). Siblings sort directories-first, then by
/// name; intermediate directories implied by a file path are
/// created as header rows even if the listing omitted them.
/// Capped at `cap` rows.
pub fn build_sidebar_entries(
    root: &Path,
    listing: &[(PathBuf, bool)],
    cap: usize,
) -> Vec<SidebarEntry> {
    let mut forest: BTreeMap<String, TreeNode> = BTreeMap::new();
    // Sort keys: (is_file, name) so directories come first.
    let mut ordered: Vec<&(PathBuf, bool)> = listing.iter().collect();
    ordered.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.file_name().cmp(&b.0.file_name()))
            .then_with(|| a.0.cmp(&b.0))
    });
    for &(path, is_dir) in &ordered {
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let mut level = &mut forest;
        let mut current = PathBuf::from(root);
        let components: Vec<std::ffi::OsString> = rel
            .components()
            .map(|c| c.as_os_str().to_os_string())
            .collect();
        let last = components.len() - 1;
        for (i, comp) in components.iter().enumerate() {
            current.push(comp);
            let name = comp.to_string_lossy().into_owned();
            let node_is_dir = if i == last { *is_dir } else { true };
            let node = level
                .entry(name)
                .or_insert_with(|| TreeNode::new(current.clone(), node_is_dir));
            if i == last {
                node.is_dir = *is_dir;
            }
            level = &mut node.children;
        }
    }
    let mut out = Vec::new();
    fn flatten(
        nodes: &BTreeMap<String, TreeNode>,
        depth: usize,
        cap: usize,
        out: &mut Vec<SidebarEntry>,
    ) {
        // Directories first, then files, each by name (BTreeMap
        // order) — matching Sublime's tree presentation.
        let mut keys: Vec<&String> = nodes.keys().collect();
        keys.sort_by_key(|name| (!nodes[*name].is_dir, (*name).clone()));
        for name in keys {
            if out.len() >= cap {
                return;
            }
            let node = &nodes[name];
            out.push(SidebarEntry {
                path: node.path.clone(),
                name: name.clone(),
                depth,
                is_dir: node.is_dir,
                has_children: !node.children.is_empty(),
            });
            if node.is_dir {
                flatten(&node.children, depth + 1, cap, out);
            }
        }
    }
    flatten(&forest, 0, cap, &mut out);
    out
}

/// Walks `root` recursively with the ignore crate (standard
/// filters: `.gitignore`, hidden files, etc. respected) collecting
/// `(path, is_dir)` pairs for both directories and files, capped
/// at `cap` pairs. Sorted output is [`build_sidebar_entries`]' job.
pub fn collect_listing(root: &Path, cap: usize) -> Vec<(PathBuf, bool)> {
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .standard_filters(true)
        .build();
    for entry in walker {
        let Ok(entry) = entry else { continue };
        let Some(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            out.push((entry.into_path(), true));
        } else if ft.is_file() {
            out.push((entry.into_path(), false));
        } else {
            continue;
        }
        if out.len() >= cap {
            break;
        }
    }
    out
}

/// Sidebar open/scroll state (scroll in physical px).
#[derive(Debug, Clone, PartialEq)]
pub struct SidebarState {
    open: bool,
    scroll_y: f32,
    /// Collapsed directory paths (their descendants are hidden).
    collapsed: BTreeSet<PathBuf>,
}

impl Default for SidebarState {
    fn default() -> Self {
        Self::new()
    }
}

impl SidebarState {
    pub fn new() -> Self {
        Self {
            open: false,
            scroll_y: 0.0,
            collapsed: BTreeSet::new(),
        }
    }

    /// Toggles a directory between expanded and collapsed.
    pub fn toggle_collapsed(&mut self, path: &Path) {
        if !self.collapsed.remove(path) {
            self.collapsed.insert(path.to_path_buf());
        }
    }

    /// Whether `path` is a collapsed directory.
    pub fn is_collapsed(&self, path: &Path) -> bool {
        self.collapsed.contains(path)
    }

    /// Collapses every directory in `entries` (the default
    /// tree state when a workspace is first built; the user
    /// expands folders from there by clicking them).
    pub fn collapse_all(&mut self, entries: &[SidebarEntry]) {
        self.collapsed = entries
            .iter()
            .filter(|e| e.is_dir)
            .map(|e| e.path.clone())
            .collect();
    }

    /// Whether `entry` is hidden because a proper ancestor
    /// directory is collapsed (a collapsed dir itself stays
    /// visible).
    pub fn is_hidden(&self, entry: &SidebarEntry) -> bool {
        entry
            .path
            .ancestors()
            .skip(1)
            .any(|a| self.collapsed.contains(a))
    }

    /// Number of entries not hidden by collapsed ancestors.
    pub fn visible_count(&self, entries: &[SidebarEntry]) -> usize {
        entries.iter().filter(|e| !self.is_hidden(e)).count()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Flips visibility; returns the new state.
    pub fn toggle(&mut self) -> bool {
        self.open = !self.open;
        self.open
    }

    /// Sets visibility explicitly (folder open shows the tree).
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    pub fn scroll_y(&self) -> f32 {
        self.scroll_y
    }

    /// Clamps the scroll offset for `count` rows of `line_h` px in
    /// an `area_h` px viewport; returns the clamped value.
    pub fn clamp_scroll(&mut self, area_h: f32, line_h: f32, count: usize) -> f32 {
        let max = (count as f32 * line_h - area_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max);
        self.scroll_y
    }

    /// Scrolls by `delta` px (clamped); returns the new offset.
    pub fn scroll_by(&mut self, delta: f32, area_h: f32, line_h: f32, count: usize) -> f32 {
        self.scroll_y += delta;
        self.clamp_scroll(area_h, line_h, count)
    }

    /// Entry index at `y_rel` (relative to the list top, physical
    /// px), accounting for scroll; `None` outside the rows.
    pub fn entry_at_y(&self, y_rel: f32, line_h: f32, count: usize) -> Option<usize> {
        if line_h <= 0.0 || y_rel < 0.0 {
            return None;
        }
        let idx = ((y_rel + self.scroll_y) / line_h) as usize;
        (idx < count).then_some(idx)
    }

    /// First row index to draw for a viewport `area_h` tall.
    pub fn first_visible_row(&self, line_h: f32) -> usize {
        if line_h <= 0.0 {
            0
        } else {
            (self.scroll_y / line_h).floor().max(0.0) as usize
        }
    }
}

// ---------------------------------------------------------------------
// Split panes (single vertical split, two distinct tabs)
// ---------------------------------------------------------------------

/// State of the one supported split: a vertical divider with the
/// tab `left` on the left pane and a *different* tab `right` on
/// the right pane. Same-file clones are deliberately not supported
/// (see app.rs documentation); `left != right` is an invariant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitPanes {
    pub left: usize,
    pub right: usize,
    pub focus_right: bool,
}

impl SplitPanes {
    pub fn new(left: usize, right: usize) -> Self {
        Self {
            left,
            right,
            focus_right: false,
        }
    }

    /// Tab index of the focused pane.
    pub fn focused(&self) -> usize {
        if self.focus_right {
            self.right
        } else {
            self.left
        }
    }

    /// Tab index of the unfocused pane.
    pub fn other(&self) -> usize {
        if self.focus_right {
            self.left
        } else {
            self.right
        }
    }

    /// Whether `tab` is shown in the focused pane.
    pub fn is_focused_tab(&self, tab: usize) -> bool {
        self.focused() == tab
    }

    /// Whether `tab` is shown in the other pane.
    pub fn is_other_tab(&self, tab: usize) -> bool {
        self.other() == tab
    }

    /// Records that the focused pane now shows `tab` (tab switch or
    /// file open routed to the focused pane).
    pub fn set_focused_tab(&mut self, tab: usize) {
        if self.focus_right {
            self.right = tab;
        } else {
            self.left = tab;
        }
    }

    /// True when `Cmd+Alt+Backslash` (no Ctrl; Shift not required)
    /// is pressed.
    pub fn is_split_toggle_chord(chord: &KeyChord) -> bool {
        chord.cmd && chord.alt && !chord.ctrl && !chord.shift && chord.key == KeyKind::Backslash
    }
}

/// Picks the tab shown on the right when a split opens showing
/// `current` on the left: the next tab after `current` if one
/// exists and differs, else the first tab that differs, else
/// `None` (only one tab — same-file clone is deferred, so the
/// toggle is a no-op in that case).
pub fn other_tab_choice(tab_count: usize, current: usize) -> Option<usize> {
    if tab_count < 2 {
        return None;
    }
    let next = current + 1;
    if next < tab_count {
        return Some(next);
    }
    (0..tab_count).find(|&i| i != current)
}

/// Remaps split pane tab indices after the tab at `closed` was
/// removed from a list that now has `tab_count_after` tabs.
/// `active_after` is the (already remapped) active tab. Returns
/// `None` when the split can no longer show two distinct tabs.
pub fn remap_after_close(
    split: SplitPanes,
    closed: usize,
    tab_count_after: usize,
    active_after: usize,
) -> Option<SplitPanes> {
    fn remap(idx: usize, closed: usize, after: usize, active: usize) -> usize {
        if idx == closed {
            active
        } else if idx > closed {
            idx - 1
        } else {
            let _ = after;
            idx
        }
    }
    let left = remap(split.left, closed, tab_count_after, active_after);
    let right = remap(split.right, closed, tab_count_after, active_after);
    if tab_count_after < 2 || left == right {
        return None;
    }
    Some(SplitPanes {
        left,
        right,
        focus_right: split.focus_right,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::{ChordStep, ChordTracker};

    trait WithAltClear {
        fn with_alt_clear(self) -> Self;
    }

    impl WithAltClear for KeyChord {
        fn with_alt_clear(mut self) -> Self {
            self.alt = false;
            self
        }
    }

    // -- Minimap geometry ---------------------------------------------

    #[test]
    fn bar_widths_scale_with_line_length() {
        // Strip 72px: avail = 72 - 8 = 64. Longest line fills it,
        // half-longest gets half, empty gets the visible minimum.
        assert_eq!(line_bar_width(20, 20, 72.0), 64.0);
        assert_eq!(line_bar_width(10, 20, 72.0), 32.0);
        assert_eq!(line_bar_width(0, 20, 72.0), MINIMAP_MIN_BAR_W);
        assert_eq!(line_bar_width(5, 0, 72.0), MINIMAP_MIN_BAR_W);
        // Never wider than the strip interior.
        assert!(line_bar_width(999, 20, 72.0) <= 64.0);
    }

    #[test]
    fn bars_one_per_line_when_they_fit() {
        let lens = [10usize, 20, 0, 5];
        let (bars, sampling) =
            minimap_bars(&lens, 72.0, 400.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        assert_eq!(sampling.step, 1);
        assert_eq!(sampling.sampled, 4);
        assert_eq!(sampling.max_chars, 20);
        assert_eq!(bars.len(), 4);
        assert_eq!(bars[0].line, 0);
        assert_eq!(bars[1].width, 64.0);
        assert_eq!(bars[2].width, MINIMAP_MIN_BAR_W);
        // Rows clamp at the max height instead of stretching to
        // fill the strip: bars end at content_h, top-aligned.
        assert_eq!(sampling.row_h, MINIMAP_MAX_ROW_H);
        assert_eq!(sampling.content_h, 4.0 * MINIMAP_MAX_ROW_H);
        assert!((bars[3].y + sampling.row_h - sampling.content_h).abs() < 1e-3);
    }

    #[test]
    fn small_file_bars_do_not_stretch_to_fill_strip() {
        // 4 lines in a 700px strip: one thin bar per line at the
        // top, most of the strip empty below.
        let sampling = minimap_sampling(4, 700.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        assert_eq!(sampling.row_h, MINIMAP_MAX_ROW_H);
        assert!(sampling.content_h <= 4.0 * MINIMAP_MAX_ROW_H);
        assert!(sampling.content_h < 700.0);
        let lens = [10usize, 20, 30, 40];
        let (bars, _) = minimap_bars(&lens, 72.0, 700.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        let bars_h = bars.last().map_or(0.0, |b| b.y + MINIMAP_MAX_ROW_H);
        assert!(bars_h <= 4.0 * MINIMAP_MAX_ROW_H, "bars_h={bars_h}");
    }

    #[test]
    fn large_file_samples_at_min_row_h() {
        // 5000 lines in 700px: sampling kicks in (step > 1) and
        // the rows fill the strip at (near) the minimum height.
        let sampling = minimap_sampling(5000, 700.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        assert!(sampling.step > 1, "step={}", sampling.step);
        assert!(sampling.row_h >= MINIMAP_MIN_ROW_H);
        assert!(sampling.row_h < MINIMAP_MAX_ROW_H);
        assert!(sampling.content_h <= 700.0 && sampling.content_h > 699.0);
        // 7000 lines divide evenly: row height is exactly the min.
        let even = minimap_sampling(7000, 700.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        assert_eq!(even.step, 10);
        assert_eq!(even.row_h, MINIMAP_MIN_ROW_H);
        assert_eq!(even.content_h, 700.0);
    }

    #[test]
    fn bars_sample_long_files() {
        // 1000 lines in 100px at min row 1px -> 100 rows, step 10.
        let lens = vec![10usize; 1000];
        let (bars, sampling) =
            minimap_bars(&lens, 72.0, 100.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        assert_eq!(sampling.step, 10);
        assert_eq!(sampling.sampled, 100);
        assert_eq!(bars.len(), 100);
        assert_eq!(bars[1].line, 10);
        assert_eq!(bars[99].line, 990);
        assert_eq!(sampling.row_h, MINIMAP_MIN_ROW_H);
        assert_eq!(sampling.content_h, 100.0);
    }

    #[test]
    fn click_y_maps_back_to_line() {
        // 4 lines in 400px: row_h clamps at the max (3px), so the
        // bars occupy only the top 12px; line = y / 3 within them.
        let lens = [1usize, 1, 1, 1];
        let (_, sampling) = minimap_bars(&lens, 72.0, 400.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        assert_eq!(sampling.row_h, MINIMAP_MAX_ROW_H);
        assert_eq!(line_at_minimap_y(0.0, 400.0, &sampling, 4), 0);
        assert_eq!(line_at_minimap_y(2.9, 400.0, &sampling, 4), 0);
        assert_eq!(line_at_minimap_y(3.0, 400.0, &sampling, 4), 1);
        assert_eq!(line_at_minimap_y(6.0, 400.0, &sampling, 4), 2);
        assert_eq!(line_at_minimap_y(9.0, 400.0, &sampling, 4), 3);
        // Below the bars (still inside the strip) clamps to the
        // last line, as does far below the strip.
        assert_eq!(line_at_minimap_y(399.9, 400.0, &sampling, 4), 3);
        assert_eq!(line_at_minimap_y(9999.0, 400.0, &sampling, 4), 3);
        // Sampled case: 1000 lines, step 10, row_h 1px (100px strip):
        // y=55 -> row 55 -> line 550.
        let lens = vec![1usize; 1000];
        let (_, sampling) = minimap_bars(&lens, 72.0, 100.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        assert_eq!(line_at_minimap_y(55.0, 100.0, &sampling, 1000), 550);
        assert_eq!(line_at_minimap_y(99.9, 100.0, &sampling, 1000), 990);
        // The very bottom edge clamps to the last document line.
        assert_eq!(line_at_minimap_y(100.0, 100.0, &sampling, 1000), 999);
    }

    #[test]
    fn click_at_strip_bottom_small_file_is_last_line() {
        // 4 lines in a 700px strip: a click at the strip bottom,
        // far below the 12px of bars, still lands on the last line.
        let sampling = minimap_sampling(4, 700.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        assert_eq!(line_at_minimap_y(700.0, 700.0, &sampling, 4), 3);
        assert_eq!(line_at_minimap_y(699.0, 700.0, &sampling, 4), 3);
    }

    #[test]
    fn click_line_centers_scroll_and_clamps() {
        // 100 lines x 20px = 2000px doc, 400px viewport, max scroll 1600.
        assert_eq!(scroll_to_center_line(0, 20.0, 400.0, 100), 0.0);
        // Line 50 center: 50*20+10-200 = 810.
        assert_eq!(scroll_to_center_line(50, 20.0, 400.0, 100), 810.0);
        // Last line clamps to max scroll, not past the document.
        assert_eq!(scroll_to_center_line(99, 20.0, 400.0, 100), 1600.0);
        // Whole document fits: no scroll.
        assert_eq!(scroll_to_center_line(2, 20.0, 400.0, 3), 0.0);
    }

    #[test]
    fn viewport_indicator_tracks_scroll() {
        // Doc 2000px tall, strip/viewport 500px, content filling
        // the strip: the indicator is the visible quarter
        // (500/2000*500 = 125px). Max scroll is 2000-500 = 1500,
        // where the indicator ends flush.
        let (y, h) = viewport_indicator(0.0, 500.0, 500.0, 100, 20.0);
        assert_eq!((y, h), (0.0, 125.0));
        let (y, h) = viewport_indicator(1500.0, 500.0, 500.0, 100, 20.0);
        assert_eq!(y, 375.0);
        assert_eq!(y + h, 500.0);
        // Halfway scroll -> halfway indicator.
        let (y, _) = viewport_indicator(750.0, 500.0, 500.0, 100, 20.0);
        assert_eq!(y, 187.5);
        // No sampling yet (content_h = 0) falls back to the strip.
        let (y, h) = viewport_indicator(0.0, 500.0, 0.0, 100, 20.0);
        assert_eq!((y, h), (0.0, 125.0));
    }

    #[test]
    fn viewport_indicator_maps_onto_content_h() {
        // 100 lines in a 500px strip: rows clamp at 3px, so the
        // bars occupy 300px and the indicator maps onto 300px
        // (visible quarter = 75px), ending flush at 300.
        let sampling = minimap_sampling(100, 500.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        assert_eq!(sampling.content_h, 300.0);
        let (y, h) = viewport_indicator(0.0, 500.0, sampling.content_h, 100, 20.0);
        assert_eq!((y, h), (0.0, 75.0));
        let (y, h) = viewport_indicator(1500.0, 500.0, sampling.content_h, 100, 20.0);
        assert_eq!(y, 225.0);
        assert_eq!(y + h, 300.0);
        let (y, _) = viewport_indicator(750.0, 500.0, sampling.content_h, 100, 20.0);
        assert_eq!(y, 112.5);
    }

    #[test]
    fn viewport_indicator_small_file_thin_at_top() {
        // 4 lines (80px of doc) in a 700px strip: everything is
        // visible, and the indicator is the thin 12px slice the
        // bars occupy, at the top — not a full-strip block.
        let sampling = minimap_sampling(4, 700.0, MINIMAP_MIN_ROW_H, MINIMAP_MAX_ROW_H);
        let (y, h) = viewport_indicator(0.0, 700.0, sampling.content_h, 4, 20.0);
        assert_eq!(y, 0.0);
        assert_eq!(h, sampling.content_h);
        assert!(h <= 4.0 * MINIMAP_MAX_ROW_H);
        assert!(h < 700.0);
    }

    #[test]
    fn minimap_hides_when_editor_area_too_narrow() {
        // 1100pt window, no sidebar: visible.
        assert!(minimap_visible(1100.0, 0.0));
        // Exactly at the threshold: visible.
        assert!(minimap_visible(MIN_EDITOR_LOGICAL_FOR_MINIMAP, 0.0));
        // Just below: hidden.
        assert!(!minimap_visible(MIN_EDITOR_LOGICAL_FOR_MINIMAP - 1.0, 0.0));
        // An open 240pt sidebar counts against the width.
        assert!(minimap_visible(800.0, SIDEBAR_W_LOGICAL));
        assert!(!minimap_visible(700.0, SIDEBAR_W_LOGICAL));
    }

    #[test]
    fn line_lens_match_buffer_lines() {
        let buffer = editor_core::Buffer::from_text("ab\n\ncdef\n");
        // ropey: trailing newline yields a final empty line.
        assert_eq!(line_char_lens(&buffer), vec![2, 0, 4, 0]);
    }

    #[test]
    fn sidebar_collapse_hides_descendants_only() {
        let root = temp_root("collapse");
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("src/nested/deep.txt"), "x").unwrap();
        std::fs::write(root.join("top.txt"), "t").unwrap();
        let listing = collect_listing(&root, 1000);
        let entries = build_sidebar_entries(&root, &listing, MAX_SIDEBAR_ENTRIES);
        let mut state = SidebarState::new();
        assert_eq!(state.visible_count(&entries), entries.len());
        // has_children flags: src has children, main.rs does not.
        let src = entries.iter().find(|e| e.name == "src").unwrap();
        assert!(src.has_children);
        let main = entries.iter().find(|e| e.name == "main.rs").unwrap();
        assert!(!main.has_children);

        state.toggle_collapsed(&root.join("src"));
        assert!(state.is_collapsed(&root.join("src")));
        // src itself stays visible; main.rs/deep.txt hide; top.txt stays.
        let visible: Vec<&str> = entries
            .iter()
            .filter(|e| !state.is_hidden(e))
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(visible, vec!["src", "top.txt"]);
        assert_eq!(state.visible_count(&entries), 2);

        state.toggle_collapsed(&root.join("src"));
        assert_eq!(state.visible_count(&entries), entries.len());
    }

    #[test]
    fn sidebar_collapse_all_collapses_every_directory_only() {
        let root = temp_root("collapse-all");
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("top.txt"), "t").unwrap();
        let listing = collect_listing(&root, 1000);
        let entries = build_sidebar_entries(&root, &listing, MAX_SIDEBAR_ENTRIES);
        let mut state = SidebarState::new();
        state.collapse_all(&entries);
        // Every directory collapsed, no file marked.
        for entry in &entries {
            if entry.is_dir {
                assert!(state.is_collapsed(&entry.path), "{}", entry.path.display());
            } else {
                assert!(!state.is_collapsed(&entry.path), "{}", entry.path.display());
            }
        }
        // Only top-level rows stay visible.
        let visible: Vec<&str> = entries
            .iter()
            .filter(|e| !state.is_hidden(e))
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(visible, vec!["empty", "src", "top.txt"]);
        // Expanding one folder reveals its direct children.
        state.toggle_collapsed(&root.join("src"));
        let visible: Vec<&str> = entries
            .iter()
            .filter(|e| !state.is_hidden(e))
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            visible,
            vec!["empty", "src", "nested", "main.rs", "top.txt"]
        );
    }

    // -- Sidebar tree ---------------------------------------------------

    fn temp_root(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("rustedit-panels-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn sidebar_tree_from_temp_dir_fixture() {
        let root = temp_root("tree");
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("README.md"), "# hi").unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        std::fs::write(root.join("src/nested/deep.txt"), "x").unwrap();
        std::fs::write(root.join("docs/guide.md"), "g").unwrap();

        let listing = collect_listing(&root, 1000);
        let entries = build_sidebar_entries(&root, &listing, MAX_SIDEBAR_ENTRIES);
        let shape: Vec<(usize, &str, bool)> = entries
            .iter()
            .map(|e| (e.depth, e.name.as_str(), e.is_dir))
            .collect();
        assert_eq!(
            shape,
            vec![
                (0, "docs", true),
                (1, "guide.md", false),
                (0, "src", true),
                (1, "nested", true),
                (2, "deep.txt", false),
                (1, "lib.rs", false),
                (1, "main.rs", false),
                (0, "README.md", false),
            ],
            "dirs first per level, depth-first, files clickable entries"
        );
        // File entries carry real paths under the root.
        let main = entries.iter().find(|e| e.name == "main.rs").unwrap();
        assert_eq!(main.path, root.join("src/main.rs"));
        assert!(!main.is_dir);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sidebar_tree_respects_gitignore() {
        let root = temp_root("ignore");
        // The ignore crate only applies .gitignore inside a git
        // repo (require_git), so the fixture carries a .git dir.
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(root.join("ignored.txt"), "no").unwrap();
        std::fs::write(root.join("kept.txt"), "yes").unwrap();
        let listing = collect_listing(&root, 1000);
        let names: Vec<String> = build_sidebar_entries(&root, &listing, 100)
            .iter()
            .map(|e| e.name.clone())
            .collect();
        assert!(names.iter().any(|n| n == "kept.txt"), "{names:?}");
        assert!(!names.iter().any(|n| n == "ignored.txt"), "{names:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sidebar_entries_imply_missing_dir_headers() {
        // A files-only listing (like workspace_files) still yields
        // directory header rows for intermediate folders.
        let root = Path::new("/ws");
        let listing = vec![
            (PathBuf::from("/ws/a/b/c.txt"), false),
            (PathBuf::from("/ws/top.txt"), false),
        ];
        let entries = build_sidebar_entries(root, &listing, 100);
        let shape: Vec<(usize, &str, bool)> = entries
            .iter()
            .map(|e| (e.depth, e.name.as_str(), e.is_dir))
            .collect();
        assert_eq!(
            shape,
            vec![
                (0, "a", true),
                (1, "b", true),
                (2, "c.txt", false),
                (0, "top.txt", false),
            ]
        );
    }

    #[test]
    fn sidebar_state_toggle_scroll_and_hit() {
        let mut state = SidebarState::new();
        assert!(!state.is_open());
        assert!(state.toggle());
        assert!(state.is_open());
        // 10 rows x 20px in a 100px viewport: max scroll 100.
        assert_eq!(state.scroll_by(999.0, 100.0, 20.0, 10), 100.0);
        assert_eq!(state.scroll_by(-999.0, 100.0, 20.0, 10), 0.0);
        state.scroll_by(40.0, 100.0, 20.0, 10);
        assert_eq!(state.entry_at_y(0.0, 20.0, 10), Some(2));
        assert_eq!(state.entry_at_y(19.9, 20.0, 10), Some(2));
        assert_eq!(state.entry_at_y(20.0, 20.0, 10), Some(3));
        assert_eq!(state.entry_at_y(999.0, 20.0, 10), None);
        assert_eq!(state.first_visible_row(20.0), 2);
    }

    // -- Split + chord logic ---------------------------------------------

    #[test]
    fn split_toggle_chord_requires_cmd_alt_backslash() {
        let good = KeyChord {
            cmd: true,
            alt: true,
            key: KeyKind::Backslash,
            ..Default::default()
        };
        assert!(SplitPanes::is_split_toggle_chord(&good));
        // Plain backslash (typing), Cmd only, and Ctrl variants: no.
        assert!(!SplitPanes::is_split_toggle_chord(&KeyChord::new(
            KeyKind::Backslash
        )));
        assert!(!SplitPanes::is_split_toggle_chord(&good.with_alt_clear()));
        let mut ctrl = good;
        ctrl.ctrl = true;
        assert!(!SplitPanes::is_split_toggle_chord(&ctrl));
        let mut shift = good;
        shift.shift = true;
        assert!(!SplitPanes::is_split_toggle_chord(&shift));
    }

    #[test]
    fn other_tab_choice_prefers_next_distinct_tab() {
        assert_eq!(other_tab_choice(0, 0), None);
        assert_eq!(other_tab_choice(1, 0), None);
        assert_eq!(other_tab_choice(2, 0), Some(1));
        assert_eq!(other_tab_choice(3, 0), Some(1));
        assert_eq!(other_tab_choice(3, 1), Some(2));
        // Last tab active: wraps to the first distinct tab.
        assert_eq!(other_tab_choice(3, 2), Some(0));
    }

    #[test]
    fn split_remap_after_close_keeps_distinct_panes() {
        let split = SplitPanes {
            left: 0,
            right: 2,
            focus_right: true,
        };
        // Close tab 1 (unshown): right shifts 2 -> 1, focus kept.
        let out = remap_after_close(split, 1, 2, 2 - 1).unwrap();
        assert_eq!(
            out,
            SplitPanes {
                left: 0,
                right: 1,
                focus_right: true
            }
        );
        // Close the right tab itself: the right pane takes the
        // active tab (0), which collides with the left pane, so
        // the split ends rather than duplicating a tab.
        assert_eq!(remap_after_close(split, 2, 2, 0), None);
    }

    #[test]
    fn split_remap_ends_when_panes_collide_or_too_few_tabs() {
        let split = SplitPanes::new(0, 1);
        // Closing tab 1 (right) leaves active 0; remapped right = 0
        // == left -> no split.
        assert_eq!(remap_after_close(split, 1, 1, 0), None);
        assert_eq!(remap_after_close(split, 1, 2, 0), None);
        // Closing an unshown middle tab keeps both panes distinct.
        let split = SplitPanes::new(0, 2);
        let out = remap_after_close(split, 1, 2, 0).unwrap();
        assert_eq!((out.left, out.right), (0, 1));
    }

    #[test]
    fn focused_pane_helpers() {
        let mut split = SplitPanes::new(0, 1);
        assert_eq!(split.focused(), 0);
        assert_eq!(split.other(), 1);
        split.focus_right = true;
        assert_eq!(split.focused(), 1);
        assert!(split.is_focused_tab(1));
        assert!(split.is_other_tab(0));
        // Routing a tab switch to the focused (right) pane.
        split.set_focused_tab(2);
        assert_eq!(split.right, 2);
        assert_eq!(split.left, 0);
    }

    #[test]
    fn cmd_k_then_b_is_the_sidebar_chord() {
        let mut tracker = ChordTracker::new();
        let cmd_k = KeyChord::new(KeyKind::Character('k')).with_cmd();
        let cmd_b = KeyChord::new(KeyKind::Character('b')).with_cmd();
        assert_eq!(tracker.on_editor_key(&cmd_k), ChordStep::Pending);
        assert_eq!(tracker.on_editor_key(&cmd_b), ChordStep::ToggleSidebar);
        // The existing Cmd+K, Cmd+D completion still works.
        assert_eq!(tracker.on_editor_key(&cmd_k), ChordStep::Pending);
        let cmd_d = KeyChord::new(KeyKind::Character('d')).with_cmd();
        assert_eq!(tracker.on_editor_key(&cmd_d), ChordStep::SkipOccurrence);
        // Cmd+B without the prefix is not a chord completion.
        assert_eq!(tracker.on_editor_key(&cmd_b), ChordStep::Normal);
    }
}

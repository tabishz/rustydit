//! Preferences window state (pure logic; rendering and font
//! reloading live in `app.rs`).
//!
//! The panel has six rows — Theme, Font family, Font size, Tab
//! size, Indentation, Whitespace — navigated with Up/Down (or
//! Tab), changed with Left/Right (or Enter to cycle forward; on
//! the boolean rows Enter toggles). Font size also responds
//! to `+`/`-`. All changes apply immediately and persist to
//! `settings.json`.

/// Which preferences row is currently focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefRow {
    Theme,
    FontFamily,
    FontSize,
    TabSize,
    Indentation,
    Whitespace,
}

impl PrefRow {
    /// All rows in display order.
    pub const ALL: [PrefRow; 6] = [
        PrefRow::Theme,
        PrefRow::FontFamily,
        PrefRow::FontSize,
        PrefRow::TabSize,
        PrefRow::Indentation,
        PrefRow::Whitespace,
    ];

    /// Display label for the row.
    pub fn label(self) -> &'static str {
        match self {
            PrefRow::Theme => "Theme",
            PrefRow::FontFamily => "Font",
            PrefRow::FontSize => "Font size",
            PrefRow::TabSize => "Tab size",
            PrefRow::Indentation => "Indent",
            PrefRow::Whitespace => "Whitespace",
        }
    }
}

/// Focus + list positions for the open preferences panel.
#[derive(Debug, Clone, PartialEq)]
pub struct PrefsState {
    /// Focused row.
    pub row: PrefRow,
    /// Index into the theme choices list.
    pub theme_index: usize,
    /// Index into the font family choices list.
    pub font_index: usize,
}

impl PrefsState {
    pub fn new(theme_index: usize, font_index: usize) -> Self {
        PrefsState {
            row: PrefRow::Theme,
            theme_index,
            font_index,
        }
    }

    /// Moves focus to the next/previous row, wrapping around.
    pub fn move_row(&mut self, down: bool) {
        let current = PrefRow::ALL
            .iter()
            .position(|r| *r == self.row)
            .unwrap_or(0);
        let len = PrefRow::ALL.len() as i32;
        let next = if down {
            (current as i32 + 1).rem_euclid(len)
        } else {
            (current as i32 - 1).rem_euclid(len)
        };
        self.row = PrefRow::ALL[next as usize];
    }

    /// Cycles one list index by `delta` (+1/-1), wrapping; returns
    /// the new index. A zero-length list stays at 0.
    pub fn cycle(index: usize, delta: i32, len: usize) -> usize {
        if len == 0 {
            return 0;
        }
        (index as i32 + delta).rem_euclid(len as i32) as usize
    }

    /// Cycles the focused row's list: theme/font indices wrap;
    /// the scalar rows (font size, tab size, indentation) are
    /// handled by the caller instead (this leaves the list
    /// indices unchanged for those rows).
    pub fn cycle_focused(&mut self, delta: i32, theme_len: usize, font_len: usize) {
        match self.row {
            PrefRow::Theme => self.theme_index = Self::cycle(self.theme_index, delta, theme_len),
            PrefRow::FontFamily => self.font_index = Self::cycle(self.font_index, delta, font_len),
            PrefRow::FontSize | PrefRow::TabSize | PrefRow::Indentation | PrefRow::Whitespace => {}
        }
    }
}

/// Smallest font size (points) the zoom controls accept.
pub const MIN_FONT_SIZE: f32 = 6.0;
/// Largest font size (points) the zoom controls accept.
pub const MAX_FONT_SIZE: f32 = 72.0;
/// Points added/removed by one zoom step.
pub const ZOOM_STEP: f32 = 1.0;

/// One zoom step from `current` in `direction` (+1/-1), clamped
/// to the accepted range and rounded to a whole point.
pub fn zoom_step(current: f32, direction: i32) -> f32 {
    let next = current + ZOOM_STEP * direction as f32;
    next.round().clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
}

/// Whether a font family name looks like a monospace/code face
/// worth offering in the preferences font list. Generous on
/// purpose: series names that are known code fonts pass even
/// without "mono" in the name.
pub fn family_is_code_candidate(name: &str) -> bool {
    const KNOWN: &[&str] = &[
        "menlo",
        "monaco",
        "sf mono",
        "courier",
        "andale mono",
        "consolas",
        "cascadia code",
        "cascadia mono",
        "lucida console",
        "iosevka",
        "hack",
        "inconsolata",
        "mononoki",
        "victor mono",
        "input mono",
        "anonymous pro",
    ];
    let lower = name.to_lowercase();
    lower.contains("mono") || KNOWN.iter().any(|known| lower.contains(known))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_navigation_wraps() {
        let mut prefs = PrefsState::new(0, 0);
        assert_eq!(prefs.row, PrefRow::Theme);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::FontFamily);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::FontSize);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::TabSize);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::Indentation);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::Whitespace);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::Theme, "wraps past the bottom");
        prefs.move_row(false);
        assert_eq!(prefs.row, PrefRow::Whitespace, "wraps past the top");
    }

    #[test]
    fn cycling_wraps_and_ignores_empty_lists() {
        assert_eq!(PrefsState::cycle(0, -1, 3), 2);
        assert_eq!(PrefsState::cycle(2, 1, 3), 0);
        assert_eq!(PrefsState::cycle(5, 1, 0), 0, "empty list stays at 0");
        let mut prefs = PrefsState::new(0, 1);
        prefs.cycle_focused(-1, 4, 3);
        assert_eq!(prefs.theme_index, 3);
        prefs.move_row(true);
        prefs.cycle_focused(1, 4, 3);
        assert_eq!(prefs.font_index, 2);
        prefs.move_row(true);
        prefs.cycle_focused(1, 4, 3);
        assert_eq!(prefs.font_index, 2, "font-size row does not cycle lists");
        // Tab size / Indentation rows also leave list indices alone.
        prefs.move_row(true);
        prefs.cycle_focused(1, 4, 3);
        assert_eq!(prefs.font_index, 2);
        prefs.move_row(true);
        prefs.cycle_focused(-1, 4, 3);
        assert_eq!(prefs.theme_index, 3);
    }

    #[test]
    fn zoom_clamps_at_bounds() {
        assert_eq!(zoom_step(14.0, 1), 15.0);
        assert_eq!(zoom_step(14.0, -1), 13.0);
        assert_eq!(zoom_step(72.0, 1), 72.0);
        assert_eq!(zoom_step(6.0, -1), 6.0);
        assert_eq!(zoom_step(14.4, 1), 15.0, "rounds to whole points");
    }

    #[test]
    fn code_family_candidates() {
        assert!(family_is_code_candidate("Menlo"));
        assert!(family_is_code_candidate("SF Mono"));
        assert!(family_is_code_candidate("JetBrains Mono"));
        assert!(family_is_code_candidate("Courier New"));
        assert!(family_is_code_candidate("Cascadia Code"));
        assert!(!family_is_code_candidate("Helvetica Neue"));
        assert!(!family_is_code_candidate("Times New Roman"));
    }
}

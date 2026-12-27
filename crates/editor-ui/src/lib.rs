//! Windowing, GPU rendering, and the editor canvas: winit (window,
//! input, IME) + wgpu (Metal surface, one quad pipeline) + cosmic-text
//! (shaping/layout/rasterisation) over editor-core buffers and
//! editor-syntax highlight spans, per PLAN.md Phase 1.
//!
//! The canvas shapes only visible lines per frame, draws line
//! numbers, the current-line highlight, selections, bracket matches,
//! and carets, and redraws only when state changes (no busy repaint
//! loop; cursor blinking is not implemented yet).
//!
//! [`run`] keeps the original scaffold signature; [`run_with_paths`]
//! opens files passed on the command line / by the binary crate as
//! tabs; [`run_with_options`] additionally takes the user's
//! [`UiOptions`] (theme, font size, data directory for
//! settings-adjacent files such as key bindings and the live
//! session). `editor-app`'s `main` calls [`run_with_options`] with
//! the settings it loaded from the data directory.
//!
//! Division of responsibilities (Phase 4): `editor-app` owns CLI
//! parsing, `settings.json`, and seeding the recent-files list;
//! `editor-ui` owns the live hot-exit `session.json` (tabs, dirty
//! contents, carets, active tab, split) plus theme resolution
//! (`Theme::light`/dark/auto + colour-scheme JSON files) and
//! `keybindings.json`. Distraction-Free/Zen layout (`zen.rs`),
//! Option-drag column selection (`column.rs`), and spell
//! checking over hunspell `.dic` dictionaries (`spell.rs`) are
//! pure GUI-free modules wired into `app.rs`.

pub mod chordguard;
pub mod column;
pub mod commands;
pub mod completion;
pub mod encoding;
pub mod fileicons;
pub mod findfiles;
pub mod gitstatus;
pub mod goto;
pub mod index;
pub mod ipc;
pub mod jsonfmt;
pub mod keybindings;
#[cfg(target_os = "macos")]
pub(crate) mod macos_open;
pub mod macros;
pub mod material_icons;
pub mod overlay;
pub mod panels;
pub mod prefs;
pub mod pybridge;
#[cfg(feature = "python")]
pub mod python;
pub mod session;
pub mod snippets;
pub mod spell;
pub mod theme;
pub mod timing;
pub mod zen;

mod app;
mod render;

pub use theme::Theme;

use std::path::{Path, PathBuf};

/// Default editor font size in points (the long-standing UI
/// default; [`run`] preserves Phase 1-3 behaviour with it).
pub const DEFAULT_FONT_SIZE: f32 = 13.5;
/// Default editor font family (loaded directly from Menlo.ttc for
/// fast startup; see `load_font_system_for` in `app.rs`).
pub const DEFAULT_FONT_FAMILY: &str = "Menlo";
/// Default indent width (columns per indent level).
pub const DEFAULT_TAB_SIZE: u32 = 4;
/// Smallest accepted indent width.
pub const MIN_TAB_SIZE: u32 = 1;
/// Largest accepted indent width.
pub const MAX_TAB_SIZE: u32 = 16;

/// Per-language indentation override from `settings.json`
/// (`syntax_settings`): applies to buffers whose language display
/// name (see `goto::language_name`) matches `language`
/// case-insensitively, e.g. `"python": {"tab_size": 4}`. Either
/// field may be omitted to inherit the global setting.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SyntaxIndentSetting {
    /// Language display name (e.g. `"Python"`, `"Rust"`).
    pub language: String,
    /// Indent width in columns (clamped to 1..=16 by sanitizing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_size: Option<u32>,
    /// Whether Tab inserts spaces (true) or a tab character.
    #[serde(
        default,
        rename = "translate_tabs_to_spaces",
        skip_serializing_if = "Option::is_none"
    )]
    pub translate_tabs_to_spaces: Option<bool>,
}

impl SyntaxIndentSetting {
    /// Sanitizing copy: trimmed language (empty drops the entry),
    /// tab size clamped into range. `None` opts components stay.
    pub fn sanitized(&self) -> Option<Self> {
        let language = self.language.trim().to_string();
        if language.is_empty() {
            return None;
        }
        Some(SyntaxIndentSetting {
            language,
            tab_size: self.tab_size.map(|n| n.clamp(MIN_TAB_SIZE, MAX_TAB_SIZE)),
            translate_tabs_to_spaces: self.translate_tabs_to_spaces,
        })
    }
}
/// Smallest accepted font size.
pub const MIN_FONT_SIZE: f32 = 6.0;
/// Largest accepted font size.
pub const MAX_FONT_SIZE: f32 = 72.0;
/// Environment variable marking a process as a child editor window
/// (spawned by Cmd+N / File > New Window in an existing window).
/// A child window skips live-session restore and never writes
/// `session.json`, so two processes cannot clobber one session file;
/// each window is its own process (see README "Known limitations").
pub const CHILD_WINDOW_ENV: &str = "RUSTEDIT_CHILD_WINDOW";

/// User options handed from the app shell (`editor-app`) into the
/// UI. Sanitized on construction via [`UiOptions::sanitized`]:
/// out-of-range/non-finite font sizes fall back to the default and
/// an empty theme name falls back to `"dracula"` (the bundled
/// default theme), mirroring `editor-app`'s settings rules.
#[derive(Debug, Clone, PartialEq)]
pub struct UiOptions {
    /// Theme setting: `"dark"`, `"light"`, `"auto"` (follows the
    /// macOS appearance), a bundled Sublime theme name
    /// (`"dracula"`, `"mars-peacock"`, `"github"`, `"andromeda"`),
    /// or a custom colour-scheme name resolved from
    /// `themes/<name>.{tmTheme,sublime-color-scheme,json}` (see
    /// `theme.rs`).
    pub theme: String,
    /// Editor font size in points.
    pub font_size: f32,
    /// Editor font family name (e.g. `"Menlo"`, `"SF Mono"`); falls
    /// back to the platform monospace font when unavailable.
    pub font_family: String,
    /// Sidebar tree font size in points; `None` (or invalid) means
    /// "follow the editor font size". Independent once set.
    pub sidebar_font_size: Option<f32>,
    /// Sidebar tree font family; `None` (or blank/invalid) means
    /// "follow the editor font family". Independent once set.
    pub sidebar_font_family: Option<String>,
    /// Global indent width in columns (1..=16; see
    /// [`SyntaxIndentSetting`] for per-language overrides).
    pub tab_size: u32,
    /// Global Tab behaviour: insert spaces (true) or a tab
    /// character (false).
    pub translate_tabs_to_spaces: bool,
    /// Detect indentation from buffer content (Sublime-style)
    /// when no per-language override applies.
    pub detect_indentation: bool,
    /// Per-language indentation overrides (`syntax_settings`).
    pub syntax_indent: Vec<SyntaxIndentSetting>,
    /// Render whitespace markers (dots/arrows/return glyphs).
    pub show_whitespaces: bool,
    /// Per-user data directory (`settings.json` lives in the shell;
    /// `keybindings.json`, `session.json`, and `themes/` are read
    /// from here). `None` disables file-backed customisation and
    /// session persistence.
    pub data_dir: Option<PathBuf>,
    /// Recent-files seed from the shell, most recent first. The UI
    /// merges it with any recents already in `session.json` and
    /// keeps the list updated in the live session file.
    pub recent_files: Vec<PathBuf>,
    /// This process is a child window spawned by an existing
    /// editor window (see [`CHILD_WINDOW_ENV`]): skip live-session
    /// restore and all session saving. `editor-app` sets this from
    /// the environment; `App::new` also honours the env var
    /// directly, so either route marks the process.
    pub child_window: bool,
}

impl Default for UiOptions {
    fn default() -> Self {
        UiOptions {
            theme: crate::theme::DEFAULT_THEME_NAME.to_string(),
            font_size: DEFAULT_FONT_SIZE,
            font_family: DEFAULT_FONT_FAMILY.to_string(),
            sidebar_font_size: None,
            sidebar_font_family: None,
            tab_size: DEFAULT_TAB_SIZE,
            translate_tabs_to_spaces: true,
            detect_indentation: true,
            syntax_indent: Vec::new(),
            show_whitespaces: false,
            data_dir: None,
            recent_files: Vec::new(),
            child_window: false,
        }
    }
}

impl UiOptions {
    /// Replace invalid values with defaults (same rules as
    /// `editor-app::Settings::sanitized`).
    pub fn sanitized(&self) -> Self {
        let theme = self.theme.trim();
        let font_size = if self.font_size.is_finite()
            && (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&self.font_size)
        {
            self.font_size
        } else {
            DEFAULT_FONT_SIZE
        };
        let font_family = sanitize_font_family(&self.font_family);
        // Sidebar font: an absent/invalid override follows the
        // (sanitized) editor font, so sidebar text always has
        // usable settings even before the user customizes it.
        let sidebar_font_size = match self.sidebar_font_size {
            Some(size) if size.is_finite() && (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&size) => {
                size
            }
            _ => font_size,
        };
        let sidebar_font_family = match &self.sidebar_font_family {
            Some(family) if !family.trim().is_empty() => sanitize_font_family(family),
            _ => font_family.clone(),
        };
        UiOptions {
            theme: if theme.is_empty() {
                crate::theme::DEFAULT_THEME_NAME.to_string()
            } else {
                theme.to_string()
            },
            font_size,
            font_family,
            sidebar_font_size: Some(sidebar_font_size),
            sidebar_font_family: Some(sidebar_font_family),
            tab_size: if (MIN_TAB_SIZE..=MAX_TAB_SIZE).contains(&self.tab_size) {
                self.tab_size
            } else {
                DEFAULT_TAB_SIZE
            },
            translate_tabs_to_spaces: self.translate_tabs_to_spaces,
            detect_indentation: self.detect_indentation,
            syntax_indent: self
                .syntax_indent
                .iter()
                .filter_map(SyntaxIndentSetting::sanitized)
                .collect(),
            show_whitespaces: self.show_whitespaces,
            data_dir: self.data_dir.clone(),
            recent_files: self.recent_files.clone(),
            child_window: self.child_window,
        }
    }

    /// Whether the theme setting follows the OS appearance.
    pub fn theme_is_auto(&self) -> bool {
        self.theme.trim().eq_ignore_ascii_case("auto")
    }
}

/// Sanitizes a font family setting: trimmed, non-empty, length
/// capped; anything unusable falls back to [`DEFAULT_FONT_FAMILY`].
pub fn sanitize_font_family(family: &str) -> String {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return DEFAULT_FONT_FAMILY.to_string();
    }
    trimmed.chars().take(64).collect()
}

/// Runs the editor event loop until the window is closed, with one
/// untitled buffer.
///
/// Returns `Err` only for fatal setup failures (no display, no GPU
/// adapter, window creation failure).
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    run_with_paths(std::iter::empty::<&Path>())
}

/// Runs the editor with each path opened as a tab, in order (the
/// first tab is active), using default options. Unreadable paths
/// open as empty buffers with their path retained for saving; an
/// empty iterator opens one untitled buffer.
pub fn run_with_paths<I, P>(paths: I) -> Result<(), Box<dyn std::error::Error>>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    run_with_options(paths, UiOptions::default())
}

/// Runs the editor with each path opened as a tab and the given
/// user [`UiOptions`] applied (theme selection everywhere, font
/// size in layout, `keybindings.json` dispatch, live session
/// persistence/restore). With no CLI file paths and a data
/// directory, the previous live session's tabs are restored
/// (including dirty contents and the split pair); CLI file paths
/// take precedence and the session tabs are ignored.
pub fn run_with_options<I, P>(
    paths: I,
    options: UiOptions,
) -> Result<(), Box<dyn std::error::Error>>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    let paths: Vec<PathBuf> = paths
        .into_iter()
        .map(|p| p.as_ref().to_path_buf())
        .collect();
    app::run_editor(paths, options.sanitized())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_falls_back_per_field() {
        let bad = UiOptions {
            theme: "  ".to_string(),
            font_size: f32::NAN,
            font_family: "  ".to_string(),
            sidebar_font_size: Some(f32::INFINITY),
            sidebar_font_family: Some("  ".to_string()),
            tab_size: 0,
            translate_tabs_to_spaces: false,
            detect_indentation: false,
            show_whitespaces: true,
            syntax_indent: vec![
                SyntaxIndentSetting {
                    language: "  python ".to_string(),
                    tab_size: Some(99),
                    translate_tabs_to_spaces: Some(true),
                },
                SyntaxIndentSetting {
                    language: "   ".to_string(),
                    tab_size: Some(2),
                    translate_tabs_to_spaces: None,
                },
            ],
            data_dir: None,
            recent_files: Vec::new(),
            child_window: false,
        }
        .sanitized();
        assert_eq!(bad.theme, "dracula");
        assert_eq!(bad.font_size, DEFAULT_FONT_SIZE);
        assert_eq!(bad.font_family, DEFAULT_FONT_FAMILY);
        assert_eq!(
            bad.sidebar_font_size,
            Some(DEFAULT_FONT_SIZE),
            "invalid sidebar size follows the sanitized editor size"
        );
        assert_eq!(
            bad.sidebar_font_family.as_deref(),
            Some(DEFAULT_FONT_FAMILY),
            "blank sidebar family follows the sanitized editor family"
        );
        assert_eq!(bad.tab_size, DEFAULT_TAB_SIZE);
        assert_eq!(bad.syntax_indent.len(), 1, "blank language dropped");
        assert_eq!(bad.syntax_indent[0].language, "python");
        assert_eq!(bad.syntax_indent[0].tab_size, Some(MAX_TAB_SIZE));

        let ok = UiOptions {
            theme: "auto".to_string(),
            font_size: 20.0,
            font_family: "SF Mono".to_string(),
            sidebar_font_size: Some(9.0),
            sidebar_font_family: Some("Menlo".to_string()),
            tab_size: 2,
            translate_tabs_to_spaces: false,
            detect_indentation: true,
            syntax_indent: Vec::new(),
            show_whitespaces: false,
            data_dir: None,
            recent_files: Vec::new(),
            child_window: true,
        }
        .sanitized();
        assert_eq!(ok.font_family, "SF Mono");
        assert_eq!(ok.tab_size, 2);
        assert!(!ok.show_whitespaces);
        assert!(bad.show_whitespaces);
        assert!(!ok.translate_tabs_to_spaces);
        assert_eq!(ok.theme, "auto");
        assert_eq!(ok.font_size, 20.0);
        assert_eq!(
            ok.sidebar_font_size,
            Some(9.0),
            "independent sidebar size kept"
        );
        assert_eq!(
            ok.sidebar_font_family.as_deref(),
            Some("Menlo"),
            "independent sidebar family kept"
        );
        assert!(ok.theme_is_auto());
        assert!(ok.child_window, "sanitized keeps the child-window flag");
    }
}

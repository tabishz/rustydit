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
pub mod findfiles;
pub mod gitstatus;
pub mod goto;
pub mod index;
pub mod jsonfmt;
pub mod keybindings;
pub mod macros;
pub mod overlay;
pub mod panels;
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
        UiOptions {
            theme: if theme.is_empty() {
                crate::theme::DEFAULT_THEME_NAME.to_string()
            } else {
                theme.to_string()
            },
            font_size: if self.font_size.is_finite()
                && (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&self.font_size)
            {
                self.font_size
            } else {
                DEFAULT_FONT_SIZE
            },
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
            data_dir: None,
            recent_files: Vec::new(),
            child_window: false,
        }
        .sanitized();
        assert_eq!(bad.theme, "dracula");
        assert_eq!(bad.font_size, DEFAULT_FONT_SIZE);

        let ok = UiOptions {
            theme: "auto".to_string(),
            font_size: 20.0,
            data_dir: None,
            recent_files: Vec::new(),
            child_window: true,
        }
        .sanitized();
        assert_eq!(ok.theme, "auto");
        assert_eq!(ok.font_size, 20.0);
        assert!(ok.theme_is_auto());
        assert!(ok.child_window, "sanitized keeps the child-window flag");
    }
}

//! User settings: `settings.json` in the per-user data directory, layered
//! over built-in defaults (PLAN.md: settings are JSON data files parsed
//! with serde; invalid files must never crash the editor).
//!
//! Loading is total: a missing, unreadable, malformed, or partially
//! invalid file yields defaults (with the bad values replaced), and a
//! warning goes to stderr. Nothing in here panics on bad user data.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default colour-scheme name: the bundled Dracula Sublime theme
/// (see `editor-ui`'s `assets/themes/SOURCES.md`). The shell only
/// carries the name through to the UI layer; an explicit setting
/// in `settings.json` always wins.
pub const DEFAULT_THEME: &str = "dracula";
/// Default editor font size, in points.
pub const DEFAULT_FONT_SIZE: f32 = 14.0;
/// Default editor font family.
pub const DEFAULT_FONT_FAMILY: &str = "Menlo";
/// Smallest accepted font size; anything outside the range falls back.
pub const MIN_FONT_SIZE: f32 = 6.0;
/// Largest accepted font size; anything outside the range falls back.
pub const MAX_FONT_SIZE: f32 = 72.0;
/// Default indent width in columns.
pub const DEFAULT_TAB_SIZE: u32 = 4;
/// Smallest accepted indent width.
pub const MIN_TAB_SIZE: u32 = 1;
/// Largest accepted indent width.
pub const MAX_TAB_SIZE: u32 = 16;

/// User settings persisted as JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Colour-scheme / theme name (e.g. `"dark"`, `"light"`).
    pub theme: String,
    /// Editor font size in points.
    pub font_size: f32,
    /// Editor font family (e.g. `"Menlo"`, `"SF Mono"`).
    #[serde(default = "default_font_family")]
    pub font_family: String,
    /// Sidebar tree font size in points; `None` in JSON follows
    /// the editor font size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_font_size: Option<f32>,
    /// Sidebar tree font family; `None` in JSON follows the
    /// editor font family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_font_family: Option<String>,
    /// Global indent width in columns (1..=16).
    pub tab_size: u32,
    /// Global Tab behaviour: insert spaces (true) or a tab
    /// character (false).
    pub translate_tabs_to_spaces: bool,
    /// Detect indentation from buffer content when no
    /// per-language override applies.
    pub detect_indentation: bool,
    /// Per-language indentation overrides (`syntax_settings` in
    /// the JSON file), matched by language display name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub syntax_settings: Vec<editor_ui::SyntaxIndentSetting>,
    /// Render whitespace markers (dots/arrows/return glyphs).
    pub show_whitespaces: bool,
}

fn default_font_family() -> String {
    DEFAULT_FONT_FAMILY.to_string()
}

/// Sanitizes a font family setting: trimmed, non-empty, length
/// capped; anything unusable falls back to the default.
pub fn sanitize_font_family(family: &str) -> String {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return DEFAULT_FONT_FAMILY.to_string();
    }
    trimmed.chars().take(64).collect()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: DEFAULT_THEME.to_owned(),
            font_size: DEFAULT_FONT_SIZE,
            font_family: DEFAULT_FONT_FAMILY.to_owned(),
            sidebar_font_size: None,
            sidebar_font_family: None,
            tab_size: DEFAULT_TAB_SIZE,
            translate_tabs_to_spaces: true,
            detect_indentation: true,
            syntax_settings: Vec::new(),
            show_whitespaces: false,
        }
    }
}

impl Settings {
    /// Path of the settings file inside a data directory.
    pub fn path_in(data_dir: &Path) -> PathBuf {
        data_dir.join("settings.json")
    }

    /// Load settings from `data_dir`, falling back to defaults field by
    /// field on any problem (missing file, bad JSON, invalid values).
    pub fn load(data_dir: &Path) -> Self {
        let path = Self::path_in(data_dir);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Settings::default();
            }
            Err(err) => {
                eprintln!(
                    "rustedit: cannot read {}: {err}; using defaults",
                    path.display()
                );
                return Settings::default();
            }
        };
        match serde_json::from_str::<Settings>(&text) {
            Ok(loaded) => loaded.sanitized(),
            Err(err) => {
                eprintln!(
                    "rustedit: cannot parse {}: {err}; using defaults",
                    path.display()
                );
                Settings::default()
            }
        }
    }

    /// Replace invalid values with defaults. Public so callers that
    /// construct settings programmatically get the same guarantees.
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
        // Sidebar overrides: absent/invalid follows the editor font.
        let sidebar_font_size = match self.sidebar_font_size {
            Some(size) if size.is_finite() && (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&size) => {
                Some(size)
            }
            _ => None,
        };
        let sidebar_font_family = match &self.sidebar_font_family {
            Some(family) if !family.trim().is_empty() => Some(sanitize_font_family(family)),
            _ => None,
        };
        Settings {
            theme: if theme.is_empty() {
                DEFAULT_THEME.to_owned()
            } else {
                theme.to_owned()
            },
            font_size,
            font_family,
            sidebar_font_size,
            sidebar_font_family,
            tab_size: if (MIN_TAB_SIZE..=MAX_TAB_SIZE).contains(&self.tab_size) {
                self.tab_size
            } else {
                DEFAULT_TAB_SIZE
            },
            translate_tabs_to_spaces: self.translate_tabs_to_spaces,
            detect_indentation: self.detect_indentation,
            syntax_settings: self
                .syntax_settings
                .iter()
                .filter_map(editor_ui::SyntaxIndentSetting::sanitized)
                .collect(),
            show_whitespaces: self.show_whitespaces,
        }
    }

    /// Persist settings to `data_dir` atomically (temp file + rename in
    /// the same directory, so a crash mid-write cannot corrupt the file).
    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(data_dir)?;
        crate::write_json_atomic(&Self::path_in(data_dir), &self.sanitized())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustedit-settings-test-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = temp_dir("missing");
        assert_eq!(Settings::load(&dir), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrip_save_load() {
        let dir = temp_dir("roundtrip");
        let settings = Settings {
            theme: "light".to_owned(),
            font_size: 18.0,
            font_family: "SF Mono".to_owned(),
            sidebar_font_size: Some(11.0),
            sidebar_font_family: Some("Menlo".to_owned()),
            tab_size: 4,
            translate_tabs_to_spaces: true,
            detect_indentation: true,
            syntax_settings: Vec::new(),
            show_whitespaces: false,
        };
        settings.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir), settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_and_invalid_values_fall_back_per_field() {
        let dir = temp_dir("invalid");
        // Only font_size present, and out of range: theme gets the
        // default from #[serde(default)], font_size is sanitized.
        std::fs::write(Settings::path_in(&dir), r#"{"font_size": 500.0}"#).unwrap();
        let loaded = Settings::load(&dir);
        assert_eq!(loaded.theme, DEFAULT_THEME);
        assert_eq!(loaded.font_size, DEFAULT_FONT_SIZE);

        // Malformed JSON entirely: full defaults, no panic.
        std::fs::write(Settings::path_in(&dir), "{not json").unwrap();
        assert_eq!(Settings::load(&dir), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_and_custom_theme_names_survive_sanitizing() {
        for name in ["auto", "light", "my-scheme"] {
            let settings = Settings {
                theme: format!("  {name}  "),
                font_size: 12.0,
                font_family: "  Menlo  ".to_string(),
                sidebar_font_size: Some(500.0),
                sidebar_font_family: Some("  SF Mono  ".to_string()),
                tab_size: 4,
                translate_tabs_to_spaces: true,
                detect_indentation: true,
                syntax_settings: Vec::new(),
                show_whitespaces: false,
            };
            let sanitized = settings.sanitized();
            assert_eq!(sanitized.theme, name);
            assert_eq!(
                sanitized.sidebar_font_size, None,
                "out-of-range sidebar size falls back to following the editor"
            );
            assert_eq!(
                sanitized.sidebar_font_family.as_deref(),
                Some("SF Mono"),
                "sidebar family is trimmed and kept independent"
            );
        }
        // Blank still falls back to the default (dracula).
        let blank = Settings {
            theme: "   ".to_string(),
            font_size: 12.0,
            font_family: "   ".to_string(),
            sidebar_font_size: Some(f32::NAN),
            sidebar_font_family: Some("   ".to_string()),
            tab_size: 0,
            translate_tabs_to_spaces: false,
            detect_indentation: false,
            syntax_settings: Vec::new(),
            show_whitespaces: false,
        };
        assert_eq!(blank.sanitized().font_family, DEFAULT_FONT_FAMILY);
        assert_eq!(blank.sanitized().theme, DEFAULT_THEME);
        assert_eq!(blank.sanitized().sidebar_font_size, None);
        assert_eq!(blank.sanitized().sidebar_font_family, None);
    }

    #[test]
    fn indent_settings_load_and_sanitize() {
        let dir = temp_dir("indent");
        std::fs::write(
            Settings::path_in(&dir),
            r#"{"tab_size": 2, "translate_tabs_to_spaces": false, "detect_indentation": false, "show_whitespaces": true,
                "syntax_settings": [{"language": "python", "tab_size": 4},
                                     {"language": "  ", "tab_size": 8}]}"#,
        )
        .unwrap();
        let loaded = Settings::load(&dir);
        assert_eq!(loaded.tab_size, 2);
        assert!(!loaded.translate_tabs_to_spaces);
        assert!(!loaded.detect_indentation);
        assert_eq!(loaded.syntax_settings.len(), 1, "blank language dropped");
        assert_eq!(loaded.syntax_settings[0].language, "python");
        assert_eq!(loaded.syntax_settings[0].tab_size, Some(4));
        assert_eq!(loaded.syntax_settings[0].translate_tabs_to_spaces, None);
        assert!(loaded.show_whitespaces);

        // Out-of-range global tab size falls back to the default.
        std::fs::write(Settings::path_in(&dir), r#"{"tab_size": 99}"#).unwrap();
        assert_eq!(Settings::load(&dir).tab_size, DEFAULT_TAB_SIZE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let dir = temp_dir("unknown");
        std::fs::write(
            Settings::path_in(&dir),
            r#"{"theme": "dark", "font_size": 12.0, "future_option": true}"#,
        )
        .unwrap();
        let loaded = Settings::load(&dir);
        assert_eq!(loaded.font_size, 12.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

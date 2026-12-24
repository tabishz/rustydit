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
/// Smallest accepted font size; anything outside the range falls back.
pub const MIN_FONT_SIZE: f32 = 6.0;
/// Largest accepted font size; anything outside the range falls back.
pub const MAX_FONT_SIZE: f32 = 72.0;

/// User settings persisted as JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Colour-scheme / theme name (e.g. `"dark"`, `"light"`).
    pub theme: String,
    /// Editor font size in points.
    pub font_size: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: DEFAULT_THEME.to_owned(),
            font_size: DEFAULT_FONT_SIZE,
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
        Settings {
            theme: if theme.is_empty() {
                DEFAULT_THEME.to_owned()
            } else {
                theme.to_owned()
            },
            font_size: if self.font_size.is_finite()
                && (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&self.font_size)
            {
                self.font_size
            } else {
                DEFAULT_FONT_SIZE
            },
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
            };
            assert_eq!(settings.sanitized().theme, name);
        }
        // Blank still falls back to the default (dracula).
        let blank = Settings {
            theme: "   ".to_string(),
            font_size: 12.0,
        };
        assert_eq!(blank.sanitized().theme, DEFAULT_THEME);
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

//! Application shell library for Rustydit: CLI parsing, settings,
//! the recent-files seed, and the launch-time plumbing around the UI.
//!
//! The binary (`main.rs`) is a thin wrapper: parse args, resolve the
//! data directory, load settings, seed recents from the existing
//! `session.json`, then call
//! [`editor_ui::run_with_options`] with an [`editor_ui::UiOptions`]
//! (theme, font size, data dir, recents).
//!
//! ## Division of responsibilities (Phase 4)
//!
//! - This shell owns: CLI parsing, `settings.json`, resolving the
//!   data directory, and seeding the recent-files list.
//! - `editor-ui` owns: theme resolution (builtins, `auto`, custom
//!   colour-scheme JSON files), `keybindings.json`, and the *live*
//!   `session.json` (open tabs, dirty contents, carets, active tab,
//!   split pair, recents) — written debounced while running and on
//!   quit, and restored at startup when no CLI file args are given.
//!
//! The shell therefore no longer saves a pre-launch session
//! snapshot or runs the autosave thread: both would overwrite the
//! UI's live file with a stale tab list. [`Session`] is kept as
//! the recents/legacy-format reader (it also migrates the
//! pre-Phase-4 `buffers` shape), and [`AutosaveHandle`] remains
//! available/tested but unused by `main`.

pub mod cli;
pub mod session;
pub mod settings;

pub use cli::{CliArgs, CliError};
pub use session::{AutosaveHandle, DEFAULT_AUTOSAVE_INTERVAL, Session, SessionBuffer};
pub use settings::Settings;

use std::path::{Path, PathBuf};

/// Product name. Keep in sync with `scripts/bundle-app.sh` and
/// the bundle `Info.plist`.
pub const APP_NAME: &str = "Rustydit";

/// Legacy data-dir name before the RustEdit → Rustydit rename;
/// used only by [`migrate_legacy_data_dir`].
const LEGACY_APP_NAME: &str = "RustEdit";

/// One-time data-dir migration for the rename: when the resolved
/// `Rustydit` data dir does not exist yet but the legacy
/// `RustEdit` sibling does, rename it over so settings, session,
/// themes, and keybindings carry across. No-op in every other
/// case (explicit `--config-dir` paths included). Called from
/// the binary entry point only — never from `resolve_data_dir`
/// or tests, which must stay side-effect free.
pub fn migrate_legacy_data_dir(data_dir: &Path) {
    if data_dir.file_name().is_some_and(|n| n != APP_NAME) {
        return;
    }
    let Some(legacy) = data_dir.parent().map(|parent| parent.join(LEGACY_APP_NAME)) else {
        return;
    };
    if legacy.is_dir() && !data_dir.exists() {
        let _ = std::fs::rename(&legacy, data_dir);
    }
}

/// Environment variable overriding the data directory (tests, portable
/// installs). `--config-dir` on the CLI wins over it.
pub const DATA_DIR_ENV: &str = "RUSTEDIT_DATA_DIR";

/// Resolve the per-user data directory: explicit override, else
/// `$RUSTEDIT_DATA_DIR`, else the platform Application Support /
/// config location (`~/Library/Application Support/Rustydit` on
/// macOS). Returns `None` when no home directory can be determined;
/// callers then run with defaults and no persistence.
pub fn resolve_data_dir(cli_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = cli_override {
        if !dir.as_os_str().is_empty() {
            return Some(dir.to_path_buf());
        }
    }
    if let Ok(dir) = std::env::var(DATA_DIR_ENV) {
        if !dir.trim().is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    let home = std::env::var_os("HOME")?;
    let home = PathBuf::from(home);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Application Support").join(APP_NAME))
    } else if cfg!(target_os = "windows") {
        match std::env::var_os("APPDATA") {
            Some(appdata) => Some(PathBuf::from(appdata).join(APP_NAME)),
            None => Some(home.join(APP_NAME)),
        }
    } else {
        match std::env::var_os("XDG_CONFIG_HOME") {
            Some(xdg) if !xdg.is_empty() => Some(PathBuf::from(xdg).join(APP_NAME)),
            _ => Some(home.join(".config").join(APP_NAME)),
        }
    }
}

/// Write `value` as pretty JSON to `path` atomically: serialize to a
/// `.<name>.tmp` sibling, then rename over the destination. A crash
/// between the two leaves either the old or the new complete file —
/// the property hot-exit restore depends on.
pub(crate) fn write_json_atomic<T: serde::Serialize>(
    path: &Path,
    value: &T,
) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(value)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_override_wins_over_env_and_default() {
        // Explicit override is consulted first, so this is deterministic
        // regardless of the test environment.
        let resolved = resolve_data_dir(Some(Path::new("/tmp/explicit")));
        assert_eq!(resolved, Some(PathBuf::from("/tmp/explicit")));
    }

    #[test]
    fn empty_override_falls_through() {
        // Empty override is ignored; with HOME present in the test
        // environment a platform default resolves, otherwise None.
        let resolved = resolve_data_dir(Some(Path::new("")));
        match std::env::var_os("HOME") {
            Some(_) => assert!(resolved.is_some()),
            None => assert_eq!(resolved, None),
        }
    }
}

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

/// Environment variable marking a process this shell itself
/// spawned detached (the fresh primary, or a new window for a
/// folder argument). Such a process runs the GUI directly instead
/// of re-entering the forwarding logic, which would loop.
pub const SPAWNED_ENV: &str = "RUSTEDIT_SPAWNED";

/// What a `rustydit [FILE]...` invocation should do, given whether
/// a primary instance is already running (see
/// [`launch_mode`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    /// Run the GUI in this process (child windows and processes
    /// this shell spawned detached).
    RunGui,
    /// Forward the file paths to the running primary window's IPC
    /// socket and exit immediately. With no files this is a
    /// focus-only request.
    ForwardToPrimary,
    /// Spawn a detached editor window process and exit.
    /// `child_window` distinguishes a secondary window (a folder
    /// opened while a primary runs — never touches the primary's
    /// session) from a fresh primary (nothing was running — owns
    /// the IPC socket and session from here on).
    SpawnDetached { child_window: bool },
}

/// Decides the launch behaviour (pure; the socket probe that
/// produces `primary_running` lives in `editor_ui::ipc`):
///
/// - child-window and self-spawned processes always run the GUI;
/// - a folder argument always opens a NEW window (child when a
///   primary is running, primary when none is);
/// - file arguments (or none) forward to the running primary when
///   one exists, else spawn a detached primary so the terminal
///   prompt returns immediately, Sublime-`subl` style.
pub fn launch_mode(
    files: &[PathBuf],
    is_child: bool,
    already_spawned: bool,
    primary_running: bool,
) -> LaunchMode {
    if is_child || already_spawned {
        return LaunchMode::RunGui;
    }
    if files.iter().any(|p| p.is_dir()) {
        return LaunchMode::SpawnDetached {
            child_window: primary_running,
        };
    }
    if primary_running {
        return LaunchMode::ForwardToPrimary;
    }
    LaunchMode::SpawnDetached {
        child_window: false,
    }
}

/// Resolve the per-user data directory: explicit override, else
/// `$RUSTEDIT_DATA_DIR`, else the platform Application Support /
/// config location (`~/Library/Application Support/Rustydit` on
/// macOS). Returns `None` when no home directory can be determined;
/// callers then run with defaults and no persistence.
pub fn resolve_data_dir(cli_override: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = cli_override
        && !dir.as_os_str().is_empty()
    {
        return Some(dir.to_path_buf());
    }
    if let Ok(dir) = std::env::var(DATA_DIR_ENV)
        && !dir.trim().is_empty()
    {
        return Some(PathBuf::from(dir));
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
    fn launch_mode_routes_files_folders_and_fresh_starts() {
        use std::path::PathBuf;
        let file = vec![PathBuf::from("a.rs")];
        // `launch_mode` stats the paths, so the "folder" must exist.
        let folder = vec![std::env::temp_dir()];
        let mixed = vec![std::env::temp_dir(), PathBuf::from("a.rs")];
        let none: Vec<PathBuf> = Vec::new();

        // Files go to the running window as tabs; bare `rustydit`
        // just focuses it.
        assert_eq!(
            launch_mode(&file, false, false, true),
            LaunchMode::ForwardToPrimary
        );
        assert_eq!(
            launch_mode(&none, false, false, true),
            LaunchMode::ForwardToPrimary
        );
        // Nothing running: detached primary, prompt returns at once.
        assert_eq!(
            launch_mode(&file, false, false, false),
            LaunchMode::SpawnDetached {
                child_window: false
            }
        );
        // A folder always opens a new window: child when a primary
        // runs, primary when none does. Mixed args ride along.
        assert_eq!(
            launch_mode(&folder, false, false, true),
            LaunchMode::SpawnDetached { child_window: true }
        );
        assert_eq!(
            launch_mode(&mixed, false, false, false),
            LaunchMode::SpawnDetached {
                child_window: false
            }
        );
        // Child windows and self-spawned processes run the GUI
        // directly, whatever was asked for.
        assert_eq!(launch_mode(&file, true, false, true), LaunchMode::RunGui);
        assert_eq!(launch_mode(&folder, false, true, true), LaunchMode::RunGui);
        assert_eq!(launch_mode(&none, true, true, false), LaunchMode::RunGui);
    }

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

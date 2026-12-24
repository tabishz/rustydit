//! Rustydit binary entry point (app shell).
//!
//! Flow: parse CLI args → resolve the data directory → load
//! settings and the recent-files seed → build
//! [`editor_ui::UiOptions`] → `editor_ui::run_with_options(...)`.
//!
//! Division of responsibilities (Phase 4): this shell owns CLI
//! parsing, `settings.json`, and the recent-files seed. Live
//! session persistence (open tabs, dirty contents, carets, split)
//! is owned by `editor-ui`, which writes `session.json` in the
//! data directory (debounced while running and on quit) and
//! restores it when no CLI file args are given. The shell
//! therefore no longer saves a pre-launch session snapshot or
//! runs an autosave thread — those would fight the UI's live
//! file. (`editor_app::Session`/`AutosaveHandle` remain as the
//! format/seeding helpers and for their tests.)

use editor_app::{CliArgs, Session, Settings, resolve_data_dir};
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let cli = match CliArgs::parse(args) {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("rustydit: {err}\n\n{}", editor_app::cli::usage());
            return ExitCode::from(2);
        }
    };
    if cli.help {
        println!("{}", editor_app::cli::usage());
        return ExitCode::SUCCESS;
    }
    if cli.version {
        println!("Rustydit {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    let data_dir = resolve_data_dir(cli.data_dir.as_deref());
    if let Some(dir) = &data_dir {
        editor_app::migrate_legacy_data_dir(dir);
    }
    let (settings, recent_files) = match &data_dir {
        Some(dir) => {
            let settings = Settings::load(dir);
            if cli.data_dir.is_some() || std::env::var_os(editor_app::DATA_DIR_ENV).is_some() {
                eprintln!(
                    "rustydit: theme={} font_size={} (data dir {})",
                    settings.theme,
                    settings.font_size,
                    dir.display()
                );
            }
            // Seed recents from the previous session file (the UI
            // owns writing it now; reading through the shell's
            // Session type picks up `recent_files` from either
            // the legacy or the live format).
            let mut session = Session::load(dir);
            for file in &cli.files {
                if file.is_dir() {
                    continue; // workspace root, not a recent file
                }
                warn_if_missing(file);
                session.record_open(file);
            }
            (settings, session.recent_files)
        }
        None => {
            eprintln!(
                "rustydit: no data directory available; running with defaults, no persistence"
            );
            (Settings::default(), Vec::new())
        }
    };

    let options = editor_ui::UiOptions {
        theme: settings.theme.clone(),
        font_size: settings.font_size,
        font_family: settings.font_family.clone(),
        tab_size: settings.tab_size,
        translate_tabs_to_spaces: settings.translate_tabs_to_spaces,
        detect_indentation: settings.detect_indentation,
        syntax_indent: settings.syntax_settings.clone(),
        show_whitespaces: settings.show_whitespaces,
        data_dir: data_dir.clone(),
        recent_files,
        // Cmd+N in an existing window spawns this process with
        // RUSTEDIT_CHILD_WINDOW=1: the UI then skips live-session
        // restore and never writes session.json, so two windows
        // cannot clobber one session file.
        child_window: std::env::var_os(editor_ui::CHILD_WINDOW_ENV).is_some(),
    };
    let result = editor_ui::run_with_options(cli.files.iter(), options);

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("rustydit: {err}");
            ExitCode::from(1)
        }
    }
}

/// A CLI-named path that does not exist yet is still a legitimate open
/// target (new file), so this only warns.
fn warn_if_missing(path: &Path) {
    if !path.exists() {
        eprintln!("rustydit: {} does not exist yet (new file)", path.display());
    }
}

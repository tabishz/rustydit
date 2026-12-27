//! Rustydit binary entry point (app shell).
//!
//! Flow: parse CLI args → resolve the data directory →
//! single-instance routing ([`editor_app::launch_mode`]: forward
//! files to the running primary window over its IPC socket, open
//! a folder in a new detached window process, or spawn a detached
//! primary when nothing is running — all returning the terminal
//! prompt immediately, Sublime-`subl` style) → load settings and
//! the recent-files seed → build [`editor_ui::UiOptions`] →
//! `editor_ui::run_with_options(...)`.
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

use editor_app::{CliArgs, LaunchMode, Session, Settings, launch_mode, resolve_data_dir};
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
    // Single-instance routing (see `launch_mode`): child windows
    // and processes this shell spawned detached run the GUI
    // directly; everyone else forwards files to the running
    // primary, spawns a detached new window for a folder, or
    // spawns a detached primary when nothing is running — each
    // returning the prompt immediately. Spawn failures fall
    // through to running the GUI in this process.
    let mut force_child_window = false;
    let is_child = std::env::var_os(editor_ui::CHILD_WINDOW_ENV).is_some();
    let already_spawned = std::env::var_os(editor_app::SPAWNED_ENV).is_some();
    // LaunchServices launches (Finder double-click, Dock, `open`)
    // run with launchd as parent and no terminal: the pending
    // document-open event is addressed to THIS process, so the
    // detached-spawn routing below must not run — exiting here
    // would drop the opened file (the detached copy inherits only
    // argv, which is empty). Such launches run the GUI in-process
    // and receive the document via `application:openFiles:`.
    // (Processes this shell spawned detached also end up parented
    // to launchd, but carry SPAWNED_ENV and skip routing anyway.)
    #[cfg(unix)]
    let launched_by_system = unsafe { libc::getppid() } == 1;
    #[cfg(not(unix))]
    let launched_by_system = false;
    if !is_child
        && !already_spawned
        && !launched_by_system
        && let Some(dir) = &data_dir
    {
        let primary_running = editor_ui::ipc::is_primary_running(dir);
        match launch_mode(&cli.files, false, false, primary_running) {
            LaunchMode::RunGui => {}
            LaunchMode::ForwardToPrimary => {
                let cwd = std::env::current_dir().unwrap_or_default();
                let paths = editor_ui::ipc::absolutize_paths(&cli.files, &cwd);
                if editor_ui::ipc::forward_paths(dir, &paths) {
                    return ExitCode::SUCCESS;
                }
                // The primary died between probe and send: fall
                // back to a detached primary window.
                match spawn_detached_window(&cli, false) {
                    Ok(_) => return ExitCode::SUCCESS,
                    Err(err) => {
                        eprintln!("rustydit: could not launch editor ({err}); opening here");
                    }
                }
            }
            LaunchMode::SpawnDetached { child_window } => {
                match spawn_detached_window(&cli, child_window) {
                    Ok(_) => return ExitCode::SUCCESS,
                    Err(err) => {
                        eprintln!("rustydit: could not launch window ({err}); opening here");
                        force_child_window = child_window;
                    }
                }
            }
        }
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
        sidebar_font_size: settings.sidebar_font_size,
        sidebar_font_family: settings.sidebar_font_family.clone(),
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
        child_window: force_child_window || std::env::var_os(editor_ui::CHILD_WINDOW_ENV).is_some(),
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

/// Spawns a detached editor window running this executable with
/// the CLI's files (and `--config-dir`, when given), marked
/// [`editor_app::SPAWNED_ENV`] so it runs the GUI directly instead
/// of forwarding again; `child_window` additionally sets
/// [`editor_ui::CHILD_WINDOW_ENV`] for a secondary window. The
/// child gets its own process group and null stdio: the terminal
/// prompt returns immediately (`subl` style) and closing the
/// terminal does not SIGHUP the editor. The caller does not wait;
/// the child is reparented to launchd, which reaps it.
fn spawn_detached_window(
    cli: &CliArgs,
    child_window: bool,
) -> std::io::Result<std::process::Child> {
    let exe = std::env::current_exe()?;
    let mut command = std::process::Command::new(exe);
    command.args(&cli.files);
    if let Some(dir) = &cli.data_dir {
        command.arg("--config-dir");
        command.arg(dir);
    }
    command.env(editor_app::SPAWNED_ENV, "1");
    if child_window {
        command.env(editor_ui::CHILD_WINDOW_ENV, "1");
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.spawn()
}

/// A CLI-named path that does not exist yet is still a legitimate open
/// target (new file), so this only warns.
fn warn_if_missing(path: &Path) {
    if !path.exists() {
        eprintln!("rustydit: {} does not exist yet (new file)", path.display());
    }
}

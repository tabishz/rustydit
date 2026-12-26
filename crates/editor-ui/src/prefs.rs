//! Preferences window state (pure logic; rendering and font
//! reloading live in `app.rs`).
//!
//! The panel has nine rows — Theme, Font family, Font size,
//! Sidebar font family, Sidebar font size, Tab size, Indentation,
//! Whitespace, Terminal command — navigated with Up/Down (or
//! Tab), changed with Left/Right (or Enter to cycle forward; on
//! the boolean rows Enter toggles). The focused font-size row's
//! `+`/`-` keys zoom that surface (editor vs sidebar). All setting
//! changes apply immediately and persist to `settings.json`. The
//! Terminal row is an action, not a setting: activating it
//! installs the `rustydit` terminal command (see
//! [`install_terminal_command`]).

/// Which preferences row is currently focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefRow {
    Theme,
    FontFamily,
    FontSize,
    /// Sidebar tree font family (independent of the editor font).
    SidebarFontFamily,
    /// Sidebar tree font size (independent of the editor size).
    SidebarFontSize,
    TabSize,
    Indentation,
    Whitespace,
    /// Action row (no setting behind it): activating it installs
    /// the `rustydit` terminal command.
    TerminalCommand,
}

impl PrefRow {
    /// All rows in display order.
    pub const ALL: [PrefRow; 9] = [
        PrefRow::Theme,
        PrefRow::FontFamily,
        PrefRow::FontSize,
        PrefRow::SidebarFontFamily,
        PrefRow::SidebarFontSize,
        PrefRow::TabSize,
        PrefRow::Indentation,
        PrefRow::Whitespace,
        PrefRow::TerminalCommand,
    ];

    /// Display label for the row.
    pub fn label(self) -> &'static str {
        match self {
            PrefRow::Theme => "Theme",
            PrefRow::FontFamily => "Font",
            PrefRow::FontSize => "Font size",
            PrefRow::SidebarFontFamily => "Sidebar font",
            PrefRow::SidebarFontSize => "Sidebar size",
            PrefRow::TabSize => "Tab size",
            PrefRow::Indentation => "Indent",
            PrefRow::Whitespace => "Whitespace",
            PrefRow::TerminalCommand => "Terminal",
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
    /// Index into the sidebar font family choices list (the same
    /// scanned list as the editor font).
    pub sidebar_font_index: usize,
}

impl PrefsState {
    pub fn new(theme_index: usize, font_index: usize, sidebar_font_index: usize) -> Self {
        PrefsState {
            row: PrefRow::Theme,
            theme_index,
            font_index,
            sidebar_font_index,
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
            PrefRow::SidebarFontFamily => {
                self.sidebar_font_index = Self::cycle(self.sidebar_font_index, delta, font_len)
            }
            PrefRow::FontSize
            | PrefRow::SidebarFontSize
            | PrefRow::TabSize
            | PrefRow::Indentation
            | PrefRow::Whitespace
            | PrefRow::TerminalCommand => {}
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

// ---------------------------------------------------------------------------
// Terminal command installation (`rustydit` on the user's PATH).
//
// Two pieces, both idempotent so the preferences action can run
// any number of times: a `rustydit` symlink in `~/.local/bin`
// pointing at the running executable, and a `~/.zshrc` line putting
// `~/.local/bin` on `PATH` — appended ONLY when no such line
// already exists (an existing PATH setup is left untouched).
// ---------------------------------------------------------------------------

/// File name of the terminal-command symlink inside `~/.local/bin`.
pub const TERMINAL_COMMAND_NAME: &str = "rustydit";
/// The `.zshrc` line ensured by [`zshrc_path_line_present`]'s
/// counterpart when missing.
pub const ZSHRC_PATH_LINE: &str = "export PATH=\"$HOME/.local/bin:$PATH\"";

/// What one [`install_terminal_command`] run did, for the
/// preferences row's status text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalInstallReport {
    /// The symlink was created by this run.
    pub symlink_created: bool,
    /// The symlink previously pointed at another path and was
    /// re-pointed by this run.
    pub symlink_replaced: bool,
    /// The `.zshrc` PATH line was appended by this run.
    pub zshrc_line_added: bool,
}

impl TerminalInstallReport {
    /// One-line outcome for display in the preferences panel.
    pub fn message(&self) -> String {
        let mut text = match (self.symlink_created, self.symlink_replaced) {
            (true, _) => "Installed `rustydit` in ~/.local/bin".to_string(),
            (_, true) => "Updated `rustydit` in ~/.local/bin".to_string(),
            _ => "`rustydit` already in ~/.local/bin".to_string(),
        };
        if self.zshrc_line_added {
            text.push_str("; added ~/.local/bin to PATH in ~/.zshrc (restart terminal)");
        } else {
            text.push_str("; ~/.zshrc PATH already set");
        }
        text
    }
}

/// Whether `contents` (a `.zshrc` body) already puts `.local/bin`
/// on `PATH`. Commented lines do not count.
pub fn zshrc_path_line_present(contents: &str) -> bool {
    contents.lines().any(|line| {
        !line.trim_start().starts_with('#') && line.contains(".local/bin") && line.contains("PATH")
    })
}

/// Appends [`ZSHRC_PATH_LINE`] to `zshrc` when no PATH-for-.local/bin
/// line exists yet; creates the file when missing. Returns whether
/// the line was added. Existing content is never rewritten — the
/// line is appended (with a separating newline first when needed).
pub fn ensure_zshrc_path_line(zshrc: &std::path::Path) -> Result<bool, String> {
    use std::io::Write;
    let contents = match std::fs::read_to_string(zshrc) {
        Ok(contents) => contents,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("could not read {}: {e}", zshrc.display())),
    };
    if zshrc_path_line_present(&contents) {
        return Ok(false);
    }
    let prefix = if contents.is_empty() || contents.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(zshrc)
        .map_err(|e| format!("could not open {}: {e}", zshrc.display()))?;
    file.write_all(format!("{prefix}{ZSHRC_PATH_LINE}\n").as_bytes())
        .map_err(|e| format!("could not write {}: {e}", zshrc.display()))?;
    Ok(true)
}

/// Whether `link` already symlinks (string- or canonical-equal)
/// to `exe`.
fn symlink_points_at(link: &std::path::Path, exe: &std::path::Path) -> bool {
    let Ok(target) = std::fs::read_link(link) else {
        return false;
    };
    target == exe
        || (std::fs::canonicalize(&target).ok().is_some()
            && std::fs::canonicalize(&target).ok() == std::fs::canonicalize(exe).ok())
}

/// Ensures `link` is a symlink to `exe`: created when absent,
/// re-pointed when it links elsewhere, left alone when already
/// correct. A non-symlink file at `link` is an error — user files
/// are never clobbered. Returns `(created, replaced)`.
#[cfg(unix)]
fn ensure_terminal_symlink(
    link: &std::path::Path,
    exe: &std::path::Path,
) -> Result<(bool, bool), String> {
    if symlink_points_at(link, exe) {
        return Ok((false, false));
    }
    if std::fs::symlink_metadata(link).is_ok() {
        // Something exists but does not point at exe.
        if std::fs::read_link(link).is_err() {
            return Err(format!(
                "{} exists and is not a symlink; not overwriting it",
                link.display()
            ));
        }
        std::fs::remove_file(link)
            .map_err(|e| format!("could not replace {}: {e}", link.display()))?;
        std::os::unix::fs::symlink(exe, link)
            .map_err(|e| format!("could not create {}: {e}", link.display()))?;
        return Ok((false, true));
    }
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    std::os::unix::fs::symlink(exe, link)
        .map_err(|e| format!("could not create {}: {e}", link.display()))?;
    Ok((true, false))
}

/// Short status for the preferences Terminal row: whether the
/// `rustydit` symlink already points at `exe`.
pub fn terminal_command_status(home: &std::path::Path, exe: &std::path::Path) -> String {
    let link = home.join(".local/bin").join(TERMINAL_COMMAND_NAME);
    if symlink_points_at(&link, exe) {
        "Installed: `rustydit`".to_string()
    } else {
        "Press Enter to install `rustydit`".to_string()
    }
}

/// Installs the terminal command for `home` pointing at `exe`:
/// the `~/.local/bin/rustydit` symlink plus the guarded `.zshrc`
/// PATH line. Idempotent — running it again reports no changes.
#[cfg(unix)]
pub fn install_terminal_command(
    home: &std::path::Path,
    exe: &std::path::Path,
) -> Result<TerminalInstallReport, String> {
    let link = home.join(".local/bin").join(TERMINAL_COMMAND_NAME);
    let (symlink_created, symlink_replaced) = ensure_terminal_symlink(&link, exe)?;
    let zshrc_line_added = ensure_zshrc_path_line(&home.join(".zshrc"))?;
    Ok(TerminalInstallReport {
        symlink_created,
        symlink_replaced,
        zshrc_line_added,
    })
}

#[cfg(not(unix))]
pub fn install_terminal_command(
    _home: &std::path::Path,
    _exe: &std::path::Path,
) -> Result<TerminalInstallReport, String> {
    Err("terminal command installation needs a Unix symlink".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_navigation_wraps() {
        let mut prefs = PrefsState::new(0, 0, 0);
        assert_eq!(prefs.row, PrefRow::Theme);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::FontFamily);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::FontSize);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::SidebarFontFamily);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::SidebarFontSize);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::TabSize);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::Indentation);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::Whitespace);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::TerminalCommand);
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::Theme, "wraps past the bottom");
        prefs.move_row(false);
        assert_eq!(
            prefs.row,
            PrefRow::TerminalCommand,
            "wraps past the top to the last row"
        );
    }

    #[test]
    fn cycling_wraps_and_ignores_empty_lists() {
        assert_eq!(PrefsState::cycle(0, -1, 3), 2);
        assert_eq!(PrefsState::cycle(2, 1, 3), 0);
        assert_eq!(PrefsState::cycle(5, 1, 0), 0, "empty list stays at 0");
        let mut prefs = PrefsState::new(0, 1, 0);
        prefs.cycle_focused(-1, 4, 3);
        assert_eq!(prefs.theme_index, 3);
        prefs.move_row(true);
        prefs.cycle_focused(1, 4, 3);
        assert_eq!(prefs.font_index, 2);
        prefs.move_row(true);
        prefs.cycle_focused(1, 4, 3);
        assert_eq!(prefs.font_index, 2, "font-size row does not cycle lists");
        // Sidebar font cycles its own index; its size row does not.
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::SidebarFontFamily);
        prefs.cycle_focused(-1, 4, 3);
        assert_eq!(prefs.sidebar_font_index, 2);
        assert_eq!(prefs.font_index, 2, "editor font index untouched");
        prefs.move_row(true);
        assert_eq!(prefs.row, PrefRow::SidebarFontSize);
        prefs.cycle_focused(1, 4, 3);
        assert_eq!(
            prefs.sidebar_font_index, 2,
            "sidebar-size row does not cycle lists"
        );
        // Tab size / Indentation rows also leave list indices alone.
        prefs.move_row(true);
        prefs.cycle_focused(1, 4, 3);
        assert_eq!(prefs.font_index, 2);
        prefs.move_row(true);
        prefs.cycle_focused(-1, 4, 3);
        assert_eq!(prefs.theme_index, 3);
    }

    #[test]
    fn zshrc_path_line_detection() {
        assert!(zshrc_path_line_present(
            "export PATH=\"/Users/x/.local/bin:$PATH\"\n"
        ));
        assert!(zshrc_path_line_present(
            "export PATH=\"$HOME/.local/bin:$PATH\"\n"
        ));
        assert!(!zshrc_path_line_present(
            "export PATH=\"/opt/homebrew/bin:$PATH\"\n"
        ));
        assert!(!zshrc_path_line_present(
            "# export PATH=\"$HOME/.local/bin:$PATH\"\n"
        ));
        assert!(!zshrc_path_line_present(""));
    }

    #[cfg(unix)]
    fn temp_home(tag: &str) -> std::path::PathBuf {
        let home =
            std::env::temp_dir().join(format!("rustydit-prefs-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    #[cfg(unix)]
    #[test]
    fn install_creates_symlink_and_zshrc_line_once() {
        let home = temp_home("fresh");
        let exe = home.join("Rustydit");
        std::fs::write(&exe, b"fake-binary").unwrap();
        assert_eq!(
            terminal_command_status(&home, &exe),
            "Press Enter to install `rustydit`"
        );

        let report = install_terminal_command(&home, &exe).unwrap();
        assert!(report.symlink_created && !report.symlink_replaced && report.zshrc_line_added);
        let link = home.join(".local/bin").join("rustydit");
        assert_eq!(std::fs::read_link(&link).unwrap(), exe);
        let zshrc = std::fs::read_to_string(home.join(".zshrc")).unwrap();
        assert_eq!(zshrc.matches(ZSHRC_PATH_LINE).count(), 1);
        assert_eq!(
            terminal_command_status(&home, &exe),
            "Installed: `rustydit`"
        );

        // Second run: fully idempotent, .zshrc untouched.
        let report = install_terminal_command(&home, &exe).unwrap();
        assert!(!report.symlink_created && !report.symlink_replaced && !report.zshrc_line_added);
        assert_eq!(std::fs::read_to_string(home.join(".zshrc")).unwrap(), zshrc);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn install_respects_existing_zshrc_and_refuses_regular_file() {
        let home = temp_home("existing");
        let exe = home.join("Rustydit");
        std::fs::write(&exe, b"fake-binary").unwrap();
        // Pre-existing PATH setup: no line appended, content intact.
        let original = "export PATH=\"/Users/x/.local/bin:$PATH\"\n# mine\n";
        std::fs::write(home.join(".zshrc"), original).unwrap();
        let report = install_terminal_command(&home, &exe).unwrap();
        assert!(!report.zshrc_line_added);
        assert_eq!(
            std::fs::read_to_string(home.join(".zshrc")).unwrap(),
            original
        );

        // A stale symlink to elsewhere gets re-pointed.
        let other = home.join("other-bin");
        std::fs::write(&other, b"old").unwrap();
        let link = home.join(".local/bin").join("rustydit");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        let report = install_terminal_command(&home, &exe).unwrap();
        assert!(report.symlink_replaced);
        assert_eq!(std::fs::read_link(&link).unwrap(), exe);

        // A regular file at the link path is refused, never clobbered.
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, b"keep me").unwrap();
        assert!(install_terminal_command(&home, &exe).is_err());
        assert_eq!(std::fs::read(&link).unwrap(), b"keep me");
        std::fs::remove_dir_all(&home).unwrap();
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

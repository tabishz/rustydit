//! The single command registry behind the Command Palette
//! (`Cmd+Shift+P`): every dispatchable editor action is one entry
//! here (id + display name + [`CommandAction`]), and `app.rs`
//! executes the action through one exhaustive `dispatch_command`.
//! Key bindings and the palette share the same actions, so a
//! command is listed only when App can actually dispatch it.

/// A dispatchable editor action. App's dispatch match is exhaustive
/// over this enum (no wildcard), so adding a variant without a
/// handler is a compile error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandAction {
    /// Open a new untitled tab (`Cmd+T`).
    NewTab,
    /// Spawn a new editor window as a separate process (`Cmd+N`).
    NewWindow,
    /// Open a file via the native picker (`Cmd+O`).
    OpenFile,
    /// Open a folder as the workspace via the native picker;
    /// shows the sidebar file tree for it.
    OpenFolder,
    /// Save the active tab (`Cmd+S`).
    Save,
    /// Save the active tab under a new path, via a save dialog
    /// (`Cmd+Shift+S`).
    SaveAs,
    /// Save every dirty tab (untitled tabs prompt for a path).
    SaveAll,
    /// Open the language picker for the active tab.
    SelectLanguage,
    /// Open the theme picker (applies live and persists the
    /// choice to `settings.json`).
    SelectTheme,
    /// Close the active tab (`Cmd+W`).
    CloseTab,
    /// Open the find bar (`Cmd+F`).
    Find,
    /// Open find & replace (`Cmd+Alt+F`).
    FindReplace,
    /// Go to the next find match (Enter in the find bar).
    FindNext,
    /// Go to the previous find match (Shift+Enter in the find bar).
    FindPrevious,
    /// Open Find in Files (`Cmd+Shift+F`).
    FindInFiles,
    /// Open Find in Files with the replace field focused
    /// (palette "Replace in Files").
    ReplaceInFiles,
    /// Add the next occurrence of the primary selection (`Cmd+D`).
    AddNextOccurrence,
    /// Skip the next occurrence (`Cmd+K, Cmd+D`).
    SkipOccurrence,
    /// Split selections into one per line (`Cmd+Shift+L`).
    SplitIntoLines,
    /// Duplicate the touched lines (`Cmd+Shift+D`).
    DuplicateLine,
    /// Move touched lines up (`Alt+Up`).
    MoveLineUp,
    /// Move touched lines down (`Alt+Down`).
    MoveLineDown,
    /// Sort touched lines ascending.
    SortAscending,
    /// Reindent the selection (or whole buffer) using bracket
    /// depth (brace languages) or `:` blocks (Python).
    Reindent,
    /// Toggle folding of the range at the caret.
    ToggleFold,
    /// Fold every foldable range in the active buffer.
    FoldAll,
    /// Unfold every range in the active buffer.
    UnfoldAll,
    /// Toggle soft word wrap in all panes.
    ToggleWordWrap,
    /// Convert all line endings in the active buffer to LF.
    ConvertToLf,
    /// Convert all line endings in the active buffer to CRLF.
    ConvertToCrlf,
    /// Pick two files and compare them side-by-side with
    /// line-level diff shading.
    CompareFiles,
    /// Sort touched lines descending.
    SortDescending,
    /// Uppercase the selections.
    UpperCase,
    /// Lowercase the selections.
    LowerCase,
    /// Title-case the selections.
    TitleCase,
    /// Snake-case the selections.
    SnakeCase,
    /// Camel-case the selections.
    CamelCase,
    /// Kebab-case the selections.
    KebabCase,
    /// Toggle line/block comments (`Cmd+/`).
    ToggleComment,
    /// Undo (`Cmd+Z`).
    Undo,
    /// Redo (`Cmd+Shift+Z`).
    Redo,
    /// Select the whole buffer (`Cmd+A`).
    SelectAll,
    /// Open Goto Anything (`Cmd+P`).
    GotoAnything,
    /// Open Goto Anything at the line prompt (`Ctrl+G` / `Cmd+G`).
    GotoLine,
    /// Open Goto Anything at the symbol prompt (`Cmd+R`).
    GotoSymbol,
    /// Open Goto Anything at the symbol prompt, project-wide
    /// (`Ctrl+Shift+R`): `@` backed by the background index.
    GotoSymbolInProject,
    /// Jump to the definition of the word at the caret (`F12`).
    GotoDefinition,
    /// List whole-word references to the word at the caret
    /// (`Shift+F12`).
    GotoReference,
    /// Prettify JSON in the active buffer (or selection).
    PrettifyJson,
    /// Toggle the sidebar file tree (`Cmd+K, Cmd+B`).
    ToggleSidebar,
    /// Toggle the vertical split pane (`Cmd+Alt+Backslash`).
    ToggleSplit,
    /// Split the focused pane right, duplicating its tab.
    SplitPaneRight,
    /// Split the focused pane down, duplicating its tab.
    SplitPaneDown,
    /// Close the focused pane (no-op when it is the only pane).
    ClosePane,
    /// Open the snippet picker to insert a snippet at the caret.
    InsertSnippet,
    /// Start recording a macro (`Cmd+Shift+M` toggles too).
    RecordMacro,
    /// Stop recording the current macro (persists it).
    StopRecording,
    /// Play back the last recorded macro.
    PlayMacro,
    /// Toggle Distraction-Free (Zen) mode (`Shift+F11`).
    ToggleDistractionFree,
    /// Toggle spell checking for all open buffers.
    ToggleSpellcheck,
    /// Fix the misspelling at (or after) the caret with the best
    /// dictionary suggestion.
    FixSpelling,
    /// Toggle the embedded-Python console panel (Phase 5). Always
    /// registered so the palette lists it; without the `python`
    /// feature it only shows a "not compiled in" notice.
    PythonConsole,
    /// Open the preferences panel (`Cmd+,`): theme, font family,
    /// and font size; changes apply live and persist.
    Preferences,
    /// Increase the font size by one point (`Cmd++`).
    ZoomIn,
    /// Decrease the font size by one point (`Cmd+-`).
    ZoomOut,
    /// Reset the font size to the startup value (`Cmd+0`).
    ZoomReset,
    /// Toggle whitespace markers (spaces, tabs, line endings).
    ToggleWhitespace,
    /// Join the lines touched by each selection (`Cmd+J`).
    JoinLines,
    /// Delete the lines touched by each selection
    /// (`Cmd+Shift+K`).
    DeleteLine,
    /// Insert a line below the touched lines (`Cmd+Shift+Enter`).
    InsertLineBelow,
    /// Insert a line above the touched lines (`Ctrl+Shift+Enter`).
    InsertLineAbove,
    /// Add a cursor on the line above the primary selection
    /// (`Cmd+Alt+Up`).
    AddCursorAbove,
    /// Add a cursor on the line below the primary selection
    /// (`Cmd+Alt+Down`).
    AddCursorBelow,
    /// Select the lines touched by each selection (`Cmd+L`).
    SelectLine,
    /// Activate the next tab (`Ctrl+Tab`).
    NextTab,
    /// Activate the previous tab (`Ctrl+Shift+Tab`).
    PrevTab,
}

/// One palette entry: a stable id, its display name, and the action
/// App dispatches when it is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    /// Stable machine-readable id (e.g. `"editor.save"`).
    pub id: &'static str,
    /// Human-readable palette name.
    pub name: &'static str,
    /// The action App executes for this entry.
    pub action: CommandAction,
}

/// Every command the palette can dispatch. Commands that cannot be
/// dispatched yet are deliberately absent.
pub const COMMANDS: &[Command] = &[
    Command {
        id: "editor.new_tab",
        name: "New Tab",
        action: CommandAction::NewTab,
    },
    Command {
        id: "editor.new_window",
        name: "New Window",
        action: CommandAction::NewWindow,
    },
    Command {
        id: "editor.open_file",
        name: "Open File...",
        action: CommandAction::OpenFile,
    },
    Command {
        id: "editor.open_folder",
        name: "Open Folder...",
        action: CommandAction::OpenFolder,
    },
    Command {
        id: "editor.save",
        name: "Save",
        action: CommandAction::Save,
    },
    Command {
        id: "editor.save_as",
        name: "Save As...",
        action: CommandAction::SaveAs,
    },
    Command {
        id: "editor.save_all",
        name: "Save All",
        action: CommandAction::SaveAll,
    },
    Command {
        id: "editor.select_language",
        name: "Select Language...",
        action: CommandAction::SelectLanguage,
    },
    Command {
        id: "editor.select_theme",
        name: "Select Theme...",
        action: CommandAction::SelectTheme,
    },
    Command {
        id: "editor.close_tab",
        name: "Close Tab",
        action: CommandAction::CloseTab,
    },
    Command {
        id: "editor.find",
        name: "Find",
        action: CommandAction::Find,
    },
    Command {
        id: "editor.find_replace",
        name: "Find and Replace",
        action: CommandAction::FindReplace,
    },
    Command {
        id: "editor.find_next",
        name: "Find Next",
        action: CommandAction::FindNext,
    },
    Command {
        id: "editor.find_previous",
        name: "Find Previous",
        action: CommandAction::FindPrevious,
    },
    Command {
        id: "editor.find_in_files",
        name: "Find in Files",
        action: CommandAction::FindInFiles,
    },
    Command {
        id: "editor.replace_in_files",
        name: "Replace in Files",
        action: CommandAction::ReplaceInFiles,
    },
    Command {
        id: "editor.add_next_occurrence",
        name: "Add Next Occurrence",
        action: CommandAction::AddNextOccurrence,
    },
    Command {
        id: "editor.select_all_occurrences",
        name: "Select All Occurrences",
        action: CommandAction::AddNextOccurrence,
    },
    Command {
        id: "editor.skip_occurrence",
        name: "Skip Occurrence",
        action: CommandAction::SkipOccurrence,
    },
    Command {
        id: "editor.split_into_lines",
        name: "Split Selection into Lines",
        action: CommandAction::SplitIntoLines,
    },
    Command {
        id: "editor.duplicate_line",
        name: "Duplicate Line",
        action: CommandAction::DuplicateLine,
    },
    Command {
        id: "editor.move_line_up",
        name: "Move Line Up",
        action: CommandAction::MoveLineUp,
    },
    Command {
        id: "editor.move_line_down",
        name: "Move Line Down",
        action: CommandAction::MoveLineDown,
    },
    Command {
        id: "editor.sort_ascending",
        name: "Sort Lines Ascending",
        action: CommandAction::SortAscending,
    },
    Command {
        id: "editor.reindent",
        name: "Reindent",
        action: CommandAction::Reindent,
    },
    Command {
        id: "editor.toggle_fold",
        name: "Toggle Fold",
        action: CommandAction::ToggleFold,
    },
    Command {
        id: "editor.fold_all",
        name: "Fold All",
        action: CommandAction::FoldAll,
    },
    Command {
        id: "editor.unfold_all",
        name: "Unfold All",
        action: CommandAction::UnfoldAll,
    },
    Command {
        id: "editor.toggle_word_wrap",
        name: "Toggle Word Wrap",
        action: CommandAction::ToggleWordWrap,
    },
    Command {
        id: "editor.convert_to_lf",
        name: "Convert Line Endings to LF",
        action: CommandAction::ConvertToLf,
    },
    Command {
        id: "editor.convert_to_crlf",
        name: "Convert Line Endings to CRLF",
        action: CommandAction::ConvertToCrlf,
    },
    Command {
        id: "editor.compare_files",
        name: "Compare Two Files...",
        action: CommandAction::CompareFiles,
    },
    Command {
        id: "editor.sort_descending",
        name: "Sort Lines Descending",
        action: CommandAction::SortDescending,
    },
    Command {
        id: "editor.upper_case",
        name: "Transform to Upper Case",
        action: CommandAction::UpperCase,
    },
    Command {
        id: "editor.lower_case",
        name: "Transform to Lower Case",
        action: CommandAction::LowerCase,
    },
    Command {
        id: "editor.title_case",
        name: "Transform to Title Case",
        action: CommandAction::TitleCase,
    },
    Command {
        id: "editor.snake_case",
        name: "Transform to Snake Case",
        action: CommandAction::SnakeCase,
    },
    Command {
        id: "editor.camel_case",
        name: "Transform to Camel Case",
        action: CommandAction::CamelCase,
    },
    Command {
        id: "editor.kebab_case",
        name: "Transform to Kebab Case",
        action: CommandAction::KebabCase,
    },
    Command {
        id: "editor.toggle_comment",
        name: "Toggle Comment",
        action: CommandAction::ToggleComment,
    },
    Command {
        id: "editor.undo",
        name: "Undo",
        action: CommandAction::Undo,
    },
    Command {
        id: "editor.redo",
        name: "Redo",
        action: CommandAction::Redo,
    },
    Command {
        id: "editor.select_all",
        name: "Select All",
        action: CommandAction::SelectAll,
    },
    Command {
        id: "editor.goto_anything",
        name: "Goto Anything",
        action: CommandAction::GotoAnything,
    },
    Command {
        id: "editor.goto_line",
        name: "Goto Line",
        action: CommandAction::GotoLine,
    },
    Command {
        id: "editor.goto_symbol",
        name: "Goto Symbol in File",
        action: CommandAction::GotoSymbol,
    },
    Command {
        id: "editor.goto_symbol_in_project",
        name: "Goto Symbol in Project",
        action: CommandAction::GotoSymbolInProject,
    },
    Command {
        id: "editor.goto_definition",
        name: "Goto Definition",
        action: CommandAction::GotoDefinition,
    },
    Command {
        id: "editor.goto_reference",
        name: "Goto References",
        action: CommandAction::GotoReference,
    },
    Command {
        id: "editor.prettify_json",
        name: "Prettify JSON",
        action: CommandAction::PrettifyJson,
    },
    Command {
        id: "editor.toggle_sidebar",
        name: "Toggle Sidebar",
        action: CommandAction::ToggleSidebar,
    },
    Command {
        id: "editor.toggle_split",
        name: "Toggle Split Editor",
        action: CommandAction::ToggleSplit,
    },
    Command {
        id: "editor.split_pane_right",
        name: "Split Pane Right",
        action: CommandAction::SplitPaneRight,
    },
    Command {
        id: "editor.split_pane_down",
        name: "Split Pane Down",
        action: CommandAction::SplitPaneDown,
    },
    Command {
        id: "editor.close_pane",
        name: "Close Pane",
        action: CommandAction::ClosePane,
    },
    Command {
        id: "editor.insert_snippet",
        name: "Insert Snippet...",
        action: CommandAction::InsertSnippet,
    },
    Command {
        id: "editor.record_macro",
        name: "Record Macro",
        action: CommandAction::RecordMacro,
    },
    Command {
        id: "editor.stop_recording",
        name: "Stop Recording",
        action: CommandAction::StopRecording,
    },
    Command {
        id: "editor.play_macro",
        name: "Play Macro",
        action: CommandAction::PlayMacro,
    },
    Command {
        id: "editor.toggle_distraction_free",
        name: "Toggle Distraction Free",
        action: CommandAction::ToggleDistractionFree,
    },
    Command {
        id: "editor.toggle_spellcheck",
        name: "Toggle Spellcheck",
        action: CommandAction::ToggleSpellcheck,
    },
    Command {
        id: "editor.fix_spelling",
        name: "Fix Spelling",
        action: CommandAction::FixSpelling,
    },
    Command {
        id: "editor.python_console",
        name: "Python Console",
        action: CommandAction::PythonConsole,
    },
    Command {
        id: "editor.preferences",
        name: "Preferences: Settings",
        action: CommandAction::Preferences,
    },
    Command {
        id: "editor.zoom_in",
        name: "Zoom In",
        action: CommandAction::ZoomIn,
    },
    Command {
        id: "editor.zoom_out",
        name: "Zoom Out",
        action: CommandAction::ZoomOut,
    },
    Command {
        id: "editor.zoom_reset",
        name: "Zoom Reset",
        action: CommandAction::ZoomReset,
    },
    Command {
        id: "editor.toggle_whitespace",
        name: "Toggle Whitespace",
        action: CommandAction::ToggleWhitespace,
    },
    Command {
        id: "editor.join_lines",
        name: "Join Lines",
        action: CommandAction::JoinLines,
    },
    Command {
        id: "editor.delete_line",
        name: "Delete Line",
        action: CommandAction::DeleteLine,
    },
    Command {
        id: "editor.insert_line_below",
        name: "Insert Line Below",
        action: CommandAction::InsertLineBelow,
    },
    Command {
        id: "editor.insert_line_above",
        name: "Insert Line Above",
        action: CommandAction::InsertLineAbove,
    },
    Command {
        id: "editor.add_cursor_above",
        name: "Add Cursor Above",
        action: CommandAction::AddCursorAbove,
    },
    Command {
        id: "editor.add_cursor_below",
        name: "Add Cursor Below",
        action: CommandAction::AddCursorBelow,
    },
    Command {
        id: "editor.select_line",
        name: "Select Line",
        action: CommandAction::SelectLine,
    },
    Command {
        id: "editor.next_tab",
        name: "Next Tab",
        action: CommandAction::NextTab,
    },
    Command {
        id: "editor.prev_tab",
        name: "Previous Tab",
        action: CommandAction::PrevTab,
    },
];

/// All palette commands, in registry order.
pub fn commands() -> &'static [Command] {
    COMMANDS
}

/// Looks a command up by its stable id.
pub fn command_by_id(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

/// Fuzzy-filters the registry by `query` (empty query = registry
/// order). Ranking is nucleo-matcher over command names, best
/// first; App turns the result into palette items.
pub fn filter_commands(query: &str) -> Vec<&'static Command> {
    let names: Vec<String> = COMMANDS.iter().map(|c| c.name.to_string()).collect();
    crate::goto::fuzzy_rank(&names, query)
        .into_iter()
        .map(|i| &COMMANDS[i])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn registry_ids_and_names_are_unique_and_nonempty() {
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for cmd in COMMANDS {
            assert!(!cmd.id.is_empty() && !cmd.name.is_empty());
            assert!(ids.insert(cmd.id), "duplicate id {}", cmd.id);
            assert!(names.insert(cmd.name), "duplicate name {}", cmd.name);
            assert_eq!(command_by_id(cmd.id), Some(cmd));
        }
    }

    #[test]
    fn every_required_action_is_registered() {
        // The Phase-2 seeded set from the task: each action must be
        // reachable from the palette (dispatch itself is exhaustive
        // in app.rs, so registration + exhaustiveness = dispatchable).
        let required = [
            CommandAction::Save,
            CommandAction::CloseTab,
            CommandAction::Find,
            CommandAction::FindNext,
            CommandAction::FindPrevious,
            CommandAction::FindInFiles,
            CommandAction::ReplaceInFiles,
            CommandAction::AddNextOccurrence,
            CommandAction::DuplicateLine,
            CommandAction::SortAscending,
            CommandAction::SortDescending,
            CommandAction::UpperCase,
            CommandAction::LowerCase,
            CommandAction::TitleCase,
            CommandAction::SnakeCase,
            CommandAction::CamelCase,
            CommandAction::KebabCase,
            CommandAction::ToggleComment,
            CommandAction::Undo,
            CommandAction::Redo,
            CommandAction::GotoAnything,
            CommandAction::GotoSymbolInProject,
            CommandAction::GotoDefinition,
            CommandAction::GotoReference,
            CommandAction::PrettifyJson,
            CommandAction::ToggleSidebar,
            CommandAction::ToggleSplit,
        ];
        for action in required {
            assert!(
                COMMANDS.iter().any(|c| c.action == action),
                "no registry entry for {action:?}"
            );
        }
    }

    #[test]
    fn new_tab_window_save_as_and_select_language_are_registered() {
        for (id, name, action) in [
            ("editor.new_tab", "New Tab", CommandAction::NewTab),
            ("editor.new_window", "New Window", CommandAction::NewWindow),
            ("editor.open_file", "Open File...", CommandAction::OpenFile),
            (
                "editor.open_folder",
                "Open Folder...",
                CommandAction::OpenFolder,
            ),
            ("editor.save_as", "Save As...", CommandAction::SaveAs),
            (
                "editor.select_language",
                "Select Language...",
                CommandAction::SelectLanguage,
            ),
        ] {
            let cmd = command_by_id(id).expect("command registered");
            assert_eq!(cmd.name, name);
            assert_eq!(cmd.action, action);
            assert!(
                COMMANDS.iter().any(|c| c.action == action),
                "no registry entry for {action:?}"
            );
        }
    }

    #[test]
    fn filter_is_fuzzy_and_empty_query_keeps_order() {
        assert_eq!(filter_commands("").len(), COMMANDS.len());
        let hits = filter_commands("dup line");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].action, CommandAction::DuplicateLine);
        let hits = filter_commands("goto sym");
        assert_eq!(hits[0].action, CommandAction::GotoSymbol);
        assert!(filter_commands("zzzzqqqq").is_empty());
    }
}

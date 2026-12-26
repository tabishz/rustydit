# Rustydit

A fast, Sublime-inspired text editor in Rust for macOS (Apple Silicon):
winit + wgpu rendering, ropey buffer, tree-sitter highlighting.
MIT-licensed; prebuilt DMGs are on the
[Releases page](https://github.com/tabishz/rustydit/releases).

## Features

- **Editing** — tabs (preview on sidebar click, permanent on double-click,
  middle-click closes), dirty-close prompts, multi-cursor
  (`Cmd+D`, `Cmd+K Cmd+D`, `Cmd+Shift+L`), auto-close/auto-indent,
  indent guides + Reindent, code folding, word wrap, LF↔CRLF conversion,
  right-click context menu, Zen mode, Option-drag column selection.
- **Navigation & search** — Goto Anything (`Cmd+P`, `@` symbols, `:` line),
  Goto line/symbol, definition/references (`F12`), hover definitions,
  find & replace, Find in Files (any folder, include/exclude globs),
  command palette, Compare Two Files.
- **Syntax highlighting** — 23 languages (Rust, TypeScript/TSX, JavaScript,
  Python, JSON, Markdown, C/C++, Go, HTML, CSS, YAML, TOML, Bash/Zsh, SQL,
  PHP, Java, C#, Lua, Groovy, PowerShell, INI).
- **Sidebar & workspace** — collapsible file tree (starts collapsed) with
  **Material icons** for files and folders, resizable (state persists),
  minimap, equal-share grid splits (same file in several panes allowed),
  git status markers and branch switching in the status bar.
- **Terminal command** — install from Preferences (`Cmd+,` → Terminal row).
  `rustydit file.txt` opens a tab in the running window and returns
  immediately; `rustydit ~/dev/` opens a new window; bare `rustydit`
  focuses the running window.
- **Customisation** — themes (Dracula default, Mars Peacock, GitHub Dark,
  Andromeda, dark/light/auto, plus custom schemes), separate **editor and
  sidebar fonts/sizes**, `keybindings.json` remapping, snippets, macros,
  spell checking (bring your own hunspell dictionary), hot-exit session
  restore, native macOS menus.

## Install

Download `Rustydit.dmg` from
[Releases](https://github.com/tabishz/rustydit/releases), drag the app to
Applications. Requires macOS 14+ on Apple Silicon. Builds are ad-hoc
signed, not notarized: right-click → **Open** on first launch (or
`xattr -dr com.apple.quarantine /Applications/Rustydit.app`).

Then open Preferences (`Cmd+,`), go to the **Terminal** row, and press
Enter to put a `rustydit` command on your PATH.

## Build & run

Requires Rust 1.101+ and `codesign` (Xcode CLT) for bundling.

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo run -p editor-app -- [FILE]...

scripts/bundle-app.sh        # release build -> target/Rustydit.app
scripts/make-dmg.sh          # + target/Rustydit.dmg (SKIP_BUILD=1 reuses .app)
```

CLI: `Rustydit [OPTIONS] [FILE]...` — files open as tabs (a missing file
opens as a new-file target), a directory sets the workspace root,
`--config-dir <DIR>` overrides the data directory, `-h/-V` print
help/version. With an instance already running, files are forwarded to
it as tabs instead of opening a new window. Everything after `--` is a
file path.

## Configuration

Data lives in `~/Library/Application Support/Rustydit/` (override with
`--config-dir` or `$RUSTEDIT_DATA_DIR`). Invalid settings fall back to
defaults; edits to `settings.json` apply on next launch, while
Preferences (`Cmd+,`) changes apply live.

`settings.json` keys: `theme`, `font_size`/`font_family` (editor),
`sidebar_font_size`/`sidebar_font_family` (tree; absent = follow editor),
`tab_size`, `translate_tabs_to_spaces`, `detect_indentation`, and
per-language `syntax_settings` overrides, e.g.
`{"language": "python", "tab_size": 4}`. Font sizes must be 6–72.
The font pickers list monospace/code families.

**Themes** — bundled: `dracula` (default), `mars-peacock`, `github`,
`andromeda`, plus `dark`/`light`/`auto`. Drop a Sublime
`.tmTheme`/`.sublime-color-scheme` (or flat `.json`) into
`<data dir>/themes/` to add it by file stem; project themes can live in
`<workspace>/.editor/themes/`. Malformed themes fall back to Dracula.

**Key bindings** — `<data dir>/keybindings.json`, an array of
`{"keys": "cmd+shift+f", "command": "editor.find_in_files"}` (command ids
are the palette registry's). Invalid entries are skipped; plain typing
keys can't be bound.

**Snippets** — JSON files in `<data dir>/snippets/` or
`<workspace>/.editor/snippets/` (`{name, trigger, body}`):
type the trigger, press Tab; `$1`–`$9` are tab-stop fields, `$0` the
final caret.

**Macros** — Record/Stop/Play Macro in the palette (`Cmd+Shift+M`
toggles); the last macro persists to `macro.json`.

**Spell checking** — palette **Toggle Spellcheck**; needs a hunspell
`.dic` in `<data dir>/dict/`, `/usr/share/hunspell/`,
`/opt/homebrew/share/hunspell/`, or `<workspace>/.editor/dict/`
(none bundled). **Fix Spelling** applies the best suggestion.

**Session** — `session.json` (hot exit: tabs incl. dirty contents,
carets, split, sidebar state/width, workspace root) is written by the
UI, debounced and on quit. CLI file arguments take precedence over
restored tabs.

**Python console (opt-in)** — not in release builds. Enable with
`cargo run -p editor-app --features python` or
`RUSTEDIT_PYTHON=1 scripts/bundle-app.sh`. The palette's Python Console
evaluates Python against the active buffer via a `rustedit` module
(`get_text`, `set_text`, `insert_text`, `selection`, `set_selection`,
`tabs`, `open_file`, `run_command`, `status`). The Python bundle links
the build machine's libpython — a dev convenience, not a distributable
artifact.

## Known limitations

- **Settings** apply on launch only (Preferences changes are live);
  there is no per-project `settings.json` layer (per-project themes,
  snippets, and dictionaries do work).
- **Windows are process-per-window.** One primary instance per data
  directory owns the IPC socket and `session.json`; `rustydit <file>`
  forwards to it, while folders and `Cmd+N` spawn child processes that
  skip session restore/save — closing a child discards its session.
- **Layout** — panes are an equal-share grid (no draggable dividers);
  the same file in several panes shares one caret/selection; sidebar
  folder expansion isn't persisted (launches start collapsed).
- **Folding/wrap** — edits can prune folds on touched blocks; wrap
  breaks greedily by character (CJK counts as one column); fold/wrap
  state and grids beyond a 1×2 split aren't persisted.
- **Indent** — Reindent is a heuristic (brace balance / block
  keywords) and can miscount inside strings or comments.
- **Line endings/encoding** — conversions and the status-bar pickers
  exist (UTF-8 default, BOM-sniffed UTF-16, Latin-1), but mixed-ending
  files keep their mix until converted.
- **Search/open guards** — Find in Files skips binary/oversize/
  non-UTF-8 files; binary files are refused on open; files over 8 MB
  open unhighlighted.
- **Large files** — highlighting re-runs over the whole buffer per
  edit (~0.2 s/edit on 1 MB, measured).
- **Fonts** — the default direct-Menlo load has no fallback faces, so
  CJK/emoji/rare symbols show as missing-glyph boxes (non-Menlo
  choices load system fonts instead). Font pickers list
  monospace/code families only.
- **Icons** — upstream pattern-based associations fall back to the
  generic icon; open/closed folders share artwork (the chevron shows
  state). Autocomplete kinds are text chips, not icons.
- **Menu accelerators win** over `keybindings.json` for standard
  chords (Cmd+S/W/Z/C/V/F/P…), since macOS handles them in the menu.
- **Snippets** — `$1`–`$9`/`$0` only (no defaults, choices, variables,
  or mirroring); expansion needs a single caret with no overlay open.
- **Macros** — movement, mouse edits, and field typing aren't
  recorded; multi-cursor replay is approximate; only the last macro
  is kept.
- **Spellcheck** — hunspell affix flags ignored; capped synchronous
  pass (buffers over 512 KB skipped); code is checked only inside
  comments/strings; no dictionary bundled.
- **Zen** — with a split on, only the focused pane shows.
- **Signing/Python** — release builds are ad-hoc signed, not
  notarized (Developer ID + `NOTARY_PROFILE` enables the notarized
  build). The opt-in Python build links the build machine's
  libpython and isn't a distributable artifact.

## Workspace layout

| Crate | Role |
| --- | --- |
| `editor-core` | ropey buffer, selections, undo, search (no GUI types) |
| `editor-syntax` | tree-sitter grammars, highlight/symbol/folding queries |
| `editor-ui` | winit events, wgpu renderer, editor canvas |
| `editor-app` | binary shell: CLI, settings/session, launch plumbing |


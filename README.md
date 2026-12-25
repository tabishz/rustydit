# Rustydit

A fast, Sublime-inspired text editor in Rust for macOS (Apple Silicon),
built with winit + wgpu + cosmic-text, a ropey-backed buffer, and
tree-sitter syntax highlighting. The original Phase 1–5 plan is
complete; development continues in small batches (folding, grid
splits, compare, clipboard/focus fixes, sidebar sizing, packaging).

## Status

Phases 1–5 are implemented, including the real winit/wgpu window in
`crates/editor-ui` (launching the binary opens the editor; it is no
longer a stub). Phase 5 added a measured performance pass (below) and
an opt-in embedded-Python console behind the `python` build feature;
the shipped `target/Rustydit.app` from `scripts/bundle-app.sh` is the
plain no-Python build (see "Bundling" and "Python Console").
`editor-core` (buffer, selections, undo, search) and
`editor-syntax` (tree-sitter grammars, highlight/symbol/folding
queries) are in place, as is the app shell in `crates/editor-app`
(CLI args, settings/session persistence, `.app` bundling).

What's in the UI today:

- Tabs (preview tabs on single click from the sidebar, permanent
  on double-click/re-click; middle-click closes), open/save/
  save-all, dirty indicators, find & replace bar (`Cmd+F` /
  `Cmd+Alt+F`, seeded from a single-line selection; clicking
  back into the text moves keyboard focus to the editor while
  the bar stays visible), auto-close/auto-indent, indent
  guides and a Reindent command, code folding (gutter markers,
  Toggle Fold / Fold All / Unfold All), word wrap (Toggle Word
  Wrap), syntax highlighting for 23 languages (Rust, TypeScript,
  TSX, JavaScript, Python, JSON, Markdown, C, C++, Go, HTML,
  CSS, YAML, TOML, Bash/Zsh, SQL, PHP, Java, C#, Lua, Groovy,
  PowerShell, and INI/conf), line-ending conversion (palette
  commands and a status-bar LF/CRLF picker), and a status bar
  (line/col, syntax, encoding, line endings, git branch — the
  language/encoding/ending/branch segments are clickable
  pickers anchored at the bottom).
- Multiple cursors (`Cmd+D` next occurrence, `Cmd+K, Cmd+D` skip,
  `Cmd+Shift+L` split into lines), Goto Anything (`Cmd+P`, with
  `@` symbols, `:` line, `#` word), Goto line (`Ctrl+G`), Goto
  Symbol in File (`Cmd+R`), and the Command Palette
  (`Cmd+Shift+P`, one registry in `crates/editor-ui/src/commands.rs`).
- Sidebar file tree (`Cmd+K, Cmd+B`): opens by default when a
  workspace folder is present, drag its divider to resize
  (double-click resets; width and open/closed state persist in
  the session). Minimap, and grid split panes — rows of
  equal-width columns via the Split Pane Right / Split Pane
  Down / Close Pane commands (`Cmd+Alt+Backslash` toggles
  to/from a two-pane split; Cmd+click a tab, sidebar file, or
  Goto result opens it in another pane; the same file can
  occupy several panes). A directory launch argument sets the
  workspace root (sidebar + index); the root is persisted in
  the session and restored on relaunch (falling back to the
  first file's parent only when no folder was ever opened).
- Phase 4 customisation (wired end-to-end): `settings.json`
  `theme`/`font_size` are handed to the UI (`editor_ui::UiOptions`
  via `run_with_options`) and actually drive theme selection and
  layout; bundled Sublime themes (Dracula default, Mars Peacock,
  GitHub Dark, Andromeda) plus built-in `dark`/`light` and
  `"auto"` (follows the macOS appearance live via winit theme
  events) and custom colour-scheme files; user `keybindings.json` remapping
  through the command registry; a live hot-exit session
  (`session.json` written by the UI, debounced and on quit,
  restoring tabs/dirty contents/carets/split, sidebar
  state/width, and the workspace root); a native
  macOS menu bar (Rustydit/File/Edit/View) via muda; file-based
  snippets (Tab-triggered expansion with `$1`..`$9` field
  tab-stops and `$0`); macros (record/playback of command
  and text-edit sequences, persisted to `macro.json`);
  distraction-free/Zen mode (`Shift+F11`); Option-drag column
  selection; and hunspell-dictionary spell checking (palette
  toggles, no dictionary bundled).
- Phase 3 project intelligence: a background symbol index over the
  workspace root (worker thread; powers `@`, `Ctrl+Shift+R` Goto
  Symbol in Project, `F12` Goto Definition / `Shift+F12` Goto
  References, Cmd+click-a-word definitions, and the ~600ms hover
  definition popup), Find in Files (`Cmd+Shift+F`, worker search
  with include/exclude globs and replace-in-files), context-aware
  autocomplete (after 2+ typed identifier chars: buffer words +
  current-file/index symbols ranked with kind labels; ↑/↓ move,
  Enter/Tab accept, Esc dismiss, F12 definition peek), a
  "Prettify JSON" palette command (whole buffer or selection,
  one undoable edit), and git markers in the sidebar (M/A/D/?…)
  plus the branch in the status bar via the system `git` CLI
  (degrades silently outside a repo), **Compare Two Files...**
  side-by-side diff shading (`editor.compare_files`), and a
  right-click context menu in the editor (Cut/Copy/Paste/
  Select All, selection-aware).
- Phase 5 performance pass (measured on this M4, release build;
  instrumentation via `RUSTEDIT_TIMING=1`, which logs `font_load_ms`,
  `window_created_ms`, and `first_frame_ms` to stderr): startup to
  first frame improved from 183.4 ms to 163.5 ms median-of-3 logged
  (window+GPU ready 165.6 ms → 146.0 ms; font load 21.0 ms → 3.5 ms
  by loading Menlo directly instead of scanning all system fonts).
  The glyph atlas is now persistent across frames (identical frames
  upload 0 bytes), and the per-edit syntax sync makes one full-text
  copy instead of three (~12 ms → ~6.5 ms per edit on a 1 MB buffer).
  Ship-gate re-measure of the bundled `.app` (3 launches with
  `/tmp/rustedit-p4/sample.rs`): median startup-to-first-frame
  213.8 ms by stderr arrival / 205.6 ms by logged `first_frame_ms`
  (run 0 was a cold/dyld outlier at 667.8 ms arrival). Caveat: the
  direct-Menlo font load holds only Menlo's faces, so CJK/emoji/
  rare-symbol fallback glyphs render as missing-glyph boxes.

## Prerequisites

- macOS on Apple Silicon (minimum macOS 14), `aarch64-apple-darwin`
- Rust 1.101.0 (workspace MSRV 1.101) with the usual components
  (`cargo`, `rustfmt`, `clippy`)
- `codesign` (ships with Xcode command-line tools) — only for bundling

## Build and run

```sh
# Check / test the whole workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check

# Build and run the binary directly
cargo run -p editor-app -- [FILE]...

# Release build + .app bundle (see next section), then launch it
scripts/bundle-app.sh
open target/Rustydit.app
```

Command-line usage:

```
Rustydit [OPTIONS] [FILE]...

  [FILE]...            Files to open (may be given more than once); a
                       directory argument instead sets the workspace
                       root for the sidebar/index and is not a tab
  --config-dir <DIR>   Data directory for settings/session
  -h, --help           Print help and exit
  -V, --version        Print version and exit
```

Everything after `--` is treated as a file path. A file that does not
exist yet is still opened as a new-file target (a warning is printed).

## Bundling: `scripts/bundle-app.sh`

```sh
scripts/bundle-app.sh
open target/Rustydit.app          # or: open "target/Rustydit.app" /path/to/file.rs
```

The script builds `editor-app` in release mode for the host target,
assembles `target/Rustydit.app` (executable `Rustydit` in
`Contents/MacOS`, the bundled `assets/icon/Rustydit.icns`, and an
`Info.plist` with `CFBundleName`/`CFBundleExecutable` set to
`Rustydit`, minimum macOS 14.0), and codesigns it — ad-hoc
(`codesign --sign -`) by default, which is enough to run the bundle
on the build machine but is **not** notarization: Gatekeeper will
warn on other machines. Set `CODESIGN_IDENTITY` to a Developer ID
Application identity and the bundle is signed with the hardened
runtime + timestamp instead, ready for notarization:

```sh
scripts/make-dmg.sh   # downloadable Rustydit.dmg (see below)
```

Packaging a distributable archive: `scripts/make-dmg.sh` builds the
`.app`, stages it with an `/Applications` shortcut and a README,
and writes a compressed `target/Rustydit.dmg`, then verifies the
image checksum and signature. With `NOTARY_PROFILE` set (and a
Developer ID identity) it also submits the DMG to Apple for
notarization and staples the ticket. `SKIP_BUILD=1` reuses an
existing `.app`; `OUT=<path>` overrides the output path.

With `RUSTEDIT_PYTHON=1` the script instead builds with
`--features python` (`PYO3_PYTHON=$(which python3)`) and tries to
bundle the linked `libpython` dylib relocatably under
`Contents/Frameworks` (see "Python Console" below for the honest
limits); any failure falls back to the plain no-Python build.

Ship-gate state (Phase 5): the current `target/Rustydit.app` (~49 MB)
was built with plain `scripts/bundle-app.sh` — **no Python shipped**.
`otool -L` on the bundled binary shows only system frameworks (no
`libpython`, no absolute pyenv paths, no `Contents/Frameworks`), and
`codesign --verify --deep --strict` passes (ad-hoc signature). To get
the Python-enabled bundle instead, run
`RUSTEDIT_PYTHON=1 scripts/bundle-app.sh` on a machine with a working
`python3` (dev-machine convenience only; see the distribution limits
under "Python Console").

## Settings and session

Settings and session live in the per-user data directory:

- macOS: `~/Library/Application Support/Rustydit/`
- Override with `--config-dir <DIR>` or `$RUSTEDIT_DATA_DIR`

`settings.json` (missing/invalid values fall back to built-in
defaults, never a crash). The shell (`crates/editor-app`) loads it
and hands it to the UI as `editor_ui::UiOptions` (theme, font size,
data dir, recent-files seed) via `editor_ui::run_with_options`;
changes apply on the next launch:

```json
{
  "theme": "dracula",
  "font_size": 14.0
}
```

`font_size` must be a finite number between 6 and 72 (the layout
font and line height scale with it). Indentation is controlled
by `tab_size` (1–16 columns), `translate_tabs_to_spaces`
(`true`: Tab inserts spaces; `false`: a tab character), and
`detect_indentation` (default `true`: when a buffer's existing
indentation is detectable — tab-indented lines, or a dominant
space-run width — it wins over the global values). All three
can also be changed live in the preferences panel (`Cmd+,`:
the Tab size and Indent rows). Per-language overrides go in
`syntax_settings`, matched by the language display name shown
in the status bar and overriding detection and the globals:

```json
{
  "tab_size": 2,
  "syntax_settings": [
    { "language": "python", "tab_size": 4 },
    { "language": "rust", "translate_tabs_to_spaces": false }
  ]
}
```

Omitted fields in an override inherit the global value.
`theme` is `"dark"`,
`"light"`, `"auto"` (follows the macOS appearance, including live
switches), a bundled Sublime theme name (below), or a custom
colour-scheme name (below). When unset, the theme defaults to
`"dracula"`; an explicit setting always wins. The Command
Palette's **Select Theme...** (`editor.select_theme`) applies a
theme live and writes the choice back into this file.

### Themes / colour schemes

Bundled Sublime Text themes (vendored under
`crates/editor-ui/assets/themes/`, with source URLs and licences
in `assets/themes/SOURCES.md` — all MIT):

| Setting name    | Picker label   | Source scheme |
| --------------- | -------------- | ------------- |
| `dracula` (default) | Dracula    | `Dracula.tmTheme` from dracula/sublime |
| `mars-peacock` (alias `mars`) | Mars Peacock | `MarsPeacock.tmTheme` from Colorsublime-Themes |
| `github`        | GitHub Dark    | `GitHub Dark.sublime-color-scheme` from mauroreisvieira/github-sublime-theme |
| `andromeda`     | Andromeda      | Converted mechanically from EliverLara's MIT VS Code theme (see SOURCES.md) |

A custom theme named `<name>` is loaded from the first matching
file, in this search order (user files always beat the bundled
theme of the same name):

1. `<data dir>/themes/<name>.tmTheme`
2. `<data dir>/themes/<name>.sublime-color-scheme`
3. `<data dir>/themes/<name>.json`
4. `<workspace>/.editor/themes/<name>.{tmTheme,sublime-color-scheme,json}` (opened project)

So dropping any Sublime Text `.tmTheme` or
`.sublime-color-scheme` file into `<data dir>/themes/` (e.g.
`~/Library/Application Support/Rustydit/themes/`) makes it
available by its file stem — in `settings.json` and in the
**Select Theme...** picker. Sublime schemes contribute their
`globals` (background, foreground, caret, selection, line
highlight, gutter) and their scoped rules; the built-in dark or
light base (by background luminance) supplies chrome colours and
any scope the scheme does not mention. Scope selectors map to
Rustydit's scope colours in this priority order: `comment`,
`string`, `constant.*`, `keyword`/`storage`, function names,
type/class names (including tags), `variable`, `punctuation`.

Flat format (`.json` only): a flat JSON object mapping theme
field names and/or highlight scope names to `#RRGGBB` colours.
Missing entries fall back to the built-in dark theme; a nested
`"scopes"` object with the same shape is also accepted. Unknown
names are ignored; a malformed colour or invalid file falls back
to the default theme (Dracula) with a status-bar notice (never a
crash):

```json
{
  "background": "#101014",
  "foreground": "#d6d6e0",
  "selection": "#264f78",
  "comment": "#7a7a8a",
  "keyword": "#c792ea",
  "string": "#9ccc65"
}
```

Field names: `background`, `foreground`, `chrome_background`,
`tab_background`, `active_tab_background`, `gutter_background`,
`gutter_foreground`, `current_line_number`, `current_line`,
`selection`, `cursor`, `bracket_highlight`, `accent`,
`find_highlight`, `find_current_highlight`, `minimap_bar`,
`sidebar_background`, `spell_error`. Scope names: `comment`, `string`, `number`
(alias `constant`), `keyword`, `type`, `function`, `property`
(alias `label`), `punctuation`.

### Key bindings

`<data dir>/keybindings.json`: a JSON array of
`{keys, command}` objects, where `command` is a command id from
the Command Palette registry (e.g. `"editor.find_in_files"`).
Chord strings are `+`-joined modifiers plus a key: `cmd` (alias
`command`), `alt`, `ctrl`, `shift`, and keys such as `f`, `/`,
`enter`, `f12`, `backslash`. Invalid entries (bad chord, unknown
command, missing fields) are skipped. User bindings dispatch
before the built-in shortcuts, but a plain typing key (a
character with no Cmd/Alt/Ctrl modifier) can never be bound, and
the built-ins still work when a chord is unbound:

```json
[
  { "keys": "cmd+shift+f", "command": "editor.find_in_files" },
  { "keys": "command+alt+k", "command": "editor.toggle_sidebar" }
]
```

### Snippets

Snippet files are searched (later sources win on duplicate
triggers) in this order:

1. Built-in snippets shipped in code (`fn`, `if`, `for`,
   `println`, `log`)
2. `<data dir>/snippets/*.json`
3. `<workspace>/.editor/snippets/*.json`

Format: a JSON array of `{name, trigger, body}` objects. `body`
may contain `$1`..`$9` field placeholders (expanded as empty
text, then selected in order as Tab cycles through them) and
`$0`, the final caret position after the last field. `$$` is a
literal `$`. Repeated fields are not mirrored (each occurrence
is its own tab-stop). Malformed files produce a status-bar
notice and are skipped; malformed entries are skipped.

```json
[
  { "name": "Function", "trigger": "fn",
    "body": "fn $1($2) {\n    $0\n}" },
  { "name": "Println", "trigger": "println",
    "body": "println!(\"$1\");\n$0" }
]
```

Type a trigger word and press Tab (single caret, no overlay or
autocomplete popup open) to expand it instead of indenting. Tab
then cycles fields, typing replaces the selected field, and
Esc / arrow keys / clicks / tab switches cancel the session.
The palette command **Insert Snippet...** lists all snippets
and inserts the chosen one at the caret (replacing the trigger
word when present, otherwise the current selection).

### Macros

Palette commands **Record Macro**, **Stop Recording**, and
**Play Macro** record and replay command + text-edit sequences.
`Cmd+Shift+M` toggles recording when idle (start when not
recording, stop and save when recording; ignored during
playback). `Cmd+Q` stays quit.

Recording captures, at two choke points in the UI:

- every command dispatched through the command registry
  (palette, `keybindings.json`, menus) as a `command` step —
  except the macro commands themselves and Insert Snippet...;
- text edits made outside a dispatched command (typing, paste,
  IME commits, Backspace/Delete, Enter, indent, keyboard
  undo/redo) as `insert` / `backspace` steps (a replacement
  records as backspace + insert).

Playback re-dispatches the steps through the same paths.
Caret/selection movement, mouse edits, overlay field typing,
and snippet field tabbing are **not** recorded (see
Limitations), and multi-cursor edits replay only approximately.

The last macro is persisted to `<data dir>/macro.json` on stop
and reloaded at startup. Format (hand-editable; invalid files
are ignored with a status-bar notice):

```json
{
  "steps": [
    { "type": "insert", "text": "hello" },
    { "type": "command", "id": "editor.duplicate_line" },
    { "type": "backspace", "count": 2 }
  ]
}
```

`command` steps use stable registry ids (the same ids as
`keybindings.json`). Snippet files and macros load at launch
only, like the other settings.

### Distraction-Free (Zen) mode

Palette **Toggle Distraction Free** (`editor.toggle_distraction_free`)
or `Shift+F11` toggles Zen mode: the window goes borderless
fullscreen (winit `set_fullscreen`), the tab bar, status bar,
sidebar, and minimap are hidden, the find bar / picker /
find-in-files overlays are closed on entry, and the focused
pane is centred in a column at most ~760 logical points wide.
With a split on, Zen shows only the focused pane at full column
width (the other pane reappears on exit). `Esc` or `Shift+F11`
exits and restores the windowed chrome; overlays keep their own
Esc behaviour first while open, and overlays opened during Zen
remain usable. If the platform ignores the fullscreen request,
the centred chrome-hidden column still applies windowed.

### Column (box) selection

Option-drag in the editor creates a rectangular selection: one
selection per touched line between the anchor and current
line/column, clamped to each line's content (short lines get a
caret at their end), updated live during the drag. Normal
multi-cursor editing (typing, delete, transforms) then applies
to every line's selection. A plain Option+click with no drag
keeps the Phase 1 add-caret behaviour; Option+drag replaces the
previous selections with the rectangle.

### Spell checking

Palette **Toggle Spellcheck** (`editor.toggle_spellcheck`, off
by default) underlines misspelled words with dashed red
segments (`spell_error` theme colour) and shows a `spell:<count>`
segment in the status bar. Palette **Fix Spelling**
(`editor.fix_spelling`) replaces the misspelling at (or after)
the caret, wrapping, with the best suggestion (edit distance
≤ 2, up to 5 candidates ranked internally; the word's casing is
preserved); with no suggestion it selects the word and reports
that in the status bar. Clicking a misspelled word still just
places the caret.

Dictionaries are hunspell `.dic` files merged from every
existing candidate, in this search order:

1. `<data dir>/dict/en_US.dic`
2. `/usr/share/hunspell/en_US.dic`
3. `/opt/homebrew/share/hunspell/en_US.dic`
4. `<workspace>/.editor/dict/*.dic` (sorted)

Format (affix flags ignored, version 1): an optional first
line holding a word count, then one word per line, optionally
`word/FLAGS` plus morphological fields after whitespace:

```
5
hello
world/S
cat
cats
the
```

Only the word before `/` is kept (lowercased), so affixed forms
not listed explicitly may be flagged. If no candidate yields
any word, toggling spellcheck on reports "no dictionary found"
in the status bar and highlights nothing — results are never
faked. Checking is a capped synchronous pass on edit (buffers
over 512 KB are skipped), not a background worker. Scope: the
whole buffer for PlainText/Markdown; for code languages only
tree-sitter `comment`/`string` highlight spans are checked (an
approximation — identifiers elsewhere are never flagged, and
prose inside strings/comments is). Single letters and
all-uppercase acronyms are never flagged; lookup is
case-insensitive.

### Python Console (embedded Python, opt-in build)

With the `python` build feature (off by default; **not** in the
shipped v1 `.app` — enable it with `RUSTEDIT_PYTHON=1
scripts/bundle-app.sh` or `cargo run -p editor-app --features
python`), palette
**Python Console** (`editor.python_console`, also View menu)
opens a bottom panel (~180px above the status bar): type an
expression or statement, press Enter to evaluate, Esc to close.
The last 200 output lines are kept. Expressions print their
`repr` (REPL-style); statements run as-is; exceptions show as
`TypeName: message` in the panel. Without the feature, the
palette command only posts a "Python support not compiled in"
status notice — default builds need no Python anywhere.

Before each evaluation the active tab's text + selections are
snapshotted into the bridge; after it, queued effects apply in
this order: `set_text` as one whole-buffer undoable edit (else
queued `insert_text`s joined into one edit at the primary
caret), then `run_command` through the normal command registry,
then `open_file` as a new/switched tab, then `status` on the
status bar. Definitions persist across evaluations.

The `rustedit` module API (char indices throughout, matching
editor-core):

```python
rustedit.get_text()          # current buffer text (sees this eval's edits)
rustedit.set_text(s)         # replace whole buffer (one undo step)
rustedit.insert_text(s)      # insert at the primary caret
rustedit.selection()         # (start, end) char range of primary selection
rustedit.set_selection(a, b) # set primary selection (clamped)
rustedit.tabs()              # open tab paths/titles
rustedit.open_file(path)     # open (or switch to) a file tab
rustedit.run_command(id)     # e.g. "editor.save", "editor.duplicate_line"
rustedit.status(msg)         # status-bar message
```

```python
>>> rustedit.insert_text('hello')
>>> rustedit.get_text()
'hello'
>>> rustedit.run_command('editor.undo')
```

Build/run with Python (dev machine pyenv Python works):

```sh
cargo run -p editor-app --features python          # PYO3_PYTHON=$(which python3) if discovery fails
cargo test -p editor-ui --features python -- --ignored   # live-interpreter check
RUSTEDIT_PYTHON=1 scripts/bundle-app.sh             # .app with bundled libpython (best effort)
```

Distribution limits, honestly: PyO3 links the build machine's
`libpython3.X.dylib`. `RUSTEDIT_PYTHON=1` copies that dylib into
`Contents/Frameworks`, rewrites the load command to
`@rpath/libpython3.X.dylib`, adds an `@loader_path/../Frameworks`
rpath, signs, and verifies with `otool -L`; if any step fails it
falls back to the no-Python `.app` and says so. The bundle is
still only ad-hoc signed (no Developer ID/notarization), the
embedded stdlib is the build machine's pyenv install found via
the copied dylib's usual prefix logic, and only the Python
version linked at build time (3.13 on the dev machine) works —
there is no bring-your-own-Python discovery at runtime. Treat
the Python `.app` as a dev-machine convenience, not a
distributable artifact yet.

### Session (hot exit)

Responsibility split: the shell owns CLI args, `settings.json`,
and seeding the recent-files list; the UI owns the live
`session.json` written from the running editor (debounced ~300 ms
after changes settle in the `about_to_wait` poll, and always on
quit). Writes are atomic (temp file + rename), so a crash mid-save
leaves either the old or the new complete file.

```json
{
  "recent_files": ["/abs/path.rs"],
  "tabs": [
    {"path": "/abs/path.rs", "name": "path.rs",
     "contents": null, "caret": 42}
  ],
  "active_tab": 0,
  "split": {"left": 0, "right": 1, "focus_right": true},
  "sidebar_open": true,
  "sidebar_width": 340.0,
  "workspace_root": "/abs/project",
  "saved_at_unix": 1735689600
}
```

`contents` holds the full unsaved text only for dirty tabs
(`null` = reload from `path`); `caret` is the primary caret char
index; `split` is the pane pair or `null`; `sidebar_open` /
`sidebar_width` are the tree's visibility and width;
`workspace_root` is the opened folder (persisted only when
explicitly chosen — see Limitations). On startup with **no
CLI file arguments**, tabs (including dirty contents, marked
dirty), the active tab, the split, the sidebar state, and the
workspace root (when the folder still exists) are restored. CLI file
arguments take precedence — session tabs are ignored for that
run, but the recent-files list is kept and updated. The
pre-Phase-4 shell format (`buffers` with `carets`) is still read
and migrated on load.

### Native menus

The macOS menu bar (via muda) has Rustydit (About, Quit),
File (New Tab `Cmd+T`, New Window `Cmd+N`, Open... `Cmd+O`,
Open Folder..., Save `Cmd+S`, Save As... `Cmd+Shift+S`,
Save All, Close Tab), Edit (Undo, Redo, Cut, Copy, Paste,
Find, Find in Files), and View (Toggle Sidebar `Cmd+B`,
Toggle Split Editor `Cmd+Alt+Backslash`, Zoom In/Out/Reset
`Cmd+=` / `Cmd+-` / `Cmd+0`, Goto Anything `Cmd+P`, Python
Console), dispatching the same commands as the palette.
Standard menu accelerators (e.g. Cmd+S) are attached to those
items; note they are handled by the menu before
`keybindings.json` can remap the same chords. Clipboard menu
actions (Cut/Copy/Paste) are routed to the focused field, so
they act on the find bar / picker input while one is focused
instead of the buffer behind it. The same chords (`Cmd+T`,
`Cmd+N`, `Cmd+Shift+S`) are also handled by winit as a
fallback if the menu ever fails to build, and `Ctrl+S` works
as a save alias (`Cmd+S` stays primary). Saving an untitled
buffer (or Save As) opens a native save dialog; every save
outcome — saved, cancelled, or the write error — is reported
in the status bar. Clicking the language, encoding, line-
ending, or branch segment in the status bar (or the palette's
**Select Language...**) opens the matching bottom-anchored
picker.

## Known limitations

- **Settings apply at launch only** (no live reload of
  `settings.json` edits; the preferences panel's own fields
  apply live), and there is no per-project `settings.json`
  layer. Per-language indent overrides (`syntax_settings`) and
  per-project *themes* under `.editor/themes/` do work.
- **Spellcheck limits**: hunspell affix flags are ignored (no
  affix expansion), checking is a capped synchronous pass on
  edit (buffers over 512 KB skipped), code files are checked
  only inside tree-sitter comment/string spans, and no
  dictionary is bundled — without a `.dic` file from the search
  paths above it reports "no dictionary" and highlights
  nothing. Suggestions come only from the **Fix Spelling**
  palette command (no click popup).
- **Zen limits**: with a split on, Zen shows only the focused
  pane (centred); exiting Zen leaves the split as it was.
- **Snippet limits**: single-digit fields only (`$1`..`$9`,
  `$0` final caret; no `${1:default}` placeholders, choices,
  variables, or mirroring of repeated fields). Expansion needs
  a single caret and no open overlay/autocomplete popup (Tab
  then keeps its Phase 3 accept behaviour); the session ends on
  Esc (after dismissing an open autocomplete popup first) /
  arrows / clicks / tab switches / overlay opens, and on
  autocomplete accept.
- **Macro recording limits**: caret/selection movement (arrows,
  Home/End, mouse clicks/drags/selection edits), tab switches
  not caused by a recorded command, typing in find/picker/panel
  fields, and snippet field tabbing are not recorded. Keyboard
  Cmd+S (save) records nothing (no text change); the palette/
  menu Save command does record. Keyboard undo/redo record as
  their text effect, not as Undo/Redo commands. Multi-cursor
  edits are captured as one whole-buffer text diff and replay
  approximately at a single caret. Only the last macro is kept
  (`macro.json`), loaded at launch; with no data dir it lives
  in memory for the session only.
- **Menu accelerators win over `keybindings.json`** for the
  standard chords attached to menu items (Cmd+S/W/Z/X/C/V/F/P…),
  since macOS handles them in the menu before winit sees the key.
- **Folding/wrap limits**: fold state is pruned when edits remove
  or shift ranges (no shift-tracking — a fold on an edited block
  can vanish); word wrap breaks greedily by character, so wide
  CJK characters measure as one column, and display rows are
  rebuilt per edit while wrap is on. Fold state, wrap mode, and
  grids beyond a single row of two panes are not persisted
  (the session stores only a legacy 1×2 split).
- **Indent**: guides render at each line's indent stops and
  Reindent is a heuristic brace-balance pass (Python: block-edge
  keywords); unusual literals or brace-heavy code inside
  strings/comments can miscount a level.
- **Line endings/encoding**: LF↔CRLF conversion commands and a
  status-bar ending picker exist, as does per-tab transcoding
  on open (UTF-8 default, BOM-sniffed UTF-16, Latin-1/ASCII;
  switchable in the Encoding picker and applied on save).
  Mixed-ending files keep their mixed endings until converted.
- **Find in Files scope**: searches the workspace root or an
  arbitrary folder chosen in the panel; binary/oversize/non-
  UTF-8 files are skipped in search. On open, binary files are
  refused with a notice; files over 8 MB open unhighlighted
  (parsing/folding skipped) to stay responsive.
- **Layout limits**: panes form an equal-share grid (rows of
  equal-width columns) — no draggable pane dividers or uneven
  splits. The same file in several panes shares one buffer and
  one caret/selection. Sidebar folder expansion state is not
  persisted: every launch starts with all folders collapsed.
- **Windows are process-per-window**: Cmd+N / File > New Window
  spawns a new editor process (not a second in-process window —
  the app uses one winit event loop / one window, and sharing one
  `session.json` between two processes would race). The child
  process is marked with `RUSTEDIT_CHILD_WINDOW=1`: it skips
  live-session restore and never writes `session.json`, so the
  primary window keeps owning hot-exit restore; each window has
  its own tabs, keybindings state, and background index. Closing
  the child discards its session entirely (no restore on next
  launch from that window).
- **Autocomplete**: kind shown as a short coloured text chip
  (`fn`, `struct`, `var`, …), not a graphical icon. Snippets are
  popup candidates alongside symbols; F12 definition peek from
  the popup works.
- **Large-file edit cost (pre-existing)**: highlighting re-runs over
  the whole buffer per edit (~190 ms/edit measured on a 1 MB buffer
  in the Phase 5 perf pass); the clone-cost fix does not change that.
- **Font fallback tradeoff**: the fast direct-Menlo load holds only
  Menlo's faces, so CJK/emoji/rare symbols show as missing-glyph
  boxes instead of system-font fallback (see Status).
- **Ad-hoc signing by default**: `scripts/make-dmg.sh` produces a
  distributable DMG, but with the default ad-hoc identity it is not
  notarized (downloaders get the Gatekeeper first-launch prompt
  described in the DMG's README). A Developer ID identity +
  `NOTARY_PROFILE` produce the notarized build; the bundled icon
  (`assets/icon/Rustydit.icns`) is included either way.
- **Python console distribution**: the shipped v1 `.app` has no
  Python at all (plain `scripts/bundle-app.sh` build; enable with
  `RUSTEDIT_PYTHON=1`). The opt-in Python build links
  the build machine's libpython; the bundle script's
  `@rpath` Frameworks embedding is best-effort dev-machine
  packaging (see "Python Console"), not a notarizable artifact.

## Workspace layout

| Crate | Role |
| --- | --- |
| `editor-core` | ropey buffer, selections, undo, search (no GUI types) |
| `editor-syntax` | tree-sitter grammars, highlight/symbol/folding queries |
| `editor-ui` | winit event handling, wgpu renderer, editor canvas |
| `editor-app` | binary shell: CLI, settings/session, launch plumbing |

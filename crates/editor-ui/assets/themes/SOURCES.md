# Bundled theme sources

Every file in this directory is vendored verbatim from the upstream
repository named below (MIT-licensed in each case; licence verified
via the GitHub repo API `license.spdx_id` and the repo `LICENSE`
file), except `Andromeda.sublime-color-scheme`, whose mechanical
conversion is documented at the bottom. RustEdit parses these files
with the parsers in `crates/editor-ui/src/theme.rs`
(`.tmTheme` plist and `.sublime-color-scheme` JSON) and embeds them
with `include_str!` as the builtin themes `dracula`, `mars-peacock`
(alias `mars`), `github`, and `andromeda`.

## Dracula → `dracula` (default theme)

- File: `Dracula.tmTheme` (upstream Dracula Theme v1.4.3)
- Source: https://raw.githubusercontent.com/dracula/sublime/master/Dracula.tmTheme
- Repo: https://github.com/dracula/sublime (also linked from
  https://draculatheme.com/sublime)
- License: MIT ("Copyright 2013-present, All rights reserved. Code
  licensed under the MIT license", file header + repo `LICENSE`)
- Verified globals: `background` `#282a36`, `foreground` `#f8f8f2`

## Mars Peacock → `mars-peacock` (alias `mars`)

There is no canonical, currently-available Sublime "Mars" package
with a verifiable source repository or licence (the Package Control
"Mars" listing has no linked repository, and the "Curiosity" theme
that says it was "inspired by Mars" is a different theme). Per the
project brief, the fallback is the "Mars Peacock" scheme from the
Colorsublime collection, named honestly as such; the setting name
`mars` is accepted as an alias for it.

- File: `MarsPeacock.tmTheme` (scheme name inside: "Mars Peacock")
- Source: https://raw.githubusercontent.com/Colorsublime/Colorsublime-Themes/master/themes/MarsPeacock.tmTheme
- Repo: https://github.com/Colorsublime/Colorsublime-Themes
- License: MIT (repo `LICENSE`; GitHub API `license.spdx_id` = MIT)
- Verified globals: `background` `#2E2B28`, `foreground` `#EDE7CB`

## GitHub Dark → `github`

The Package Control "GitHub Theme" package by Mauro Reis Vieira
ships several colour schemes under `schemes/`; the dark one is
bundled here as `github`.

- File: `GitHub Dark.sublime-color-scheme` (scheme name inside:
  "GitHub Dark"; note it spells its scope list `rules`, which the
  parser accepts alongside the standard `scopes`)
- Source: https://raw.githubusercontent.com/mauroreisvieira/github-sublime-theme/main/schemes/GitHub%20Dark.sublime-color-scheme
- Repo: https://github.com/mauroreisvieira/github-sublime-theme
- License: MIT (repo `LICENSE`; GitHub API `license.spdx_id` = MIT)
- Verified variables: `background` `#0d1117`, `foreground` `#e6edf3`

## Andromeda → `andromeda` (mechanical conversion, palette verbatim)

No Sublime-native Andromeda port with a verifiable licence was
found: EliverLara's own repository ships VS Code themes only, the
Package Control "Andromeda" listing links no repository, and the
two Sublime ports found on GitHub (`chutichhuy/sublime-andromeda`,
`rohan-pckg/andromeda-color-scheme`) carry no licence at all, so
neither was used. Instead, EliverLara's MIT-licensed VS Code theme
is vendored as `Andromeda-vscode.json` and converted mechanically:

- Source: https://raw.githubusercontent.com/EliverLara/Andromeda/master/themes/Andromeda-color-theme.json
- Repo: https://github.com/EliverLara/Andromeda
- License: MIT (repo `LICENSE.md`; GitHub API `license.spdx_id` = MIT)

Conversion rules (palette values copied verbatim, nothing invented):

- `globals.background` ← `colors["editor.background"]`,
  `foreground` ← `colors["editor.foreground"]`,
  `caret` ← `colors["editorCursor.foreground"]`,
  `selection` ← `colors["editor.selectionBackground"]`,
  `line_highlight` ← `colors["editor.lineHighlightBackground"]`,
  `gutter_foreground` ← `colors["editorLineNumber.foreground"]`
  (each omitted if absent upstream).
- Each `tokenColors[]` entry with a `settings.foreground` becomes
  one `scopes[]` entry: its `scope` (string, or list joined with
  `", "`) and that foreground.
- Colours are normalised only in form: `#RRGGBBAA` → `#RRGGBB`
  (alpha dropped; RustEdit theme colours are opaque), `#RGB` →
  `#RRGGBB`, and letter case is lowered. No colour value changes.

`Andromeda.sublime-color-scheme` in this directory is that
conversion's output; regenerate it from
`Andromeda-vscode.json` with the rules above if the source changes.

//! Built-in dark and light themes: chrome colours plus the
//! scope -> colour table that maps editor-syntax highlight scopes
//! (stable strings such as `"keyword"`) to concrete RGB colours.
//! Custom colour-scheme JSON files (Phase 4) override individual
//! fields/scopes on top of the dark builtin; see
//! [`resolve_theme`] and README.md for the file format.
//!
//! Real Sublime Text schemes are supported too: `.tmTheme` plist
//! files and `.sublime-color-scheme` JSON files (globals +
//! `scopes`/`rules` + `var(--name)` references), both user-supplied
//! from the data dir's `themes/` folder and bundled (Dracula,
//! Mars Peacock, GitHub Dark, Andromeda; see
//! `assets/themes/SOURCES.md`). The default theme is `dracula`.

/// An RGB colour triple, 0..=255 per channel.
pub type Rgb = [u8; 3];

/// The editor colour scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Editor background.
    pub background: Rgb,
    /// Default text colour.
    pub foreground: Rgb,
    /// Tab bar / status bar background.
    pub chrome_background: Rgb,
    /// Inactive tab background.
    pub tab_background: Rgb,
    /// Active tab background.
    pub active_tab_background: Rgb,
    /// Gutter (line-number column) background.
    pub gutter_background: Rgb,
    /// Line-number colour.
    pub gutter_foreground: Rgb,
    /// Current-line number colour.
    pub current_line_number: Rgb,
    /// Current-line highlight background.
    pub current_line: Rgb,
    /// Selection background.
    pub selection: Rgb,
    /// Caret colour.
    pub cursor: Rgb,
    /// Bracket-match highlight background.
    pub bracket_highlight: Rgb,
    /// Accent (preedit underline, links).
    pub accent: Rgb,
    /// Find-bar occurrence highlight background (non-current matches).
    pub find_highlight: Rgb,
    /// Find-bar current-match highlight background.
    pub find_current_highlight: Rgb,
    /// Minimap bar colour.
    pub minimap_bar: Rgb,
    /// Sidebar background.
    pub sidebar_background: Rgb,
    /// Spellcheck error underline colour.
    pub spell_error: Rgb,
    /// Highlight colour for `comment` scopes.
    pub scope_comment: Rgb,
    /// Highlight colour for `string` scopes.
    pub scope_string: Rgb,
    /// Highlight colour for `number`/`constant` scopes.
    pub scope_number: Rgb,
    /// Highlight colour for `keyword` scopes.
    pub scope_keyword: Rgb,
    /// Highlight colour for `type` scopes.
    pub scope_type: Rgb,
    /// Highlight colour for `function` scopes.
    pub scope_function: Rgb,
    /// Highlight colour for `property`/`label` scopes.
    pub scope_property: Rgb,
    /// Highlight colour for `punctuation` scopes.
    pub scope_punctuation: Rgb,
}

impl Theme {
    /// The built-in dark theme (One-Dark-inspired values).
    pub const fn dark() -> Self {
        Self {
            background: [0x21, 0x25, 0x2b],
            foreground: [0xab, 0xb2, 0xbf],
            chrome_background: [0x1a, 0x1e, 0x24],
            tab_background: [0x1a, 0x1e, 0x24],
            active_tab_background: [0x2c, 0x31, 0x3a],
            gutter_background: [0x21, 0x25, 0x2b],
            gutter_foreground: [0x5c, 0x63, 0x6e],
            current_line_number: [0xab, 0xb2, 0xbf],
            current_line: [0x2c, 0x31, 0x3a],
            selection: [0x33, 0x52, 0x75],
            cursor: [0xae, 0xaf, 0xb3],
            bracket_highlight: [0x4a, 0x5a, 0x6a],
            accent: [0x61, 0xaf, 0xef],
            find_highlight: [0x3d, 0x4d, 0x66],
            find_current_highlight: [0x61, 0xaf, 0xef],
            minimap_bar: [0x5c, 0x63, 0x6e],
            sidebar_background: [0x1a, 0x1e, 0x24],
            spell_error: [0xe5, 0x51, 0x51],
            scope_comment: [0x7f, 0x84, 0x8e],
            scope_string: [0x98, 0xc3, 0x79],
            scope_number: [0xd1, 0x9a, 0x66],
            scope_keyword: [0xc6, 0x78, 0xdd],
            scope_type: [0xe5, 0xc0, 0x7b],
            scope_function: [0x61, 0xaf, 0xef],
            scope_property: [0x56, 0xb6, 0xc2],
            scope_punctuation: [0x8b, 0x93, 0xa3],
        }
    }

    /// The built-in light theme (bright background, dark text).
    pub const fn light() -> Self {
        Self {
            background: [0xf7, 0xf7, 0xf5],
            foreground: [0x38, 0x3a, 0x42],
            chrome_background: [0xe6, 0xe6, 0xe3],
            tab_background: [0xe6, 0xe6, 0xe3],
            active_tab_background: [0xff, 0xff, 0xff],
            gutter_background: [0xf7, 0xf7, 0xf5],
            gutter_foreground: [0x9c, 0xa0, 0xa6],
            current_line_number: [0x38, 0x3a, 0x42],
            current_line: [0xea, 0xea, 0xe6],
            selection: [0xb5, 0xd0, 0xf0],
            cursor: [0x38, 0x3a, 0x42],
            bracket_highlight: [0xd8, 0xd8, 0xd0],
            accent: [0x40, 0x70, 0xc0],
            find_highlight: [0xf2, 0xe2, 0xa8],
            find_current_highlight: [0xe8, 0x9c, 0x4a],
            minimap_bar: [0x9c, 0xa0, 0xa6],
            sidebar_background: [0xee, 0xee, 0xeb],
            spell_error: [0xc0, 0x2a, 0x2a],
            scope_comment: [0x8a, 0x91, 0xa0],
            scope_string: [0x50, 0x8a, 0x2e],
            scope_number: [0xb0, 0x6a, 0x1e],
            scope_keyword: [0x8a, 0x3a, 0xc8],
            scope_type: [0xa8, 0x72, 0x14],
            scope_function: [0x2a, 0x62, 0xc4],
            scope_property: [0x1e, 0x7a, 0x8c],
            scope_punctuation: [0x6e, 0x74, 0x80],
        }
    }

    /// Applies one `#RRGGBB` override named by a theme field or a
    /// highlight scope. Unknown names are ignored (forward
    /// compatibility); a malformed colour for a known name is an
    /// error so the caller can fall back to a builtin theme.
    fn apply_override(&mut self, name: &str, value: &str) -> Result<(), String> {
        let field: Option<&mut Rgb> = match name {
            "background" => Some(&mut self.background),
            "foreground" => Some(&mut self.foreground),
            "chrome_background" => Some(&mut self.chrome_background),
            "tab_background" => Some(&mut self.tab_background),
            "active_tab_background" => Some(&mut self.active_tab_background),
            "gutter_background" => Some(&mut self.gutter_background),
            "gutter_foreground" => Some(&mut self.gutter_foreground),
            "current_line_number" => Some(&mut self.current_line_number),
            "current_line" => Some(&mut self.current_line),
            "selection" => Some(&mut self.selection),
            "cursor" => Some(&mut self.cursor),
            "bracket_highlight" => Some(&mut self.bracket_highlight),
            "accent" => Some(&mut self.accent),
            "find_highlight" => Some(&mut self.find_highlight),
            "find_current_highlight" => Some(&mut self.find_current_highlight),
            "minimap_bar" => Some(&mut self.minimap_bar),
            "sidebar_background" => Some(&mut self.sidebar_background),
            "spell_error" => Some(&mut self.spell_error),
            "comment" | "scope_comment" => Some(&mut self.scope_comment),
            "string" | "scope_string" => Some(&mut self.scope_string),
            "number" | "constant" | "scope_number" => Some(&mut self.scope_number),
            "keyword" | "scope_keyword" => Some(&mut self.scope_keyword),
            "type" | "scope_type" => Some(&mut self.scope_type),
            "function" | "scope_function" => Some(&mut self.scope_function),
            "property" | "label" | "scope_property" => Some(&mut self.scope_property),
            "punctuation" | "scope_punctuation" => Some(&mut self.scope_punctuation),
            _ => None,
        };
        match field {
            Some(slot) => {
                *slot = parse_hex_color(value)
                    .ok_or_else(|| format!("invalid colour for \"{name}\": {value:?}"))?;
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Colour for an editor-syntax highlight `scope` (see
    /// `editor_syntax::HighlightSpan`). Matching is by substring so
    /// dotted scopes (`keyword.control.rust`) resolve to their family;
    /// unknown scopes fall back to the default foreground.
    pub fn scope_color(&self, scope: &str) -> Rgb {
        let fg = self.foreground;
        if scope.contains("comment") {
            self.scope_comment
        } else if scope.contains("string") {
            self.scope_string
        } else if scope.contains("number") || scope.contains("constant") {
            self.scope_number
        } else if scope.contains("keyword") {
            self.scope_keyword
        } else if scope.contains("type") {
            self.scope_type
        } else if scope.contains("function") {
            self.scope_function
        } else if scope.contains("property") || scope.contains("label") {
            self.scope_property
        } else if scope.contains("punctuation") {
            self.scope_punctuation
        } else {
            // `variable` and any unknown scope: default foreground.
            fg
        }
    }

    /// Converts an [`Rgb`] to the `[f32; 4]` (non-premultiplied) colour
    /// the quad renderer expects.
    pub fn rgba(&self, rgb: Rgb) -> [f32; 4] {
        rgba(rgb, 1.0)
    }
}

/// Converts an [`Rgb`] plus alpha (0..=1) to f32 RGBA.
pub fn rgba(rgb: Rgb, alpha: f32) -> [f32; 4] {
    [
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
        alpha,
    ]
}

/// Parses `#RRGGBB` (the leading `#` is optional, case-insensitive).
pub fn parse_hex_color(value: &str) -> Option<Rgb> {
    let hex = value
        .trim()
        .strip_prefix('#')
        .unwrap_or_else(|| value.trim());
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// Builds a theme from a colour-scheme JSON document: a flat map of
/// theme field names and scope names to `#RRGGBB` strings (a nested
/// `"scopes"` object with the same shape is also accepted). Missing
/// entries fall back to `base`; unknown names are ignored; a
/// malformed colour or non-object document is an error. See
/// README.md for the documented format.
pub fn theme_from_json_str(text: &str, base: Theme) -> Result<Theme, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|err| format!("invalid JSON: {err}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "theme file must be a JSON object".to_string())?;
    let mut theme = base;
    let mut apply_map = |map: &serde_json::Map<String, serde_json::Value>| -> Result<(), String> {
        for (name, raw) in map {
            if name == "scopes" {
                continue;
            }
            let Some(text) = raw.as_str() else {
                return Err(format!("colour for \"{name}\" must be a string"));
            };
            theme.apply_override(name, text)?;
        }
        Ok(())
    };
    apply_map(object)?;
    if let Some(scopes) = object.get("scopes") {
        let Some(map) = scopes.as_object() else {
            return Err("\"scopes\" must be an object".to_string());
        };
        apply_map(map)?;
    }
    Ok(theme)
}

/// Setting name of the default theme (used when the setting is
/// unset/empty and as the fallback for unknown or broken themes).
pub const DEFAULT_THEME_NAME: &str = "dracula";

/// Relative luminance (WCAG/sRGB coefficients on linearised
/// channels) of a colour, in `0.0..=1.0`.
pub fn relative_luminance(rgb: Rgb) -> f32 {
    let linear = |c: u8| {
        let c = f32::from(c) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2])
}

/// The builtin base theme for a scheme: light when the scheme
/// background is bright (relative luminance above 0.5), dark
/// otherwise. Chrome colours (tab bar, sidebar, …) come from this
/// base; Sublime colour schemes carry no chrome of their own.
pub fn base_for_background(background: Rgb) -> Theme {
    if relative_luminance(background) > 0.5 {
        Theme::light()
    } else {
        Theme::dark()
    }
}

/// Parses a Sublime colour value: `#RGB`, `#RGBA`, `#RRGGBB`,
/// `#RRGGBBAA` (alpha, when present, is dropped — theme colours
/// are opaque), or `rgb(r, g, b)` / `rgba(r, g, b, a)`.
pub fn parse_scheme_color(value: &str) -> Option<Rgb> {
    let text = value.trim();
    if let Some(hex) = text.strip_prefix('#') {
        let expand = |digits: &str| -> Option<Rgb> {
            let bytes: Vec<u8> = (0..digits.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok())
                .collect::<Option<Vec<u8>>>()?;
            if bytes.len() != 3 {
                return None;
            }
            Some([bytes[0], bytes[1], bytes[2]])
        };
        return match hex.len() {
            3 | 4 => {
                let short: String = hex[..3].chars().flat_map(|c| [c, c]).collect();
                expand(&short)
            }
            6 => expand(hex),
            8 => expand(&hex[..6]),
            _ => None,
        };
    }
    let inner = text
        .strip_prefix("rgba(")
        .or_else(|| text.strip_prefix("rgb("))?;
    let inner = inner.strip_suffix(')')?;
    let mut parts = inner.split(',').map(str::trim);
    let r = parts.next()?.parse::<u8>().ok()?;
    let g = parts.next()?.parse::<u8>().ok()?;
    let b = parts.next()?.parse::<u8>().ok()?;
    Some([r, g, b])
}

/// Resolves one scheme colour reference against the scheme's
/// `variables` (one level of `var(name)` indirection, plus the
/// `color(var(name) alpha(a))` form Sublime emits for translucent
/// colours). Unresolvable references return `None`.
fn resolve_scheme_color(
    value: &str,
    variables: &std::collections::HashMap<String, String>,
) -> Option<Rgb> {
    fn resolve_one(
        value: &str,
        variables: &std::collections::HashMap<String, String>,
        depth: usize,
    ) -> Option<Rgb> {
        let text = value.trim();
        if depth < 2 {
            if let Some(rest) = text.strip_prefix("var(") {
                let name = rest.strip_suffix(')')?.trim();
                return resolve_one(variables.get(name)?, variables, depth + 1);
            }
            if let Some(rest) = text.strip_prefix("color(") {
                let inner = rest.strip_suffix(')')?.trim();
                // `color(<colour> alpha(<a>))`: keep the colour,
                // drop the alpha (theme colours are opaque).
                let colour = inner.split_whitespace().next().unwrap_or(inner);
                return resolve_one(colour, variables, depth + 1);
            }
        }
        parse_scheme_color(text)
    }
    resolve_one(value, variables, 0)
}

/// Applies a Sublime scope rule's foreground to the one theme
/// scope field its selector matches. Documented priority (first
/// match in this list wins; rules apply in document order, so a
/// later rule for the same field overwrites an earlier one):
/// `comment` → comment, `string` → string, `constant` (numeric,
/// language, character, …) → number, `keyword`/`storage` →
/// keyword, `entity.name.function`/`support.function` →
/// function, `entity.name.type`/`entity.name.class`/
/// `support.type`/`support.class` → type, `entity.name.tag` →
/// type, `variable` → property, `punctuation` → punctuation.
/// Selectors matching nothing are ignored (the base foreground
/// already covers them).
fn apply_scheme_scope(theme: &mut Theme, selector: &str, colour: Rgb) {
    let field: Option<&mut Rgb> = if selector.contains("comment") {
        Some(&mut theme.scope_comment)
    } else if selector.contains("string") {
        Some(&mut theme.scope_string)
    } else if selector.contains("constant") {
        Some(&mut theme.scope_number)
    } else if selector.contains("keyword") || selector.contains("storage") {
        Some(&mut theme.scope_keyword)
    } else if selector.contains("entity.name.function") || selector.contains("support.function") {
        Some(&mut theme.scope_function)
    } else if selector.contains("entity.name.type")
        || selector.contains("entity.name.class")
        || selector.contains("support.type")
        || selector.contains("support.class")
        || selector.contains("entity.name.tag")
    {
        // `entity.name.tag` shares the type field (see priority list).
        Some(&mut theme.scope_type)
    } else if selector.contains("variable") {
        Some(&mut theme.scope_property)
    } else if selector.contains("punctuation") {
        Some(&mut theme.scope_punctuation)
    } else {
        None
    };
    if let Some(slot) = field {
        *slot = colour;
    }
}

/// Applies the recognised Sublime `globals` keys of a scheme
/// (values already resolved to colours) over `theme`.
fn apply_scheme_globals(theme: &mut Theme, globals: &[(String, Option<Rgb>)]) {
    for (key, colour) in globals {
        let Some(colour) = colour else { continue };
        match key.as_str() {
            "background" => theme.background = *colour,
            "foreground" => theme.foreground = *colour,
            "caret" => theme.cursor = *colour,
            "selection" => theme.selection = *colour,
            "line_highlight" | "lineHighlight" => theme.current_line = *colour,
            "gutter" => theme.gutter_background = *colour,
            "gutter_foreground" => theme.gutter_foreground = *colour,
            "find_highlight" | "findHighlight" => theme.find_highlight = *colour,
            _ => {}
        }
    }
}

/// Builds a theme from a `.sublime-color-scheme` JSON document:
/// `variables` (resolved one level), `globals`, and the
/// `scopes` array (the `rules` spelling some schemes use instead
/// is accepted too). The builtin base is chosen by the luminance
/// of the scheme background. A document with no usable
/// `background` global is an error.
pub fn theme_from_sublime_scheme_str(text: &str) -> Result<Theme, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|err| format!("invalid JSON: {err}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "colour scheme must be a JSON object".to_string())?;
    let mut variables: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Some(vars) = object.get("variables") {
        let vars = vars
            .as_object()
            .ok_or_else(|| "\"variables\" must be an object".to_string())?;
        for (name, raw) in vars {
            if let Some(text) = raw.as_str() {
                variables.insert(name.clone(), text.to_string());
            }
        }
    }

    let mut globals: Vec<(String, Option<Rgb>)> = Vec::new();
    if let Some(raw_globals) = object.get("globals") {
        let raw_globals = raw_globals
            .as_object()
            .ok_or_else(|| "\"globals\" must be an object".to_string())?;
        for (key, raw) in raw_globals {
            let colour = raw
                .as_str()
                .and_then(|text| resolve_scheme_color(text, &variables));
            globals.push((key.clone(), colour));
        }
    }
    let background = globals
        .iter()
        .find(|(key, _)| key == "background")
        .and_then(|(_, colour)| *colour)
        .ok_or_else(|| "colour scheme has no usable \"background\" global".to_string())?;
    let mut theme = base_for_background(background);
    apply_scheme_globals(&mut theme, &globals);
    let rules_value = object.get("scopes").or_else(|| object.get("rules"));
    if let Some(rules) = rules_value {
        let rules = rules
            .as_array()
            .ok_or_else(|| "\"scopes\" must be an array".to_string())?;
        for rule in rules {
            let Some(rule) = rule.as_object() else {
                continue;
            };
            let selector = match rule.get("scope") {
                Some(serde_json::Value::String(text)) => text.clone(),
                Some(serde_json::Value::Array(parts)) => parts
                    .iter()
                    .filter_map(|part| part.as_str())
                    .collect::<Vec<&str>>()
                    .join(", "),
                _ => continue,
            };
            let Some(colour) = rule
                .get("foreground")
                .and_then(|raw| raw.as_str())
                .and_then(|text| resolve_scheme_color(text, &variables))
            else {
                continue;
            };
            apply_scheme_scope(&mut theme, &selector, colour);
        }
    }
    Ok(theme)
}

/// Builds a theme from a `.tmTheme` plist document: the
/// scope-less `settings` entry carries the globals
/// (`background`, `foreground`, `caret`, `lineHighlight`,
/// `selection`, `findHighlight`), later entries are scoped rules
/// (`scope` + `settings.foreground`). The builtin base is chosen
/// by the luminance of the global background; a document with no
/// usable global background is an error.
pub fn theme_from_tmtheme_str(text: &str) -> Result<Theme, String> {
    use plist::Value;
    let root = Value::from_reader_xml(text.as_bytes())
        .map_err(|err| format!("invalid tmTheme plist: {err}"))?;
    let root = root
        .as_dictionary()
        .ok_or_else(|| "tmTheme root must be a dictionary".to_string())?;
    let settings = root
        .get("settings")
        .and_then(|value| value.as_array())
        .ok_or_else(|| "tmTheme has no \"settings\" array".to_string())?;
    // (selector, settings dict) per entry, in document order;
    // `None` selector marks a scope-less (global) entry.
    let mut entries: Vec<(Option<String>, plist::Dictionary)> = Vec::new();
    for entry in settings {
        let Some(entry) = entry.as_dictionary() else {
            continue;
        };
        let Some(dict) = entry.get("settings").and_then(|v| v.as_dictionary()) else {
            continue;
        };
        let selector = entry
            .get("scope")
            .and_then(|v| v.as_string())
            .map(str::to_string);
        entries.push((selector, dict.clone()));
    }
    let colour_of = |dict: &plist::Dictionary, key: &str| -> Option<Rgb> {
        dict.get(key)
            .and_then(|v| v.as_string())
            .and_then(parse_scheme_color)
    };
    let background = entries
        .iter()
        .filter(|(selector, _)| selector.is_none())
        .find_map(|(_, dict)| colour_of(dict, "background"))
        .ok_or_else(|| "tmTheme global settings have no usable \"background\"".to_string())?;
    let mut theme = base_for_background(background);
    for (selector, dict) in &entries {
        match selector {
            None => {
                let globals: Vec<(String, Option<Rgb>)> = dict
                    .iter()
                    .map(|(key, _)| (key.clone(), colour_of(dict, key)))
                    .collect();
                apply_scheme_globals(&mut theme, &globals);
            }
            Some(selector) => {
                if let Some(colour) = colour_of(dict, "foreground") {
                    apply_scheme_scope(&mut theme, selector, colour);
                }
            }
        }
    }
    Ok(theme)
}

/// Parses a user theme file by its extension: `.tmTheme` as a
/// plist scheme, `.sublime-color-scheme` as a Sublime JSON scheme,
/// and `.json` as a Sublime scheme when it has the
/// `globals`/`scopes`/`rules`/`variables` shape, otherwise as the
/// flat colour-scheme JSON layered over the dark builtin.
fn theme_from_file_text(text: &str, path: &std::path::Path) -> Result<Theme, String> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_lowercase();
    match extension.as_str() {
        "tmtheme" => theme_from_tmtheme_str(text),
        "sublime-color-scheme" => theme_from_sublime_scheme_str(text),
        _ => {
            let is_sublime = serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .and_then(|value| value.as_object().cloned())
                .is_some_and(|object| {
                    ["globals", "scopes", "rules", "variables"]
                        .iter()
                        .any(|key| object.contains_key(*key))
                });
            if is_sublime {
                theme_from_sublime_scheme_str(text)
            } else {
                theme_from_json_str(text, Theme::dark())
            }
        }
    }
}

/// How a bundled theme file is parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemeFormat {
    /// `.tmTheme` plist.
    TmTheme,
    /// `.sublime-color-scheme` JSON.
    SublimeScheme,
}

/// One bundled (compiled-in) theme: setting `name`, picker
/// `label`, the vendored file text, and its format. Sources and
/// licences: `assets/themes/SOURCES.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundledTheme {
    /// Setting name (`"dracula"`, `"mars-peacock"`, `"github"`,
    /// `"andromeda"`).
    pub name: &'static str,
    /// Picker display name.
    pub label: &'static str,
    /// Extra accepted setting names (aliases), e.g. `"mars"` for
    /// Mars Peacock.
    pub aliases: &'static [&'static str],
    /// Vendored file contents.
    pub text: &'static str,
    /// How `text` is parsed.
    pub format: SchemeFormat,
}

/// The bundled Sublime themes, vendored under
/// `assets/themes/` (see `SOURCES.md` there for source URLs and
/// licences).
pub const BUNDLED_THEMES: &[BundledTheme] = &[
    BundledTheme {
        name: "dracula",
        label: "Dracula",
        aliases: &[],
        text: include_str!("../assets/themes/Dracula.tmTheme"),
        format: SchemeFormat::TmTheme,
    },
    BundledTheme {
        name: "mars-peacock",
        label: "Mars Peacock",
        aliases: &["mars"],
        text: include_str!("../assets/themes/MarsPeacock.tmTheme"),
        format: SchemeFormat::TmTheme,
    },
    BundledTheme {
        name: "github",
        label: "GitHub Dark",
        aliases: &[],
        text: include_str!("../assets/themes/GitHub Dark.sublime-color-scheme"),
        format: SchemeFormat::SublimeScheme,
    },
    BundledTheme {
        name: "andromeda",
        label: "Andromeda",
        aliases: &[],
        text: include_str!("../assets/themes/Andromeda.sublime-color-scheme"),
        format: SchemeFormat::SublimeScheme,
    },
];

/// Finds a bundled theme by setting name (case-insensitive;
/// aliases included, so `"mars"` resolves to Mars Peacock).
pub fn bundled_theme(name: &str) -> Option<&'static BundledTheme> {
    let trimmed = name.trim();
    BUNDLED_THEMES.iter().find(|theme| {
        theme.name.eq_ignore_ascii_case(trimmed)
            || theme
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(trimmed))
    })
}

/// Parses a bundled theme; `None` only if the vendored file is
/// somehow malformed (the vendored-theme tests guard this).
pub fn bundled_theme_parsed(theme: &BundledTheme) -> Option<Theme> {
    let result = match theme.format {
        SchemeFormat::TmTheme => theme_from_tmtheme_str(theme.text),
        SchemeFormat::SublimeScheme => theme_from_sublime_scheme_str(theme.text),
    };
    result.ok()
}

/// The fallback theme for unset/unknown/broken settings: the
/// bundled default (`dracula`), or the dark builtin if even that
/// cannot be parsed.
fn default_theme() -> Theme {
    bundled_theme(DEFAULT_THEME_NAME)
        .and_then(bundled_theme_parsed)
        .unwrap_or_else(Theme::dark)
}

/// Candidate file paths for a custom theme name, in search order:
/// the data directory's `themes/` folder first, then the workspace
/// project's `.editor/themes/` folder; within each folder
/// `.tmTheme`, then `.sublime-color-scheme`, then `.json`.
pub fn theme_file_candidates(
    name: &str,
    data_dir: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    let extensions = ["tmTheme", "sublime-color-scheme", "json"];
    if let Some(dir) = data_dir {
        for ext in extensions {
            paths.push(dir.join("themes").join(format!("{name}.{ext}")));
        }
    }
    if let Some(root) = workspace_root {
        for ext in extensions {
            paths.push(
                root.join(".editor")
                    .join("themes")
                    .join(format!("{name}.{ext}")),
            );
        }
    }
    paths
}

/// One row of the theme picker: the setting `name` to persist and
/// the display `label`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeChoice {
    /// Setting name (`"auto"`, `"dark"`, `"light"`, a bundled
    /// name, or a user theme's file stem).
    pub name: String,
    /// Picker display name.
    pub label: String,
}

/// Theme names offered by user files in `themes/` folders (data
/// dir first, then workspace), de-duplicated case-insensitively
/// and sorted; stems of `.tmTheme`, `.sublime-color-scheme`, and
/// `.json` files. Unreadable folders yield no names.
pub fn user_theme_names(
    data_dir: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) -> Vec<String> {
    let mut folders: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = data_dir {
        folders.push(dir.join("themes"));
    }
    if let Some(root) = workspace_root {
        folders.push(root.join(".editor").join("themes"));
    }
    let mut names: Vec<String> = Vec::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            let Some(stem) = file_name
                .strip_suffix(".tmTheme")
                .or_else(|| file_name.strip_suffix(".sublime-color-scheme"))
                .or_else(|| file_name.strip_suffix(".json"))
            else {
                continue;
            };
            if !stem.is_empty() && !names.iter().any(|known| known.eq_ignore_ascii_case(stem)) {
                names.push(stem.to_string());
            }
        }
    }
    names.sort();
    names
}

/// Every theme the picker offers, in display order: `Auto`,
/// `Dark`, `Light`, the bundled themes, then user themes whose
/// names do not shadow an earlier entry.
pub fn theme_choices(
    data_dir: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) -> Vec<ThemeChoice> {
    let mut choices = vec![
        ThemeChoice {
            name: "auto".to_string(),
            label: "Auto".to_string(),
        },
        ThemeChoice {
            name: "dark".to_string(),
            label: "Dark".to_string(),
        },
        ThemeChoice {
            name: "light".to_string(),
            label: "Light".to_string(),
        },
    ];
    for theme in BUNDLED_THEMES {
        choices.push(ThemeChoice {
            name: theme.name.to_string(),
            label: theme.label.to_string(),
        });
    }
    for name in user_theme_names(data_dir, workspace_root) {
        if choices
            .iter()
            .any(|choice| choice.name.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        choices.push(ThemeChoice {
            label: name.clone(),
            name,
        });
    }
    choices
}

/// Parses an existing settings document into a JSON object map;
/// unparseable or missing input starts from an empty object.
fn settings_object(existing: Option<&str>) -> serde_json::Map<String, serde_json::Value> {
    existing
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn settings_text(object: serde_json::Map<String, serde_json::Value>) -> String {
    let mut text =
        serde_json::to_string_pretty(&serde_json::Value::Object(object)).unwrap_or_default();
    text.push('\n');
    text
}

/// Settings-file JSON with `theme_name` set: the existing
/// document's other keys (e.g. `font_size`) are preserved;
/// unparseable or missing input starts from an empty object.
pub fn settings_json_with_theme(existing: Option<&str>, theme_name: &str) -> String {
    let mut object = settings_object(existing);
    object.insert(
        "theme".to_string(),
        serde_json::Value::String(theme_name.to_string()),
    );
    settings_text(object)
}

/// Settings-file JSON with theme, font size, and font family set:
/// the existing document's other keys are preserved; unparseable
/// or missing input starts from an empty object. A non-finite or
/// out-of-range `font_size` is clamped into the accepted range
/// (6..=72 points) so a corrupt value cannot poison startup.
#[allow(clippy::too_many_arguments)]
pub fn settings_json_with_prefs(
    existing: Option<&str>,
    theme_name: &str,
    font_size: f32,
    font_family: &str,
    sidebar_font_size: f32,
    sidebar_font_family: &str,
    tab_size: u32,
    translate_tabs_to_spaces: bool,
    show_whitespaces: bool,
) -> String {
    let mut object = settings_object(existing);
    object.insert(
        "theme".to_string(),
        serde_json::Value::String(theme_name.to_string()),
    );
    let size_f32 = if font_size.is_finite() {
        font_size.clamp(6.0, 72.0)
    } else {
        14.0
    };
    let size = serde_json::Number::from_f64(size_f32 as f64)
        .map(serde_json::Value::Number)
        .unwrap_or_else(|| serde_json::Value::from(14));
    object.insert("font_size".to_string(), size);
    object.insert(
        "font_family".to_string(),
        serde_json::Value::String(font_family.to_string()),
    );
    let sidebar_size_f32 = if sidebar_font_size.is_finite() {
        sidebar_font_size.clamp(6.0, 72.0)
    } else {
        size_f32
    };
    let sidebar_size = serde_json::Number::from_f64(sidebar_size_f32 as f64)
        .map(serde_json::Value::Number)
        .unwrap_or_else(|| serde_json::Value::from(14));
    object.insert("sidebar_font_size".to_string(), sidebar_size);
    object.insert(
        "sidebar_font_family".to_string(),
        serde_json::Value::String(sidebar_font_family.to_string()),
    );
    object.insert(
        "tab_size".to_string(),
        serde_json::Value::from(tab_size.clamp(1, 16)),
    );
    object.insert(
        "translate_tabs_to_spaces".to_string(),
        serde_json::Value::from(translate_tabs_to_spaces),
    );
    object.insert(
        "show_whitespaces".to_string(),
        serde_json::Value::from(show_whitespaces),
    );
    settings_text(object)
}

/// Persists theme + font size + font family + indent settings
/// into `<data_dir>/settings.json` (the same file/shaping
/// `editor-app` reads; other keys — including per-language
/// `syntax_settings` — are preserved). Written atomically (temp
/// file + rename, like the session file). Errors are returned
/// for the caller to surface as a notice — the change still
/// applies for the session.
#[allow(clippy::too_many_arguments)]
pub fn persist_settings(
    data_dir: &std::path::Path,
    theme_name: &str,
    font_size: f32,
    font_family: &str,
    sidebar_font_size: f32,
    sidebar_font_family: &str,
    tab_size: u32,
    translate_tabs_to_spaces: bool,
    show_whitespaces: bool,
) -> Result<(), String> {
    std::fs::create_dir_all(data_dir)
        .map_err(|err| format!("could not create {}: {err}", data_dir.display()))?;
    let path = data_dir.join("settings.json");
    let existing = std::fs::read_to_string(&path).ok();
    let text = settings_json_with_prefs(
        existing.as_deref(),
        theme_name,
        font_size,
        font_family,
        sidebar_font_size,
        sidebar_font_family,
        tab_size,
        translate_tabs_to_spaces,
        show_whitespaces,
    );
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)
        .map_err(|err| format!("could not write {}: {err}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|err| format!("could not save {}: {err}", path.display()))
}

/// Persists the theme setting into `<data_dir>/settings.json`
/// (the same file/shaping `editor-app` reads; other keys are
/// preserved). Written atomically (temp file + rename, like the
/// session file). Errors are returned for the caller to surface
/// as a notice — the theme still applies for the session.
pub fn persist_theme_name(data_dir: &std::path::Path, theme_name: &str) -> Result<(), String> {
    std::fs::create_dir_all(data_dir)
        .map_err(|err| format!("could not create {}: {err}", data_dir.display()))?;
    let path = data_dir.join("settings.json");
    let existing = std::fs::read_to_string(&path).ok();
    let text = settings_json_with_theme(existing.as_deref(), theme_name);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)
        .map_err(|err| format!("could not write {}: {err}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|err| format!("could not save {}: {err}", path.display()))
}

/// Resolves a theme setting name to a concrete theme.
/// Precedence: `"dark"`/`"light"` builtins (any case) and
/// `"auto"` (resolved by the caller against the live window
/// theme; dark here) first, then user theme files in
/// [`theme_file_candidates`] (`.tmTheme`, `.sublime-color-scheme`,
/// and flat/Sublime `.json`), then the bundled Sublime themes
/// ([`bundled_theme`]). An empty name selects the default theme
/// (`dracula`). On any file/parse problem the default theme is
/// returned with a notice for the status bar — never a panic.
pub fn resolve_theme(
    name: &str,
    data_dir: Option<&std::path::Path>,
    workspace_root: Option<&std::path::Path>,
) -> (Theme, Option<String>) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return (default_theme(), None);
    }
    if trimmed.eq_ignore_ascii_case("dark") || trimmed.eq_ignore_ascii_case("auto") {
        return (Theme::dark(), None);
    }
    if trimmed.eq_ignore_ascii_case("light") {
        return (Theme::light(), None);
    }
    for candidate in theme_file_candidates(trimmed, data_dir, workspace_root) {
        match std::fs::read_to_string(&candidate) {
            Ok(text) => match theme_from_file_text(&text, &candidate) {
                Ok(theme) => return (theme, None),
                Err(err) => {
                    return (
                        default_theme(),
                        Some(format!(
                            "Theme \"{trimmed}\" failed to load ({}): {err}; using Dracula",
                            candidate.display()
                        )),
                    );
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return (
                    default_theme(),
                    Some(format!(
                        "Theme \"{trimmed}\" could not be read ({}): {err}; using Dracula",
                        candidate.display()
                    )),
                );
            }
        }
    }
    if let Some(theme) = bundled_theme(trimmed) {
        return match bundled_theme_parsed(theme) {
            Some(parsed) => (parsed, None),
            None => (
                Theme::dark(),
                Some(format!(
                    "Bundled theme \"{trimmed}\" failed to load; using Dark"
                )),
            ),
        };
    }
    (
        default_theme(),
        Some(format!("Theme \"{trimmed}\" not found; using Dracula")),
    )
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_families_map_to_distinct_colours() {
        let theme = Theme::dark();
        assert_ne!(theme.scope_color("keyword"), theme.scope_color("string"));
        assert_ne!(theme.scope_color("comment"), theme.scope_color("type"));
        assert_eq!(
            theme.scope_color("keyword.control.rust"),
            theme.scope_color("keyword")
        );
        assert_eq!(
            theme.scope_color("something-unknown"),
            theme.foreground,
            "unknown scopes fall back to foreground"
        );
    }

    #[test]
    fn light_theme_is_bright_with_dark_text() {
        let theme = Theme::light();
        assert!(theme.background.iter().all(|c| *c > 200));
        assert!(theme.foreground.iter().all(|c| *c < 100));
        assert_ne!(
            theme.scope_color("keyword"),
            Theme::dark().scope_color("keyword")
        );
    }

    #[test]
    fn hex_parsing_accepts_hash_and_bare() {
        assert_eq!(parse_hex_color("#a1B2c3"), Some([0xa1, 0xb2, 0xc3]));
        assert_eq!(parse_hex_color("112233"), Some([0x11, 0x22, 0x33]));
        assert_eq!(parse_hex_color("#123"), None);
        assert_eq!(parse_hex_color("#gggggg"), None);
        assert_eq!(parse_hex_color(""), None);
    }

    #[test]
    fn json_overrides_fields_and_scopes_over_base() {
        let theme = theme_from_json_str(
            r##"{"background": "#000000", "keyword": "#ff0000", "future_key": "#123456"}"##,
            Theme::dark(),
        )
        .unwrap();
        assert_eq!(theme.background, [0, 0, 0]);
        assert_eq!(theme.scope_color("keyword"), [0xff, 0, 0]);
        // Unmentioned fields keep the base (dark) values.
        assert_eq!(theme.foreground, Theme::dark().foreground);
    }

    #[test]
    fn json_bad_colour_is_error_not_panic() {
        assert!(theme_from_json_str(r#"{"background": "red"}"#, Theme::dark()).is_err());
        assert!(theme_from_json_str("{nope", Theme::dark()).is_err());
        assert!(theme_from_json_str("[1,2]", Theme::dark()).is_err());
    }

    #[test]
    fn resolve_builtins_and_missing_custom() {
        let dir = std::env::temp_dir().join(format!("rustedit-theme-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        assert_eq!(resolve_theme("dark", None, None).0, Theme::dark());
        assert_eq!(resolve_theme("LIGHT", None, None).0, Theme::light());
        assert_eq!(resolve_theme("auto", None, None).0, Theme::dark());
        // Unknown names and the empty (unset) name fall back to
        // the default theme (bundled Dracula), not dark.
        let dracula = resolve_theme("dracula", Some(&dir), None);
        assert!(dracula.1.is_none());
        let (theme, notice) = resolve_theme("nope", Some(&dir), None);
        assert_eq!(theme, dracula.0);
        assert!(notice.unwrap().contains("not found"));
        assert_eq!(resolve_theme("", None, None).0, dracula.0);

        // Custom file in the data dir wins; workspace file is the
        // fallback when the data dir has no such theme.
        std::fs::write(
            dir.join("themes").join("mine.json"),
            r##"{"background": "#101010"}"##,
        )
        .unwrap();
        let (theme, notice) = resolve_theme("mine", Some(&dir), None);
        assert_eq!(theme.background, [0x10, 0x10, 0x10]);
        assert!(notice.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vendored_dracula_parses_with_its_documented_globals() {
        // Expected values verified against the vendored file
        // (dracula/sublime Dracula.tmTheme v1.4.3, MIT).
        let theme = theme_from_tmtheme_str(BUNDLED_THEMES[0].text).unwrap();
        assert_eq!(theme.background, [0x28, 0x2a, 0x36]);
        assert_eq!(theme.foreground, [0xf8, 0xf8, 0xf2]);
        assert_eq!(theme.selection, [0x44, 0x47, 0x5a]);
        assert_eq!(theme.scope_color("comment"), [0x62, 0x72, 0xa4]);
        // The file's plain `string` rule is #f1fa8c, but later
        // dictionary-value rules whose selectors also contain
        // `string` (#ffb86c) overwrite the same field in document
        // order, so the mapped string colour is #ffb86c.
        assert_eq!(theme.scope_color("string"), [0xff, 0xb8, 0x6c]);
        assert_eq!(theme.scope_color("keyword"), [0xff, 0x79, 0xc6]);
        assert_eq!(theme.scope_color("constant.numeric"), [0xbd, 0x93, 0xf9]);
    }

    #[test]
    fn every_bundled_theme_parses_to_a_nonbuiltin_background() {
        let builtin_bgs = [Theme::dark().background, Theme::light().background];
        for bundled in BUNDLED_THEMES {
            let theme = bundled_theme_parsed(bundled)
                .unwrap_or_else(|| panic!("bundled theme {} must parse", bundled.name));
            assert!(
                !builtin_bgs.contains(&theme.background),
                "{} background {:?} must differ from both builtins",
                bundled.name,
                theme.background
            );
        }
        // The vendored GitHub Dark scheme (real file) globals.
        let github = bundled_theme_parsed(bundled_theme("github").unwrap()).unwrap();
        assert_eq!(github.background, [0x0d, 0x11, 0x17]);
        assert_eq!(github.foreground, [0xe6, 0xed, 0xf3]);
        assert_eq!(github.scope_color("comment"), [0x8b, 0x94, 0x9e]);
        // Mars Peacock (Colorsublime) globals from the vendored file.
        let mars = bundled_theme_parsed(bundled_theme("mars").unwrap()).unwrap();
        assert_eq!(mars.background, [0x2e, 0x2b, 0x28]);
        assert_eq!(mars.foreground, [0xed, 0xe7, 0xcb]);
        // Andromeda globals from the converted scheme (EliverLara
        // VS Code palette: editor.background #23262E).
        let andromeda = bundled_theme_parsed(bundled_theme("andromeda").unwrap()).unwrap();
        assert_eq!(andromeda.background, [0x23, 0x26, 0x2e]);
        assert_eq!(andromeda.foreground, [0xd5, 0xce, 0xd9]);
    }

    #[test]
    fn sublime_scheme_scope_mapping_and_variables() {
        let text = r##"{
            "variables": {"bg": "#101014", "fg": "#d6d6e0", "kw": "#ff0000"},
            "globals": {
                "background": "var(bg)", "foreground": "var(fg)",
                "caret": "#00ff00", "line_highlight": "#222222",
                "gutter_foreground": "color(var(fg) alpha(0.5))"
            },
            "scopes": [
                {"scope": "comment", "foreground": "#111111"},
                {"scope": "punctuation.definition.string", "foreground": "#777777"},
                {"scope": "string.quoted.double", "foreground": "#222222"},
                {"scope": "constant.numeric", "foreground": "#333333"},
                {"scope": "constant.language", "foreground": "#333333"},
                {"scope": "keyword.control", "foreground": "var(kw)"},
                {"scope": "storage.type", "foreground": "#ff0000"},
                {"scope": "entity.name.function", "foreground": "#444444"},
                {"scope": "support.function", "foreground": "#444444"},
                {"scope": "entity.name.type.class", "foreground": "#555555"},
                {"scope": "entity.name.tag", "foreground": "#555555"},
                {"scope": "variable.other", "foreground": "#666666"},
                {"scope": "markup.heading", "foreground": "#888888"}
            ]
        }"##;
        let theme = theme_from_sublime_scheme_str(text).unwrap();
        assert_eq!(theme.background, [0x10, 0x10, 0x14]);
        assert_eq!(theme.foreground, [0xd6, 0xd6, 0xe0]);
        assert_eq!(theme.cursor, [0x00, 0xff, 0x00]);
        assert_eq!(theme.current_line, [0x22, 0x22, 0x22]);
        assert_eq!(theme.gutter_foreground, [0xd6, 0xd6, 0xe0]);
        assert_eq!(theme.scope_comment, [0x11, 0x11, 0x11]);
        assert_eq!(theme.scope_string, [0x22, 0x22, 0x22]);
        assert_eq!(theme.scope_number, [0x33, 0x33, 0x33]);
        assert_eq!(theme.scope_keyword, [0xff, 0x00, 0x00]);
        assert_eq!(theme.scope_function, [0x44, 0x44, 0x44]);
        assert_eq!(theme.scope_type, [0x55, 0x55, 0x55]);
        assert_eq!(theme.scope_property, [0x66, 0x66, 0x66]);
        // `punctuation.definition.string` contains "string" and so
        // lands on the string field by documented priority; the
        // plain punctuation rule still maps to punctuation.
        let punct = theme_from_sublime_scheme_str(
            r##"{"globals": {"background": "#000000"}, "scopes": [
                {"scope": "punctuation.separator", "foreground": "#777777"}]}"##,
        )
        .unwrap();
        assert_eq!(punct.scope_punctuation, [0x77, 0x77, 0x77]);
        // Unmatched selectors leave the base foreground in place.
        assert_eq!(theme.scope_color("markup.heading"), theme.foreground);
    }

    #[test]
    fn scheme_colour_forms_and_malformed_schemes() {
        assert_eq!(parse_scheme_color("#abc"), Some([0xaa, 0xbb, 0xcc]));
        assert_eq!(parse_scheme_color("#11223344"), Some([0x11, 0x22, 0x33]));
        assert_eq!(parse_scheme_color("rgb(1, 2, 3)"), Some([1, 2, 3]));
        assert_eq!(parse_scheme_color("rgba(1, 2, 3, 0.5)"), Some([1, 2, 3]));
        assert_eq!(parse_scheme_color("#12"), None);
        // No usable background -> error (caller falls back), no panic.
        assert!(theme_from_sublime_scheme_str("{}").is_err());
        assert!(theme_from_sublime_scheme_str("{nope").is_err());
        assert!(theme_from_tmtheme_str("<plist><dict></dict></plist>").is_err());
        assert!(theme_from_tmtheme_str("not a plist").is_err());
    }

    #[test]
    fn luminance_chooses_light_base_for_bright_backgrounds() {
        assert_eq!(
            base_for_background([0xf5, 0xf5, 0xf0]),
            Theme::light(),
            "bright background -> light base"
        );
        assert_eq!(
            base_for_background([0x10, 0x10, 0x14]),
            Theme::dark(),
            "dark background -> dark base"
        );
        assert!(relative_luminance([255, 255, 255]) > 0.99);
        assert!(relative_luminance([0, 0, 0]) < 0.01);
        // End to end: a bright scheme keeps the light chrome.
        let theme = theme_from_sublime_scheme_str(
            r##"{"globals": {"background": "#fafafa", "foreground": "#111111"}}"##,
        )
        .unwrap();
        assert_eq!(theme.chrome_background, Theme::light().chrome_background);
    }

    #[test]
    fn bundled_aliases_and_user_precedence() {
        assert_eq!(bundled_theme("MARS").unwrap().name, "mars-peacock");
        assert_eq!(bundled_theme("mars-peacock").unwrap().label, "Mars Peacock");
        assert!(bundled_theme("nope").is_none());
        // A user file shadows the bundled theme of the same name.
        let dir = std::env::temp_dir().join(format!("rustedit-theme-prec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::write(
            dir.join("themes").join("dracula.sublime-color-scheme"),
            r##"{"globals": {"background": "#010203", "foreground": "#aabbcc"}}"##,
        )
        .unwrap();
        let (theme, notice) = resolve_theme("dracula", Some(&dir), None);
        assert_eq!(theme.background, [0x01, 0x02, 0x03]);
        assert!(notice.is_none());
        // A malformed user file falls back to the default, no panic.
        std::fs::write(dir.join("themes").join("broken.tmTheme"), "garbage").unwrap();
        let (theme, notice) = resolve_theme("broken", Some(&dir), None);
        assert_eq!(theme.background, [0x28, 0x2a, 0x36]);
        assert!(notice.unwrap().contains("failed to load"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn theme_choices_and_settings_persist_helpers() {
        let choices = theme_choices(None, None);
        let names: Vec<&str> = choices.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "auto",
                "dark",
                "light",
                "dracula",
                "mars-peacock",
                "github",
                "andromeda"
            ]
        );
        // Existing settings keys survive a theme change.
        let text = settings_json_with_theme(
            Some("{\"font_size\": 18.0, \"theme\": \"dark\"}"),
            "dracula",
        );
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["theme"], "dracula");
        assert_eq!(value["font_size"], 18.0);
        // Missing/unparseable existing file starts fresh.
        let text = settings_json_with_theme(Some("{nope"), "github");
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["theme"], "github");
        assert!(value.get("font_size").is_none());
    }

    #[test]
    fn persist_theme_name_roundtrips_through_settings_file() {
        let dir = std::env::temp_dir().join(format!("rustedit-theme-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            "{\"theme\": \"dark\", \"font_size\": 16.0}",
        )
        .unwrap();
        persist_theme_name(&dir, "andromeda").unwrap();
        let text = std::fs::read_to_string(dir.join("settings.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["theme"], "andromeda");
        assert_eq!(value["font_size"], 16.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

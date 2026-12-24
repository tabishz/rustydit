//! Case transforms and comment tokens: pure text helpers shared by
//! [`Editor`](crate::Editor) operations.

/// A case transformation to apply to selected text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaseTransform {
    /// `hello` -> `HELLO`
    Upper,
    /// `HELLO` -> `hello`
    Lower,
    /// `hello world` -> `Hello World` (each alphanumeric run capitalized,
    /// separators preserved)
    Title,
    /// `HelloWorld` / `hello-world` -> `hello_world`
    Snake,
    /// `hello_world` / `HelloWorld` -> `helloWorld`
    Camel,
    /// `HelloWorld` / `hello_world` -> `hello-world`
    Kebab,
}

/// Splits `text` into lowercase word segments: on every non-alphanumeric
/// separator, on lower/digit -> upper transitions, and on acronym
/// boundaries (`HTTPRequest` -> `http`, `request`).
pub fn word_segments(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut segments: Vec<String> = Vec::new();
    let mut current: Vec<char> = Vec::new();
    let flush = |current: &mut Vec<char>, segments: &mut Vec<String>| {
        if !current.is_empty() {
            let lowered: String = current.iter().flat_map(|c| c.to_lowercase()).collect();
            segments.push(lowered);
            current.clear();
        }
    };
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            flush(&mut current, &mut segments);
            continue;
        }
        if !current.is_empty() {
            let prev = chars[i - 1];
            let boundary = (prev.is_lowercase() || prev.is_numeric()) && c.is_uppercase()
                || (prev.is_uppercase()
                    && c.is_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_lowercase()));
            if boundary {
                flush(&mut current, &mut segments);
            }
        }
        current.push(c);
    }
    flush(&mut current, &mut segments);
    segments
}

fn capitalize(segment: &str) -> String {
    let mut chars = segment.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => {
            let mut out: String = first.to_uppercase().collect();
            out.push_str(chars.as_str());
            out
        }
    }
}

/// Applies `kind` to `text` and returns the result. (Empty text -> empty;
/// text with no word segments under Snake/Camel/Kebab -> empty.)
pub fn transform_case_text(text: &str, kind: CaseTransform) -> String {
    match kind {
        CaseTransform::Upper => text.to_uppercase(),
        CaseTransform::Lower => text.to_lowercase(),
        CaseTransform::Title => {
            let mut out = String::with_capacity(text.len());
            let mut at_word_start = true;
            for c in text.chars() {
                if c.is_alphanumeric() {
                    if at_word_start {
                        out.extend(c.to_uppercase());
                        at_word_start = false;
                    } else {
                        out.extend(c.to_lowercase());
                    }
                } else {
                    out.push(c);
                    at_word_start = true;
                }
            }
            out
        }
        CaseTransform::Snake => word_segments(text).join("_"),
        CaseTransform::Kebab => word_segments(text).join("-"),
        CaseTransform::Camel => {
            let mut segments = word_segments(text).into_iter();
            match segments.next() {
                None => String::new(),
                Some(first) => {
                    let mut out = first;
                    for seg in segments {
                        out.push_str(&capitalize(&seg));
                    }
                    out
                }
            }
        }
    }
}

/// Comment markers for a language: an optional line token and an optional
/// block pair, e.g. `//` + `/*` `*/`, or `#` alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommentTokens {
    line: Option<String>,
    block_start: Option<String>,
    block_end: Option<String>,
}

impl CommentTokens {
    /// Line comments only, e.g. `CommentTokens::line("//")`.
    pub fn line(token: impl Into<String>) -> Self {
        Self {
            line: Some(token.into()),
            block_start: None,
            block_end: None,
        }
    }

    /// Block comments only, e.g. `CommentTokens::block("/*", "*/")`.
    pub fn block(start: impl Into<String>, end: impl Into<String>) -> Self {
        Self {
            line: None,
            block_start: Some(start.into()),
            block_end: Some(end.into()),
        }
    }

    /// Both a line token and a block pair.
    pub fn line_and_block(
        line: impl Into<String>,
        start: impl Into<String>,
        end: impl Into<String>,
    ) -> Self {
        Self {
            line: Some(line.into()),
            block_start: Some(start.into()),
            block_end: Some(end.into()),
        }
    }

    /// The line token, if any.
    pub fn line_token(&self) -> Option<&str> {
        self.line.as_deref()
    }

    /// The block-start token, if any.
    pub fn block_start_token(&self) -> Option<&str> {
        self.block_start.as_deref()
    }

    /// The block-end token, if any.
    pub fn block_end_token(&self) -> Option<&str> {
        self.block_end.as_deref()
    }

    /// Whether a line token is available.
    pub fn has_line(&self) -> bool {
        self.line.is_some()
    }

    /// Whether a complete block pair is available.
    pub fn has_block(&self) -> bool {
        self.block_start.is_some() && self.block_end.is_some()
    }
}

/// Byte index of the first non-space/tab char in `content`
/// (`content.len()` if there is none).
fn indent_end(content: &str) -> usize {
    content
        .char_indices()
        .find(|(_, c)| *c != ' ' && *c != '\t')
        .map(|(i, _)| i)
        .unwrap_or(content.len())
}

/// Whether `content` (a single line, no ending) is blank (only spaces/tabs).
pub fn is_blank_line(content: &str) -> bool {
    content.chars().all(|c| c == ' ' || c == '\t')
}

/// Whether the first non-whitespace of `content` starts with `token`.
pub fn is_commented_line(content: &str, token: &str) -> bool {
    !token.is_empty() && content[indent_end(content)..].starts_with(token)
}

/// `token` followed by one space, unless the token already ends with
/// whitespace (or is empty).
fn comment_prefix(token: &str) -> String {
    if token.is_empty() || token.ends_with(|c: char| c.is_whitespace()) {
        token.to_string()
    } else {
        format!("{token} ")
    }
}

/// Comments one line: inserts `token` + space at the indentation point.
/// Blank lines are returned unchanged.
pub fn comment_line(content: &str, token: &str) -> String {
    if is_blank_line(content) {
        return content.to_string();
    }
    let at = indent_end(content);
    format!(
        "{}{}{}",
        &content[..at],
        comment_prefix(token),
        &content[at..]
    )
}

/// Uncomments one line: removes `token` and one following space at the
/// indentation point. Lines not starting with `token` are unchanged.
pub fn uncomment_line(content: &str, token: &str) -> String {
    let at = indent_end(content);
    let rest = &content[at..];
    if token.is_empty() || !rest.starts_with(token) {
        return content.to_string();
    }
    let after = &rest[token.len()..];
    let after = after.strip_prefix(' ').unwrap_or(after);
    format!("{}{}", &content[..at], after)
}

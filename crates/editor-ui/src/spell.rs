//! Pure spell-checking logic: hunspell `.dic` parsing, word
//! tokenizing, misspelling detection, and edit-distance
//! suggestions. No GUI types; `app.rs` owns loading dictionary
//! files, deciding which scopes to check per language, and
//! rendering the red underlines.
//!
//! Dictionary format (hunspell `.dic`, affix flags ignored —
//! version 1): an optional first line holding a word count,
//! then one word per line, optionally `word/FLAGS` and optional
//! morphological fields after whitespace. Only the word itself
//! (before `/`) is kept, lowercased; affix expansion is *not*
//! attempted, so correctly-affixed forms whose root is listed
//! (e.g. `worlds` for `world/S`) will be flagged — a documented
//! approximation of the PLAN.md Phase 4 spike.

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Buffers larger than this (in bytes) are not spell-checked;
/// `app.rs` skips them silently. The check is a capped
/// synchronous pass on the UI thread (see README), so the cap
/// bounds the worst-case pause.
pub const MAX_CHECK_BYTES: usize = 512 * 1024;

/// Maximum Levenshtein distance for a suggestion.
pub const MAX_SUGGESTION_DISTANCE: usize = 2;
/// Maximum suggestions returned for one word.
pub const MAX_SUGGESTIONS: usize = 5;

/// A parsed dictionary: lowercased words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dictionary {
    words: HashSet<String>,
}

impl Dictionary {
    /// Number of words in the dictionary.
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// Whether the dictionary has no words.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Whether `word` is in the dictionary (case-insensitive).
    pub fn contains(&self, word: &str) -> bool {
        self.words.contains(&word.to_lowercase())
    }

    /// All dictionary words (lowercased, unordered).
    pub fn words(&self) -> impl Iterator<Item = &str> {
        self.words.iter().map(String::as_str)
    }
}

/// Parses hunspell `.dic` text (see module docs). Never fails:
/// blank lines and a leading numeric count line are skipped.
pub fn parse_dictionary(text: &str) -> Dictionary {
    let mut words = HashSet::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // Hunspell header: a bare count on the first line.
        if i == 0 && line.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        // Word is the first whitespace-separated field, up to `/`.
        let field = line.split_whitespace().next().unwrap_or("");
        let word = field.split('/').next().unwrap_or("");
        if !word.is_empty() {
            words.insert(word.to_lowercase());
        }
    }
    Dictionary { words }
}

/// Candidate dictionary file paths in search order: the data
/// dir, the system hunspell locations, then every `.dic` file
/// in the workspace `.editor/dict/` (sorted by name).
pub fn dictionary_candidates(
    data_dir: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = data_dir {
        paths.push(dir.join("dict").join("en_US.dic"));
    }
    paths.push(PathBuf::from("/usr/share/hunspell/en_US.dic"));
    paths.push(PathBuf::from("/opt/homebrew/share/hunspell/en_US.dic"));
    if let Some(root) = workspace_root {
        let dir = root.join(".editor").join("dict");
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("dic"))
                })
                .collect();
            found.sort();
            paths.extend(found);
        }
    }
    paths
}

/// Loads and merges every existing candidate dictionary.
/// Returns `None` when no candidate yields any word — the
/// caller must then report "no dictionary" and highlight
/// nothing (never fake a clean bill of health).
pub fn load_dictionary(
    data_dir: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Option<Dictionary> {
    let mut merged = Dictionary::default();
    for path in dictionary_candidates(data_dir, workspace_root) {
        if let Ok(text) = std::fs::read_to_string(&path) {
            merged.words.extend(parse_dictionary(&text).words);
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some(merged)
    }
}

/// One alphabetic word token in a buffer, as a char range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordToken {
    pub char_range: Range<usize>,
    pub text: String,
}

/// Splits `text` into maximal runs of alphabetic characters
/// (Unicode `is_alphabetic`), with char-index ranges.
pub fn tokenize_words(text: &str) -> Vec<WordToken> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    let mut current = String::new();
    for (i, c) in text.chars().enumerate() {
        if c.is_alphabetic() {
            if start.is_none() {
                start = Some(i);
            }
            current.push(c);
        } else if let Some(s) = start.take() {
            tokens.push(WordToken {
                char_range: s..i,
                text: std::mem::take(&mut current),
            });
        }
    }
    if let Some(s) = start {
        let end = s + current.chars().count();
        tokens.push(WordToken {
            char_range: s..end,
            text: current,
        });
    }
    tokens
}

/// Whether `word` should be reported as misspelled against
/// `dict`. Skipped (never flagged): single characters (`a`,
/// `I`, the `t` of `don't`) and all-uppercase tokens longer
/// than one letter (acronyms). Lookup is case-insensitive.
pub fn is_misspelled(word: &str, dict: &Dictionary) -> bool {
    if word.chars().count() < 2 {
        return false;
    }
    if word.chars().all(|c| c.is_uppercase()) {
        return false; // acronym
    }
    !dict.contains(word)
}

/// One misspelled word found in a buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Misspelling {
    /// Char range of the word in the buffer.
    pub char_range: Range<usize>,
    pub word: String,
}

/// Finds misspellings in `text`. When `scopes` is `Some`, only
/// tokens fully inside one of the given char ranges are
/// checked; `None` checks the whole buffer.
pub fn misspellings(
    text: &str,
    dict: &Dictionary,
    scopes: Option<&[Range<usize>]>,
) -> Vec<Misspelling> {
    tokenize_words(text)
        .into_iter()
        .filter(|tok| match scopes {
            None => true,
            Some(ranges) => ranges
                .iter()
                .any(|r| tok.char_range.start >= r.start && tok.char_range.end <= r.end),
        })
        .filter(|tok| is_misspelled(&tok.text, dict))
        .map(|tok| Misspelling {
            char_range: tok.char_range,
            word: tok.text,
        })
        .collect()
}

/// Whether a buffer of `byte_len` bytes is within the
/// synchronous-check cap ([`MAX_CHECK_BYTES`]).
pub fn within_check_cap(byte_len: usize) -> bool {
    byte_len <= MAX_CHECK_BYTES
}

/// Levenshtein edit distance over chars.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Up to [`MAX_SUGGESTIONS`] dictionary words within edit
/// distance [`MAX_SUGGESTION_DISTANCE`] of `word`, best first
/// (distance, then alphabetical). Returned in dictionary
/// (lowercase) form; use [`apply_case_pattern`] for display.
pub fn suggestions(word: &str, dict: &Dictionary) -> Vec<String> {
    let needle = word.to_lowercase();
    let needle_len = needle.chars().count();
    let mut scored: Vec<(usize, &str)> = Vec::new();
    for cand in dict.words() {
        let len_diff = cand.chars().count().abs_diff(needle_len);
        if len_diff > MAX_SUGGESTION_DISTANCE {
            continue;
        }
        let d = edit_distance(&needle, cand);
        if d <= MAX_SUGGESTION_DISTANCE {
            scored.push((d, cand));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored.truncate(MAX_SUGGESTIONS);
    scored.into_iter().map(|(_, w)| w.to_string()).collect()
}

/// Applies `original`'s casing to a (lowercase) suggestion:
/// all-uppercase stays all-uppercase, a capitalised word keeps
/// its capital, anything else uses the suggestion as-is.
pub fn apply_case_pattern(original: &str, suggestion: &str) -> String {
    let mut chars = original.chars();
    let Some(first) = chars.next() else {
        return suggestion.to_string();
    };
    if original.chars().count() > 1 && original.chars().all(|c| c.is_uppercase()) {
        return suggestion.to_uppercase();
    }
    if first.is_uppercase() {
        let mut out = String::with_capacity(suggestion.len());
        let mut s_chars = suggestion.chars();
        if let Some(s_first) = s_chars.next() {
            out.extend(s_first.to_uppercase());
            out.push_str(s_chars.as_str());
        }
        out
    } else {
        suggestion.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = "5\nhello\nworld/S\ncat\ncats\nthe\n";

    fn words_of(v: &[Misspelling]) -> Vec<&str> {
        v.iter().map(|m| m.word.as_str()).collect()
    }

    #[test]
    fn parse_skips_count_header_and_flags() {
        let dict = parse_dictionary(FIXTURE);
        assert_eq!(dict.len(), 5);
        assert!(dict.contains("hello"));
        assert!(dict.contains("WORLD")); // case-insensitive, flags stripped
        assert!(!dict.contains("5"));
    }

    #[test]
    fn parse_ignores_morphology_and_blanks() {
        let dict = parse_dictionary("2\napple po:noun\n\nbanana  ab:xyz\n");
        assert!(dict.contains("apple"));
        assert!(dict.contains("banana"));
        assert_eq!(dict.len(), 2);
    }

    #[test]
    fn tokenize_alphabetic_runs_with_char_ranges() {
        let toks = tokenize_words("hi, wurld! don't");
        let got: Vec<(&str, Range<usize>)> = toks
            .iter()
            .map(|t| (t.text.as_str(), t.char_range.clone()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("hi", 0..2),
                ("wurld", 4..9),
                ("don", 11..14),
                ("t", 15..16),
            ]
        );
    }

    #[test]
    fn misspellings_whole_buffer() {
        let dict = parse_dictionary(FIXTURE);
        let text = "hello wurld NASA cat";
        // NASA is an acronym (skipped); cat is known.
        assert_eq!(words_of(&misspellings(text, &dict, None)), vec!["wurld"]);
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn misspellings_scoped_to_ranges() {
        let dict = parse_dictionary(FIXTURE);
        let text = "wurld hello wurld";
        // Only the second wurld (chars 12..17) is in scope.
        let scope = [12..17];
        let found = misspellings(text, &dict, Some(&scope));
        assert_eq!(words_of(&found), vec!["wurld"]);
        assert_eq!(found[0].char_range, 12..17);
    }

    #[test]
    fn single_chars_and_acronyms_never_flagged() {
        let dict = parse_dictionary(FIXTURE);
        assert!(!is_misspelled("a", &dict));
        assert!(!is_misspelled("I", &dict));
        assert!(!is_misspelled("NASA", &dict));
        assert!(is_misspelled("wurld", &dict));
        assert!(!is_misspelled("Hello", &dict));
    }

    #[test]
    fn suggestions_rank_and_cap() {
        let dict = parse_dictionary(FIXTURE);
        let s = suggestions("helo", &dict);
        assert_eq!(s.first().map(String::as_str), Some("hello"));
        let s = suggestions("cta", &dict);
        assert!(s.contains(&"cat".to_string()), "got {s:?}");
        assert!(s.len() <= MAX_SUGGESTIONS);
        assert!(suggestions("zzzzqq", &dict).is_empty());
    }

    #[test]
    fn edit_distance_basics() {
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("", "ab"), 2);
        assert_eq!(edit_distance("same", "same"), 0);
    }

    #[test]
    fn case_pattern_preserved() {
        assert_eq!(apply_case_pattern("Wurld", "world"), "World");
        assert_eq!(apply_case_pattern("wurld", "world"), "world");
        assert_eq!(apply_case_pattern("WURLD", "world"), "WORLD");
    }

    #[test]
    fn check_cap_boundary() {
        assert!(within_check_cap(MAX_CHECK_BYTES));
        assert!(!within_check_cap(MAX_CHECK_BYTES + 1));
    }

    #[test]
    fn candidate_paths_order_and_workspace_glob() {
        let base = std::env::temp_dir().join(format!("rustedit-spell-test-{}", std::process::id()));
        let dict_dir = base.join(".editor").join("dict");
        std::fs::create_dir_all(&dict_dir).unwrap();
        std::fs::write(dict_dir.join("b.dic"), "beta\n").unwrap();
        std::fs::write(dict_dir.join("a.dic"), "alpha\n").unwrap();
        std::fs::write(dict_dir.join("ignore.txt"), "nope\n").unwrap();
        let paths = dictionary_candidates(Some(&base), Some(&base));
        assert_eq!(paths[0], base.join("dict").join("en_US.dic"));
        assert_eq!(paths[1], PathBuf::from("/usr/share/hunspell/en_US.dic"));
        assert_eq!(
            paths[2],
            PathBuf::from("/opt/homebrew/share/hunspell/en_US.dic")
        );
        assert_eq!(paths[3], dict_dir.join("a.dic"));
        assert_eq!(paths[4], dict_dir.join("b.dic"));
        let dict = load_dictionary(Some(&base), Some(&base)).unwrap();
        assert!(dict.contains("alpha") && dict.contains("beta"));
        let _ = std::fs::remove_dir_all(&base);
    }
}

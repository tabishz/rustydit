//! Built-in JSON prettify (pure): parse with serde_json and emit
//! `serde_json::to_string_pretty` (2-space indent). App applies the
//! result as ONE undoable `editor-core` edit (whole buffer, or the
//! current selection when non-empty). Invalid JSON is a non-fatal
//! `Err` carrying the parser message; App leaves the buffer
//! untouched and shows it in the status bar.
//!
//! Note: serde_json is depended on with `preserve_order`, so object
//! key order is kept as written. Number formatting follows
//! serde_json (e.g. `1e2` may print as `100.0`).

/// Pretty-prints `text` as JSON (no trailing newline added).
/// Leading/trailing whitespace around the value is accepted.
pub fn prettify_json(text: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    serde_json::to_string_pretty(&value).map_err(|e| format!("could not format JSON: {e}"))
}

/// Pretty-prints a whole document, preserving a single trailing
/// newline when the input ended with one (editor files convention).
pub fn prettify_json_document(text: &str) -> Result<String, String> {
    let mut out = prettify_json(text)?;
    if text.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prettifies_object_and_array() {
        let out = prettify_json(r#"{"b":1,"a":[1,2,{"x":true}]}"#).unwrap();
        // Round-trips to the same value.
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["a"][2]["x"], serde_json::json!(true));
        // Pretty shape: 2-space indent, one key per line.
        assert!(out.contains(",\n"), "{out}");
        assert!(out.contains("  \"b\""), "{out}");
    }

    #[test]
    fn preserves_key_order() {
        let out = prettify_json(r#"{"z":1,"a":2,"m":3}"#).unwrap();
        let z = out.find("\"z\"").unwrap();
        let a = out.find("\"a\"").unwrap();
        let m = out.find("\"m\"").unwrap();
        assert!(z < a && a < m, "key order changed: {out}");
    }

    #[test]
    fn scalars_and_surrounding_whitespace() {
        assert_eq!(prettify_json("  42 ").unwrap(), "42");
        assert_eq!(prettify_json("\"hi\"").unwrap(), "\"hi\"");
        assert_eq!(prettify_json("true").unwrap(), "true");
        assert_eq!(prettify_json("[]").unwrap(), "[]");
        assert_eq!(prettify_json("{}").unwrap(), "{}");
    }

    #[test]
    fn invalid_json_is_an_error_not_a_panic() {
        for bad in ["", " ", "{", "[1,]", "{'a':1}", "nul", "{\"a\":}"] {
            let err = prettify_json(bad).unwrap_err();
            assert!(err.contains("invalid JSON"), "{bad:?} -> {err}");
        }
    }

    #[test]
    fn document_preserves_trailing_newline() {
        let out = prettify_json_document("{\"a\":1}\n").unwrap();
        assert!(out.ends_with("}\n"), "{out:?}");
        let out = prettify_json_document("{\"a\":1}").unwrap();
        assert!(!out.ends_with('\n'), "{out:?}");
        // CRLF input parses fine; output uses LF pretty format.
        let out = prettify_json_document("{\"a\":1}\r\n").unwrap();
        assert!(out.ends_with("}\n"), "{out:?}");
    }
}

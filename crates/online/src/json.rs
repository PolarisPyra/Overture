//! Lenient accessors for the loosely typed JSON many music APIs return.
//!
//! Last.fm in particular returns numbers as strings, single-element lists as bare objects and
//! text under `#text` keys; these helpers flatten those quirks.

// Rust guideline compliant 2026-10-09

use serde_json::Value;

/// Returns the items of a list, treating a bare object as a one-element list.
pub(crate) fn list(value: Option<&Value>) -> Vec<&Value> {
    match value {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(item @ Value::Object(_)) => vec![item],
        _ => Vec::new(),
    }
}

/// Returns a non-empty string, accepting numbers and `{"#text": ...}` objects too.
pub(crate) fn text(value: Option<&Value>) -> Option<String> {
    let text = match value? {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        object @ Value::Object(_) => return text(object.get("#text")),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

/// Returns an unsigned number, accepting numeric strings.
pub(crate) fn uint(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f.round() as u64)),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| *f >= 0.0)
            .map(|f| f.round() as u64),
        _ => None,
    }
}

/// Returns a floating point number, accepting numeric strings.
pub(crate) fn float(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Returns a boolean, accepting `0`/`1` numbers and strings.
pub(crate) fn flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|n| n != 0),
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quirks() {
        let value = json!({"a": {"x": 1}, "n": "42", "t": {"#text": "hi"}, "f": "1", "e": ""});
        assert_eq!(list(value.get("a")).len(), 1);
        assert_eq!(uint(value.get("n")), Some(42));
        assert_eq!(text(value.get("t")).as_deref(), Some("hi"));
        assert_eq!(text(value.get("e")), None);
        assert!(flag(value.get("f")));
        assert_eq!(float(value.get("n")), Some(42.0));
    }
}

//! Lenient accessors over `serde_json::Value`.
//!
//! Media servers are inconsistent about JSON types: ids arrive as numbers or strings, booleans
//! as `"true"` or `1`, and single-element arrays as bare objects (legacy Subsonic). Reading
//! through these helpers instead of strict serde structs keeps parsing tolerant.

// Rust guideline compliant 2026-10-09

use serde_json::Value;

/// Receives one page of a paged listing: the items, the number fetched so far and the total.
pub(crate) type PageSink<'a> = dyn FnMut(&[Value], u64, Option<u64>) + 'a;

/// String field; numbers are converted, empty strings become `None`.
pub(crate) fn s(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Unsigned integer field; floats are truncated and numeric strings parsed.
pub(crate) fn u(value: &Value, key: &str) -> Option<u64> {
    match value.get(key)? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(text) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| *f >= 0.0)
            .map(|f| f as u64),
        _ => None,
    }
}

/// Signed integer field.
pub(crate) fn i(value: &Value, key: &str) -> Option<i64> {
    match value.get(key)? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64)),
        Value::String(text) => text.trim().parse::<f64>().ok().map(|f| f as i64),
        _ => None,
    }
}

/// Floating point field.
pub(crate) fn f(value: &Value, key: &str) -> Option<f64> {
    match value.get(key)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// Boolean field; accepts `true`, `"true"`, `1` and `"1"`.
pub(crate) fn b(value: &Value, key: &str) -> Option<bool> {
    match value.get(key)? {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => Some(number.as_f64().is_some_and(|f| f != 0.0)),
        Value::String(text) => Some(matches!(text.as_str(), "true" | "1" | "True")),
        _ => None,
    }
}

/// `u32` field.
pub(crate) fn u32_(value: &Value, key: &str) -> Option<u32> {
    u(value, key).and_then(|n| u32::try_from(n).ok())
}

/// `i32` field.
pub(crate) fn i32_(value: &Value, key: &str) -> Option<i32> {
    i(value, key).and_then(|n| i32::try_from(n).ok())
}

/// Array field; a bare object is treated as a one-element array.
pub(crate) fn list<'a>(value: &'a Value, key: &str) -> Vec<&'a Value> {
    match value.get(key) {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(object @ Value::Object(_)) => vec![object],
        _ => Vec::new(),
    }
}

/// Array of strings; also accepts arrays of objects with a `name` field.
pub(crate) fn strings(value: &Value, key: &str) -> Vec<String> {
    list(value, key)
        .into_iter()
        .filter_map(|item| match item {
            Value::String(text) if !text.is_empty() => Some(text.clone()),
            Value::Object(_) => s(item, "name")
                .or_else(|| s(item, "Name"))
                .or_else(|| s(item, "tag")),
            _ => None,
        })
        .collect()
}

/// Follows a path of object keys.
pub(crate) fn path<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().try_fold(value, |current, key| current.get(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lenient_types() {
        let value = json!({"a": 5, "b": "7", "c": "", "d": 1.9, "e": "true", "f": {"x": 1},
                           "g": [{"name": "Rock"}, "Pop"], "h": 0});
        assert_eq!(s(&value, "a").as_deref(), Some("5"));
        assert_eq!(s(&value, "c"), None);
        assert_eq!(u(&value, "b"), Some(7));
        assert_eq!(u(&value, "d"), Some(1));
        assert_eq!(b(&value, "e"), Some(true));
        assert_eq!(b(&value, "h"), Some(false));
        assert_eq!(list(&value, "f").len(), 1);
        assert_eq!(list(&value, "zz").len(), 0);
        assert_eq!(strings(&value, "g"), vec!["Rock", "Pop"]);
        assert_eq!(path(&value, &["f", "x"]), Some(&json!(1)));
    }
}

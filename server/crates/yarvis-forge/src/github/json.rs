//! Reading GitHub's loosely typed JSON the way the sidecar's `any` code did:
//! a missing field and `null` read the same, and a wrong type reads as absent.

use serde_json::Value;

/// JavaScript truthiness: `null`, `false`, `0`, `""` and a missing field are false.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(v)` for a scalar, `None` for null or a missing field.
pub(crate) fn js_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `v ?? default` for a string field.
pub(crate) fn str_or(v: &Value, default: &str) -> String {
    v.as_str().unwrap_or(default).to_string()
}

pub(crate) fn opt_str(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

/// `v ?? default` for a number field.
pub(crate) fn i64_or(v: &Value, default: i64) -> i64 {
    v.as_i64()
        .or_else(|| v.as_f64().map(|f| f as i64))
        .unwrap_or(default)
}

/// `Number(v) || 0`.
pub(crate) fn number_or_zero(v: &Value) -> i64 {
    match v {
        Value::String(s) => s.trim().parse::<f64>().map(|f| f as i64).unwrap_or(0),
        _ => i64_or(v, 0),
    }
}

/// `v ?? []` for a list.
pub(crate) fn arr(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

/// `v.length`, or 0 when `v` is not a list.
pub(crate) fn len(v: &Value) -> i64 {
    arr(v).len() as i64
}

/// `Number(header)`, as JavaScript reads a header value: missing or blank is 0,
/// anything else that isn't a number is NaN.
pub(crate) fn js_number(raw: Option<&str>) -> f64 {
    match raw.map(str::trim) {
        None | Some("") => 0.0,
        Some(s) => s.parse::<f64>().unwrap_or(f64::NAN),
    }
}

/// `encodeURIComponent`.
pub(crate) fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_truthiness_like_javascript() {
        for falsy in [json!(null), json!(false), json!(0), json!("")] {
            assert!(!truthy(&falsy));
        }
        for t in [json!(true), json!(1), json!("x"), json!([]), json!({})] {
            assert!(truthy(&t));
        }
    }

    #[test]
    fn encodes_like_encode_uri_component() {
        assert_eq!(encode_uri_component("a b/c?d=é"), "a%20b%2Fc%3Fd%3D%C3%A9");
        assert_eq!(encode_uri_component("x.y-z_~!*'()"), "x.y-z_~!*'()");
    }

    #[test]
    fn reads_header_numbers_like_javascript() {
        assert_eq!(js_number(None), 0.0);
        assert_eq!(js_number(Some(" 30 ")), 30.0);
        assert!(js_number(Some("soon")).is_nan());
    }
}

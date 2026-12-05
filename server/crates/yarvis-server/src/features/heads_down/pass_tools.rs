//! Ported from `sidecar/src/headsDown/passTools.ts`.

use crate::features::web::extract::has_invisible_chars;

/// Checks a field the user will approve and later passes will read: one to
/// `max` characters, all of them visible, so what the user approves is what
/// gets read.
pub fn visible_text(text: &str, max: usize) -> Result<(), String> {
    let len = text.encode_utf16().count();
    if len == 0 || len > max {
        return Err(format!("must be 1 to {max} characters"));
    }
    if has_invisible_chars(text) {
        return Err("contains invisible characters; write it in plain visible text".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_empty_too_long_or_invisible_text() {
        assert!(visible_text("Checks the release", 200).is_ok());
        assert!(visible_text("", 200).is_err());
        assert!(visible_text(&"x".repeat(201), 200).is_err());
        assert!(visible_text("Checks\u{200B} the release", 200).is_err());
    }
}

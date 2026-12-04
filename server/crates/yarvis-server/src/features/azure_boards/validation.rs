//! Input rules shared by the Azure Boards routes, the agent's Boards tools and
//! the per-repo tracker setting, which all hand these values to the same
//! client. The client doesn't check them.
//! Ported from `sidecar/src/azureBoards/validation.ts`.

/// The largest work item id. It keeps a long digit string from turning into
/// an imprecise number.
pub const MAX_WORK_ITEM_ID: i64 = 2_147_483_647;

/// A work item id from a path or query string. zod's `coerce.number()` also
/// took forms like " 7" and "1e1"; only plain digits are accepted here.
pub fn parse_work_item_id(raw: &str) -> Option<i64> {
    if raw.is_empty() || raw.len() > 10 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<i64>()
        .ok()
        .filter(|id| (1..=MAX_WORK_ITEM_ID).contains(id))
}

pub fn is_work_item_id(id: i64) -> bool {
    (1..=MAX_WORK_ITEM_ID).contains(&id)
}

fn is_control(ch: char) -> bool {
    ch < ' ' || ch == '\x7f'
}

/// An Azure project name. It can't contain `/`, `\` or control characters,
/// and `..` would traverse once put in an API path. The name also lands in the
/// agent's brief, so a newline must not get through.
pub fn is_project_name(name: &str) -> bool {
    let len = name.encode_utf16().count();
    (1..=64).contains(&len)
        && !name.chars().any(|c| is_control(c) || c == '/' || c == '\\')
        && !name.contains("..")
}

/// An area path, trimmed. `\` separates levels ("Project\Team"), so only
/// control characters are refused; it is sent as a field value, never in a URL.
pub fn parse_area_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let len = trimmed.encode_utf16().count();
    ((1..=256).contains(&len) && !trimmed.chars().any(is_control)).then(|| trimmed.to_string())
}

/// Tags, trimmed. Azure stores them as one `;`-separated string, so a `;`
/// would split a tag.
pub fn parse_tag_list(tags: &[String]) -> Result<Vec<String>, String> {
    if tags.len() > 50 {
        return Err("at most 50 tags".into());
    }
    tags.iter()
        .map(|tag| {
            let tag = tag.trim();
            let len = tag.encode_utf16().count();
            if !(1..=400).contains(&len) {
                return Err("a tag must be 1 to 400 characters".into());
            }
            if tag.contains(';') {
                return Err("tags can't contain ;".into());
            }
            Ok(tag.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_positive_ids_up_to_the_int32_limit() {
        assert_eq!(parse_work_item_id("7"), Some(7));
        assert_eq!(parse_work_item_id("2147483647"), Some(MAX_WORK_ITEM_ID));
        for raw in [
            "0",
            "-1",
            "abc",
            "1.5",
            "2147483648",
            "99999999999",
            "",
            " 7",
        ] {
            assert_eq!(parse_work_item_id(raw), None, "{raw}");
        }
    }

    #[test]
    fn refuses_project_names_that_traverse_or_break_lines() {
        assert!(is_project_name("Web App"));
        for name in [
            "",
            "../x",
            "a..b",
            "Web\nApp",
            "a/b",
            "a\\b",
            &"p".repeat(65),
        ] {
            assert!(!is_project_name(name), "{name:?}");
        }
    }

    #[test]
    fn keeps_backslashes_in_area_paths_and_refuses_control_characters() {
        assert_eq!(
            parse_area_path(" Web\\Payments ").as_deref(),
            Some("Web\\Payments")
        );
        assert_eq!(parse_area_path("a\tb"), None);
        assert_eq!(parse_area_path("  "), None);
    }

    #[test]
    fn refuses_a_tag_holding_the_separator() {
        assert_eq!(
            parse_tag_list(&[" a ".into(), "b".into()]).unwrap(),
            ["a", "b"]
        );
        assert!(parse_tag_list(&["a;b".into()]).is_err());
        assert!(parse_tag_list(&[" ".into()]).is_err());
        assert!(parse_tag_list(&vec!["t".to_string(); 51]).is_err());
    }
}

//! Matching workflow status names the way the JIRA and Azure Boards pickers
//! need: whole names, ignoring case and surrounding whitespace.

/// Whether `name`, trimmed, is `wanted` ignoring case.
pub fn names_exactly(name: &str, wanted: &str) -> bool {
    name.trim().eq_ignore_ascii_case(wanted)
}

/// "In Progress", "In-Progress", "InProgress" and the like, as the sidecar's
/// `/^in[\s-]?progress$/i` matched on the trimmed name.
pub fn is_in_progress_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("in") else {
        return false;
    };
    let rest = rest
        .strip_prefix(|c: char| c == '-' || c.is_whitespace())
        .unwrap_or(rest);
    rest == "progress"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_in_progress_with_one_optional_separator() {
        for name in ["In Progress", " in-progress ", "INPROGRESS", "In\tProgress"] {
            assert!(is_in_progress_name(name), "{name}");
        }
        for name in [
            "In  Progress",
            "Progress",
            "In Progress Review",
            "Not In Progress",
        ] {
            assert!(!is_in_progress_name(name), "{name}");
        }
    }
}

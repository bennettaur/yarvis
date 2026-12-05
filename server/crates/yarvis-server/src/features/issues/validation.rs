//! GitHub owner and repo names. Both go into `{owner}/{repo}/...` API paths
//! with the user's token attached, so they must not carry extra path segments.
//! Ported from `sidecar/src/issues/validation.ts`.

/// A GitHub user or org name: 1 to 39 characters, alphanumeric or `-`, not
/// starting with `-`.
pub fn is_owner_name(owner: &str) -> bool {
    let bytes = owner.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 39
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

/// A GitHub repo name. `.` and `..` are legal repo characters, so the charset
/// admits a whole dot segment; it is refused here rather than trusting URL
/// normalization elsewhere to collapse it.
pub fn is_repo_name(repo: &str) -> bool {
    !repo.is_empty()
        && repo.len() <= 100
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && repo != "."
        && repo != ".."
}

/// A positive whole issue number, as a path segment or a string id.
pub fn parse_issue_number(raw: &str) -> Option<i64> {
    // Number() accepted forms like "1e3" and " 7"; an issue id is plain digits.
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<i64>().ok().filter(|n| *n >= 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_github_owner_and_repo_names() {
        for owner in ["o", "bennettaur", "a-b", "A1"] {
            assert!(is_owner_name(owner), "{owner}");
        }
        for repo in ["r", "my.repo", "a_b-c", ".github", "x..y"] {
            assert!(is_repo_name(repo), "{repo}");
        }
    }

    #[test]
    fn refuses_names_that_could_change_the_api_path() {
        for owner in ["", "-a", "a/b", "a.b", &"a".repeat(40)] {
            assert!(!is_owner_name(owner), "{owner}");
        }
        for repo in ["", ".", "..", "a/b", "a b", "a?b", &"r".repeat(101)] {
            assert!(!is_repo_name(repo), "{repo}");
        }
    }

    #[test]
    fn parses_only_positive_digit_issue_numbers() {
        assert_eq!(parse_issue_number("42"), Some(42));
        for raw in ["0", "-1", "1.5", "1e3", " 7", "", "x"] {
            assert_eq!(parse_issue_number(raw), None, "{raw}");
        }
    }
}

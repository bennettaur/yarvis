//! JIRA keys. They go into JIRA API paths with the user's API token, and the
//! client doesn't check them, so every route and tool does.
//! Ported from `sidecar/src/jira/validation.ts`.

/// An issue key: project key and number, like "PROJ-45". Case-insensitive;
/// JIRA's own keys are upper case.
pub fn is_issue_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 64 {
        return false;
    }
    let Some((project, number)) = key.rsplit_once('-') else {
        return false;
    };
    is_project_key_shape(project)
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
}

/// A project key like "PROJ".
pub fn is_project_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 64 && is_project_key_shape(key)
}

fn is_project_key_shape(key: &str) -> bool {
    let bytes = key.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_alphabetic()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    mod issue_key {
        use super::*;

        #[test]
        fn accepts_a_project_key_and_number() {
            for key in ["PROJ-45", "ab_2-7", "X-1234"] {
                assert!(is_issue_key(key), "{key}");
            }
        }

        #[test]
        fn refuses_anything_that_could_carry_extra_path_segments() {
            for key in [
                "PROJ-45/../x",
                "../PROJ-45",
                "PROJ-45?x=1",
                " PROJ-45",
                "PROJ-",
                "45",
            ] {
                assert!(!is_issue_key(key), "{key}");
            }
        }
    }

    #[test]
    fn project_keys_have_no_number_or_separator() {
        assert!(is_project_key("PROJ"));
        assert!(is_project_key("ab_2"));
        for key in ["", "1AB", "PROJ-1", "A/B", "A B"] {
            assert!(!is_project_key(key), "{key}");
        }
    }
}

//! Ported from `sidecar/src/pr/resolveConflicts.ts`.

use super::types::PrRef;

/// What JavaScript's `encodeURIComponent` leaves as is.
fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The pull request's page on its provider. An Azure PR is addressed under
/// the configured org URL when there is one, which may be an on-premises host.
pub fn pr_web_url(pr: &PrRef, azure_org_url: Option<&str>) -> String {
    match pr {
        PrRef::Github {
            owner,
            repo,
            number,
        } => format!("https://github.com/{owner}/{repo}/pull/{number}"),
        PrRef::Azure {
            org,
            project,
            repo,
            pr_id,
        } => {
            let base = azure_org_url
                .map(|url| url.trim_end_matches('/'))
                .filter(|url| !url.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("https://dev.azure.com/{}", encode_uri_component(org)));
            format!(
                "{base}/{}/_git/{}/pullrequest/{pr_id}",
                encode_uri_component(project),
                encode_uri_component(repo)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn az() -> PrRef {
        PrRef::Azure {
            org: "acme".into(),
            project: "My Shop".into(),
            repo: "web".into(),
            pr_id: 3,
        }
    }

    #[test]
    fn links_a_github_pull_request() {
        let pr = PrRef::Github {
            owner: "o".into(),
            repo: "r".into(),
            number: 1,
        };
        assert_eq!(pr_web_url(&pr, None), "https://github.com/o/r/pull/1");
    }

    #[test]
    fn links_an_azure_pull_request_under_the_configured_org_url() {
        assert_eq!(
            pr_web_url(&az(), Some("https://tfs.example.test/acme/")),
            "https://tfs.example.test/acme/My%20Shop/_git/web/pullrequest/3"
        );
    }

    #[test]
    fn falls_back_to_dev_azure_com_without_an_org_url() {
        assert_eq!(
            pr_web_url(&az(), None),
            "https://dev.azure.com/acme/My%20Shop/_git/web/pullrequest/3"
        );
    }

    #[test]
    fn encodes_like_encode_uri_component() {
        assert_eq!(encode_uri_component("a b/c?d=é"), "a%20b%2Fc%3Fd%3D%C3%A9");
        assert_eq!(encode_uri_component("x.y-z_~!*'()"), "x.y-z_~!*'()");
    }
}

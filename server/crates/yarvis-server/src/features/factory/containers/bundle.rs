//! Checks a bundle read out of a build container and fetches it into the
//! run's quarantine repo. The builder wrote every byte of it, so its header
//! is read here, by the server, before git opens it: one ref, the run's
//! branch, and no prerequisite git can't find already in the quarantine
//! repo's base or published history. Then `git bundle verify`, then a fetch
//! of that one ref with every object checked.

use std::io::Read;
use std::path::Path;

use yarvis_git::{GitError, git_pinned, git_pinned_bytes};

/// The most of a bundle's header read. A real one is a few lines; one
/// prerequisite per boundary commit.
const MAX_HEADER_BYTES: usize = 1024 * 1024;
/// The most prerequisites a bundle may name. Each costs a git run to check,
/// and a builder's branch has one boundary commit, or a few after a merge.
const MAX_PREREQUISITES: usize = 64;
/// For the fetch: the first carries the whole of a builder's work.
const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8 * 60);

/// What a bundle's header says it holds.
#[derive(Debug)]
struct Header {
    /// Commits the receiving repo must have already.
    prerequisites: Vec<String>,
    /// `(object id, ref name)` pairs.
    refs: Vec<(String, String)>,
}

fn is_object_id(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parses the text before a bundle's pack: the signature, any v3
/// capabilities, the prerequisites and the refs, ended by an empty line.
/// Only SHA-1 bundles without a filter are accepted.
fn parse_header(bytes: &[u8]) -> Result<Header, String> {
    let end = bytes
        .windows(2)
        .position(|w| w == b"\n\n")
        .ok_or("the bundle has no complete header")?;
    let text = std::str::from_utf8(&bytes[..end]).map_err(|_| "the bundle's header isn't text")?;
    let mut lines = text.split('\n');
    let v3 = match lines.next() {
        Some("# v2 git bundle") => false,
        Some("# v3 git bundle") => true,
        _ => return Err("the file isn't a git bundle".into()),
    };
    let mut header = Header {
        prerequisites: Vec::new(),
        refs: Vec::new(),
    };
    for line in lines {
        if let Some(capability) = line.strip_prefix('@') {
            if !v3 || capability != "object-format=sha1" || !header.refs.is_empty() {
                return Err(format!(
                    "the bundle declares a capability that isn't allowed: {line:?}"
                ));
            }
        } else if let Some(rest) = line.strip_prefix('-') {
            let id = rest.split(' ').next().unwrap_or("");
            if !is_object_id(id) || !header.refs.is_empty() {
                return Err("the bundle lists a prerequisite that isn't a commit id".into());
            }
            if header.prerequisites.len() == MAX_PREREQUISITES {
                return Err("the bundle names more prerequisites than a branch has".into());
            }
            header.prerequisites.push(id.to_string());
        } else {
            let (id, name) = line
                .split_once(' ')
                .ok_or("the bundle's header has a line that isn't a ref")?;
            if !is_object_id(id) {
                return Err("the bundle lists a ref that isn't an object id".into());
            }
            header.refs.push((id.to_string(), name.to_string()));
        }
    }
    Ok(header)
}

/// Reads a bundle file's header, at most [`MAX_HEADER_BYTES`] of it.
fn read_header(bundle: &Path) -> Result<Header, String> {
    let file = std::fs::File::open(bundle).map_err(|e| format!("couldn't open the bundle: {e}"))?;
    let mut head = Vec::new();
    file.take(MAX_HEADER_BYTES as u64)
        .read_to_end(&mut head)
        .map_err(|e| format!("couldn't read the bundle: {e}"))?;
    parse_header(&head)
}

/// Whether `commit` is in `repo` and reachable from `tip`.
async fn reaches(repo: &Path, commit: &str, tip: &str) -> Result<bool, GitError> {
    match git_pinned(repo, &["merge-base", "--is-ancestor", commit, tip]).await {
        Ok(_) => Ok(true),
        // 1 is "not an ancestor"; 128 is a commit or tip the repo lacks.
        Err(GitError::Failed { code: 1 | 128, .. }) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Checks `bundle` and fetches its one ref, `refs/heads/<branch>`, into
/// `quarantine` as `refs/factory/build`. `known` are the quarantine refs a
/// prerequisite may come from (the base, and the published head once there
/// is one), which must be in the repo already.
pub async fn fetch_build(
    quarantine: &Path,
    bundle: &Path,
    branch: &str,
    known: &[&str],
) -> Result<(), String> {
    let header = read_header(bundle)?;
    let wanted = format!("refs/heads/{branch}");
    match header.refs.as_slice() {
        [(_, name)] if *name == wanted => {}
        _ => return Err(format!("the bundle must hold {wanted} and nothing else")),
    }
    for prerequisite in &header.prerequisites {
        let mut found = false;
        for tip in known {
            if reaches(quarantine, prerequisite, tip)
                .await
                .map_err(|e| e.to_string())?
            {
                found = true;
                break;
            }
        }
        if !found {
            return Err(format!(
                "the bundle builds on {prerequisite}, which isn't on the base or the published branch"
            ));
        }
    }
    let path = bundle
        .to_str()
        .filter(|p| p.starts_with('/'))
        .ok_or("the bundle's path can't be given to git")?;
    git_pinned(quarantine, &["bundle", "verify", "-q", path])
        .await
        .map_err(|e| format!("git refused the bundle: {e}"))?;
    let refspec = format!("+{wanted}:refs/factory/build");
    git_pinned_bytes(
        quarantine,
        &[
            // git counts a bundle path as the file transport. The path is
            // the server's own file.
            "-c",
            "protocol.file.allow=always",
            "-c",
            "transfer.fsckObjects=true",
            "-c",
            "fetch.fsckObjects=true",
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--",
            path,
            &refspec,
        ],
        None,
        Some(FETCH_TIMEOUT),
    )
    .await
    .map(|_| ())
    .map_err(|e| format!("couldn't fetch the bundle: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";

    #[test]
    fn a_v2_header_lists_its_prerequisites_and_refs() {
        let bytes = format!("# v2 git bundle\n-{A} base\n{B} refs/heads/factory-7\n\nPACK");
        let header = parse_header(bytes.as_bytes()).unwrap();
        assert_eq!(header.prerequisites, [A]);
        assert_eq!(
            header.refs,
            [(B.to_string(), "refs/heads/factory-7".to_string())]
        );
    }

    #[test]
    fn a_v3_header_may_name_sha1_and_nothing_else() {
        let ok = format!("# v3 git bundle\n@object-format=sha1\n{B} refs/heads/x\n\n");
        assert!(parse_header(ok.as_bytes()).is_ok());
        for bad in [
            format!("# v3 git bundle\n@filter=blob:none\n{B} refs/heads/x\n\n"),
            format!("# v3 git bundle\n@object-format=sha256\n{B} refs/heads/x\n\n"),
            format!("# v2 git bundle\n@object-format=sha1\n{B} refs/heads/x\n\n"),
        ] {
            assert!(parse_header(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_header_that_isnt_a_bundle_is_refused() {
        for bad in [
            "PACK".to_string(),
            "# v2 git bundle\n".to_string(),
            format!("# v2 git bundle\n-xyz\n{B} refs/heads/x\n\n"),
            "# v2 git bundle\nHEAD refs/heads/x\n\n".to_string(),
            format!("# v2 git bundle\n{B} refs/heads/x\n-{A}\n\n"),
            format!("# v9 git bundle\n{B} refs/heads/x\n\n"),
        ] {
            assert!(parse_header(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}

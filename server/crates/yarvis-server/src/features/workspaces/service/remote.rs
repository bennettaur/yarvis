//! Reading clone URLs and naming the things a workspace puts on disk.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

/// Extracts owner and repo from an ssh or https git remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitUrlParts {
    pub owner: String,
    pub repo: String,
}

/// Extracts `{owner, repo}` from an ssh or https git remote, or `None`.
pub fn parse_git_url(url: &str) -> Option<GitUrlParts> {
    static TAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[:/]([^/:]+)/([^/]+)$").expect("valid regex"));
    let trimmed = strip_git_suffix(url.trim());
    let caps = TAIL.captures(trimmed)?;
    Some(GitUrlParts {
        owner: caps[1].to_string(),
        repo: caps[2].to_string(),
    })
}

fn strip_git_suffix(url: &str) -> &str {
    url.strip_suffix(".git").unwrap_or(url)
}

/// A clone URL classified by provider. GitHub is addressed by owner/repo; Azure
/// DevOps by org/project/repo. This is the single place the workspace flow
/// learns a repo's provider: the `repos` table stores only the raw clone URL,
/// so the poller and the PR-to-workspace backlink both parse it here.
///
/// Keep in sync with the frontend copy in `src/lib/repos.ts`: both must
/// classify a clone URL identically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "provider", rename_all = "lowercase")]
pub enum RepoRemote {
    Github {
        owner: String,
        repo: String,
    },
    Azure {
        org: String,
        project: String,
        repo: String,
    },
}

/// Hosts that identify an Azure DevOps remote (modern and legacy forms). The
/// legacy org lives in the subdomain (`{org}.visualstudio.com`), so a bare
/// `visualstudio.com` is not a real remote host and is left out.
fn is_azure_host(host: &str) -> bool {
    host == "dev.azure.com"
        || host == "ssh.dev.azure.com"
        || host == "vs-ssh.visualstudio.com"
        || host.ends_with(".visualstudio.com")
}

/// Decodes one path segment, keeping it as written when it isn't valid
/// percent-encoding, as `decodeURIComponent` failing did.
fn decode_segment(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = segment.get(i + 1..i + 3);
            match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(byte) => {
                    out.push(byte);
                    i += 3;
                    continue;
                }
                None => return segment.to_string(),
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| segment.to_string())
}

/// True for a decoded segment that would change the shape of a URL built from it.
fn is_unsafe_segment(segment: &str) -> bool {
    segment == "." || segment == ".." || segment.contains(['/', '\\'])
}

/// A git remote's host and path segments, for scp-like (`git@host:path`) and
/// URL (`https://…`, `ssh://…`) forms.
struct RemoteParts {
    host: String,
    segments: Vec<String>,
}

/// Splits a git remote into its host and percent-decoded path segments (Azure
/// writes "My Project" as `My%20Project`). `None` when a decoded segment is
/// `.`, `..`, or holds a slash, since those would escape their place in the
/// API paths built from them.
fn split_remote(url: &str) -> Option<RemoteParts> {
    static SCP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[^/]+@([^/:]+):(.+)$").expect("valid regex"));
    let trimmed = strip_git_suffix(url.trim());
    // scp-like syntax (`user@host:path`) has no scheme and a `:` before the path.
    let (host, path) = match SCP.captures(trimmed) {
        Some(caps) => (caps[1].to_string(), caps[2].to_string()),
        None => match url::Url::parse(trimmed) {
            Ok(u) => (
                u.host_str().unwrap_or_default().to_string(),
                u.path().to_string(),
            ),
            Err(_) => (String::new(), String::new()),
        },
    };
    if host.is_empty() {
        return None;
    }
    let segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(decode_segment)
        .collect();
    if segments.iter().any(|s| is_unsafe_segment(s)) {
        return None;
    }
    Some(RemoteParts { host, segments })
}

/// Classifies a clone URL as GitHub or Azure DevOps. Azure DevOps encodes
/// org/project/repo three ways: modern HTTPS
/// `dev.azure.com/{org}/{project}/_git/{repo}`, SSH
/// `ssh.dev.azure.com:v3/{org}/{project}/{repo}`, and legacy
/// `{org}.visualstudio.com/…/{project}/_git/{repo}` (org in the subdomain). Any
/// other host falls back to GitHub owner/repo.
pub fn parse_repo_remote(url: &str) -> Option<RepoRemote> {
    let RemoteParts { host, segments } = split_remote(url)?;

    if is_azure_host(&host) {
        if segments.first().map(String::as_str) == Some("v3") && segments.len() >= 4 {
            return Some(RepoRemote::Azure {
                org: segments[1].clone(),
                project: segments[2].clone(),
                repo: segments[3].clone(),
            });
        }
        // HTTPS form: the `_git` marker follows the project and precedes the repo.
        let git_idx = segments.iter().position(|s| s == "_git")?;
        if git_idx >= 1 && segments.len() > git_idx + 1 {
            let legacy = host == "visualstudio.com" || host.ends_with(".visualstudio.com");
            let org = if legacy {
                host.split('.').next().unwrap_or_default().to_string()
            } else {
                segments[0].clone()
            };
            return Some(RepoRemote::Azure {
                org,
                project: segments[git_idx - 1].clone(),
                repo: segments[git_idx + 1].clone(),
            });
        }
        return None;
    }

    parse_git_url(url).map(|p| RepoRemote::Github {
        owner: p.owner,
        repo: p.repo,
    })
}

/// Whether a clone URL points at github.com, read the way [`split_remote`] reads hosts.
pub fn is_github_clone_url(url: &str) -> bool {
    split_remote(url).is_some_and(|p| p.host.eq_ignore_ascii_case("github.com"))
}

/// Allowed clone-URL transports. Git's `ext::`/`fd::` remote helpers execute
/// arbitrary commands, and a leading `-` is read as a flag; both would turn a
/// registry entry into code execution, so only these schemes are accepted. The
/// scp-style user therefore cannot start with `-` either: `-ox@host:path` is
/// the `-o` server option to `git ls-remote`.
static ALLOWED_CLONE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(https?://|git://|ssh://|[A-Za-z0-9_][A-Za-z0-9._-]*@[A-Za-z0-9._-]+:)")
        .expect("valid regex")
});

/// Refuses a clone URL that uses a transport that could execute arbitrary code.
pub fn assert_safe_clone_url(url: &str) -> Result<(), String> {
    if ALLOWED_CLONE_URL.is_match(url.trim()) {
        Ok(())
    } else {
        Err(format!("unsupported clone URL transport: {url}"))
    }
}

/// Refuses a branch name git could misread. The important case is a leading
/// `-`, which git's option parser reads as a flag rather than a ref, so a
/// chosen existing branch can't smuggle a git option into `fetch` or
/// `worktree add`. Also refuses whitespace and the characters git forbids in
/// ref names, so a real remote branch (which the picker offers) always passes.
pub fn assert_safe_branch_name(branch: &str) -> Result<(), String> {
    let trimmed = branch.trim();
    let forbidden = |c: char| {
        c.is_whitespace()
            || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
            || (c as u32) < 0x20
    };
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.chars().any(forbidden) {
        return Err(format!("unsupported branch name: {branch}"));
    }
    Ok(())
}

/// A repo's primary clone under the workspaces root.
pub fn primary_clone_path(root: &Path, owner: &str, repo: &str) -> PathBuf {
    root.join(".repos")
        .join(format!("{}-{}", owner.to_lowercase(), repo.to_lowercase()))
}

/// Whether a value can be one path segment under a workspace root. A display
/// name or a parsed owner/repo ends up in a worktree path, so anything that
/// could climb out of the root or split into two segments is refused.
pub fn is_safe_path_segment(value: &str) -> bool {
    !value.is_empty() && value != "." && value != ".." && !value.contains(['/', '\\'])
}

/// The folder a repo's worktree gets inside a workspace. `in_use` holds folders
/// a sibling already has or claims; existing folders cannot move, so only the
/// repo being placed falls back to `name-owner`, and a second clash is refused
/// rather than putting two repos in one folder.
pub fn workspace_repo_folder(
    name: &str,
    owner: &str,
    in_use: &HashSet<String>,
) -> Result<String, String> {
    let plain = name.to_lowercase();
    let with_owner = format!("{plain}-{}", owner.to_lowercase());
    let folder = if !in_use.contains(&plain) {
        plain
    } else if !in_use.contains(&with_owner) {
        with_owner
    } else {
        return Err(format!(
            "folders \"{plain}\" and \"{with_owner}\" are both in use in this workspace"
        ));
    };
    if !is_safe_path_segment(&folder) {
        return Err(format!(
            "unsafe folder name for {owner}/{name}: \"{folder}\""
        ));
    }
    Ok(folder)
}

/// Filesystem- and branch-safe slug derived from a workspace name.
pub fn slugify(name: &str) -> String {
    let mut slug = String::new();
    let mut pending_dash = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.push(c);
        } else {
            pending_dash = true;
        }
    }
    let slug: String = slug.chars().take(60).collect();
    if slug.is_empty() {
        "workspace".to_string()
    } else {
        slug
    }
}

/// Git's own message, with any credentials a clone URL's userinfo carried
/// removed, since these become something a model reads. Callers pair this with
/// `sanitize_issue_text` for the hidden characters. What neither removes is the
/// `remote:` prose a server-side hook writes, which git relays verbatim: that
/// stays third-party text, and the chat agent's system prompt is what keeps it
/// from being read as instruction.
pub fn error_text(message: &str) -> String {
    // Userinfo runs to the last `@` before the path: a password may hold its own.
    static USERINFO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)[^/\s]*@").expect("valid regex"));
    USERINFO.replace_all(message, "$1").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github(owner: &str, repo: &str) -> Option<RepoRemote> {
        Some(RepoRemote::Github {
            owner: owner.into(),
            repo: repo.into(),
        })
    }

    fn azure(org: &str, project: &str, repo: &str) -> Option<RepoRemote> {
        Some(RepoRemote::Azure {
            org: org.into(),
            project: project.into(),
            repo: repo.into(),
        })
    }

    fn parts(owner: &str, repo: &str) -> Option<GitUrlParts> {
        Some(GitUrlParts {
            owner: owner.into(),
            repo: repo.into(),
        })
    }

    #[test]
    fn parse_git_url_parses_an_ssh_remote() {
        assert_eq!(
            parse_git_url("git@github.com:acme/widget.git"),
            parts("acme", "widget")
        );
    }

    #[test]
    fn parse_git_url_parses_an_https_remote() {
        assert_eq!(
            parse_git_url("https://github.com/acme/widget"),
            parts("acme", "widget")
        );
    }

    #[test]
    fn parse_git_url_strips_a_trailing_git() {
        assert_eq!(
            parse_git_url("https://github.com/acme/widget.git").map(|p| p.repo),
            Some("widget".into())
        );
    }

    #[test]
    fn parse_git_url_returns_none_for_an_unparseable_url() {
        assert_eq!(parse_git_url("not-a-url"), None);
    }

    #[test]
    fn parse_repo_remote_classifies_a_github_ssh_remote() {
        assert_eq!(
            parse_repo_remote("git@github.com:acme/widget.git"),
            github("acme", "widget")
        );
    }

    #[test]
    fn parse_repo_remote_classifies_a_github_https_remote() {
        assert_eq!(
            parse_repo_remote("https://github.com/acme/widget"),
            github("acme", "widget")
        );
    }

    #[test]
    fn parse_repo_remote_classifies_a_modern_azure_devops_https_remote() {
        assert_eq!(
            parse_repo_remote("https://dev.azure.com/myorg/MyProject/_git/web"),
            azure("myorg", "MyProject", "web")
        );
    }

    #[test]
    fn parse_repo_remote_classifies_an_azure_devops_https_remote_with_an_org_in_the_userinfo() {
        assert_eq!(
            parse_repo_remote("https://myorg@dev.azure.com/myorg/MyProject/_git/web"),
            azure("myorg", "MyProject", "web")
        );
    }

    #[test]
    fn parse_repo_remote_classifies_an_azure_devops_ssh_remote() {
        assert_eq!(
            parse_repo_remote("git@ssh.dev.azure.com:v3/myorg/MyProject/web"),
            azure("myorg", "MyProject", "web")
        );
    }

    #[test]
    fn parse_repo_remote_classifies_a_legacy_visualstudio_com_remote() {
        assert_eq!(
            parse_repo_remote("https://myorg.visualstudio.com/MyProject/_git/web"),
            azure("myorg", "MyProject", "web")
        );
    }

    #[test]
    fn parse_repo_remote_classifies_a_legacy_visualstudio_com_remote_with_a_default_collection_segment()
     {
        assert_eq!(
            parse_repo_remote(
                "https://myorg.visualstudio.com/DefaultCollection/MyProject/_git/web"
            ),
            azure("myorg", "MyProject", "web")
        );
    }

    #[test]
    fn parse_repo_remote_decodes_a_percent_encoded_azure_devops_project_name() {
        assert_eq!(
            parse_repo_remote("https://dev.azure.com/myorg/My%20Project/_git/web"),
            azure("myorg", "My Project", "web")
        );
    }

    #[test]
    fn parse_repo_remote_decodes_a_percent_encoded_project_in_an_azure_devops_ssh_remote() {
        assert_eq!(
            parse_repo_remote("git@ssh.dev.azure.com:v3/myorg/My%20Project/web"),
            azure("myorg", "My Project", "web")
        );
    }

    #[test]
    fn parse_repo_remote_keeps_a_segment_with_invalid_percent_encoding_as_written() {
        assert_eq!(
            parse_repo_remote("https://dev.azure.com/myorg/Bad%E0%A4%A/_git/web"),
            azure("myorg", "Bad%E0%A4%A", "web")
        );
    }

    #[test]
    fn parse_repo_remote_returns_none_when_a_decoded_segment_would_escape_its_path_position() {
        assert_eq!(
            parse_repo_remote("https://dev.azure.com/myorg/%2e%2e/_git/web"),
            None
        );
        assert_eq!(
            parse_repo_remote("https://dev.azure.com/myorg/MyProject/_git/%2E%2E"),
            None
        );
        assert_eq!(
            parse_repo_remote("https://dev.azure.com/myorg/My%2FProject/_git/web"),
            None
        );
    }

    #[test]
    fn parse_repo_remote_returns_none_for_an_azure_host_with_no_git_or_v3_marker() {
        assert_eq!(
            parse_repo_remote("https://dev.azure.com/myorg/MyProject"),
            None
        );
    }

    #[test]
    fn parse_repo_remote_strips_a_trailing_git_from_an_azure_repo_name() {
        assert_eq!(
            parse_repo_remote("https://dev.azure.com/myorg/MyProject/_git/web.git"),
            azure("myorg", "MyProject", "web")
        );
    }

    #[test]
    fn parse_repo_remote_returns_none_for_an_unparseable_url() {
        assert_eq!(parse_repo_remote("not-a-url"), None);
    }

    #[test]
    fn slugify_lowercases_and_dashes_non_alphanumerics() {
        assert_eq!(slugify("Rename the API!"), "rename-the-api");
    }

    #[test]
    fn slugify_trims_leading_and_trailing_separators() {
        assert_eq!(slugify("  --Hello--  "), "hello");
    }

    #[test]
    fn slugify_falls_back_to_workspace_for_an_empty_result() {
        assert_eq!(slugify("!!!"), "workspace");
    }

    #[test]
    fn assert_safe_clone_url_accepts_https_ssh_and_scp_style_remotes() {
        assert!(assert_safe_clone_url("https://github.com/a/b.git").is_ok());
        assert!(assert_safe_clone_url("git@github.com:a/b.git").is_ok());
        assert!(assert_safe_clone_url("ssh://git@host/a/b").is_ok());
    }

    #[test]
    fn assert_safe_clone_url_rejects_ext_remote_helpers_and_flag_like_values() {
        // git's ext:: transport runs arbitrary commands; a leading - is read as a flag.
        assert!(assert_safe_clone_url("ext::sh -c touch/owner/repo").is_err());
        assert!(assert_safe_clone_url("--upload-pack=evil").is_err());
    }

    #[test]
    fn assert_safe_clone_url_rejects_an_scp_style_remote_whose_user_starts_with_a_dash() {
        // git ls-remote reads -ox@host:path as the -o server option.
        let err = assert_safe_clone_url("-ox@github.com:acme/widget.git").unwrap_err();
        assert!(err.contains("unsupported clone URL transport"));
    }

    #[test]
    fn assert_safe_branch_name_accepts_ordinary_branch_names() {
        for name in ["main", "feature/x", "yarvis/rename-the-api", "release-1.2"] {
            assert!(assert_safe_branch_name(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn assert_safe_branch_name_rejects_a_leading_dash_so_git_cant_read_it_as_a_flag() {
        assert!(assert_safe_branch_name("--upload-pack=evil").is_err());
    }

    #[test]
    fn assert_safe_branch_name_rejects_whitespace_and_git_forbidden_characters() {
        for name in [
            "a b", "a~1", "a^", "a:b", "a?", "a*", "a[b", "a\\b", "", "a\u{1}",
        ] {
            assert!(assert_safe_branch_name(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn error_text_strips_userinfo_from_a_url_in_the_message() {
        assert_eq!(
            error_text("fatal: unable to access 'https://user:tok@host/o/r.git/'"),
            "fatal: unable to access 'https://host/o/r.git/'"
        );
    }

    #[test]
    fn error_text_strips_userinfo_whose_password_holds_an_at() {
        assert_eq!(
            error_text("fatal: unable to access 'https://user:p@ss@github.com/o/r'"),
            "fatal: unable to access 'https://github.com/o/r'"
        );
    }

    #[test]
    fn error_text_keeps_an_at_in_the_path() {
        assert_eq!(
            error_text("see https://host/o/r@v1"),
            "see https://host/o/r@v1"
        );
    }

    #[test]
    fn primary_clone_path_places_clones_under_root_repos_owner_repo() {
        assert_eq!(
            primary_clone_path(
                Path::new("/home/me/dev/yarvis-workspaces"),
                "acme",
                "widget"
            ),
            Path::new("/home/me/dev/yarvis-workspaces/.repos/acme-widget")
        );
    }

    #[test]
    fn primary_clone_path_lowercases_the_owner_and_repo_names() {
        assert_eq!(
            primary_clone_path(
                Path::new("/home/me/dev/yarvis-workspaces"),
                "Acme",
                "Widget"
            ),
            Path::new("/home/me/dev/yarvis-workspaces/.repos/acme-widget")
        );
    }

    #[test]
    fn is_safe_path_segment_accepts_a_plain_folder_name() {
        assert!(is_safe_path_segment("widget"));
    }

    #[test]
    fn is_safe_path_segment_refuses_empty_dot_and_dot_dot() {
        for bad in ["", ".", ".."] {
            assert!(!is_safe_path_segment(bad), "{bad}");
        }
    }

    #[test]
    fn is_safe_path_segment_refuses_a_slash_or_a_backslash() {
        for bad in ["a/b", "a\\b", "/", "\\"] {
            assert!(!is_safe_path_segment(bad), "{bad}");
        }
    }

    fn set(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn workspace_repo_folder_uses_the_lowercased_display_name_when_free() {
        assert_eq!(
            workspace_repo_folder("Widget", "Acme", &set(&[])).as_deref(),
            Ok("widget")
        );
    }

    #[test]
    fn workspace_repo_folder_falls_back_to_name_owner_when_the_name_is_taken() {
        assert_eq!(
            workspace_repo_folder("Widget", "Acme", &set(&["widget"])).as_deref(),
            Ok("widget-acme")
        );
    }

    #[test]
    fn workspace_repo_folder_refuses_when_both_names_are_taken() {
        let err =
            workspace_repo_folder("Widget", "Acme", &set(&["widget", "widget-acme"])).unwrap_err();
        assert!(err.contains("both in use"));
    }

    #[test]
    fn workspace_repo_folder_refuses_an_unsafe_folder_name() {
        for name in ["", "..", ".", "a/b", "a\\b"] {
            let err = workspace_repo_folder(name, "acme", &set(&[])).unwrap_err();
            assert!(err.contains("unsafe folder name"), "{name}: {err}");
        }
    }
}

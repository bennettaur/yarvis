//! The Claude Code plugins Yarvis ships to its headless runs.
//!
//! Each plugin's source is a folder under this crate's `claude-plugins/`, laid out
//! the way Claude Code expects, so it can be reviewed in git and loaded by
//! hand with `claude --plugin-dir`. Its files are embedded with
//! `include_str!`, since a release build has no source tree to point Claude
//! Code at, and [`write_plugin_copy`] writes them out for a run.
//!
//! A file reaches a run only by being listed here: adding an agent or a skill
//! is its file in the plugin folder plus an entry in that plugin's list.

use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

/// One file of the `yarvis-review` plugin's source folder, embedded.
macro_rules! review_file {
    ($path:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/claude-plugins/yarvis-review/",
            $path
        ))
    };
}

/// Where a review agent's source takes the shared inputs-and-trust section.
pub const INPUTS_AND_TRUST_MARKER: &str = "<!-- yarvis-review:inputs-and-trust -->";

/// The same for the re-review agent, whose inputs are a since-review's rather
/// than the whole PR's.
pub const REREVIEW_INPUTS_AND_TRUST_MARKER: &str =
    "<!-- yarvis-review:rereview-inputs-and-trust -->";

/// Where the source of an agent that reports findings takes the shared rules for one.
pub const FINDINGS_MARKER: &str = "<!-- yarvis-review:findings -->";

const FINDINGS: &str = review_file!("shared/findings.md");
const INPUTS_AND_TRUST: &str = review_file!("shared/inputs-and-trust.md");
const REREVIEW_INPUTS_AND_TRUST: &str = review_file!("shared/rereview-inputs-and-trust.md");

/// A review agent with the shared section spliced in. Claude Code agent files
/// have no include, so each agent carries the trust rules itself; keeping
/// them in one file is what stops the copies drifting apart. Refuses an agent
/// without the marker, so a missing guardrail can't ship.
pub fn with_inputs_and_trust(agent: &str, shared: &str, marker: &str) -> Result<String, String> {
    let parts: Vec<&str> = agent.split(marker).collect();
    if parts.len() != 2 {
        return Err(format!("a review agent must contain {marker} exactly once"));
    }
    Ok(parts.join(shared.trim()))
}

/// The review agents that take the shared section, by file name.
const REVIEW_AGENTS: [(&str, &str); 23] = [
    ("change-summary", review_file!("agents/change-summary.md")),
    ("risk-reviewer", review_file!("agents/risk-reviewer.md")),
    ("change-mapper", review_file!("agents/change-mapper.md")),
    ("claims-lister", review_file!("agents/claims-lister.md")),
    (
        "behaviour-reader",
        review_file!("agents/behaviour-reader.md"),
    ),
    ("claims-verifier", review_file!("agents/claims-verifier.md")),
    ("intent-reviewer", review_file!("agents/intent-reviewer.md")),
    (
        "security-reviewer",
        review_file!("agents/security-reviewer.md"),
    ),
    (
        "rollout-reviewer",
        review_file!("agents/rollout-reviewer.md"),
    ),
    (
        "external-services-reviewer",
        review_file!("agents/external-services-reviewer.md"),
    ),
    ("bug-hunter", review_file!("agents/bug-hunter.md")),
    ("test-reviewer", review_file!("agents/test-reviewer.md")),
    (
        "complexity-reviewer",
        review_file!("agents/complexity-reviewer.md"),
    ),
    (
        "performance-reviewer",
        review_file!("agents/performance-reviewer.md"),
    ),
    (
        "comment-reviewer",
        review_file!("agents/comment-reviewer.md"),
    ),
    (
        "observability-reviewer",
        review_file!("agents/observability-reviewer.md"),
    ),
    (
        "quality-reviewer",
        review_file!("agents/quality-reviewer.md"),
    ),
    (
        "improvement-reviewer",
        review_file!("agents/improvement-reviewer.md"),
    ),
    ("second-opinion", review_file!("agents/second-opinion.md")),
    (
        "approach-reviewer",
        review_file!("agents/approach-reviewer.md"),
    ),
    ("flow-diagram", review_file!("agents/flow-diagram.md")),
    ("repo-verifier", review_file!("agents/repo-verifier.md")),
    (
        "playbook-verifier",
        review_file!("agents/playbook-verifier.md"),
    ),
];

/// The review agents that report findings, unfinished work or concerns, and so
/// take the shared rules for one.
const FINDING_AGENTS: [&str; 17] = [
    "risk-reviewer",
    "claims-verifier",
    "intent-reviewer",
    "security-reviewer",
    "rollout-reviewer",
    "external-services-reviewer",
    "bug-hunter",
    "test-reviewer",
    "complexity-reviewer",
    "performance-reviewer",
    "comment-reviewer",
    "observability-reviewer",
    "quality-reviewer",
    "improvement-reviewer",
    "second-opinion",
    "repo-verifier",
    "playbook-verifier",
];

/// A shipped plugin's files: path inside the plugin folder, then contents.
pub type PluginFiles = Vec<(String, String)>;

static YARVIS_REVIEW: LazyLock<PluginFiles> = LazyLock::new(|| {
    let splice = |agent: &str, shared: &str, marker: &str| {
        with_inputs_and_trust(agent, shared, marker).unwrap_or_else(|e| panic!("{e}"))
    };
    let mut files: PluginFiles = vec![
        (
            ".claude-plugin/plugin.json".into(),
            review_file!(".claude-plugin/plugin.json").into(),
        ),
        ("README.md".into(), review_file!("README.md").into()),
    ];
    files.extend(REVIEW_AGENTS.iter().map(|(name, source)| {
        let mut agent = splice(source, INPUTS_AND_TRUST, INPUTS_AND_TRUST_MARKER);
        if FINDING_AGENTS.contains(name) {
            agent = splice(&agent, FINDINGS, FINDINGS_MARKER);
        }
        (format!("agents/{name}.md"), agent)
    }));
    files.push((
        "agents/rereviewer.md".into(),
        splice(
            review_file!("agents/rereviewer.md"),
            REREVIEW_INPUTS_AND_TRUST,
            REREVIEW_INPUTS_AND_TRUST_MARKER,
        ),
    ));
    // Its inputs are no other agent's, so its trust rules are in its own file.
    files.push((
        "agents/prevention-suggester.md".into(),
        review_file!("agents/prevention-suggester.md").into(),
    ));
    files
});

/// The plugins Yarvis ships.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginName {
    YarvisReview,
}

impl PluginName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::YarvisReview => "yarvis-review",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        (name == "yarvis-review").then_some(Self::YarvisReview)
    }

    pub fn files(self) -> &'static PluginFiles {
        match self {
            Self::YarvisReview => &YARVIS_REVIEW,
        }
    }
}

/// A plugin agent's prompt, without its frontmatter, for a harness that
/// can't load a Claude Code plugin. `agent` is named as `--agent` takes it,
/// e.g. `yarvis-review:risk-reviewer`.
pub fn plugin_agent_prompt(agent: &str) -> Result<String, String> {
    let missing = || format!("no such plugin agent: {agent}");
    let (plugin, name) = agent.split_once(':').ok_or_else(missing)?;
    let plugin = PluginName::parse(plugin).ok_or_else(missing)?;
    let path = format!("agents/{name}.md");
    let source = plugin
        .files()
        .iter()
        .find(|(p, _)| *p == path)
        .map(|(_, s)| s.as_str())
        .ok_or_else(missing)?;
    Ok(strip_frontmatter(source).trim().to_string())
}

/// `source` without a leading `---` block.
fn strip_frontmatter(source: &str) -> &str {
    let Some(rest) = source.strip_prefix("---\n") else {
        return source;
    };
    match rest.find("\n---\n") {
        Some(end) => &rest[end + "\n---\n".len()..],
        None => source,
    }
}

/// A plugin written out for one run. The folder goes when this is dropped.
#[derive(Debug)]
pub struct PluginCopy {
    /// The directory to hand to `--plugin-dir`.
    pub dir: PathBuf,
    root: Option<tempfile::TempDir>,
}

impl PluginCopy {
    /// Removes the copy now rather than on drop.
    pub fn remove(mut self) {
        if let Some(root) = self.root.take() {
            let _ = root.close();
        }
    }
}

/// Refuses a listed path that would land outside the plugin's folder.
fn checked_relative_path(path: &str) -> Result<PathBuf, String> {
    let escapes = || format!("plugin file path escapes its folder: {path}");
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(escapes()),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(escapes());
    }
    Ok(out)
}

/// Writes a fresh copy of a plugin for one run, in a new private temp
/// directory (0700, so other users can't read or swap it).
///
/// Fresh per run rather than one long-lived copy: a plugin is agent prompts
/// and tool grants, and a shared copy under the home directory is something
/// anything running as the user could edit between runs, including an
/// earlier run that was pointed at a hostile checkout.
pub fn write_plugin_copy(
    name: PluginName,
    files: Option<&[(String, String)]>,
) -> Result<PluginCopy, String> {
    let files = files.unwrap_or(name.files());
    let root = tempfile::Builder::new()
        .prefix("yarvis-plugin-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| format!("could not make a folder for the plugin: {e}"))?;
    let dir = root.path().join(name.as_str());
    // On an error `root` drops here, which removes whatever was written.
    for (path, content) in files {
        let destination = dir.join(checked_relative_path(path)?);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("could not write the plugin: {e}"))?;
        }
        std::fs::write(&destination, content)
            .map_err(|e| format!("could not write the plugin: {e}"))?;
    }
    Ok(PluginCopy {
        dir,
        root: Some(root),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The review agents whose output becomes a section of the review.
    const SECTION_AGENTS: [&str; 23] = [
        "yarvis-review:change-summary",
        "yarvis-review:change-mapper",
        "yarvis-review:claims-lister",
        "yarvis-review:behaviour-reader",
        "yarvis-review:claims-verifier",
        "yarvis-review:risk-reviewer",
        "yarvis-review:intent-reviewer",
        "yarvis-review:security-reviewer",
        "yarvis-review:rollout-reviewer",
        "yarvis-review:external-services-reviewer",
        "yarvis-review:test-reviewer",
        "yarvis-review:complexity-reviewer",
        "yarvis-review:performance-reviewer",
        "yarvis-review:comment-reviewer",
        "yarvis-review:observability-reviewer",
        "yarvis-review:quality-reviewer",
        "yarvis-review:bug-hunter",
        "yarvis-review:improvement-reviewer",
        "yarvis-review:second-opinion",
        "yarvis-review:approach-reviewer",
        "yarvis-review:flow-diagram",
        "yarvis-review:repo-verifier",
        "yarvis-review:playbook-verifier",
    ];

    fn source() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("claude-plugins/yarvis-review")
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn files(list: &[(&str, &str)]) -> PluginFiles {
        list.iter()
            .map(|(p, c)| (p.to_string(), c.to_string()))
            .collect()
    }

    // writing out a shipped plugin

    #[test]
    fn writes_the_bundled_yarvis_review_plugin_as_claude_code_expects_to_find_it() {
        let copy = write_plugin_copy(PluginName::YarvisReview, None).unwrap();
        assert!(copy.dir.ends_with("yarvis-review"));
        let manifest: serde_json::Value =
            serde_json::from_str(&read(&copy.dir.join(".claude-plugin/plugin.json"))).unwrap();
        assert_eq!(manifest["name"], "yarvis-review");
        assert!(copy.dir.join("README.md").exists());
    }

    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, base, out);
            } else {
                out.push(
                    path.strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }

    #[test]
    fn ships_every_file_in_the_plugins_source_folder_agents_with_the_shared_section() {
        let source = source();
        let shared = read(&source.join("shared/inputs-and-trust.md"));
        let rereview_shared = read(&source.join("shared/rereview-inputs-and-trust.md"));
        let findings = read(&source.join("shared/findings.md"));
        let copy = write_plugin_copy(PluginName::YarvisReview, None).unwrap();
        let mut source_files = Vec::new();
        walk(&source, &source, &mut source_files);
        // Spliced into the agents rather than shipped.
        source_files.retain(|p| !p.starts_with("shared/"));
        source_files.sort();
        let agents = source_files
            .iter()
            .filter(|p| p.starts_with("agents/"))
            .count();
        assert_eq!(agents, 25);
        for path in &source_files {
            let shipped = read(&copy.dir.join(path));
            let original = read(&source.join(path));
            if path == "agents/rereviewer.md" {
                assert_eq!(
                    shipped,
                    original.replacen(REREVIEW_INPUTS_AND_TRUST_MARKER, rereview_shared.trim(), 1)
                );
                assert!(shipped.contains("index.md"));
                assert!(!shipped.contains(REREVIEW_INPUTS_AND_TRUST_MARKER));
            } else if path.starts_with("agents/") {
                assert_eq!(
                    shipped,
                    original
                        .replacen(INPUTS_AND_TRUST_MARKER, shared.trim(), 1)
                        .replacen(FINDINGS_MARKER, findings.trim(), 1),
                    "{path}"
                );
                assert!(shipped.contains("## Inputs and trust"));
                assert!(!shipped.contains(INPUTS_AND_TRUST_MARKER));
            } else {
                assert_eq!(shipped, original, "{path}");
            }
        }
        assert!(!copy.dir.join("shared").exists());
    }

    #[test]
    fn gives_every_agent_that_answers_with_findings_the_shared_rules_for_one() {
        for (name, _) in REVIEW_AGENTS {
            let prompt = plugin_agent_prompt(&format!("yarvis-review:{name}")).unwrap();
            // The answer's own example shows whether an agent reports any.
            let reports = prompt.contains(r#""quote": "…""#);
            assert_eq!(reports, FINDING_AGENTS.contains(&name), "{name}");
            assert_eq!(
                prompt.contains("## What a finding holds"),
                reports,
                "{name}"
            );
            assert!(!prompt.contains("<!-- yarvis-review:"), "{name}");
        }
    }

    #[test]
    fn ships_an_agent_for_every_verification_section() {
        // Coverage counts reads by these names, so a typo would drop a section's reads silently.
        let copy = write_plugin_copy(PluginName::YarvisReview, None).unwrap();
        for name in SECTION_AGENTS {
            let file = name.strip_prefix("yarvis-review:").unwrap();
            assert!(
                copy.dir.join(format!("agents/{file}.md")).exists(),
                "{name}"
            );
        }
    }

    #[test]
    fn refuses_an_agent_without_exactly_one_shared_section_marker() {
        let m = INPUTS_AND_TRUST_MARKER;
        assert!(
            with_inputs_and_trust("no marker", "x", m)
                .unwrap_err()
                .contains("exactly once")
        );
        assert!(
            with_inputs_and_trust(&format!("{m}\n{m}"), "x", m)
                .unwrap_err()
                .contains("exactly once")
        );
        assert_eq!(
            with_inputs_and_trust(&format!("a\n{m}\nb"), "  shared \n", m).unwrap(),
            "a\nshared\nb"
        );
    }

    #[test]
    fn gives_each_run_its_own_private_copy_holding_only_the_listed_files() {
        let listed = files(&[("agents/a.md", "one")]);
        let first = write_plugin_copy(PluginName::YarvisReview, Some(&listed)).unwrap();
        let second = write_plugin_copy(PluginName::YarvisReview, Some(&listed)).unwrap();
        assert_ne!(first.dir, second.dir);
        let names: Vec<_> = std::fs::read_dir(first.dir.join("agents"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["a.md"]);
        // Only the user can read or change it.
        let mode = std::fs::metadata(first.dir.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }

    #[test]
    fn lets_every_agent_a_run_starts_as_its_main_thread_give_a_structured_answer() {
        let copy = write_plugin_copy(PluginName::YarvisReview, None).unwrap();
        for agent in SECTION_AGENTS.iter().copied().chain([
            "yarvis-review:rereviewer",
            "yarvis-review:prevention-suggester",
        ]) {
            let name = agent.split_once(':').unwrap().1;
            let file = read(&copy.dir.join(format!("agents/{name}.md")));
            let tools: Vec<&str> = file
                .lines()
                .find_map(|l| l.strip_prefix("tools: "))
                .map(|t| t.split(", ").collect())
                .unwrap_or_default();
            // A run started with --json-schema answers through this tool.
            assert!(tools.contains(&"StructuredOutput"), "{agent}: {tools:?}");
        }
    }

    #[test]
    fn removes_the_copy_when_asked() {
        let listed = files(&[("agents/a.md", "one")]);
        let copy = write_plugin_copy(PluginName::YarvisReview, Some(&listed)).unwrap();
        let root = copy.dir.parent().unwrap().to_path_buf();
        copy.remove();
        assert!(!root.exists());
    }

    #[test]
    fn refuses_a_listed_path_that_leaves_the_plugin_folder_leaving_nothing_behind() {
        for path in ["../x.md", "/etc/x.md", "agents/../../x.md"] {
            let listed = files(&[(path, "no")]);
            assert!(
                write_plugin_copy(PluginName::YarvisReview, Some(&listed))
                    .unwrap_err()
                    .contains("escapes")
            );
        }
    }

    // a plugin agent's prompt, for a harness that can't load the plugin

    #[test]
    fn is_the_agents_body_trust_section_included_without_its_frontmatter() {
        let prompt = plugin_agent_prompt("yarvis-review:risk-reviewer").unwrap();
        assert!(prompt.starts_with("You assess the risk of merging one pull request."));
        assert!(prompt.contains("## Inputs and trust"));
        assert!(!prompt.contains("tools: Read"));
        assert!(!prompt.contains(INPUTS_AND_TRUST_MARKER));
    }

    #[test]
    fn refuses_an_agent_or_plugin_that_isnt_shipped() {
        for agent in ["yarvis-review:nope", "nope", "other:risk-reviewer"] {
            assert!(
                plugin_agent_prompt(agent)
                    .unwrap_err()
                    .contains("no such plugin agent")
            );
        }
    }
}

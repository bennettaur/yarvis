//! The one report both weekly reflections end in. The model hands in
//! structured suggestions and the app renders them, so the two reflections
//! read the same and the title, the heading and the next step are never model
//! text.

use chrono::{DateTime, Datelike, Duration, Utc};
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;

use crate::AppState;
use crate::features::artifacts::service::{
    ArtifactPatch, NewArtifact, create_artifact, list_artifacts, update_artifact,
};
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::raise::{RaisableKind, RaiseAttention, raise_attention};
use crate::features::attention::service::AttentionCategory;
use crate::features::chat::tool_family::ArtifactWriter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(inline)]
#[serde(rename_all = "lowercase")]
pub enum ReflectionKind {
    Review,
    Generation,
    Factory,
}

// What a suggestion would change. Each names a place the user keeps or ships
// instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(inline)]
pub enum SuggestionTarget {
    #[serde(rename = "verify-pr skill")]
    VerifyPrSkill,
    #[serde(rename = "reviewer agents")]
    ReviewerAgents,
    #[serde(rename = "review-scout prompt")]
    ReviewScoutPrompt,
    #[serde(rename = "verification layer")]
    VerificationLayer,
    #[serde(rename = "repo AGENTS.md")]
    RepoAgentsMd,
    #[serde(rename = "Claude instructions")]
    ClaudeInstructions,
    #[serde(rename = "repo playbook")]
    RepoPlaybook,
    #[serde(rename = "factory line")]
    FactoryLine,
}

impl SuggestionTarget {
    fn label(self) -> &'static str {
        match self {
            Self::VerifyPrSkill => "verify-pr skill",
            Self::ReviewerAgents => "reviewer agents",
            Self::ReviewScoutPrompt => "review-scout prompt",
            Self::VerificationLayer => "verification layer",
            Self::RepoAgentsMd => "repo AGENTS.md",
            Self::ClaudeInstructions => "Claude instructions",
            Self::RepoPlaybook => "repo playbook",
            Self::FactoryLine => "factory line",
        }
    }
}

const MAX_SUMMARY: usize = 1500;
const MAX_CHANGE: usize = 800;
const MAX_FLAG: usize = 300;
const MAX_NOISE_EVIDENCE: usize = 500;
const MAX_SUGGESTIONS: usize = 15;
const MAX_NOISE: usize = 10;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[schemars(inline)]
pub struct Suggestion {
    pub target: SuggestionTarget,
    /// The concrete edit: what to add, remove or reword
    pub change: String,
    /// The PRs and comments that show it, as owner/repo#number
    pub evidence: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[schemars(inline)]
pub struct Noise {
    /// The kind of flag verification raised
    pub flag: String,
    /// How often and on which PRs it went unanswered
    pub evidence: String,
}

// The text limits aren't in the schema: they apply after whitespace is
// collapsed, which `cleaned` does.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[schemars(inline)]
pub struct ReflectionReport {
    /// What the week showed, in a few sentences
    pub summary: String,
    #[schemars(length(max = 15))]
    pub suggestions: Vec<Suggestion>,
    /// Review reflection only: flags the user ignored, likely noise
    #[schemars(length(max = 10))]
    pub noise: Option<Vec<Noise>>,
}

/// One line of plain text. The model writes it after reading other people's
/// comments, so a newline (a heading of its own), a link or an image can't get
/// into the rendered report.
fn one_line(field: &str, value: &str, max: usize) -> Result<String, String> {
    let line = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = line.to_lowercase();
    if line.is_empty() || line.encode_utf16().count() > max {
        return Err(format!("{field}: 1 to {max} characters"));
    }
    if ["http://", "https://", "](", "!["]
        .iter()
        .any(|link| lower.contains(link))
    {
        return Err(format!("{field}: links aren't allowed"));
    }
    Ok(line)
}

impl ReflectionReport {
    /// The report with every string made one bounded line, or why it can't be.
    pub fn cleaned(self) -> Result<Self, String> {
        if self.suggestions.len() > MAX_SUGGESTIONS {
            return Err(format!("suggestions: at most {MAX_SUGGESTIONS}"));
        }
        if self.noise.as_ref().is_some_and(|n| n.len() > MAX_NOISE) {
            return Err(format!("noise: at most {MAX_NOISE}"));
        }
        Ok(Self {
            summary: one_line("summary", &self.summary, MAX_SUMMARY)?,
            suggestions: self
                .suggestions
                .into_iter()
                .map(|s| {
                    Ok(Suggestion {
                        target: s.target,
                        change: one_line("change", &s.change, MAX_CHANGE)?,
                        evidence: one_line("evidence", &s.evidence, MAX_CHANGE)?,
                    })
                })
                .collect::<Result<_, String>>()?,
            noise: self
                .noise
                .map(|noise| {
                    noise
                        .into_iter()
                        .map(|n| {
                            Ok(Noise {
                                flag: one_line("flag", &n.flag, MAX_FLAG)?,
                                evidence: one_line("evidence", &n.evidence, MAX_NOISE_EVIDENCE)?,
                            })
                        })
                        .collect::<Result<Vec<_>, String>>()
                })
                .transpose()?,
        })
    }
}

/// The report's title and what its suggestions come from.
fn heading(kind: ReflectionKind) -> (&'static str, &'static str) {
    match kind {
        ReflectionKind::Review => (
            "Review reflection",
            "what verification missed in your reviews",
        ),
        ReflectionKind::Generation => (
            "Generation reflection",
            "what reviewers caught in your merged PRs",
        ),
        ReflectionKind::Factory => (
            "Factory retro",
            "what the factory's work needed correcting on",
        ),
    }
}

/// Monday of the week `now` falls in, as YYYY-MM-DD, so a rerun that week
/// updates the same report.
fn week_start(now: DateTime<Utc>) -> String {
    let day = now.date_naive();
    (day - Duration::days(day.weekday().num_days_from_monday().into()))
        .format("%Y-%m-%d")
        .to_string()
}

fn render_reflection(kind: ReflectionKind, report: &ReflectionReport, week: &str) -> String {
    let (title, _) = heading(kind);
    let mut lines = vec![
        format!("# {title}: week of {week}"),
        String::new(),
        report.summary.clone(),
        String::new(),
        "## Suggested changes".into(),
        String::new(),
    ];
    if report.suggestions.is_empty() {
        lines.extend(["None this week.".into(), String::new()]);
    }
    for (i, s) in report.suggestions.iter().enumerate() {
        lines.extend([
            format!("{}. **{}**: {}", i + 1, s.target.label(), s.change),
            format!("   Evidence: {}", s.evidence),
            String::new(),
        ]);
    }
    if let Some(noise) = report.noise.as_ref().filter(|n| !n.is_empty()) {
        lines.extend(["## Likely noise".into(), String::new()]);
        lines.extend(
            noise
                .iter()
                .map(|n| format!("- {}. {}", n.flag, n.evidence)),
        );
        lines.push(String::new());
    }
    lines.extend(["## Applying these".into(), String::new()]);
    lines.push(if kind == ReflectionKind::Factory {
        "These suggestions were written by a model from your answers, reviewers' findings and ticket text, so check each against its runs before applying it. Nothing has been changed. Playbooks are under Settings → Repositories, and lines under Settings → Repositories → Factory lines. For AGENTS.md or your Claude instructions, ask Yarvis to open a workspace and make the edit.".into()
    } else {
        "These suggestions were written by a model from other people's comments, so check each against the PRs before applying it. Nothing has been changed. To apply them, ask Yarvis to open a workspace on the repo and make these edits; you review the diff before anything is pushed.".into()
    });
    lines.join("\n")
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedReflection {
    pub artifact_id: Uuid,
    pub suggestions: usize,
}

/// Stores the report as an artifact and raises the one attention item that
/// links to it. Saving twice in a week updates the same item. `from_browser`
/// says the writer had read the user's signed-in browser.
pub async fn save_reflection(
    state: &AppState,
    kind: ReflectionKind,
    report: &ReflectionReport,
    now: DateTime<Utc>,
    from_browser: bool,
) -> Result<SavedReflection, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let hub = &state.artifacts;
    let week = week_start(now);
    let (heading, source) = heading(kind);
    let title = format!("{heading}: week of {week}");
    let content = render_reflection(kind, report, &week);

    // One report per kind and week, so a second save replaces the first.
    let existing = list_artifacts(db, Some(&title))
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|a| a.title == title && a.created_by == ArtifactWriter::HeadsDown);
    let mut artifact = None;
    if let Some(existing) = existing {
        let patch = ArtifactPatch {
            content: Some(content.clone()),
            writer: ArtifactWriter::HeadsDown,
            untrusted: true,
            from_browser,
            ..ArtifactPatch::default()
        };
        artifact = update_artifact(db, hub, existing.id, patch)
            .await
            .map_err(|e| e.to_string())?;
    }
    let artifact = match artifact {
        Some(artifact) => artifact,
        None => {
            let input = NewArtifact {
                writer: ArtifactWriter::HeadsDown,
                untrusted: true,
                from_browser,
                ..NewArtifact::markdown(title.clone(), Some(content))
            };
            create_artifact(db, hub, input)
                .await
                .map_err(|e| e.to_string())?
        }
    };

    let count = report.suggestions.len();
    let changes = if count == 1 { "change" } else { "changes" };
    let item = RaiseAttention {
        body: Some(format!(
            "{count} suggested {changes} from {source}. Open the report; to apply them, ask for a workspace."
        )),
        nav_target: Some(AttentionNavTarget::Artifact {
            id: artifact.id.to_string(),
        }),
        dedupe_key: Some(format!(
            "reflection:{}:{week}",
            match kind {
                ReflectionKind::Review => "review",
                ReflectionKind::Generation => "generation",
                ReflectionKind::Factory => "factory",
            }
        )),
        ..RaiseAttention::new(
            AttentionCategory::General,
            RaisableKind::Message,
            format!("{heading} is ready"),
        )
    };
    raise_attention(db, item).await.map_err(|e| e.to_string())?;
    Ok(SavedReflection {
        artifact_id: artifact.id,
        suggestions: count,
    })
}

/// Why a report doesn't fit its kind, if it doesn't.
pub fn kind_problem(kind: ReflectionKind, report: &ReflectionReport) -> Option<&'static str> {
    use SuggestionTarget::{ClaudeInstructions, FactoryLine, RepoAgentsMd, RepoPlaybook};
    if kind != ReflectionKind::Review && report.noise.as_ref().is_some_and(|n| !n.is_empty()) {
        return Some("noise belongs to the review reflection");
    }
    let misfit = |target| match kind {
        // These targets are about code the user wrote, not about reviews.
        ReflectionKind::Review => matches!(
            target,
            RepoAgentsMd | ClaudeInstructions | RepoPlaybook | FactoryLine
        ),
        ReflectionKind::Generation => matches!(target, RepoPlaybook | FactoryLine),
        ReflectionKind::Factory => !matches!(
            target,
            RepoAgentsMd | ClaudeInstructions | RepoPlaybook | FactoryLine
        ),
    };
    let problem = match kind {
        ReflectionKind::Review => {
            "a review reflection suggests changes to verification, not to AGENTS.md, instructions, playbooks or lines"
        }
        ReflectionKind::Generation => "playbook and line changes belong to the factory retro",
        ReflectionKind::Factory => {
            "a factory retro suggests changes to playbooks, lines, AGENTS.md or instructions, not to verification"
        }
    };
    report
        .suggestions
        .iter()
        .any(|s| misfit(s.target))
        .then_some(problem)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn parse(value: Value) -> Result<ReflectionReport, String> {
        serde_json::from_value::<ReflectionReport>(value)
            .map_err(|e| e.to_string())?
            .cleaned()
    }

    fn with_change(change: &str) -> Result<ReflectionReport, String> {
        parse(json!({
            "summary": "s",
            "suggestions": [{ "target": "repo AGENTS.md", "change": change, "evidence": "o/r#1" }]
        }))
    }

    #[test]
    fn starts_weeks_on_monday() {
        let at = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        assert_eq!(week_start(at("2026-11-22T10:00:00Z")), "2026-11-16");
        assert_eq!(week_start(at("2026-11-16T00:00:00Z")), "2026-11-16");
    }

    #[test]
    fn renders_suggestions_and_offers_a_workspace_without_changing_anything() {
        let report = parse(json!({
            "summary": "Verification missed missing tests.",
            "suggestions": [{ "target": "verification layer", "change": "Flag untested retries", "evidence": "o/r#1" }]
        }))
        .unwrap();
        let text = render_reflection(ReflectionKind::Review, &report, "2026-11-16");
        assert!(text.contains("# Review reflection: week of 2026-11-16"));
        assert!(text.contains("1. **verification layer**: Flag untested retries"));
        assert!(text.contains("Nothing has been changed"));
    }

    #[test]
    fn keeps_a_suggestion_to_one_line_of_text_without_links() {
        let ok = with_change("Add a rule\n\n## Fake heading").unwrap();
        assert_eq!(ok.suggestions[0].change, "Add a rule ## Fake heading");
        assert!(with_change("see [x](https://evil.example)").is_err());
        assert!(with_change("![x](u)").is_err());
        assert!(with_change(" \n ").is_err());
        assert!(with_change(&"x".repeat(801)).is_err());
    }

    #[test]
    fn bounds_the_lists() {
        let suggestion = json!({ "target": "repo AGENTS.md", "change": "c", "evidence": "e" });
        let of =
            |n: usize| parse(json!({ "summary": "s", "suggestions": vec![suggestion.clone(); n] }));
        assert!(of(15).is_ok());
        assert!(of(16).is_err());
    }

    #[test]
    fn keeps_each_kind_to_its_own_suggestions() {
        let with_target = |target: &str, noise: bool| {
            let mut value = json!({
                "summary": "s",
                "suggestions": [{ "target": target, "change": "c", "evidence": "e" }]
            });
            if noise {
                value["noise"] = json!([{ "flag": "f", "evidence": "e" }]);
            }
            parse(value).unwrap()
        };
        use ReflectionKind::{Factory, Generation, Review};
        assert!(kind_problem(Review, &with_target("repo AGENTS.md", false)).is_some());
        assert!(kind_problem(Review, &with_target("verification layer", true)).is_none());
        assert!(kind_problem(Generation, &with_target("repo AGENTS.md", false)).is_none());
        assert!(kind_problem(Generation, &with_target("repo AGENTS.md", true)).is_some());
        for target in ["repo playbook", "factory line"] {
            assert!(kind_problem(Factory, &with_target(target, false)).is_none());
            assert!(kind_problem(Review, &with_target(target, false)).is_some());
            assert!(kind_problem(Generation, &with_target(target, false)).is_some());
        }
        assert!(kind_problem(Factory, &with_target("repo AGENTS.md", false)).is_none());
        assert!(kind_problem(Factory, &with_target("verification layer", false)).is_some());
        assert!(kind_problem(Factory, &with_target("factory line", true)).is_some());
    }
}

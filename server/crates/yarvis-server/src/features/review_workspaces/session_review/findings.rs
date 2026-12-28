//! What a session's review found, what the session answered, and what still
//! holds its push. Each finding shown to a session is a `review_findings` row,
//! which keeps its id across calls and its text for good.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::features::pr::types::PrRef;
use crate::features::questions::service::{QuestionStatus, get_question};
use crate::features::review_workspaces::verification::answer::Severity;
use crate::features::review_workspaces::verification::report::{
    CHECK_FAILED_TITLE, CONCERNS_KEY, Report, is_folded, is_unmet_claim, same_item,
};
use crate::features::review_workspaces::verification::{CHECK_SECTIONS, ReportSection};

/// Which list of the report an item came from, as `review_findings.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingKind {
    /// A check's finding.
    Finding,
    /// Unfinished work.
    Gap,
    /// A claim the code doesn't fully meet.
    Claim,
    /// A risk concern. The Decision counts only high ones.
    Concern,
}

impl FindingKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Finding => "finding",
            Self::Gap => "gap",
            Self::Claim => "claim",
            Self::Concern => "concern",
        }
    }
}

/// The branch whose findings are kept together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub workspace_id: Uuid,
    pub repo: String,
    pub branch: String,
}

/// A repo as `review_findings.repo` names it: a PR's key without its number,
/// in lower case since both providers ignore case.
pub fn repo_key(pr_ref: &PrRef) -> String {
    let key = pr_ref.key();
    let repo = key.rsplit_once('/').map_or(key.as_str(), |(repo, _)| repo);
    repo.to_lowercase()
}

/// What the session said about a finding.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct AnsweredRow {
    section: String,
    kind: String,
    finding: Value,
    answer: String,
    reason: Option<String>,
    question_id: Option<Uuid>,
}

/// One thing the report says about the change, with the session's answer to it.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionFinding {
    pub id: Uuid,
    pub section: ReportSection,
    pub kind: FindingKind,
    pub severity: Severity,
    /// The report's own words, with `title` set on a claim too.
    pub value: Value,
    /// Why the session disagrees, when it does.
    pub disagreed: Option<String>,
    /// Whether the user agreed to go past it.
    pub user_agreed: bool,
}

impl SessionFinding {
    pub fn text(&self, key: &str) -> Option<&str> {
        self.value.get(key).and_then(Value::as_str)
    }

    /// Whether the push waits for it. An improvement and a low finding never
    /// hold one, and neither does a claim another finding covers. A risk concern
    /// does only when it's high, so it can't stand in for a claim.
    pub fn holds(&self) -> bool {
        if (self.kind == FindingKind::Concern && self.severity != Severity::High)
            || self.section == ReportSection::Improvements
            || self.severity == Severity::Low
            || self.text("coveredBy").is_some_and(|by| by != CONCERNS_KEY)
        {
            return false;
        }
        match self.disagreed {
            Some(_) => self.needs_user(),
            None => true,
        }
    }

    /// A high finding the session disagrees with, which only the user can let go.
    pub fn needs_user(&self) -> bool {
        self.severity == Severity::High && self.disagreed.is_some() && !self.user_agreed
    }
}

fn severity_of(kind: FindingKind, value: &Value) -> Severity {
    if kind == FindingKind::Claim {
        return match value.get("status").and_then(Value::as_str) {
            Some("partial") => Severity::Medium,
            _ => Severity::High,
        };
    }
    value
        .get("severity")
        .and_then(Value::as_str)
        .and_then(Severity::parse)
        .unwrap_or(Severity::Medium)
}

fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::High => "high",
        Severity::Medium => "medium",
        Severity::Low => "low",
    }
}

/// Calls `visit` with every finding, gap, unmet claim and concern a report shows.
fn visit_items(report: &mut Report, mut visit: impl FnMut(ReportSection, FindingKind, &mut Value)) {
    let lists = CHECK_SECTIONS
        .into_iter()
        .map(|s| (s, FindingKind::Finding, "findings"))
        .chain([
            (ReportSection::Claims, FindingKind::Gap, "gaps"),
            (ReportSection::Claims, FindingKind::Claim, "items"),
            (ReportSection::Risk, FindingKind::Concern, "concerns"),
        ]);
    for (section, kind, key) in lists {
        let items = report
            .get_mut(section.as_str())
            .and_then(|s| s.get_mut(key))
            .and_then(Value::as_array_mut);
        for item in items.into_iter().flatten() {
            let status = item.get("status").and_then(Value::as_str);
            if kind == FindingKind::Claim && !status.is_some_and(is_unmet_claim) {
                continue;
            }
            // It stands for a check that failed, which is listed as one.
            if item.get("title").and_then(Value::as_str) == Some(CHECK_FAILED_TITLE) {
                continue;
            }
            // The second opinion disproved it.
            if is_folded(item) {
                continue;
            }
            visit(section, kind, item);
        }
    }
}

/// The item with a claim's text as its title, so every kind compares alike.
fn titled(kind: FindingKind, item: &Value) -> Value {
    let mut value = item.clone();
    if kind == FindingKind::Claim {
        value["title"] = item.get("claim").cloned().unwrap_or_default();
    }
    value
}

/// The newest answer to the same problem.
fn answer_to<'a>(
    answers: &'a [AnsweredRow],
    section: ReportSection,
    kind: FindingKind,
    value: &Value,
) -> Option<&'a AnsweredRow> {
    answers.iter().find(|a| {
        a.section == section.as_str() && a.kind == kind.as_str() && same_item(&a.finding, value)
    })
}

fn fingerprint(value: &Value) -> String {
    let field = |key: &str| value.get(key).map(Value::to_string).unwrap_or_default();
    let text = [field("path"), field("line"), field("title")].join("\n");
    crate::features::hex(&Sha256::digest(text.as_bytes()))
}

/// The report's findings with their ids and answers, most severe first. An
/// answer carries over from an earlier commit of the branch: a `disagree`
/// stands, while a `fixed` finding that is reported again is open again.
pub async fn session_findings(
    db: &PgPool,
    at: &Branch,
    commit_sha: &str,
    report: &Report,
) -> sqlx::Result<Vec<SessionFinding>> {
    let mut items: Vec<(ReportSection, FindingKind, Value)> = Vec::new();
    visit_items(&mut report.clone(), |section, kind, item| {
        items.push((section, kind, titled(kind, item)));
    });
    let answers: Vec<AnsweredRow> = sqlx::query_as(
        "SELECT section, kind, finding, answer, reason, question_id FROM review_findings \
         WHERE workspace_id = $1 AND repo = $2 AND branch = $3 AND answer IS NOT NULL \
         ORDER BY answered_at DESC",
    )
    .bind(at.workspace_id)
    .bind(&at.repo)
    .bind(&at.branch)
    .fetch_all(db)
    .await?;
    let mut found = Vec::with_capacity(items.len());
    for (section, kind, value) in items {
        let severity = severity_of(kind, &value);
        // What an answer was given to stays as it was read.
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO review_findings \
               (workspace_id, repo, branch, commit_sha, section, kind, severity, fingerprint, finding) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (workspace_id, repo, branch, commit_sha, section, kind, fingerprint) \
             DO UPDATE SET \
               severity = CASE WHEN review_findings.answer IS NULL \
                 THEN EXCLUDED.severity ELSE review_findings.severity END, \
               finding = CASE WHEN review_findings.answer IS NULL \
                 THEN EXCLUDED.finding ELSE review_findings.finding END \
             RETURNING id",
        )
        .bind(at.workspace_id)
        .bind(&at.repo)
        .bind(&at.branch)
        .bind(commit_sha)
        .bind(section.as_str())
        .bind(kind.as_str())
        .bind(severity_name(severity))
        .bind(fingerprint(&value))
        .bind(&value)
        .fetch_one(db)
        .await?;
        let answer = answer_to(&answers, section, kind, &value).filter(|a| a.answer == "disagree");
        found.push(SessionFinding {
            id,
            section,
            kind,
            severity,
            disagreed: answer.map(|a| a.reason.clone().unwrap_or_default()),
            user_agreed: answer.is_some_and(|a| a.question_id.is_some()),
            value,
        });
    }
    found.sort_by_key(|f| f.severity);
    Ok(found)
}

/// Puts what a session answered on the findings of its PR's report, for the
/// reviewer to judge. The findings themselves stay as they are.
pub async fn mark_session_answers(
    db: &PgPool,
    pr_ref: &PrRef,
    report: &mut Report,
) -> sqlx::Result<()> {
    let answers: Vec<AnsweredRow> = sqlx::query_as(
        "SELECT section, kind, finding, answer, reason, question_id FROM review_findings f \
         WHERE f.repo = $1 AND f.answer IS NOT NULL AND EXISTS ( \
           SELECT 1 FROM workspace_repos wr \
           JOIN workspace_repo_pr p ON p.workspace_repo_id = wr.id \
           WHERE wr.workspace_id = f.workspace_id AND p.pr_number = $2 \
             AND p.head_branch = f.branch AND NOT p.dismissed) \
         ORDER BY f.answered_at DESC",
    )
    .bind(repo_key(pr_ref))
    .bind(i32::try_from(pr_ref.number()).unwrap_or_default())
    .fetch_all(db)
    .await?;
    if answers.is_empty() {
        return Ok(());
    }
    visit_items(report, |section, kind, item| {
        let answer = answer_to(&answers, section, kind, &titled(kind, item));
        if let Some(answer) = answer.filter(|a| a.answer == "disagree") {
            item["sessionAnswer"] = json!({
                "answer": "disagree",
                "reason": answer.reason,
            });
        }
    });
    Ok(())
}

/// A session's answer to one finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Fixed,
    Disagree {
        reason: String,
        /// The question in which the user agreed.
        question_id: Option<Uuid>,
    },
}

/// Where an answered finding stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered {
    pub id: Uuid,
    /// It is high and the user hasn't been asked, so it still holds the push.
    pub needs_user: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Records a session's answer to a finding of its own workspace. The question
/// is checked to be the workspace's and answered; what the user said in it is
/// for the session to read honestly, since no code can.
pub async fn answer_finding(
    db: &PgPool,
    workspace_id: Uuid,
    id: Uuid,
    answer: Answer,
) -> Result<Answered, AnswerError> {
    let (name, reason, question_id) = match answer {
        Answer::Fixed => ("fixed", None, None),
        Answer::Disagree {
            reason,
            question_id,
        } => ("disagree", Some(reason), question_id),
    };
    if let Some(question_id) = question_id {
        let question = get_question(db, question_id)
            .await?
            .filter(|q| q.workspace_id == Some(workspace_id))
            .ok_or_else(|| {
                AnswerError::Refused(format!(
                    "No question {question_id} was asked from this workspace."
                ))
            })?;
        if question.status != QuestionStatus::Answered {
            return Err(AnswerError::Refused(
                "The user hasn't answered that question. Wait for the answer, then call again."
                    .into(),
            ));
        }
    }
    let severity: Option<String> = sqlx::query_scalar(
        "UPDATE review_findings SET answer = $3, reason = $4, question_id = $5, \
           answered_at = clock_timestamp() \
         WHERE id = $1 AND workspace_id = $2 RETURNING severity",
    )
    .bind(id)
    .bind(workspace_id)
    .bind(name)
    .bind(reason)
    .bind(question_id)
    .fetch_optional(db)
    .await?;
    let severity = severity.ok_or_else(|| {
        AnswerError::Refused(format!(
            "No finding {id} in this workspace. Call review_changes for current ids."
        ))
    })?;
    Ok(Answered {
        id,
        needs_user: name == "disagree" && severity == "high" && question_id.is_none(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(kind: FindingKind, section: ReportSection, severity: Severity) -> SessionFinding {
        SessionFinding {
            id: Uuid::nil(),
            section,
            kind,
            severity,
            value: json!({ "title": "Retry never stops" }),
            disagreed: None,
            user_agreed: false,
        }
    }

    #[test]
    fn high_and_medium_findings_and_unmet_claims_hold_a_push() {
        use FindingKind::{Claim, Finding, Gap};
        for severity in [Severity::High, Severity::Medium] {
            for kind in [Finding, Gap, Claim] {
                assert!(finding(kind, ReportSection::Bugs, severity).holds());
            }
        }
        assert!(finding(FindingKind::Concern, ReportSection::Risk, Severity::High).holds());
        assert!(!finding(Finding, ReportSection::Bugs, Severity::Low).holds());
    }

    #[test]
    fn improvements_medium_concerns_and_covered_claims_never_hold() {
        let high = Severity::High;
        assert!(!finding(FindingKind::Finding, ReportSection::Improvements, high).holds());
        assert!(!finding(FindingKind::Concern, ReportSection::Risk, Severity::Medium).holds());
        let mut claim = finding(FindingKind::Claim, ReportSection::Claims, high);
        claim.value["coveredBy"] = "bugs".into();
        assert!(!claim.holds());
        claim.value["coveredBy"] = CONCERNS_KEY.into();
        assert!(claim.holds());
    }

    #[test]
    fn a_disagreement_lets_a_medium_finding_go_but_a_high_one_only_with_the_user() {
        let mut medium = finding(FindingKind::Finding, ReportSection::Bugs, Severity::Medium);
        medium.disagreed = Some("the caller bounds it".into());
        assert!(!medium.holds());
        let mut high = SessionFinding {
            severity: Severity::High,
            ..medium
        };
        assert!(high.holds() && high.needs_user());
        high.user_agreed = true;
        assert!(!high.holds() && !high.needs_user());
    }

    #[test]
    fn an_answer_is_found_again_for_a_short_title_but_not_for_another_one() {
        let claim = |title: &str| json!({ "title": title });
        let answers = [AnsweredRow {
            section: "claims".into(),
            kind: "claim".into(),
            finding: claim("Is approved"),
            answer: "disagree".into(),
            reason: None,
            question_id: None,
        }];
        let find = |title| {
            let (section, kind) = (ReportSection::Claims, FindingKind::Claim);
            answer_to(&answers, section, kind, &claim(title)).is_some()
        };
        assert!(find("Is approved"));
        assert!(!find("Is tested"));
        assert!(!find(""));
    }

    #[test]
    fn a_repo_key_leaves_the_number_out_and_ignores_case() {
        let pr = PrRef::Github {
            owner: "Acme".into(),
            repo: "Api".into(),
            number: 0,
        };
        assert_eq!(repo_key(&pr), "gh:acme/api");
    }
}

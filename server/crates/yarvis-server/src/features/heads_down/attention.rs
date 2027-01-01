//! A heads-down question also shows in the attention bell, since the user
//! may not have the Heads down page open. One attention item per question,
//! settled when the question is answered or dismissed. Merges a pass makes
//! are shown there too.
//!
//! The bell hears these writes through the `attention_items` trigger, so
//! nothing here publishes them itself.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::service::{
    HeadsDownQuestion, QuestionInput, QuestionKind, QuestionStatus, ask_question, get_question,
    put_away_questions,
};
use crate::features::attention::category::stream_category;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::service::{
    AttentionCategory, AttentionKind, AttentionScope, AttentionSource, AttentionStatus,
    NewAttention, clear_attention_scope, create_attention,
};

fn session_key_for(question_id: Uuid) -> String {
    format!("heads-down:{question_id}")
}

/// A merge held back for open review feedback, carried on its approval's bell
/// item. That payload is what makes the app pop up the merge review modal.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeReview {
    /// Each PR's feedback, as `merge_feedback::PrFeedback` serializes it.
    pub prs: Vec<Value>,
    /// Why the feedback couldn't be checked, when it couldn't.
    pub unchecked: Option<String>,
    /// The text the call would type into a workspace's session, when it types
    /// any. Shown because an instruction that only mentions merging is held
    /// like one that merges.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
}

fn nav(target: &AttentionNavTarget) -> Value {
    serde_json::to_value(target).expect("a nav target serializes")
}

/// Asks the user, and makes sure the question is in the bell.
pub async fn ask_user(
    db: &PgPool,
    input: &QuestionInput,
    merge_review: Option<MergeReview>,
) -> sqlx::Result<HeadsDownQuestion> {
    let question = ask_question(db, input).await?;
    let approval = question.kind == QuestionKind::Approval;
    let category = stream_category(db, input.stream_id)
        .await?
        .unwrap_or(AttentionCategory::General);
    let mut item = NewAttention::new(
        AttentionSource::System,
        if approval {
            AttentionKind::Permission
        } else {
            AttentionKind::Info
        },
        category,
        if approval {
            "Heads down needs your approval"
        } else {
            "Heads down has a question"
        },
    );
    // Raised again for a question already open: the bell keeps one pending
    // item per question.
    item.session_key = Some(session_key_for(question.id));
    item.body = Some(question.question.clone());
    item.nav_target = Some(nav(&AttentionNavTarget::HeadsDown));
    if let Some(review) = merge_review {
        let mut review = serde_json::to_value(review).expect("a merge review serializes");
        review["questionId"] = json!(question.id);
        if let Some(verdict) = &question.decision_review {
            review["decisionReview"] = json!(verdict);
        }
        item.payload = Some(json!({ "headsDownMergeReview": review }));
    }
    create_attention(db, item).await?;
    // Settled while the item was being written, whoever settled it found no item
    // to clear, and this one would ask about a question nobody can answer.
    let open = |q: HeadsDownQuestion| q.status == QuestionStatus::Open;
    if !get_question(db, question.id).await?.is_some_and(open) {
        settle_question_attention(db, question.id).await?;
    }
    Ok(question)
}

/// Clears a question's bell item once it has been answered or dismissed.
pub async fn settle_question_attention(db: &PgPool, question_id: Uuid) -> sqlx::Result<()> {
    let key = session_key_for(question_id);
    clear_attention_scope(
        db,
        AttentionScope {
            session_key: Some(&key),
            workspace_id: None,
        },
        AttentionStatus::Resolved,
    )
    .await?;
    Ok(())
}

/// Dismisses every open question when heads-down mode stops or its old work is
/// cleared, without telling a later pass. Their answers would reach no pass,
/// and an approval only holds within its run, so leaving them in the bell
/// would ask the user for nothing.
pub async fn dismiss_open_questions(db: &PgPool) -> sqlx::Result<()> {
    for id in put_away_questions(db).await? {
        settle_question_attention(db, id).await?;
    }
    Ok(())
}

/// How risky a merge is, as the pass judged it; `Unknown` when it merged
/// without saying. Ordered so a higher risk compares greater, and a pass's
/// own judgment outranks `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeRisk {
    Unknown,
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeAnnouncement {
    /// "owner/repo", or empty when the merge call didn't name one.
    pub repo: String,
    /// `None` for an instruction to a workspace's session that mentions
    /// merging, where the PR isn't known.
    pub number: Option<i64>,
    /// The workspace whose session gets the instruction, for those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// The PR's own title, as the pass read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub risk: MergeRisk,
    pub why: String,
}

/// Identifies a PR across announce_merge and the merge call itself.
pub fn merge_key(repo: &str, number: i64) -> String {
    format!("{}#{number}", repo.trim().to_lowercase())
}

/// One alert per PR, or per instruction when the PR isn't known: `why` quotes
/// the instruction, so one that only mentions merging can't replace the alert
/// for one that merges. Hashed, since a key ending in `#12` reads as PR 12's.
pub(super) fn key_of(merge: &MergeAnnouncement) -> String {
    match merge.number {
        None => format!(
            "workspace:{}:{}",
            merge.workspace_id.as_deref().unwrap_or_default(),
            crate::features::hex(&Sha256::digest(&merge.why))
        ),
        Some(number) => merge_key(&merge.repo, number),
    }
}

const MERGE_KEY_PREFIX: &str = "heads-down-merge:";

/// Whether this pass already announced the merge. A merge call that doesn't
/// name its repo matches any announced PR with the same number.
pub fn was_announced(announced: &HashSet<String>, repo: &str, number: i64) -> bool {
    if !repo.is_empty() {
        return announced.contains(&merge_key(repo, number));
    }
    let suffix = format!("#{number}");
    announced.iter().any(|key| key.ends_with(&suffix))
}

/// Escapes `LIKE`'s wildcards, so a repo name is matched as written.
fn like_literal(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// The merge alert still waiting for the user about this PR, if any.
async fn pending_merge_alert(
    db: &PgPool,
    repo: &str,
    number: i64,
) -> sqlx::Result<Option<MergeAnnouncement>> {
    let payload: Option<Option<Value>> = if repo.is_empty() {
        sqlx::query_scalar(
            "SELECT payload FROM attention_items
             WHERE session_key LIKE $1 AND kind = 'info' AND status = 'pending' LIMIT 1",
        )
        .bind(format!("{}%#{number}", like_literal(MERGE_KEY_PREFIX)))
        .fetch_optional(db)
        .await?
    } else {
        sqlx::query_scalar(
            "SELECT payload FROM attention_items
             WHERE session_key = $1 AND kind = 'info' AND status = 'pending' LIMIT 1",
        )
        .bind(format!("{MERGE_KEY_PREFIX}{}", merge_key(repo, number)))
        .fetch_optional(db)
        .await?
    };
    Ok(payload
        .flatten()
        .and_then(|p| p.get("headsDownMerge").cloned())
        .and_then(|m| serde_json::from_value(m).ok()))
}

/// Whether the user already has an alert up for this PR, from this pass or
/// an earlier one.
pub async fn has_pending_merge_alert(db: &PgPool, repo: &str, number: i64) -> sqlx::Result<bool> {
    Ok(pending_merge_alert(db, repo, number).await?.is_some())
}

/// Tells the user a pass is merging a PR, or sending an instruction that
/// mentions merging. The item carries the merge in its payload, which is what
/// makes the app pop it up over whatever page is open. Announcing a PR again
/// updates its alert, but never lowers the risk shown.
pub async fn announce_merge(db: &PgPool, merge: &MergeAnnouncement) -> sqlx::Result<()> {
    let mut shown = merge.clone();
    if let Some(number) = merge.number
        && let Some(earlier) = pending_merge_alert(db, &merge.repo, number).await?
        && earlier.risk > merge.risk
    {
        shown.risk = earlier.risk;
        shown.why = earlier.why;
    }
    let mut parts = shown.repo.splitn(3, '/');
    let (owner, name) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let nav_target = match (shown.number, &shown.workspace_id) {
        (Some(number), _) if !owner.is_empty() && !name.is_empty() => AttentionNavTarget::Pr {
            owner: owner.into(),
            repo: name.into(),
            number,
        },
        (_, Some(workspace_id)) if !workspace_id.is_empty() => AttentionNavTarget::Workspace {
            workspace_id: workspace_id.clone(),
        },
        _ => AttentionNavTarget::HeadsDown,
    };
    let title = match shown.number {
        None => "Heads down is sending an instruction that mentions merging".to_string(),
        Some(number) => format!("Heads down is merging {}#{number}", shown.repo),
    };
    let mut item = NewAttention::new(
        AttentionSource::System,
        AttentionKind::Info,
        AttentionCategory::Build,
        title,
    );
    // Announcing the same merge again updates its item.
    item.session_key = Some(format!("{MERGE_KEY_PREFIX}{}", key_of(&shown)));
    item.body = Some(
        [shown.title.as_deref(), Some(shown.why.as_str())]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    item.nav_target = Some(nav(&nav_target));
    item.payload = Some(json!({ "headsDownMerge": shown }));
    create_attention(db, item).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_a_merge_with_no_repo_on_its_number_alone() {
        let announced = HashSet::from([merge_key(" Acme/Billing ", 12)]);
        assert!(was_announced(&announced, "acme/billing", 12));
        assert!(was_announced(&announced, "", 12));
        assert!(!was_announced(&announced, "", 1));
        assert!(!was_announced(&announced, "acme/web", 12));
    }

    #[test]
    fn gives_each_workspace_its_own_alert_for_the_same_instruction() {
        let to = |workspace: &str| MergeAnnouncement {
            repo: String::new(),
            number: None,
            workspace_id: Some(workspace.into()),
            title: None,
            risk: MergeRisk::Unknown,
            why: "Merge the PR".into(),
        };
        assert_eq!(key_of(&to("w1")), key_of(&to("w1")));
        assert_ne!(key_of(&to("w1")), key_of(&to("w2")));
    }

    #[test]
    fn ranks_a_judged_risk_over_unknown_and_higher_over_lower() {
        assert!(MergeRisk::Low > MergeRisk::Unknown);
        assert!(MergeRisk::High > MergeRisk::Medium);
    }
}

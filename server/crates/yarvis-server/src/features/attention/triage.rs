//! Attention triage: the decision model says whether a new item is worth a
//! notification or can wait in the bar. It can only set an item's `quiet`
//! flag. The item is stored and shown before anyone asks, and any failure
//! leaves it to notify as usual.

use serde_json::json;
use uuid::Uuid;
use yarvis_llm::decision::{DecisionMode, DecisionModelConfig};

use super::service::{AttentionItem, AttentionKind, AttentionStatus};
use crate::AppState;
use crate::features::agents::decide::judge;
use crate::features::agents::decision_records::{NewRecord, RecordedDecision, insert_record};

const SPECIALIST: &str = "attention-triage";
const QUIET: &str = "quiet";

/// Items that must always notify though their kind says nothing of it:
/// heads-down questions, merges and approvals, and a warning that a
/// workspace's git data was tampered with.
const ALWAYS_NOTIFY_KEYS: [&str; 3] = ["heads-down:", "heads-down-merge:", "workspace-integrity:"];

/// Whether the item is new and one the decision model may judge.
///
/// Kinds are listed rather than ruled out, so a kind added later notifies
/// until someone decides otherwise. `Action` is left out because the
/// factory's approvals and anything else only the user can do arrive as one,
/// and `Idle` because Claude Code raises it for an unanswered prompt.
pub fn may_triage(item: &AttentionItem) -> bool {
    let kind = matches!(
        item.kind,
        AttentionKind::Completed
            | AttentionKind::Error
            | AttentionKind::Info
            | AttentionKind::Message
    );
    let always = item
        .session_key
        .as_deref()
        .is_some_and(|key| ALWAYS_NOTIFY_KEYS.iter().any(|p| key.starts_with(p)));
    // Raising an item again moves `updated_at`, and clients don't notify for
    // that anyway.
    let new = item.status == AttentionStatus::Pending && item.created_at == item.updated_at;
    kind && !always && new && !item.quiet
}

/// Asks about one item and records the answer. With the use on, a `quiet`
/// answer also sets the item's flag.
pub async fn triage(state: &AppState, config: &DecisionModelConfig, item: &AttentionItem) {
    let input = json!({
        "kind": item.kind,
        "category": item.category,
        "raisedBy": raised_by(item),
        "title": item.title,
        "body": item.body,
    });
    let Some(judged) = judge(state, config, SPECIALIST, &input.to_string(), None).await else {
        return;
    };
    let quiet = config.triage_attention == DecisionMode::On && judged.choice() == Some(QUIET);
    let record = NewRecord {
        acted: quiet,
        attention_item_id: Some(item.id),
        ..NewRecord::new(
            RecordedDecision::AttentionTriage,
            config.triage_attention,
            &judged,
        )
    };
    if let Err(e) = store(state, record, item.id, quiet).await {
        tracing::warn!("[attention] couldn't record a triage decision: {e}");
    }
}

/// The record and the flag go in together. Another instance on the same
/// database may have asked too; whoever records first decides.
async fn store(
    state: &AppState,
    record: NewRecord<'_>,
    item: Uuid,
    quiet: bool,
) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let stored = async {
        let mut tx = db.begin().await?;
        if insert_record(&mut tx, record).await? && quiet {
            sqlx::query("UPDATE attention_items SET quiet = true WHERE id = $1")
                .bind(item)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    };
    stored.await.map_err(|e: sqlx::Error| e.to_string())
}

/// What raised the item, from the fixed start of its session key. The rest
/// of a key is an id, which says nothing.
fn raised_by(item: &AttentionItem) -> &str {
    item.session_key
        .as_deref()
        .and_then(|key| {
            key.strip_prefix("raise:system:")
                .unwrap_or(key)
                .split(':')
                .next()
        })
        .unwrap_or("unknown")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::attention::service::{AttentionCategory, AttentionSource};
    use yarvis_db::Timestamp;

    fn item(kind: AttentionKind, session_key: Option<&str>) -> AttentionItem {
        let now = Timestamp::now();
        AttentionItem {
            id: Uuid::nil(),
            seq: 1,
            source: AttentionSource::System,
            session_key: session_key.map(str::to_string),
            workspace_id: None,
            kind,
            category: AttentionCategory::General,
            title: "t".into(),
            body: None,
            status: AttentionStatus::Pending,
            nav_target: None,
            risk: None,
            payload: None,
            created_at: now,
            updated_at: now,
            read_at: None,
            resolved_at: None,
            quiet: false,
            deciding: false,
        }
    }

    #[test]
    fn never_judges_questions_approvals_or_anything_waiting_on_the_user() {
        use AttentionKind::*;
        for kind in [Question, Permission, Action, Idle] {
            assert!(!may_triage(&item(kind, None)), "{kind:?}");
        }
        for kind in [Completed, Error, Info, Message] {
            assert!(
                may_triage(&item(kind, Some("scheduled-task:x"))),
                "{kind:?}"
            );
        }
        for key in [
            "heads-down:q1",
            "heads-down-merge:a/b#1",
            "workspace-integrity:w",
        ] {
            assert!(!may_triage(&item(Info, Some(key))), "{key}");
        }
    }

    #[test]
    fn judges_an_item_only_while_it_is_new() {
        let mut raised_again = item(AttentionKind::Info, None);
        raised_again.updated_at =
            Timestamp(raised_again.created_at.0 + chrono::Duration::seconds(1));
        assert!(!may_triage(&raised_again));
        let mut read = item(AttentionKind::Info, None);
        read.status = AttentionStatus::Read;
        assert!(!may_triage(&read));
    }

    #[test]
    fn names_the_producer_without_its_ids() {
        let by = |key| raised_by(&item(AttentionKind::Info, key)).to_string();
        assert_eq!(
            by(Some("raise:system:reflection:review:2026")),
            "reflection"
        );
        assert_eq!(by(Some("scheduled-task:123")), "scheduled-task");
        assert_eq!(by(None), "unknown");
    }
}

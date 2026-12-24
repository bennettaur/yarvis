//! Attention triage: the decision model says whether a new item is worth a
//! notification or can wait in the bar. It can only set an item's `quiet`
//! flag. The item is stored and shown before anyone asks, and any failure
//! leaves it to notify as usual.

use serde_json::json;
use yarvis_llm::decision::{DecisionMode, DecisionModelConfig};
use yarvis_llm::error::redact_secrets;

use super::service::{AttentionItem, AttentionKind, AttentionSource, AttentionStatus};
use crate::AppState;
use crate::features::agents::decide::judge;
use crate::features::agents::decision_records::{NewRecord, RecordedDecision, insert_record};

const SPECIALIST: &str = "attention-triage";
const QUIET: &str = "quiet";

/// Whether the item is new and one the decision model may judge.
///
/// Both kinds and sources are listed rather than ruled out, so anything added
/// later notifies until someone decides otherwise:
///
/// - `Question`, `Permission`, `Idle` and `Action` wait on the user.
/// - The app raises some of its questions, go-ahead requests and security
///   warnings as `Info` or `Error`, so only its `Completed` items are judged.
/// - A Claude Code session's items say only that it stopped, which may have
///   been to ask something.
/// - An item that opens the Heads down page may be the answer the user is
///   waiting for, and nothing in it says so.
pub fn may_triage(item: &AttentionItem) -> bool {
    use AttentionKind::{Completed, Error, Info, Message};
    let judgeable = match item.source {
        AttentionSource::ChatAgent => matches!(item.kind, Completed | Error | Info | Message),
        AttentionSource::System => item.kind == Completed,
        AttentionSource::ClaudeHook => false,
    };
    let from_heads_down = item
        .nav_target
        .as_ref()
        .is_some_and(|target| target["type"] == "heads-down");
    // Raising an item again moves `updated_at`. That one notifies unless the
    // user was already told of it.
    let new = item.status == AttentionStatus::Pending && item.created_at == item.updated_at;
    judgeable && !from_heads_down && new && !item.quiet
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
    let input = redact_secrets(&input.to_string());
    let Some(judged) = judge(state, config, SPECIALIST, &input, None).await else {
        return;
    };
    let quiet = config.triage_attention == DecisionMode::On && judged.choice() == Some(QUIET);
    let record = NewRecord {
        attention_item_id: Some(item.id),
        ..NewRecord::new(
            RecordedDecision::AttentionTriage,
            config.triage_attention,
            &judged,
        )
    };
    if let Err(e) = store(state, record, item, quiet).await {
        tracing::warn!("[attention] couldn't record a triage decision: {e}");
    }
}

/// The record and the flag go in together. Another instance on the same
/// database may have asked too; whoever records first decides.
async fn store(
    state: &AppState,
    mut record: NewRecord<'_>,
    item: &AttentionItem,
    quiet: bool,
) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let stored = async {
        let mut tx = db.begin().await?;
        if quiet {
            // An item raised again meanwhile has text nobody judged.
            let updated = sqlx::query(
                "UPDATE attention_items SET quiet = true
                 WHERE id = $1 AND status = 'pending' AND updated_at = $2",
            )
            .bind(item.id)
            .bind(item.updated_at)
            .execute(&mut *tx)
            .await?;
            record.acted = updated.rows_affected() > 0;
        }
        if insert_record(&mut tx, record).await? {
            tx.commit().await
        } else {
            tx.rollback().await
        }
    };
    stored.await.map_err(|e: sqlx::Error| e.to_string())
}

/// What raised the item: the fixed start of the app's own session keys, or
/// the assistant for a note it left. The rest of a key is an id.
fn raised_by(item: &AttentionItem) -> &str {
    item.session_key
        .as_deref()
        .and_then(|key| key.split(':').next())
        .filter(|start| *start != "raise")
        .unwrap_or("assistant")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::attention::service::AttentionCategory;
    use yarvis_db::Timestamp;

    fn item(source: AttentionSource, kind: AttentionKind) -> AttentionItem {
        let now = Timestamp::now();
        AttentionItem {
            id: uuid::Uuid::nil(),
            seq: 1,
            source,
            session_key: None,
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
    fn judges_only_finished_work_and_what_the_assistant_reports() {
        use AttentionKind::*;
        let all = [
            Question, Permission, Action, Idle, Completed, Error, Info, Message,
        ];
        let judged = |source| {
            all.into_iter()
                .filter(|kind| may_triage(&item(source, *kind)))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            judged(AttentionSource::ChatAgent),
            [Completed, Error, Info, Message]
        );
        assert_eq!(judged(AttentionSource::System), [Completed]);
        assert_eq!(judged(AttentionSource::ClaudeHook), []);
    }

    #[test]
    fn leaves_what_heads_down_reports_to_notify() {
        use crate::features::attention::nav_target::AttentionNavTarget;
        let mut report = item(AttentionSource::ChatAgent, AttentionKind::Message);
        assert!(may_triage(&report));
        report.nav_target = Some(AttentionNavTarget::HeadsDown.to_value());
        assert!(!may_triage(&report));
    }

    #[test]
    fn judges_an_item_only_while_it_is_new() {
        let new = || item(AttentionSource::ChatAgent, AttentionKind::Info);
        assert!(may_triage(&new()));
        let mut raised_again = new();
        raised_again.updated_at =
            Timestamp(raised_again.created_at.0 + chrono::Duration::seconds(1));
        assert!(!may_triage(&raised_again));
        let mut read = new();
        read.status = AttentionStatus::Read;
        assert!(!may_triage(&read));
    }

    #[test]
    fn names_the_producer_without_its_ids() {
        let by = |key: Option<&str>| {
            let mut item = item(AttentionSource::ChatAgent, AttentionKind::Info);
            item.session_key = key.map(str::to_string);
            raised_by(&item).to_string()
        };
        assert_eq!(by(Some("scheduled-task:123")), "scheduled-task");
        assert_eq!(by(Some("raise:chat-agent:pr:1")), "assistant");
        assert_eq!(by(None), "assistant");
    }
}

//! Fixtures for the app identity's unit tests.

use chrono::Utc;
use uuid::Uuid;

/// A run building ticket o/r#7, for unit tests.
pub(crate) fn run_fixture() -> crate::features::factory::store::FactoryRun {
    use yarvis_db::Timestamp;
    crate::features::factory::store::FactoryRun {
        id: Uuid::nil(),
        repo_id: Uuid::nil(),
        repo_owner: "o".into(),
        repo_name: "r".into(),
        source_kind: "github_issue".into(),
        source_number: 7,
        source_title: "Fix the thing".into(),
        source_body: "It is broken.".into(),
        source_url: "https://github.com/o/r/issues/7".into(),
        line_id: None,
        line_config: None,
        line_name: None,
        status: "building".into(),
        stage: Some("build".into()),
        stage_changed_at: None,
        planning_workspace_id: None,
        criteria: None,
        refine_verdict: None,
        refine_notes: None,
        too_big: false,
        gate_a_passed_by: None,
        priority: 0,
        position: 1.0,
        workspace_id: None,
        pr_number: None,
        pr_url: None,
        error: None,
        created_at: Timestamp(Utc::now()),
        started_at: None,
        finished_at: None,
        updated_at: Timestamp(Utc::now()),
        github_identity: None,
        pr_branch: None,
        published_head_sha: None,
        approval_review_id: None,
        approval_sha: None,
        criteria_reviews: Vec::new(),
        steps: Vec::new(),
    }
}

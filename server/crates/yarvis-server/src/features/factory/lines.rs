//! The factory's view of its lines. The lines themselves are core settings
//! ([`crate::factory_lines`]); this adds what needs the database.

use sqlx::PgPool;
use uuid::Uuid;

use crate::AppState;
use crate::factory_lines::{
    CriteriaReviewMode, DEFAULT_CRITERIA_REVIEW_ROUNDS, DEFAULT_FIX_ROUNDS,
    DEFAULT_MAX_QUESTION_ROUNDS, FactoryLine, GateMode, InFlight, InFlightMode, LineMerge,
    LinePriority, OnVague,
};
use crate::features::workspaces::harnesses::list_agent_harnesses;

/// The built-in line's id. A saved line can't take it: ids have no
/// underscore.
pub const DEFAULT_LINE_ID: &str = "_default";

/// The built-in line, for work the user hands over without a line of their
/// own. It builds in whichever repo it is given and asks at every gate.
pub fn default_line(state: &AppState, repo_id: Uuid) -> Result<FactoryLine, String> {
    let harness = list_agent_harnesses(state)
        .into_iter()
        .find(|h| h.is_default)
        .ok_or("there is no default agent harness; pick one in Settings")?
        .id;
    Ok(FactoryLine {
        id: DEFAULT_LINE_ID.into(),
        name: "Default".into(),
        priority: LinePriority::Normal,
        repos: vec![repo_id],
        harness,
        merge: LineMerge::Ask,
        in_flight: InFlight {
            limit: 1,
            mode: InFlightMode::Hold,
        },
        max_question_rounds: DEFAULT_MAX_QUESTION_ROUNDS,
        on_vague: OnVague::Ask,
        gate_a: GateMode::Ask,
        breakdown: Default::default(),
        gate_b: Some(GateMode::Ask),
        final_check: CriteriaReviewMode::On,
        gate_c: GateMode::Ask,
        criteria_review: CriteriaReviewMode::On,
        criteria_review_rounds: DEFAULT_CRITERIA_REVIEW_ROUNDS,
        fix_rounds: DEFAULT_FIX_ROUNDS,
        feeder: None,
        tracker: None,
        confirm_fed: true,
        builder_isolation: Default::default(),
        container_credential: Default::default(),
        local_model_url: None,
    })
}

/// The saved lines, in the order Settings lists them.
pub fn current_lines(state: &AppState) -> Vec<FactoryLine> {
    state.settings.snapshot().factory_lines.unwrap_or_default()
}

/// Refuses lines naming a repo that isn't registered. The settings layer
/// can't reach the database, so the `set_factory_lines` core command calls
/// this before it saves.
pub async fn check_repos_registered(db: &PgPool, lines: &[FactoryLine]) -> Result<(), String> {
    let wanted: Vec<Uuid> = lines.iter().flat_map(|l| l.repos.iter().copied()).collect();
    let known: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM repos WHERE id = ANY($1)")
        .bind(&wanted)
        .fetch_all(db)
        .await
        .map_err(|e| e.to_string())?;
    for line in lines {
        if let Some(missing) = line.repos.iter().find(|r| !known.contains(r)) {
            return Err(format!(
                "line \"{}\" names repo {missing}, which isn't registered",
                line.id
            ));
        }
    }
    Ok(())
}

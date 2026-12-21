//! The factory's view of its lines. The lines themselves are core settings
//! ([`crate::factory_lines`]); this adds what needs the database.

use sqlx::PgPool;
use uuid::Uuid;

use crate::AppState;
use crate::factory_lines::FactoryLine;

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

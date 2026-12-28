//! What each chat turn's model calls used, for the user to see. Nothing
//! limits, warns about or stops a turn by it.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_agent_cli::pricing::listed_rates;
use yarvis_llm::types::Usage;

/// Counts one turn as it streams.
pub struct TurnUsage {
    started_at: Instant,
    first_token_after: Option<Duration>,
    steps: i32,
    tokens: Usage,
    tools_offered: usize,
}

impl TurnUsage {
    pub fn start() -> Self {
        Self {
            started_at: Instant::now(),
            first_token_after: None,
            steps: 0,
            tokens: Usage::default(),
            tools_offered: 0,
        }
    }

    /// The model said or called something.
    pub fn model_answered(&mut self) {
        self.first_token_after
            .get_or_insert_with(|| self.started_at.elapsed());
    }

    pub fn add_step(&mut self, tokens: &Usage, tools_offered: usize) {
        self.steps += 1;
        self.tokens.add(tokens);
        self.tools_offered = self.tools_offered.max(tools_offered);
    }

    /// Stores the count in the background, so it can't slow or fail the turn.
    pub fn save(self, db: &PgPool, session_id: Uuid, model: &str) {
        // A provider that reports no usage gives zeros, which would read as free.
        if self.tokens.input_tokens == 0 && self.tokens.output_tokens == 0 {
            return;
        }
        let (db, model) = (db.clone(), model.to_string());
        tokio::spawn(async move {
            if let Err(e) = self.insert(&db, session_id, &model).await {
                tracing::warn!("[chat] recording a turn's token use failed: {e}");
            }
        });
    }

    async fn insert(&self, db: &PgPool, session_id: Uuid, model: &str) -> sqlx::Result<()> {
        sqlx::query(
            "INSERT INTO chat_turn_usage
                 (session_id, model, steps, input_tokens, output_tokens, cache_read_tokens,
                  cache_write_tokens, first_token_ms, tools_offered)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(session_id)
        .bind(model)
        .bind(self.steps)
        .bind(self.tokens.input_tokens as i64)
        .bind(self.tokens.output_tokens as i64)
        .bind(self.tokens.cache_read_tokens as i64)
        .bind(self.tokens.cache_write_tokens as i64)
        .bind(self.first_token_after.map(|d| d.as_millis() as i32))
        .bind(self.tools_offered as i32)
        .execute(db)
        .await?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    /// Includes `cache_read_tokens`.
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    /// An estimate from list prices. `None` when any of the models has none,
    /// since a partial sum would read as the whole cost.
    pub cost_usd: Option<f64>,
    pub models: Vec<String>,
    pub steps: i64,
    /// The slowest turn's.
    pub first_token_ms: Option<i32>,
    /// The most on any one step.
    pub tools_offered: i32,
}

impl Default for UsageTotals {
    fn default() -> Self {
        Self {
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cost_usd: Some(0.0),
            models: Vec::new(),
            steps: 0,
            first_token_ms: None,
            tools_offered: 0,
        }
    }
}

impl UsageTotals {
    pub fn add(&mut self, other: &UsageTotals) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cost_usd = self.cost_usd.zip(other.cost_usd).map(|(a, b)| a + b);
        for model in &other.models {
            if !self.models.contains(model) {
                self.models.push(model.clone());
            }
        }
        self.steps += other.steps;
        self.first_token_ms = self.first_token_ms.max(other.first_token_ms);
        self.tools_offered = self.tools_offered.max(other.tools_offered);
    }
}

/// One session's tokens on one model.
#[derive(sqlx::FromRow)]
struct ModelUsage {
    session_id: Uuid,
    model: String,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    steps: i64,
    first_token_ms: Option<i32>,
    tools_offered: i32,
}

impl ModelUsage {
    fn totals(&self) -> UsageTotals {
        let cost_usd = listed_rates(&self.model).map(|rates| {
            let uncached = self.input_tokens - self.cache_read_tokens - self.cache_write_tokens;
            // Chat's cache markers use the 5-minute lifetime, written at 1.25x.
            (uncached as f64 * rates.input
                + self.cache_write_tokens as f64 * rates.input * 1.25
                + self.cache_read_tokens as f64 * rates.cache_read
                + self.output_tokens as f64 * rates.output)
                / 1_000_000.0
        });
        UsageTotals {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cost_usd,
            models: vec![self.model.clone()],
            steps: self.steps,
            first_token_ms: self.first_token_ms,
            tools_offered: self.tools_offered,
        }
    }
}

/// What each session's turns used. A session with none recorded is left out.
pub async fn usage_by_session(
    db: &PgPool,
    session_ids: &[Uuid],
) -> sqlx::Result<HashMap<Uuid, UsageTotals>> {
    let rows: Vec<ModelUsage> = sqlx::query_as(
        "SELECT session_id, model, sum(input_tokens)::bigint AS input_tokens,
             sum(output_tokens)::bigint AS output_tokens,
             sum(cache_read_tokens)::bigint AS cache_read_tokens,
             sum(cache_write_tokens)::bigint AS cache_write_tokens, sum(steps) AS steps,
             max(first_token_ms) AS first_token_ms, max(tools_offered) AS tools_offered
         FROM chat_turn_usage WHERE session_id = ANY($1)
         GROUP BY session_id, model ORDER BY model",
    )
    .bind(session_ids)
    .fetch_all(db)
    .await?;
    let mut sessions: HashMap<Uuid, UsageTotals> = HashMap::new();
    for row in rows {
        sessions
            .entry(row.session_id)
            .or_default()
            .add(&row.totals());
    }
    Ok(sessions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(model: &str) -> UsageTotals {
        ModelUsage {
            session_id: Uuid::nil(),
            model: model.into(),
            input_tokens: 4_000_000,
            output_tokens: 1_000_000,
            cache_read_tokens: 2_000_000,
            cache_write_tokens: 1_000_000,
            steps: 1,
            first_token_ms: None,
            tools_offered: 0,
        }
        .totals()
    }

    #[test]
    fn prices_cached_input_at_its_own_rates() {
        // Opus 5.5: 1M uncached at $4, 1M written at $5, 2M read at $0.20, 1M out at $20.
        let cost = used("claude-opus-5-5").cost_usd.unwrap();
        assert!((cost - 29.4).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn gives_no_cost_once_any_model_has_no_listed_price() {
        let mut totals = used("claude-opus-5-5");
        totals.add(&used("qwen3:32b"));
        assert_eq!(totals.cost_usd, None);
        assert_eq!(totals.input_tokens, 8_000_000);
    }
}

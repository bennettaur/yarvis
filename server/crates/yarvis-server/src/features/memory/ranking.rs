//! How recall scores a memory: how closely it matches the query in meaning and
//! in words, how long it has gone unconfirmed, and whether the claim holds at
//! the time asked about. Pure, so the unit tests exercise the same scoring the
//! store uses without a database.
//!
//! The half-lives, floor, expired factor and word weight are first guesses,
//! not tuned against real recall, so they are safe to adjust.

use chrono::{DateTime, Utc};

use super::MemoryKind;
use super::validity::{Validity, validity_at};

const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

/// Days for an unconfirmed memory's strength to fall halfway to the floor. How
/// a user works and what they decided stay true for years, and reference
/// material close to it. Plain facts and notes go stale over months, project
/// state moves with the project, and summaries of past work matter less the
/// further back they are: an activity summary answers "what am I in the middle
/// of", so it fades within weeks.
pub fn half_life_days(kind: MemoryKind) -> f64 {
    match kind {
        MemoryKind::Preference | MemoryKind::Decision => 730.0,
        MemoryKind::AgentFeedback | MemoryKind::Doc => 365.0,
        MemoryKind::Fact => 180.0,
        MemoryKind::Note => 90.0,
        MemoryKind::Project | MemoryKind::DaySummary => 60.0,
        MemoryKind::SessionSummary => 45.0,
        MemoryKind::ActivitySummary => 14.0,
    }
}

/// The lowest a memory's strength falls, so decay reorders close matches
/// without burying a strong one. At the floor, an old memory still outranks a
/// fresh one whose relevance (similarity, raised by matching words) is less
/// than 0.6 times its own.
pub const STRENGTH_FLOOR: f64 = 0.6;

/// Multiplier for a memory past its `validUntil`. It still comes back, so the
/// agent knows to re-check it, but a current memory that matches about as well
/// and is about as fresh ranks above it.
pub const EXPIRED_FACTOR: f64 = 0.8;

/// How much of the gap between a memory's similarity and 1 is closed when it
/// holds every word of the query. An embedding can rate a name or a ticket key
/// as barely related to the memory that holds it.
pub const WORD_WEIGHT: f64 = 0.5;

/// How much of its weight a memory keeps, from 1 when just written or
/// confirmed down to [`STRENGTH_FLOOR`]. Each confirmation adds a full
/// half-life, so a memory that keeps being checked and confirmed fades slower
/// than one never re-checked.
pub fn strength_at(
    kind: MemoryKind,
    confirmed_at: DateTime<Utc>,
    confirm_count: i32,
    at: DateTime<Utc>,
) -> f64 {
    let age_days = ((at - confirmed_at).num_milliseconds().max(0) as f64) / DAY_MS;
    let half_life = half_life_days(kind) * f64::from(1 + confirm_count.max(0));
    STRENGTH_FLOOR + (1.0 - STRENGTH_FLOOR) * 0.5_f64.powf(age_days / half_life)
}

#[derive(Debug, Clone, Copy)]
pub struct MemoryScoreInput {
    pub kind: MemoryKind,
    /// Cosine similarity to the query, 0–1.
    pub similarity: f64,
    /// Share of the query's words the memory holds, 0–1, with rare words
    /// counting for more. 0 when it holds none, or when the search didn't look
    /// for words.
    pub word_match: f64,
    pub valid_from: DateTime<Utc>,
    pub valid_until: Option<DateTime<Utc>>,
    pub confirmed_at: DateTime<Utc>,
    pub confirm_count: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemoryScore {
    pub similarity: f64,
    pub strength: f64,
    /// What results are ordered by: similarity, raised by matching words, then
    /// scaled by strength, and down if expired.
    pub score: f64,
}

/// Scores one search candidate. Decay is measured from `now`, but validity
/// from `valid_at`: a question about last Tuesday wants what held last
/// Tuesday, while how long ago a memory was confirmed is a fact about today.
pub fn score_memory(
    input: &MemoryScoreInput,
    now: DateTime<Utc>,
    valid_at: DateTime<Utc>,
) -> MemoryScore {
    let strength = strength_at(input.kind, input.confirmed_at, input.confirm_count, now);
    let expired = validity_at(input.valid_from, input.valid_until, valid_at) == Validity::Expired;
    let relevance = input.similarity + (1.0 - input.similarity) * WORD_WEIGHT * input.word_match;
    let score = relevance * strength * if expired { EXPIRED_FACTOR } else { 1.0 };
    MemoryScore {
        similarity: input.similarity,
        strength,
        score,
    }
}

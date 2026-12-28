//! A rough price list for estimating what a run spent before Claude Code says.
//!
//! Claude Code reports the real cost only on its final `result` line, so a run
//! that is cancelled, times out or crashes never does. Its `assistant` lines do
//! carry token usage, and this turns that into an estimate so such a run still
//! records roughly what it cost. Whenever the `result` line arrives its figure
//! replaces the estimate.
//!
//! USD per million tokens, first-party API rates (October 2026). Cache writes
//! are priced from the input rate (1.25x for the 5-minute TTL, 2x for one
//! hour). A model not listed here is priced at the most expensive rates listed,
//! so an unknown model overstates its cost rather than hiding it.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
}

const fn rates(input: f64, output: f64, cache_read: f64) -> Rates {
    Rates {
        input,
        output,
        cache_read,
    }
}

/// Longest prefix first where two share a start, since the first match wins.
const RATES: &[(&str, Rates)] = &[
    ("claude-fable-", rates(10.0, 50.0, 0.25)),
    ("claude-mythos-", rates(10.0, 50.0, 0.25)),
    ("claude-opus-5-5", rates(4.0, 20.0, 0.2)),
    ("claude-opus-", rates(5.0, 25.0, 0.5)),
    ("claude-sonnet-5", rates(2.0, 10.0, 0.2)),
    ("claude-sonnet-", rates(3.0, 15.0, 0.3)),
    ("claude-haiku-5-5", rates(0.1, 0.5, 0.01)),
    ("claude-haiku-", rates(1.0, 5.0, 0.1)),
];

const MOST_EXPENSIVE: Rates = rates(10.0, 50.0, 1.0);

/// A model's rates, or `None` when it isn't listed.
pub fn listed_rates(model: &str) -> Option<Rates> {
    RATES
        .iter()
        .find(|(prefix, _)| model.starts_with(prefix))
        .map(|(_, rates)| *rates)
}

pub fn rates_for(model: Option<&str>) -> Rates {
    model.and_then(listed_rates).unwrap_or(MOST_EXPENSIVE)
}

/// The estimated USD cost of one API response's `usage` object.
pub fn estimate_cost_usd(model: Option<&str>, usage: &Value) -> f64 {
    let rates = rates_for(model);
    let tokens = |key: &str| usage.get(key).and_then(Value::as_f64);
    let split = usage.get("cache_creation");
    let split_tokens = |key: &str| split.and_then(|s| s.get(key)).and_then(Value::as_f64);
    let five_minute = split_tokens("ephemeral_5m_input_tokens");
    let one_hour = split_tokens("ephemeral_1h_input_tokens");
    // Without the split, cache writes are priced at the dearer one-hour rate.
    let write_cost = if five_minute.is_some() || one_hour.is_some() {
        five_minute.unwrap_or(0.0) * rates.input * 1.25
            + one_hour.unwrap_or(0.0) * rates.input * 2.0
    } else {
        tokens("cache_creation_input_tokens").unwrap_or(0.0) * rates.input * 2.0
    };
    let per_million = tokens("input_tokens").unwrap_or(0.0) * rates.input
        + tokens("output_tokens").unwrap_or(0.0) * rates.output
        + tokens("cache_read_input_tokens").unwrap_or(0.0) * rates.cache_read
        + write_cost;
    per_million / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prices_a_listed_model_by_its_longest_matching_prefix() {
        assert_eq!(rates_for(Some("claude-opus-5-5")).input, 4.0);
        assert_eq!(rates_for(Some("claude-opus-4-6")).input, 5.0);
        assert_eq!(rates_for(None), MOST_EXPENSIVE);
    }

    #[test]
    fn prices_cache_writes_by_ttl_when_split_and_at_the_hour_rate_when_not() {
        let split = json!({ "cache_creation": { "ephemeral_5m_input_tokens": 1_000_000 } });
        assert!((estimate_cost_usd(Some("claude-opus-5-5"), &split) - 5.0).abs() < 1e-9);
        let whole = json!({ "cache_creation_input_tokens": 1_000_000 });
        assert!((estimate_cost_usd(Some("claude-opus-5-5"), &whole) - 8.0).abs() < 1e-9);
    }
}

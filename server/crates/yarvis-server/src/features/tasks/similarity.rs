//! Title matching for tasks, so the agent can tell "I plan to write the
//! migration" from a task it already captured yesterday.
//!
//! Deliberately lexical rather than semantic: an embedding call per candidate
//! would cost a round-trip on every "I plan to..." turn, and the thing being
//! compared is a short title the same person wrote both times, where token
//! overlap is a good enough signal. The agent still sees the near-misses and
//! decides, so a false negative costs a duplicate the user can delete, not a
//! silently dropped task.

use std::collections::HashSet;

/// Words carrying no distinguishing signal in a task title. Kept short on
/// purpose: dropping a real word ("review", "merge") would make two different
/// tasks look alike.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "the", "to", "for", "of", "in", "on", "at", "by", "with", "is", "it", "this",
    "that", "my", "our", "i", "we",
];

/// Above this, two titles are treated as the same piece of work.
pub const DUPLICATE_THRESHOLD: f64 = 0.6;

/// Above this, a title is worth showing the agent as "did you mean this one?".
pub const SIMILAR_THRESHOLD: f64 = 0.34;

/// The content words of an already-lowercased title: punctuation separates
/// words, and short words and stopwords are dropped.
///
/// A word is a run of `char::is_alphanumeric`, the nearest the standard
/// library has to `\p{L}\p{N}`; it also keeps the combining marks of some
/// scripts (Devanagari vowel signs) that `\p{L}\p{N}` would split a word on.
fn words(lowercased: &str) -> impl Iterator<Item = &str> {
    lowercased
        .split(|c: char| !c.is_alphanumeric())
        // The length is counted in UTF-16 units, as JavaScript's `length` did,
        // so one astral letter is 2 and survives.
        .filter(|word| {
            word.chars().map(char::len_utf16).sum::<usize>() > 1 && !STOPWORDS.contains(word)
        })
}

/// Lowercased content words, in order. Public for the tests, which check the
/// tokenizer directly.
pub fn title_tokens(title: &str) -> Vec<String> {
    words(&title.to_lowercase()).map(str::to_owned).collect()
}

/// The content words as the set the comparison wants.
pub fn token_set(title: &str) -> HashSet<String> {
    words(&title.to_lowercase()).map(str::to_owned).collect()
}

/// Overlap of two already-tokenized titles, 0-1. Jaccard rather than a
/// containment ratio so "fix login" doesn't score 1.0 against "fix login
/// redirect after the session expires": a much larger task is not the same
/// task.
///
/// Takes sets rather than strings so a caller comparing many pairs can
/// tokenize each string once; the nested loop in `reconcile` would otherwise
/// re-tokenize the same few hundred strings thousands of times.
pub fn token_similarity(left: &HashSet<String>, right: &HashSet<String>) -> f64 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let (small, large) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    let shared = small.iter().filter(|word| large.contains(*word)).count();
    let union = left.len() + right.len() - shared;
    shared as f64 / union as f64
}

/// Overlap of two titles' content words. Public for the tests.
pub fn title_similarity(a: &str, b: &str) -> f64 {
    token_similarity(&token_set(a), &token_set(b))
}

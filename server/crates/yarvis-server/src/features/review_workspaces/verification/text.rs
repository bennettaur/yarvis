//! Text helpers the answer schemas use, from `sidecar/src/reviewWorkspaces/agentContext.ts`.
//! `agent_context` is 2B's; these move there (or it re-exports them) once it is ported.

/// Cuts text to `max` characters, ending in an ellipsis when it had to cut.
/// Counted in UTF-16 units, as the sidecar and the frontend count them.
pub fn clip(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.encode_utf16().count() <= max {
        return trimmed.to_string();
    }
    let mut kept = String::new();
    let mut units = 0;
    for c in trimmed.chars() {
        units += c.len_utf16();
        if units > max.saturating_sub(1) {
            break;
        }
        kept.push(c);
    }
    format!("{}…", kept.trim_end())
}

/// A word ending a sentence: `.`, `!` or `?`, optionally followed by one closing quote or bracket.
fn ends_sentence(word: &str) -> bool {
    let mut chars = word.chars().rev();
    match chars.next() {
        Some('.' | '!' | '?') => true,
        Some('"' | '\'' | ')' | ']') => matches!(chars.next(), Some('.' | '!' | '?')),
        _ => false,
    }
}

/// Cuts text to `max` words. Ends at the last full sentence that fits when that
/// keeps most of the allowance, since a summary that stops mid-clause reads
/// worse than a shorter one; otherwise cuts mid-sentence and adds an ellipsis.
pub fn clip_words(text: &str, max: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() <= max {
        return words.join(" ");
    }
    let kept = &words[..max];
    for end in (max.div_ceil(2).max(1)..=max).rev() {
        if ends_sentence(kept[end - 1]) {
            return kept[..end].join(" ");
        }
    }
    format!("{}…", kept.join(" "))
}

/// A positive whole number, or `None` for anything else (zero, a fraction, a negative).
pub fn positive_int(n: Option<f64>) -> Option<u64> {
    n.filter(|n| n.is_finite() && n.fract() == 0.0 && *n > 0.0)
        .map(|n| n as u64)
}

/// A path as the repo knows it. Agents sometimes cite the absolute path Read
/// showed them, which would match no changed file and no other check's finding.
pub fn repo_path(path: &str, checkout_dir: Option<&str>) -> String {
    let mut p = path.trim();
    if let Some(dir) = checkout_dir {
        let root = dir.trim_end_matches('/');
        if let Some(rest) = p.strip_prefix(root).and_then(|r| r.strip_prefix('/')) {
            p = rest;
        }
    }
    while let Some(rest) = p.strip_prefix("./") {
        p = rest;
    }
    p.to_string()
}

/// "1 file", "2 files": a count with its noun agreeing; `many` for an irregular plural.
pub fn plural(n: usize, one: &str, many: Option<&str>) -> String {
    match (n, many) {
        (1, _) => format!("{n} {one}"),
        (_, Some(many)) => format!("{n} {many}"),
        (_, None) => format!("{n} {one}s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_cuts_with_an_ellipsis_only_when_it_must() {
        assert_eq!(clip("  short  ", 10), "short");
        assert_eq!(clip("abcdefghij", 5), "abcd…");
        assert_eq!(clip("abc def", 5), "abc…");
    }

    #[test]
    fn clip_words_ends_at_a_sentence_when_that_keeps_most_of_it() {
        assert_eq!(
            clip_words(
                "One two three four five six seven. Eight nine ten eleven twelve.",
                10
            ),
            "One two three four five six seven."
        );
        assert_eq!(
            clip_words("one two three four five six", 4),
            "one two three four…"
        );
        assert_eq!(clip_words("  short   enough ", 4), "short enough");
        assert_eq!(
            clip_words("Hi. two three four five six", 4),
            "Hi. two three four…"
        );
        assert_eq!(
            clip_words("one two (three.) four five", 3),
            "one two (three.)"
        );
    }

    #[test]
    fn positive_int_takes_only_positive_whole_numbers() {
        assert_eq!(positive_int(Some(3.0)), Some(3));
        for n in [0.0, -1.0, 1.5, f64::NAN] {
            assert_eq!(positive_int(Some(n)), None, "{n}");
        }
        assert_eq!(positive_int(None), None);
    }

    #[test]
    fn repo_path_makes_a_checkout_path_relative() {
        assert_eq!(repo_path("/tmp/co/src/a.ts", Some("/tmp/co/")), "src/a.ts");
        assert_eq!(repo_path("././src/a.ts", None), "src/a.ts");
        assert_eq!(repo_path("/tmp/cox/a.ts", Some("/tmp/co")), "/tmp/cox/a.ts");
    }

    #[test]
    fn plural_agrees_with_its_count() {
        assert_eq!(plural(1, "file", None), "1 file");
        assert_eq!(plural(2, "file", None), "2 files");
        assert_eq!(plural(2, "patch is", Some("patches are")), "2 patches are");
    }
}

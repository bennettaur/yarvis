//! Azure has no endpoint that returns a unified-diff patch, so the client
//! diffs the two sides of a file itself. The output matches GitHub's `patch`
//! field (it starts at the first `@@`), so one frontend renders both.

use similar::{Algorithm, DiffOp, DiffTag, capture_diff_slices, group_diff_ops};

const CONTEXT_LINES: usize = 4;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuiltDiff {
    /// None when there is nothing to show.
    pub patch: Option<String>,
    pub additions: i64,
    pub deletions: i64,
}

pub fn build_patch(base: &str, head: &str) -> BuiltDiff {
    if base == head {
        return BuiltDiff::default();
    }
    // Split on "\n" only: a lone "\r" is part of its line, as git sees it.
    let old: Vec<&str> = base.split_inclusive('\n').collect();
    let new: Vec<&str> = head.split_inclusive('\n').collect();
    let ops = capture_diff_slices(Algorithm::Myers, &old, &new);

    let mut built = BuiltDiff::default();
    let mut patch = String::new();
    for hunk in group_diff_ops(ops, CONTEXT_LINES) {
        write_header(&mut patch, &hunk);
        for op in &hunk {
            let (tag, old_range, new_range) = op.as_tag_tuple();
            if tag == DiffTag::Equal {
                write_lines(&mut patch, ' ', &old[old_range]);
                continue;
            }
            built.deletions += old_range.len() as i64;
            built.additions += new_range.len() as i64;
            write_lines(&mut patch, '-', &old[old_range]);
            write_lines(&mut patch, '+', &new[new_range]);
        }
    }
    patch.truncate(patch.trim_end().len());
    built.patch = (!patch.is_empty()).then_some(patch);
    built
}

fn write_header(patch: &mut String, hunk: &[DiffOp]) {
    let (Some(first), Some(last)) = (hunk.first(), hunk.last()) else {
        return;
    };
    let side = |start: usize, end: usize| {
        let count = end - start;
        // An empty side names the line before it.
        let line = if count == 0 { start } else { start + 1 };
        format!("{line},{count}")
    };
    let old = side(first.old_range().start, last.old_range().end);
    let new = side(first.new_range().start, last.new_range().end);
    patch.push_str(&format!("@@ -{old} +{new} @@\n"));
}

fn write_lines(patch: &mut String, sign: char, lines: &[&str]) {
    for line in lines {
        patch.push(sign);
        patch.push_str(line);
        if !line.ends_with('\n') {
            patch.push_str("\n\\ No newline at end of file\n");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The expected patches are jsdiff's output for the same inputs.
    #[test]
    fn writes_the_same_hunks_as_jsdiff() {
        let base: String = (1..=20).map(|i| format!("l{i}\n")).collect();
        let head = base
            .replace("l2\n", "two\n")
            .replace("l19\nl20\n", "l19\nlast");
        assert_eq!(
            build_patch(&base, &head).patch.unwrap(),
            "@@ -1,6 +1,6 @@\n l1\n-l2\n+two\n l3\n l4\n l5\n l6\n\
             @@ -16,5 +16,5 @@\n l16\n l17\n l18\n l19\n-l20\n+last\n\\ No newline at end of file"
        );
        assert_eq!(
            build_patch("", "x\ny\n").patch.unwrap(),
            "@@ -0,0 +1,2 @@\n+x\n+y"
        );
    }

    #[test]
    fn returns_null_patch_when_content_is_unchanged() {
        assert_eq!(build_patch("same\n", "same\n"), BuiltDiff::default());
    }

    #[test]
    fn builds_a_patch_that_starts_at_the_first_hunk_header() {
        let patch = build_patch("a\nb\nc\n", "a\nB\nc\n").patch.unwrap();
        assert!(patch.starts_with("@@"));
        assert!(!patch.contains("Index:"));
        assert!(!patch.contains("+++"));
    }

    #[test]
    fn counts_a_single_line_modification_as_one_addition_and_one_deletion() {
        let built = build_patch("a\nb\nc\n", "a\nB\nc\n");
        assert_eq!((built.additions, built.deletions), (1, 1));
    }

    #[test]
    fn treats_an_empty_base_as_an_added_file() {
        let built = build_patch("", "x\ny\n");
        assert_eq!((built.additions, built.deletions), (2, 0));
    }

    #[test]
    fn treats_an_empty_head_as_a_removed_file() {
        let built = build_patch("x\ny\n", "");
        assert_eq!((built.additions, built.deletions), (0, 2));
    }
}

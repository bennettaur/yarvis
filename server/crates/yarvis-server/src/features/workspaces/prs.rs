//! Picking among a workspace repo's PRs.
//!
//! A repo can have several PRs, but some places need one: the right column's
//! checks, the stack view's anchor, the merged PR archive records. They use the
//! main PR: the newest open PR on the repo's own worktree branch, then the
//! newest merged one there, then the newest of the rest.

use std::cmp::Ordering;

/// The fields of a linked PR the ordering reads.
pub trait LinkedPr {
    fn pr_number(&self) -> i32;
    fn pr_state(&self) -> Option<&str>;
    fn head_branch(&self) -> Option<&str>;
    fn dismissed(&self) -> bool;
}

/// Whether a PR merges from the repo's own `branch`. A fork's head is stored as
/// `owner:branch`, so it never matches. A PR whose head branch is unknown isn't
/// trusted to be on it: archive deletes a branch on the strength of this.
pub fn is_on_branch(pr: &impl LinkedPr, branch: &str) -> bool {
    pr.head_branch() == Some(branch)
}

/// [`is_on_branch`] in SQL, for a query joining `workspace_repo_pr` to its
/// `workspace_repos` row.
pub const PR_ON_OWN_BRANCH_SQL: &str =
    "coalesce(workspace_repo_pr.head_branch = workspace_repos.branch, false)";

/// Open before merged before closed.
fn state_rank(state: Option<&str>) -> u8 {
    match state {
        Some("merged") => 1,
        Some("closed") => 2,
        _ => 0,
    }
}

/// By state; newest (highest number) first within each.
fn by_relevance(a: &impl LinkedPr, b: &impl LinkedPr) -> Ordering {
    state_rank(a.pr_state())
        .cmp(&state_rank(b.pr_state()))
        .then(b.pr_number().cmp(&a.pr_number()))
}

/// The PRs to show for a repo, the main one first: own branch first, then by relevance.
pub fn order_prs<T: LinkedPr>(prs: impl IntoIterator<Item = T>, branch: &str) -> Vec<T> {
    let mut out: Vec<T> = prs.into_iter().filter(|pr| !pr.dismissed()).collect();
    out.sort_by(|a, b| {
        is_on_branch(b, branch)
            .cmp(&is_on_branch(a, branch))
            .then_with(|| by_relevance(a, b))
    });
    out
}

/// The repo's main PR, or `None` when it has none.
pub fn main_pr<T: LinkedPr>(prs: impl IntoIterator<Item = T>, branch: &str) -> Option<T> {
    order_prs(prs, branch).into_iter().next()
}

/// The PR number a workspace's title shows, given each repo's main PR with that
/// repo's branch and name: own branch first, then by state. A tie goes to the
/// first repo name, since numbers from different repos don't compare.
pub fn title_pr_number<'a, T: LinkedPr>(
    mains: impl IntoIterator<Item = (T, &'a str, &'a str)>,
) -> Option<i32> {
    mains
        .into_iter()
        .min_by_key(|(pr, branch, repo)| {
            (!is_on_branch(pr, branch), state_rank(pr.pr_state()), *repo)
        })
        .map(|(pr, ..)| pr.pr_number())
}

/// The main PR among those on `branch` only, or `None`.
pub fn branch_pr<T: LinkedPr>(prs: impl IntoIterator<Item = T>, branch: &str) -> Option<T> {
    main_pr(
        prs.into_iter().filter(|pr| is_on_branch(pr, branch)),
        branch,
    )
}

impl<T: LinkedPr> LinkedPr for &T {
    fn pr_number(&self) -> i32 {
        (*self).pr_number()
    }
    fn pr_state(&self) -> Option<&str> {
        (*self).pr_state()
    }
    fn head_branch(&self) -> Option<&str> {
        (*self).head_branch()
    }
    fn dismissed(&self) -> bool {
        (*self).dismissed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct Pr {
        number: i32,
        state: Option<&'static str>,
        head: Option<&'static str>,
        dismissed: bool,
    }

    impl LinkedPr for Pr {
        fn pr_number(&self) -> i32 {
            self.number
        }
        fn pr_state(&self) -> Option<&str> {
            self.state
        }
        fn head_branch(&self) -> Option<&str> {
            self.head
        }
        fn dismissed(&self) -> bool {
            self.dismissed
        }
    }

    /// A linked PR on `head` in `state`.
    fn pr(number: i32, state: &'static str) -> Pr {
        pr_on(number, state, Some("topic"), false)
    }

    fn pr_on(number: i32, state: &'static str, head: Option<&'static str>, dismissed: bool) -> Pr {
        Pr {
            number,
            state: Some(state),
            head,
            dismissed,
        }
    }

    fn numbers(prs: Vec<Pr>) -> Vec<i32> {
        prs.into_iter().map(|p| p.number).collect()
    }

    #[test]
    fn order_prs_puts_open_before_merged_before_closed_newest_first_within_each() {
        let ordered = order_prs(
            [
                pr(1, "closed"),
                pr(2, "merged"),
                pr(3, "open"),
                pr(4, "merged"),
                pr(5, "open"),
            ],
            "topic",
        );
        assert_eq!(numbers(ordered), [5, 3, 4, 2, 1]);
    }

    #[test]
    fn order_prs_puts_the_worktrees_own_branch_ahead_of_an_open_pr_from_another_branch() {
        let ordered = order_prs(
            [
                pr_on(9, "open", Some("stack-2"), false),
                pr_on(4, "merged", Some("topic"), false),
            ],
            "topic",
        );
        assert_eq!(numbers(ordered), [4, 9]);
    }

    #[test]
    fn order_prs_leaves_out_the_prs_the_user_unlinked() {
        let ordered = order_prs(
            [pr_on(1, "open", Some("topic"), true), pr(2, "open")],
            "topic",
        );
        assert_eq!(numbers(ordered), [2]);
    }

    #[test]
    fn main_pr_is_none_when_every_pr_was_unlinked_or_there_are_none() {
        assert_eq!(main_pr(Vec::<Pr>::new(), "topic"), None);
        assert_eq!(
            main_pr([pr_on(1, "open", Some("topic"), true)], "topic"),
            None
        );
    }

    #[test]
    fn main_pr_falls_back_to_another_branchs_pr_when_the_worktrees_own_has_none() {
        let main = main_pr([pr_on(9, "open", Some("stack-2"), false)], "topic");
        assert_eq!(main.map(|p| p.number), Some(9));
    }

    #[test]
    fn branch_pr_never_picks_a_pr_from_another_branch() {
        assert_eq!(
            branch_pr([pr_on(9, "open", Some("stack-2"), false)], "topic"),
            None
        );
        let picked = branch_pr(
            [pr_on(9, "open", Some("stack-2"), false), pr(4, "merged")],
            "topic",
        );
        assert_eq!(picked.map(|p| p.number), Some(4));
    }

    #[test]
    fn is_on_branch_trusts_only_a_pr_known_to_merge_from_the_repos_own_branch() {
        assert!(is_on_branch(
            &pr_on(1, "open", Some("topic"), false),
            "topic"
        ));
        assert!(!is_on_branch(&pr_on(1, "open", None, false), "topic"));
        assert!(!is_on_branch(
            &pr_on(1, "open", Some("other"), false),
            "topic"
        ));
        // A fork's same-named branch, as the providers' reads store it.
        assert!(!is_on_branch(
            &pr_on(1, "open", Some("someone:topic"), false),
            "topic"
        ));
    }

    #[test]
    fn title_pr_number_prefers_an_own_branch_pr_then_an_open_one_across_repos() {
        let stacked = pr_on(1, "open", Some("stack-2"), false);
        let merged = pr(2, "merged");
        let open = pr(3, "open");
        assert_eq!(
            title_pr_number([
                (&stacked, "topic", "a"),
                (&merged, "topic", "b"),
                (&open, "topic", "c"),
            ]),
            Some(3)
        );
        assert_eq!(
            title_pr_number([(&stacked, "topic", "a"), (&merged, "topic", "b")]),
            Some(2)
        );
    }

    #[test]
    fn title_pr_number_gives_a_tie_to_the_first_repo_name_whatever_the_numbers_or_order() {
        let gadget = pr(900, "open");
        let widget = pr(4, "open");
        assert_eq!(
            title_pr_number([(&widget, "topic", "widget"), (&gadget, "topic", "gadget")]),
            Some(900)
        );
        assert_eq!(title_pr_number(Vec::<(&Pr, &str, &str)>::new()), None);
    }
}

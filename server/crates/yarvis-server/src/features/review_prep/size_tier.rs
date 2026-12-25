//! Which checks review prep runs, from the PR's size. A small PR is quicker to
//! read than to wait for a dozen checks on, so it gets only the summary, risk,
//! malicious-intent, security and rollout checks, plus the repo's own. A big one also
//! gets the flow diagram and the Story walkthrough, so they are ready when the
//! user opens it. Everything else runs the repo's default checks.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;
use serde_json::Value;
use uuid::Uuid;

use super::deps::ReviewPrepDeps;
use super::summary::plural;
use crate::AppState;
use crate::features::pr::guide_run::GuideKickoff;
use crate::features::pr::guides::get_guide;
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::patch_files::PATCH_LIMITS;
use crate::features::review_workspaces::service::{
    BulkClass, ReviewResult, get_review_pr, resume_if_stalled, review_diff_facts,
};
use crate::features::review_workspaces::verification::{ReportSection, normalize_sections};
use crate::settings::SettingsStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrepTier {
    Small,
    Normal,
    Big,
}

/// The size thresholds, at `reviewPrep.sizeTiers` in `~/.yarvis/settings.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeTierThresholds {
    /// At or under both, a PR is small.
    pub small_max_lines: i64,
    pub small_max_files: i64,
    /// At or over either, a PR is big.
    pub big_min_lines: i64,
    pub big_min_files: i64,
}

pub const DEFAULT_SIZE_TIERS: SizeTierThresholds = SizeTierThresholds {
    small_max_lines: 20,
    small_max_files: 2,
    big_min_lines: 500,
    big_min_files: 10,
};

/// What a small PR runs: what it does, how risky it is, and the
/// malicious-intent, security and rollout checks, since a backdoor, a dropped
/// access check or a dropped column fits in a few lines.
pub const SMALL_SECTIONS: [ReportSection; 5] = [
    ReportSection::Summary,
    ReportSection::Risk,
    ReportSection::Malice,
    ReportSection::Security,
    ReportSection::Rollout,
];

/// A count a hand-edited setting may hold; anything else falls back to the default.
fn setting_count(value: Option<&Value>, fallback: i64) -> i64 {
    value
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map_or(fallback, |v| v.round() as i64)
}

/// The thresholds from the stored `reviewPrep` section.
pub fn size_tiers_from(stored: Option<&Value>) -> SizeTierThresholds {
    let raw = stored.and_then(|s| s.get("sizeTiers"));
    let field = |name: &str| raw.and_then(|r| r.get(name));
    SizeTierThresholds {
        small_max_lines: setting_count(field("smallMaxLines"), DEFAULT_SIZE_TIERS.small_max_lines),
        small_max_files: setting_count(field("smallMaxFiles"), DEFAULT_SIZE_TIERS.small_max_files),
        big_min_lines: setting_count(field("bigMinLines"), DEFAULT_SIZE_TIERS.big_min_lines),
        big_min_files: setting_count(field("bigMinFiles"), DEFAULT_SIZE_TIERS.big_min_files),
    }
}

pub async fn get_size_tier_config(settings: &SettingsStore) -> SizeTierThresholds {
    size_tiers_from(
        super::config::read_review_prep_section(settings)
            .await
            .as_ref(),
    )
}

/// A file in a `__snapshots__` folder, or a `.snap` file anywhere.
static SNAPSHOT_DIR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)__snapshots__/").unwrap());
/// Drizzle's migration metadata: a journal and one schema snapshot per migration.
static MIGRATION_META: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|/)meta/(_journal\.json|\d+_snapshot\.json)$").unwrap());

/// Whether a file is generated rather than written: lockfiles and what
/// `bulkKind` already skims, test snapshots, and migration metadata.
pub fn is_generated(path: &str, bulk: Option<&BulkClass>) -> bool {
    bulk.is_some_and(|b| b.skim.is_some())
        || SNAPSHOT_DIR.is_match(path)
        || path.ends_with(".snap")
        || MIGRATION_META.is_match(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrepSize {
    pub files: usize,
    pub changed_lines: u64,
    /// Changed files with no text diff, which count no lines however big they are.
    pub binary: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasuredSize {
    /// Generated files left out.
    pub counted: PrepSize,
    pub total: PrepSize,
}

pub struct SizedFile<'a> {
    pub path: &'a str,
    pub binary: bool,
    pub additions: u64,
    pub deletions: u64,
}

/// The PR's size with generated files left out, and with every file in.
pub fn measure(files: &[SizedFile<'_>], bulk: &HashMap<String, BulkClass>) -> MeasuredSize {
    let sum = |list: &[&SizedFile<'_>]| PrepSize {
        files: list.len(),
        changed_lines: list
            .iter()
            .map(|f| {
                if f.binary {
                    0
                } else {
                    f.additions + f.deletions
                }
            })
            .sum(),
        binary: list.iter().filter(|f| f.binary).count(),
    };
    let all: Vec<&SizedFile<'_>> = files.iter().collect();
    let counted: Vec<&SizedFile<'_>> = files
        .iter()
        .filter(|f| !is_generated(f.path, bulk.get(f.path)))
        .collect();
    MeasuredSize {
        counted: sum(&counted),
        total: sum(&all),
    }
}

/// Big goes by the written files alone, so a lockfile's churn doesn't make a
/// PR big. Small goes by every file: generated files don't count toward size,
/// but a PR can't hide its change in a file named like one to skip the checks.
/// A binary change is never small, since its size isn't in the line count.
pub fn pick_tier(size: &MeasuredSize, thresholds: &SizeTierThresholds) -> PrepTier {
    let MeasuredSize { counted, total } = size;
    if counted.changed_lines as i64 >= thresholds.big_min_lines
        || counted.files as i64 >= thresholds.big_min_files
    {
        return PrepTier::Big;
    }
    if total.binary == 0
        && total.changed_lines as i64 <= thresholds.small_max_lines
        && total.files as i64 <= thresholds.small_max_files
    {
        return PrepTier::Small;
    }
    PrepTier::Normal
}

/// The sections a tier runs, given the repo's defaults. A small PR still runs
/// the repo's own checks the user turned on for it.
pub fn tier_sections(tier: PrepTier, repo_defaults: &[ReportSection]) -> Vec<ReportSection> {
    match tier {
        PrepTier::Small => {
            let picked: Vec<ReportSection> = SMALL_SECTIONS
                .into_iter()
                .chain(
                    repo_defaults
                        .iter()
                        .copied()
                        .filter(|s| s.is_repo_section()),
                )
                .collect();
            normalize_sections(Some(&picked), &[])
        }
        PrepTier::Big => {
            let picked: Vec<ReportSection> = repo_defaults
                .iter()
                .copied()
                .chain([ReportSection::Flow])
                .collect();
            normalize_sections(Some(&picked), &[])
        }
        PrepTier::Normal => repo_defaults.to_vec(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierChoice {
    pub tier: PrepTier,
    pub sections: Vec<ReportSection>,
    /// The size the tier was picked from, generated files left out; `None`
    /// when it couldn't be read.
    pub size: Option<PrepSize>,
}

/// Waits for the PR's commits to be known (which comes before its checkout),
/// then picks its tier. A PR that can't be sized is treated as normal, so it
/// gets the repo's default checks rather than fewer.
pub async fn choose_prep_tier(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &ReviewPrepDeps,
) -> ReviewResult<TierChoice> {
    let db = state.db.pool()?;
    let kickoff = &deps.kickoff;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let repo = kickoff.verification.repo_settings(db, &pr.pr_ref).await?;
    let normal = TierChoice {
        tier: PrepTier::Normal,
        sections: tier_sections(PrepTier::Normal, &repo.default_sections),
        size: None,
    };
    let deadline = Instant::now() + kickoff.wait;
    // A prep requeued after a restart finds its clone stopped; nothing else restarts it.
    resume_if_stalled(state, &pr, &kickoff.review).await?;
    let mut current = pr;
    while current.status != "ready" {
        if current.status == "error" || current.worktree_status == "error" {
            return Ok(normal);
        }
        if Instant::now() > deadline {
            return Ok(normal);
        }
        tokio::time::sleep(kickoff.poll).await;
        current = get_review_pr(db, workspace_id, pr_id).await?;
    }
    let facts = match review_diff_facts(
        state,
        workspace_id,
        pr_id,
        kickoff.review.as_ref(),
        PATCH_LIMITS.max_patch_bytes,
    )
    .await
    {
        Ok(facts) => facts,
        Err(e) => {
            tracing::error!("[review-prep] could not size the PR: {e}");
            return Ok(normal);
        }
    };
    let files: Vec<SizedFile<'_>> = facts
        .files
        .iter()
        .map(|f| SizedFile {
            path: &f.path,
            binary: f.binary,
            additions: f.additions,
            deletions: f.deletions,
        })
        .collect();
    let size = measure(&files, &facts.bulk);
    let tier = pick_tier(&size, &deps.hooks.size_tiers().await);
    Ok(TierChoice {
        tier,
        sections: tier_sections(tier, &repo.default_sections),
        size: Some(size.counted),
    })
}

/// Starts writing a big PR's Story walkthrough beside its checks, without a
/// bell item of its own: the prep's item says how it went. A PR that already
/// has one keeps it, with the reader's place in it.
pub async fn start_story(pr: &PrRef, deps: &ReviewPrepDeps) -> GuideKickoff {
    match deps.hooks.kick_off_story(pr).await {
        Ok(GuideKickoff::Error { error }) => {
            tracing::error!("[review-prep] could not start the Story walkthrough: {error}");
            GuideKickoff::Error { error }
        }
        Ok(started) => started,
        Err(error) => {
            tracing::error!("[review-prep] could not start the Story walkthrough: {error}");
            GuideKickoff::Error { error }
        }
    }
}

/// What the prep's item says about the Story walkthrough, once the checks have ended.
pub async fn story_note(state: &AppState, pr: &PrRef, story: &GuideKickoff) -> String {
    match story {
        GuideKickoff::Error { .. } => {
            return "The Story walkthrough couldn't start; see Settings → Diagnostics.".into();
        }
        // A guide written for an earlier commit is kept, with the reader's place in it.
        GuideKickoff::Exists { stale: true, .. } => {
            return "Its Story walkthrough is from an earlier commit; regenerate it from the PR."
                .into();
        }
        _ => {}
    }
    let saved = match state.db.pool() {
        Ok(db) => get_guide(db, pr).await.ok().flatten().is_some(),
        Err(_) => false,
    };
    if saved {
        "The Story walkthrough is ready.".into()
    } else {
        "The Story walkthrough is still being written.".into()
    }
}

/// The attention item's line saying which tier ran, and what that changed.
pub fn tier_line(choice: &TierChoice, story: Option<&str>) -> String {
    let size = match choice.size {
        Some(size) => format!(
            "{} in {}, generated files left out",
            plural(size.changed_lines as usize, "changed line", "changed lines"),
            plural(size.files, "file", "files")
        ),
        None => "size unknown".into(),
    };
    match choice.tier {
        PrepTier::Small => format!(
            "Small PR ({size}): only the summary, risk, malicious-intent, security, rollout and the repo's own checks ran, since reading it is quicker."
        ),
        PrepTier::Big => format!(
            "Big PR ({size}): the flow diagram ran too.{}",
            story.map(|s| format!(" {s}")).unwrap_or_default()
        ),
        PrepTier::Normal => format!("Normal PR ({size}): the repo's default checks ran."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::review_workspaces::verification::default_sections;
    use serde_json::json;

    fn file(path: &str, lines: u64, binary: bool) -> SizedFile<'_> {
        SizedFile {
            path,
            binary,
            additions: lines,
            deletions: 0,
        }
    }

    fn skim(kind: &str) -> BulkClass {
        BulkClass {
            skim: Some(kind.into()),
            marked_by_pr: false,
        }
    }

    #[test]
    fn leaves_lockfiles_snapshots_and_migration_metadata_out_of_the_counted_size() {
        let files = [
            file("src/a.ts", 10, false),
            file("bun.lock", 900, false),
            file("src/__snapshots__/a.test.ts.snap", 300, false),
            file("sidecar/drizzle/meta/0063_snapshot.json", 4000, false),
            file("sidecar/drizzle/meta/_journal.json", 7, false),
            file("image.png", 0, true),
        ];
        let bulk = HashMap::from([("bun.lock".to_string(), skim("lockfile"))]);
        assert_eq!(
            measure(&files, &bulk),
            MeasuredSize {
                counted: PrepSize {
                    files: 2,
                    changed_lines: 10,
                    binary: 1
                },
                total: PrepSize {
                    files: 6,
                    changed_lines: 5217,
                    binary: 1
                },
            }
        );
    }

    #[test]
    fn counts_a_file_the_pr_marked_generated_itself() {
        let marked = BulkClass {
            skim: None,
            marked_by_pr: true,
        };
        assert!(!is_generated("src/evil.ts", Some(&marked)));
        assert!(is_generated("src/meta/0001_snapshot.json", None));
        assert!(!is_generated("src/snapshot.ts", None));
    }

    fn size(counted: (usize, u64), total: (usize, u64), binary: usize) -> MeasuredSize {
        MeasuredSize {
            counted: PrepSize {
                files: counted.0,
                changed_lines: counted.1,
                binary,
            },
            total: PrepSize {
                files: total.0,
                changed_lines: total.1,
                binary,
            },
        }
    }

    #[test]
    fn is_small_at_or_under_both_small_limits_counting_every_file() {
        let t = &DEFAULT_SIZE_TIERS;
        assert_eq!(pick_tier(&size((1, 20), (2, 20), 0), t), PrepTier::Small);
        // A two-line change beside a lockfile bump isn't small.
        assert_eq!(pick_tier(&size((1, 2), (2, 400), 0), t), PrepTier::Normal);
        assert_eq!(pick_tier(&size((3, 3), (3, 3), 0), t), PrepTier::Normal);
        // A binary's size isn't in the line count, so it can't make a PR small.
        assert_eq!(pick_tier(&size((1, 0), (1, 0), 1), t), PrepTier::Normal);
    }

    #[test]
    fn is_big_at_either_big_limit_counting_only_written_files() {
        let t = &DEFAULT_SIZE_TIERS;
        assert_eq!(pick_tier(&size((1, 500), (1, 500), 0), t), PrepTier::Big);
        assert_eq!(pick_tier(&size((10, 30), (10, 30), 0), t), PrepTier::Big);
        assert_eq!(pick_tier(&size((2, 40), (3, 9000), 0), t), PrepTier::Normal);
    }

    #[test]
    fn runs_summary_risk_malice_security_rollout_and_the_repos_own_checks_when_small_the_repos_set_when_normal_and_adds_the_diagram_when_big()
     {
        use ReportSection::*;
        let repo = [Summary, Tests, RepoVerify];
        assert_eq!(
            tier_sections(PrepTier::Small, &repo),
            [Summary, Risk, Malice, Security, Rollout, RepoVerify]
        );
        assert_eq!(tier_sections(PrepTier::Normal, &repo), repo);
        assert_eq!(
            tier_sections(PrepTier::Big, &repo),
            [Summary, Tests, RepoVerify, Flow]
        );
        let mut with_flow = default_sections();
        with_flow.push(Flow);
        assert_eq!(tier_sections(PrepTier::Big, &with_flow), with_flow);
    }

    #[test]
    fn says_which_tier_ran() {
        let sized = |tier| TierChoice {
            tier,
            sections: vec![],
            size: Some(PrepSize {
                files: 1,
                changed_lines: 1,
                binary: 0,
            }),
        };
        assert_eq!(
            tier_line(&sized(PrepTier::Small), None),
            "Small PR (1 changed line in 1 file, generated files left out): only the summary, risk, malicious-intent, security, rollout and the repo's own checks ran, since reading it is quicker."
        );
        let no_size = TierChoice {
            tier: PrepTier::Normal,
            sections: vec![],
            size: None,
        };
        assert_eq!(
            tier_line(&no_size, None),
            "Normal PR (size unknown): the repo's default checks ran."
        );
        assert!(
            tier_line(
                &sized(PrepTier::Big),
                Some("The Story walkthrough is ready.")
            )
            .ends_with("the flow diagram ran too. The Story walkthrough is ready.")
        );
    }

    #[test]
    fn defaults_to_20_lines_and_2_files_for_small_500_lines_or_10_files_for_big() {
        assert_eq!(
            size_tiers_from(None),
            SizeTierThresholds {
                small_max_lines: 20,
                small_max_files: 2,
                big_min_lines: 500,
                big_min_files: 10,
            }
        );
    }

    #[test]
    fn reads_review_prep_size_tiers_falling_back_per_value_on_anything_that_isnt_a_count() {
        let stored = json!({ "sizeTiers": { "smallMaxLines": 5, "bigMinFiles": "lots" } });
        assert_eq!(
            size_tiers_from(Some(&stored)),
            SizeTierThresholds {
                small_max_lines: 5,
                ..DEFAULT_SIZE_TIERS
            }
        );
    }
}

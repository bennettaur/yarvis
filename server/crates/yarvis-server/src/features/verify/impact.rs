//! Scores how far a pull request's mistakes could spread, from a list of its
//! changes that a reviewing agent classifies. The agent judges each change's
//! kind, reach and evidence; the band comes from the table here, so the same
//! classification always scores the same and the numbers can be tuned in one
//! place. Both verification reports use it: `/verify-pr`'s
//! (`scripts/verify/report.ts`), where the band can raise the verdict, and
//! the PR workspace's (`review_workspaces::verification`).
//!
//! This is separate from the risk tier in `scripts/verify/tier.ts`, which
//! asks whether a safeguard needs a person to check it. This asks how likely
//! the PR is to break something, and how much would break.
//!
//! Ported from `sidecar/src/verify/impact.ts`.

use serde::{Deserialize, Serialize};

/// What a change does, from least to most likely to break something. A
/// change where any existing input can now behave differently is `Logic`,
/// whatever else it looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Passive,
    Reorganization,
    Addition,
    Removal,
    Interface,
    Logic,
}

pub const CHANGE_KINDS: [ChangeKind; 6] = [
    ChangeKind::Passive,
    ChangeKind::Reorganization,
    ChangeKind::Addition,
    ChangeKind::Removal,
    ChangeKind::Interface,
    ChangeKind::Logic,
];

/// How much code depends on the changed thing, by its own users, not its file's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reach {
    Leaf,
    Local,
    Shared,
    Core,
}

/// Whether tests or analysis show the change does what it should. What
/// counts as proof depends on the kind: unchanged behaviour for a
/// reorganization, every caller updated and tested for an interface, tests
/// that fail without the change for logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Evidence {
    Proven,
    Partial,
    Unproven,
}

/// 1 (minimal) to 5 (very high).
pub type ImpactBand = u8;

pub fn band_label(band: ImpactBand) -> &'static str {
    match band {
        1 => "minimal",
        2 => "low",
        3 => "moderate",
        4 => "high",
        _ => "very high",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifiedChange {
    pub kind: ChangeKind,
    pub reach: Reach,
    pub evidence: Evidence,
    /// Touches secrets, permissions, what an agent may do, or deletes or migrates data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
    /// A mistake here can only reach the organization's own employees: no
    /// client-facing surface, no writes, no data or API another system reads.
    /// Ignored on a sensitive or interface change, and on shared or core reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal: Option<bool>,
    /// How many like changes this entry stands for, so twelve small additions can be one entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
}

/// Anything scored: a [`ClassifiedChange`] or a caller's type carrying one.
pub trait Classified {
    fn change(&self) -> &ClassifiedChange;
}

impl Classified for ClassifiedChange {
    fn change(&self) -> &ClassifiedChange {
        self
    }
}

/// The band for each kind, by reach: leaf, local, shared, core.
fn table(kind: ChangeKind, reach: Reach) -> i32 {
    let row = match kind {
        ChangeKind::Passive => [1, 1, 1, 1],
        ChangeKind::Reorganization => [1, 1, 2, 2],
        ChangeKind::Addition => [1, 2, 2, 3],
        ChangeKind::Removal => [1, 2, 3, 3],
        ChangeKind::Interface => [2, 2, 3, 4],
        ChangeKind::Logic => [2, 3, 4, 4],
    };
    row[reach as usize]
}

/// Other features' users can reach a shared or core change, and an interface
/// change's callers may sit outside what the reviewer read, so neither counts
/// as internal-only.
fn lowers_as_internal(change: &ClassifiedChange) -> bool {
    change.internal == Some(true)
        && change.kind != ChangeKind::Interface
        && matches!(change.reach, Reach::Leaf | Reach::Local)
}

fn clamp_band(band: i32) -> ImpactBand {
    band.clamp(1, 5) as ImpactBand
}

/// One change's band: the table, then at most one step for evidence and one
/// for sensitive ground or internal-only exposure. A passive change or a
/// proven reorganization behaves as before, so neither moves, wherever it is.
pub fn change_band(change: &ClassifiedChange) -> ImpactBand {
    // A move nobody showed to be a move might change behaviour, so it scores as one that does.
    if change.kind == ChangeKind::Reorganization && change.evidence != Evidence::Proven {
        return change_band(&ClassifiedChange {
            kind: ChangeKind::Logic,
            ..change.clone()
        });
    }
    let mut band = table(change.kind, change.reach);
    if matches!(
        change.kind,
        ChangeKind::Passive | ChangeKind::Reorganization
    ) {
        return clamp_band(band);
    }

    if change.evidence == Evidence::Unproven {
        band += 1;
    } else if change.evidence == Evidence::Proven
        && change.kind != ChangeKind::Interface
        && band > 2
    {
        // Tests lower a band only down to 2, since a tested logic change is still riskier than one
        // that changes nothing. Never for an interface: they don't show callers elsewhere still work.
        band -= 1;
    }

    if change.sensitive == Some(true) {
        band += 1;
    } else if lowers_as_internal(change) {
        band -= 1;
    }
    clamp_band(band)
}

/// Each band's share of the chance that a PR breaks something. Shipping many
/// changes at once adds those chances up, and makes a bad deploy harder to
/// trace and revert than the same changes merged one at a time. Passive
/// changes add nothing, so a sweeping rename stays minimal. Additions add
/// nothing either: only other new code reaches them, and the edit that wires
/// them in is scored as its own change, so a new page split over twelve
/// files is one feature, not twelve risks.
fn load_weight(kind: ChangeKind, band: ImpactBand) -> i64 {
    if kind == ChangeKind::Addition {
        return 0;
    }
    match band {
        1 => 0,
        2 => 1,
        3 => 2,
        _ => 4,
    }
}

/// Loads at which the volume of change raises the PR's band, highest first,
/// since `score_impact` takes the first one reached. Two high-band changes
/// make a load of 8, which is how touching several core pieces becomes very
/// high. These are first guesses, to tune against reverts.
const VOLUME_STEPS: [(i64, i32); 2] = [(16, 2), (8, 1)];

/// Volume alone raises a PR no further than this. Very high needs at least
/// one change that is high on its own, so a pile of small changes reaches
/// the agent reviewer but not a person.
const VOLUME_ONLY_CEILING: ImpactBand = 4;

/// At and above this band a change is listed for a reviewer's attention.
pub const ATTENTION_BAND: ImpactBand = 4;

#[derive(Debug, Clone, PartialEq)]
pub struct Scored<T> {
    pub item: T,
    pub band: ImpactBand,
}

/// How many changes of each kind, counting `count`, in [`CHANGE_KINDS`] order.
pub type KindCounts = [i64; 6];

#[derive(Debug, Clone, PartialEq)]
pub struct Impact<T> {
    /// The PR's band: its highest change band, raised by volume.
    pub band: ImpactBand,
    /// The highest band any one change has.
    pub highest_change_band: ImpactBand,
    pub load: i64,
    /// How many bands volume added. Non-zero means splitting the PR would lower it.
    pub raised_by_volume: u8,
    /// Every change with its band, highest first.
    pub changes: Vec<Scored<T>>,
    /// Changes at or above [`ATTENTION_BAND`], highest first.
    pub attention: Vec<Scored<T>>,
    pub counts: KindCounts,
}

fn kind_index(kind: ChangeKind) -> usize {
    CHANGE_KINDS
        .iter()
        .position(|k| *k == kind)
        .expect("every kind is listed")
}

/// Scores a PR's changes, or `None` when there are none to score.
pub fn score_impact<T: Classified + Clone>(changes: &[T]) -> Option<Impact<T>> {
    if changes.is_empty() {
        return None;
    }
    let mut scored: Vec<Scored<T>> = changes
        .iter()
        .map(|item| Scored {
            band: change_band(item.change()),
            item: item.clone(),
        })
        .collect();
    // Stable, so equal bands keep their input order, as JS's sort does.
    scored.sort_by_key(|s| std::cmp::Reverse(s.band));
    let top = scored[0].band;
    let mut counts: KindCounts = [0; 6];
    let mut load = 0;
    for entry in &scored {
        let change = entry.item.change();
        let count = change.count.unwrap_or(1).max(1);
        counts[kind_index(change.kind)] += count;
        load += load_weight(change.kind, entry.band) * count;
    }
    let raise = VOLUME_STEPS
        .iter()
        .find(|(at, _)| load >= *at)
        .map_or(0, |(_, raise)| *raise);
    let ceiling = if top >= ATTENTION_BAND {
        5
    } else {
        VOLUME_ONLY_CEILING
    };
    let band = clamp_band((top as i32 + raise).min(ceiling as i32));
    let attention = scored
        .iter()
        .filter(|c| c.band >= ATTENTION_BAND)
        .cloned()
        .collect();
    Some(Impact {
        band,
        highest_change_band: top,
        load,
        raised_by_volume: band - top,
        changes: scored,
        attention,
        counts,
    })
}

fn kind_name(kind: ChangeKind, one: bool) -> &'static str {
    match (kind, one) {
        (ChangeKind::Passive, _) => "passive",
        (ChangeKind::Reorganization, true) => "reorganization",
        (ChangeKind::Reorganization, false) => "reorganizations",
        (ChangeKind::Addition, true) => "addition",
        (ChangeKind::Addition, false) => "additions",
        (ChangeKind::Removal, true) => "removal",
        (ChangeKind::Removal, false) => "removals",
        (ChangeKind::Interface, true) => "interface change",
        (ChangeKind::Interface, false) => "interface changes",
        (ChangeKind::Logic, true) => "logic change",
        (ChangeKind::Logic, false) => "logic changes",
    }
}

/// "6 passive, 2 reorganizations, 1 addition": the kinds in a PR, for a summary line.
pub fn describe_counts(counts: &KindCounts) -> String {
    CHANGE_KINDS
        .iter()
        .zip(counts)
        .filter(|(_, n)| **n > 0)
        .map(|(kind, n)| format!("{n} {}", kind_name(*kind, *n == 1)))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChangeKind::*;
    use Evidence::*;
    use Reach::*;

    fn change(kind: ChangeKind, reach: Reach, evidence: Evidence) -> ClassifiedChange {
        ClassifiedChange {
            kind,
            reach,
            evidence,
            sensitive: None,
            internal: None,
            count: None,
        }
    }

    /// The test file's default: logic, local, partial.
    fn kind(kind: ChangeKind) -> ClassifiedChange {
        change(kind, Local, Partial)
    }

    fn sensitive(mut c: ClassifiedChange) -> ClassifiedChange {
        c.sensitive = Some(true);
        c
    }

    fn internal(mut c: ClassifiedChange) -> ClassifiedChange {
        c.internal = Some(true);
        c
    }

    fn count(mut c: ClassifiedChange, n: i64) -> ClassifiedChange {
        c.count = Some(n);
        c
    }

    // changeBand

    #[test]
    fn keeps_a_passive_change_minimal_even_in_core_code() {
        assert_eq!(change_band(&change(Passive, Core, Unproven)), 1);
    }

    #[test]
    fn scores_logic_in_core_code_high() {
        assert_eq!(change_band(&change(Logic, Core, Partial)), 4);
    }

    #[test]
    fn scores_a_reorganization_nobody_proved_as_a_logic_change() {
        assert_eq!(change_band(&change(Reorganization, Shared, Proven)), 2);
        assert_eq!(change_band(&change(Reorganization, Shared, Partial)), 4);
    }

    #[test]
    fn raises_an_unproven_change_one_band_and_lowers_a_proven_one_but_not_below_low() {
        assert_eq!(change_band(&change(Interface, Shared, Unproven)), 4);
        assert_eq!(change_band(&change(Logic, Shared, Proven)), 3);
        assert_eq!(change_band(&change(Logic, Leaf, Proven)), 2);
    }

    #[test]
    fn doesnt_let_proof_lower_an_interface_change_since_callers_outside_the_tests_may_break() {
        assert_eq!(change_band(&change(Interface, Core, Proven)), 4);
    }

    #[test]
    fn scores_an_unproven_reorganization_as_an_unproven_logic_change() {
        assert_eq!(change_band(&change(Reorganization, Shared, Unproven)), 5);
    }

    #[test]
    fn lowers_a_proven_addition_in_core_code() {
        assert_eq!(change_band(&change(Addition, Core, Proven)), 2);
    }

    #[test]
    fn doesnt_move_a_change_that_behaves_as_before_even_on_sensitive_ground() {
        assert_eq!(change_band(&sensitive(change(Passive, Core, Partial))), 1);
        assert_eq!(
            change_band(&sensitive(change(Reorganization, Core, Proven))),
            2
        );
    }

    #[test]
    fn lets_proof_and_sensitive_ground_cancel_out() {
        assert_eq!(change_band(&sensitive(change(Logic, Core, Proven))), 4);
    }

    #[test]
    fn raises_sensitive_ground_one_band_up_to_very_high() {
        assert_eq!(change_band(&sensitive(change(Addition, Local, Partial))), 3);
        assert_eq!(change_band(&sensitive(change(Logic, Core, Unproven))), 5);
    }

    #[test]
    fn lowers_an_internal_only_change_one_band() {
        assert_eq!(change_band(&internal(change(Logic, Local, Partial))), 2);
        assert_eq!(change_band(&internal(change(Logic, Leaf, Partial))), 1);
    }

    #[test]
    fn ignores_internal_on_shared_or_core_reach_where_other_features_users_can_reach_it() {
        assert_eq!(change_band(&internal(change(Logic, Shared, Partial))), 4);
        assert_eq!(change_band(&internal(change(Logic, Core, Partial))), 4);
    }

    #[test]
    fn ignores_internal_on_an_interface_change_since_its_callers_may_sit_elsewhere() {
        assert_eq!(change_band(&internal(change(Interface, Local, Partial))), 2);
        assert_eq!(change_band(&internal(change(Interface, Leaf, Partial))), 2);
    }

    #[test]
    fn lowers_an_unproven_reorganization_marked_internal_as_logic_and_leaves_a_proven_one() {
        assert_eq!(
            change_band(&internal(change(Reorganization, Local, Partial))),
            2
        );
        assert_eq!(
            change_band(&internal(change(Reorganization, Local, Proven))),
            1
        );
    }

    #[test]
    fn ignores_internal_on_sensitive_ground() {
        assert_eq!(
            change_band(&internal(sensitive(change(Logic, Local, Partial)))),
            4
        );
    }

    // scoreImpact

    fn summary(impact: &Impact<ClassifiedChange>) -> (u8, u8, i64, u8) {
        (
            impact.band,
            impact.highest_change_band,
            impact.load,
            impact.raised_by_volume,
        )
    }

    #[test]
    fn has_nothing_to_score_without_changes() {
        assert!(score_impact::<ClassifiedChange>(&[]).is_none());
    }

    #[test]
    fn takes_the_highest_changes_band_when_volume_is_low() {
        let impact =
            score_impact(&[count(kind(Passive), 40), change(Logic, Local, Partial)]).unwrap();
        assert_eq!(summary(&impact), (3, 3, 2, 0));
        assert!(impact.attention.is_empty());
    }

    #[test]
    fn raises_many_small_changes_one_band() {
        let impact = score_impact(&[count(change(Logic, Leaf, Partial), 10)]).unwrap();
        assert_eq!(summary(&impact), (3, 2, 10, 1));
    }

    #[test]
    fn doesnt_raise_below_a_load_of_8() {
        let impact = score_impact(&[count(change(Logic, Leaf, Partial), 7)]).unwrap();
        assert_eq!(
            (impact.band, impact.load, impact.raised_by_volume),
            (2, 7, 0)
        );
    }

    #[test]
    fn raises_one_band_up_to_a_load_of_15_and_two_from_16() {
        let at = |n| score_impact(&[count(change(Logic, Leaf, Partial), n)]).unwrap();
        let fifteen = at(15);
        assert_eq!((fifteen.band, fifteen.raised_by_volume), (3, 1));
        let sixteen = at(16);
        assert_eq!(
            (
                sixteen.band,
                sixteen.highest_change_band,
                sixteen.raised_by_volume
            ),
            (4, 2, 2)
        );
    }

    #[test]
    fn adds_no_load_for_additions_since_only_new_code_reaches_them() {
        let impact = score_impact(&[
            count(change(Addition, Local, Partial), 12),
            change(Logic, Local, Partial),
        ])
        .unwrap();
        assert_eq!(summary(&impact), (3, 3, 2, 0));
    }

    #[test]
    fn still_scores_an_addition_at_its_own_band() {
        let impact = score_impact(&[change(Addition, Core, Unproven)]).unwrap();
        assert_eq!((impact.band, impact.load), (4, 0));
    }

    #[test]
    fn scores_an_internal_read_only_page_with_its_wiring_as_low() {
        let impact = score_impact(&[
            count(internal(change(Addition, Local, Partial)), 12),
            internal(change(Logic, Local, Partial)),
            count(kind(Passive), 2),
        ])
        .unwrap();
        assert_eq!((impact.band, impact.raised_by_volume), (2, 0));
    }

    #[test]
    fn never_lets_volume_alone_raise_a_pr_past_high() {
        let impact = score_impact(&[count(change(Logic, Local, Partial), 20)]).unwrap();
        assert_eq!(summary(&impact), (4, 3, 40, 1));
    }

    #[test]
    fn makes_two_high_changes_very_high() {
        let core = change(Logic, Core, Partial);
        let impact = score_impact(&[
            core.clone(),
            ClassifiedChange {
                kind: Interface,
                ..core
            },
        ])
        .unwrap();
        assert_eq!(
            (impact.band, impact.highest_change_band, impact.load),
            (5, 4, 8)
        );
        assert_eq!(impact.attention.len(), 2);
    }

    #[test]
    fn lists_changes_highest_band_first() {
        let impact = score_impact(&[
            kind(Passive),
            change(Logic, Core, Partial),
            change(Addition, Shared, Partial),
        ])
        .unwrap();
        let bands: Vec<u8> = impact.changes.iter().map(|c| c.band).collect();
        assert_eq!(bands, vec![4, 2, 1]);
    }

    #[test]
    fn counts_kinds_by_each_entrys_count() {
        let impact = score_impact(&[
            count(kind(Passive), 6),
            count(change(Reorganization, Local, Proven), 2),
            kind(Addition),
        ])
        .unwrap();
        assert_eq!(
            describe_counts(&impact.counts),
            "6 passive, 2 reorganizations, 1 addition"
        );
    }
}

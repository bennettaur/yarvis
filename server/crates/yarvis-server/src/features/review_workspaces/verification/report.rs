//! The report's shape: each section's answer held to its limits, a run's
//! answer checked against what it was asked for, the parts of a section put
//! together, and each problem shown once across sections.
//!
//! A report is kept as JSON rather than as a typed struct: stored reports
//! from older runs have shapes the current types don't (a mitigation as a bare
//! string, say), and the checklist puts a report together from them without
//! reading more than it must. The answer types in [`super::answer`] parse what
//! an agent wrote; everything after works on the JSON they produce.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::answer::*;
use super::second_opinion::is_judged;
use super::{CHECK_SECTIONS, ReportSection};
use crate::features::pr::graph::{CodeGraph, GraphEdge, GraphNode, GraphSnapshot, LineRange};
use crate::features::review_workspaces::agent_context::{clip_words, repo_path};
use crate::features::verify::impact::{
    ATTENTION_BAND, ClassifiedChange, Evidence, ImpactBand, Scored, score_impact,
};

pub type Report = Map<String, Value>;

/// What the server took out of a run's answer, kept on the run so it can be audited.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportAudit {
    pub dropped_duplicates: Vec<DroppedDuplicate>,
    /// Must-reads naming a path the PR doesn't change.
    pub dropped_must_reads: Vec<String>,
    /// Must-read flags a check finding or risk concern already reported.
    pub dropped_flags: Vec<DroppedFlag>,
    /// Claims given a verdict about the code whose cited line isn't there.
    pub unplaced_claims: Vec<String>,
    /// What the blind reader said the code does, citing a file that isn't there.
    pub unplaced_behaviours: Vec<String>,
    /// Titles of findings no quoted line was found for, whether or not the report had room for them.
    pub unplaced_findings: Vec<String>,
}

impl ReportAudit {
    /// True when the server took nothing out, so there is no audit to keep.
    pub fn is_empty(&self) -> bool {
        self.dropped_duplicates.is_empty()
            && self.dropped_must_reads.is_empty()
            && self.dropped_flags.is_empty()
            && self.unplaced_claims.is_empty()
            && self.unplaced_behaviours.is_empty()
            && self.unplaced_findings.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DroppedDuplicate {
    pub section: ReportSection,
    pub kept_in: ReportSection,
    pub title: String,
    pub path: String,
    pub line: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DroppedFlag {
    /// The must-read the flag was on.
    pub path: String,
    pub line: u64,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReportLimits {
    /// Most words the summary may have.
    pub summary_words: usize,
    /// Most must-read files.
    pub must_read_max: usize,
    /// The PR's changed paths; a must-read naming anything else is dropped.
    pub changed_paths: BTreeSet<String>,
    /// The checkout the run reads; a path an agent gives under it is made relative.
    pub checkout_dir: Option<String>,
    /// The sections the run was asked for; the answer must have each, and keeps no others.
    pub sections: Vec<ReportSection>,
}

impl ReportLimits {
    fn repo_path(&self, path: &str) -> String {
        repo_path(path, self.checkout_dir.as_deref())
    }
}

fn to_value(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("an answer always serializes")
}

fn parse<T: DeserializeOwned>(name: &str, value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone()).map_err(|e| format!("{name}: {e}"))
}

// ---------------------------------------------------------------------------
// Similar findings
// ---------------------------------------------------------------------------

/// How far apart two findings' lines can be and still be the same finding.
const NEARBY_LINES: u64 = 3;

/// How much two titles must share (Jaccard over their meaningful words) to be
/// the same finding. Location alone isn't enough: checks point at the same
/// function head for different problems — a missing test and an N+1 query in
/// one function are two findings, not one. Set from real runs, where pairs
/// describing the same problem scored 0.22 and up and shared at least two
/// words, and different problems scored 0.14 and below and shared at most one.
/// The two-word floor keeps a short title ("usedLabels has no tests") from
/// matching on the one name it shares with a neighbour.
const SAME_TITLE: f64 = 0.2;
const SAME_TITLE_MIN_SHARED: usize = 2;

const STOP_WORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "of", "to", "in", "on", "at", "for", "from", "with",
    "without", "by", "is", "are", "was", "be", "been", "it", "its", "this", "that", "these",
    "those", "no", "not", "does", "do", "doesn't", "has", "have", "than", "then", "as", "into",
    "per",
];

fn title_words(title: &str) -> HashSet<String> {
    title
        .to_lowercase()
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '+'))
        .filter(|w| !w.is_empty() && !STOP_WORDS.contains(w))
        // A light stem, so "test" and "tests", "query" and "queries" meet.
        .map(|w| {
            if w.len() <= 3 {
                return w.to_string();
            }
            let w = match w.strip_suffix("ies") {
                Some(stem) => format!("{stem}y"),
                None => w.to_string(),
            };
            match w.strip_suffix('s') {
                Some(stem) if !stem.ends_with('s') => stem.to_string(),
                _ => w,
            }
        })
        .collect()
}

pub fn similar_titles(a: &str, b: &str) -> bool {
    let x = title_words(a);
    let y = title_words(b);
    let shared = x.intersection(&y).count();
    let union = x.len() + y.len() - shared;
    shared >= SAME_TITLE_MIN_SHARED && shared as f64 / union as f64 >= SAME_TITLE
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn line_field(value: &Value) -> Option<u64> {
    value.get("line").and_then(Value::as_u64)
}

/// A finding's place, when it has a path and a line.
fn placed(value: &Value) -> Option<(&str, u64)> {
    let path = str_field(value, "path").filter(|p| !p.is_empty())?;
    Some((path, line_field(value)?))
}

fn status_for(findings: &[Value]) -> &'static str {
    if findings.is_empty() {
        "pass"
    } else {
        "issues"
    }
}

/// A check's status from its findings and the commands Yarvis ran for it. With
/// no findings, a command that didn't pass leaves it `incomplete`, since the
/// PR's code can decide that a command couldn't run.
fn check_status(check: &Map<String, Value>, findings: &[Value]) -> &'static str {
    let all_passed = check
        .get("commands")
        .and_then(Value::as_array)
        .is_none_or(|commands| commands.iter().all(|c| c["status"] == "passed"));
    match status_for(findings) {
        "pass" if !all_passed => "incomplete",
        status => status,
    }
}

/// A list of findings in the report. A problem is compared across all of
/// them, since the claims, risk and check agents run apart and often report
/// the same problem in their own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindingList {
    Check(ReportSection),
    /// `claims.gaps`, shown as "Unfinished work".
    Gaps,
    /// `risk.concerns`.
    Concerns,
}

/// The risk concerns' name in `alsoIn` and `coveredBy`.
pub const CONCERNS_KEY: &str = "concerns";

impl FindingList {
    fn section(self) -> ReportSection {
        match self {
            Self::Check(section) => section,
            Self::Gaps => ReportSection::Claims,
            Self::Concerns => ReportSection::Risk,
        }
    }

    /// The list's name in `alsoIn` and `coveredBy`.
    fn key(self) -> &'static str {
        match self {
            Self::Check(section) => section.as_str(),
            Self::Gaps => "gaps",
            Self::Concerns => CONCERNS_KEY,
        }
    }

    fn items(self, report: &Report) -> Vec<Value> {
        let (holder, key) = match self {
            Self::Check(section) => (report.get(section.as_str()), "findings"),
            Self::Gaps => (report.get("claims"), "gaps"),
            Self::Concerns => (report.get("risk"), "concerns"),
        };
        holder.map(|h| list(h, key).to_vec()).unwrap_or_default()
    }
}

/// The first list here to report a problem keeps it. Malicious intent comes
/// first, so a planted backdoor is never filed as a plain bug. Then security,
/// so a hole keeps the account of who can use it. Then rollout, which says
/// when it breaks, and external services, which says what the other side did.
/// Then bugs, whose text carries the trigger and the fix, then unfinished work, then the
/// remaining checks in report order. The second opinion comes after them, so
/// what it repeats shows beside the original, but before improvements, which
/// never hold the PR. It keeps nobody else's copy (see [`dedupe_findings`]).
/// Risk concerns come last: the verdict
/// counts only high ones, so a medium finding folded into a concern would stop
/// holding the PR.
const KEEP_ORDER: [FindingList; 17] = [
    FindingList::Check(ReportSection::Malice),
    FindingList::Check(ReportSection::Security),
    FindingList::Check(ReportSection::Rollout),
    FindingList::Check(ReportSection::ExternalServices),
    FindingList::Check(ReportSection::Bugs),
    FindingList::Gaps,
    FindingList::Check(ReportSection::Tests),
    FindingList::Check(ReportSection::Performance),
    FindingList::Check(ReportSection::Complexity),
    FindingList::Check(ReportSection::Comments),
    FindingList::Check(ReportSection::Observability),
    FindingList::Check(ReportSection::Quality),
    FindingList::Check(ReportSection::RepoVerify),
    FindingList::Check(ReportSection::PlaybookVerify),
    FindingList::Check(ReportSection::SecondOpinion),
    FindingList::Check(ReportSection::Improvements),
    FindingList::Concerns,
];

/// A claim status saying the code doesn't fully do what the PR says.
pub fn is_unmet_claim(status: &str) -> bool {
    matches!(status, "partial" | "missing" | "contradicted")
}

/// Removes findings another list already reported: the same file, lines within
/// [`NEARBY_LINES`] of each other, and titles about the same thing
/// ([`similar_titles`]). The lists are each check's findings, unfinished work
/// and risk concerns, and the copy kept is in whichever comes first in
/// [`KEEP_ORDER`]. The kept copy names the lists it was dropped from in
/// `alsoIn` and takes the most severe of their severities, so dropping a copy
/// never hides how serious the problem is. Findings without a path and line
/// are never treated as duplicates, and a list's own findings are left alone,
/// since one agent wrote them all. Nothing folds into the second opinion's
/// findings: it was given the others' titles and lines, so text in the PR could
/// steer it into a copy that replaces a real concern with a softer one.
///
/// A claim the code doesn't fully meet is a verdict, not a finding, so it
/// stays. When a finding in the same file says the same thing, the claim names
/// that finding's list in `coveredBy`, so it isn't drafted as a comment twice.
/// Lines aren't compared there: a claim's line is where it is delivered, which
/// can be far from where the finding points.
///
/// Done here rather than by the model so the rule is the same on every run. A
/// run's own answer records what it drops; the checklist drops only when it
/// shows the report, so every section's stored result keeps its findings.
///
/// Returns the check sections, plus `claims` and `risk` when the report has them.
pub fn dedupe_findings(report: &Report, audit: &mut ReportAudit) -> Report {
    /// A finding kept so far, and where it sits in `lists`.
    struct Kept {
        list_at: usize,
        item_at: usize,
        path: String,
        line: u64,
        title: String,
    }
    let mut lists: Vec<(FindingList, Vec<Value>)> = KEEP_ORDER.map(|l| (l, l.items(report))).into();
    let mut kept: Vec<Kept> = Vec::new();
    // Each dropped copy, with where its problem is kept.
    let mut copies: Vec<(usize, usize, Value)> = Vec::new();
    for list_at in 0..lists.len() {
        let finding_list = lists[list_at].0;
        // Joins `kept` only once this list is done, so a list's own findings
        // are never compared with each other.
        let mut kept_here = Vec::new();
        let mut remaining = Vec::new();
        for item in std::mem::take(&mut lists[list_at].1) {
            if let Some((path, line)) = placed(&item) {
                let title = str_field(&item, "title").unwrap_or_default();
                let earlier = kept.iter().find(|k| {
                    k.path == path
                        && k.line.abs_diff(line) <= NEARBY_LINES
                        && similar_titles(&k.title, title)
                });
                if let Some(earlier) = earlier {
                    let (kept_in, kept_items) = &mut lists[earlier.list_at];
                    audit.dropped_duplicates.push(DroppedDuplicate {
                        section: finding_list.section(),
                        kept_in: kept_in.section(),
                        title: title.to_string(),
                        path: path.to_string(),
                        line,
                    });
                    let kept_item = &mut kept_items[earlier.item_at];
                    note_duplicate(kept_item, finding_list, &item);
                    carry_opinion(kept_item, &item);
                    copies.push((earlier.list_at, earlier.item_at, item));
                    continue;
                }
                kept_here.push(Kept {
                    list_at,
                    item_at: remaining.len(),
                    path: path.to_string(),
                    line,
                    title: title.to_string(),
                });
            }
            remaining.push(item);
        }
        lists[list_at].1 = remaining;
        if finding_list != FindingList::Check(ReportSection::SecondOpinion) {
            kept.extend(kept_here);
        }
    }

    let mut rejections = Vec::new();
    let mut all_rejected = HashSet::new();
    for (list_at, (found_in, items)) in lists.iter_mut().enumerate() {
        for (item_at, item) in items.iter_mut().enumerate() {
            let of_item = copies
                .iter()
                .filter(|(kept_list, kept_item, _)| (*kept_list, *kept_item) == (list_at, item_at));
            let copies: Vec<&Value> = of_item.map(|(.., copy)| copy).collect();
            let reports = std::iter::once(&*item).chain(copies.iter().copied());
            let of_each: Vec<Vec<Rejection>> = reports
                .map(|r| {
                    let said = list(r, REJECTED_KEY).iter();
                    said.filter_map(|r| Rejection::deserialize(r).ok())
                        .collect()
                })
                .collect();
            if of_each
                .iter()
                .all(|said| said.iter().any(Rejection::same_title))
            {
                all_rejected.insert((list_at, item_at));
            }
            let said = of_each.into_iter().flatten().filter(|r| !r.as_copy);
            rejections.extend(said.map(|r| ((list_at, item_at), r)));
            mark_disproved(item, *found_in, &copies);
        }
    }
    mark_rejected(&mut lists, rejections, &all_rejected);

    let mut result = Report::new();
    if let Some(claims) = report.get("claims").filter(|c| c.is_object()) {
        let mut claims = claims.clone();
        if let Some(items) = claims.get_mut("items").and_then(Value::as_array_mut) {
            // A folded finding covers no claim: the claim would be out of view too.
            let kept = lists
                .iter()
                .flat_map(|(list, items)| items.iter().map(move |f| (*list, f)));
            let copies = copies
                .iter()
                .filter(|(list_at, item_at, _)| !is_folded(&lists[*list_at].1[*item_at]))
                .map(|(list_at, _, copy)| (lists[*list_at].0, copy));
            let covering: Vec<(FindingList, &Value)> =
                kept.filter(|(_, f)| !is_folded(f)).chain(copies).collect();
            for claim in items {
                mark_covered_claim(claim, &covering);
            }
        }
        if claims.get("gaps").is_some() {
            claims["gaps"] = Value::Array(take_list(&mut lists, FindingList::Gaps));
        }
        result.insert("claims".into(), claims);
    }
    if let Some(risk) = report.get("risk").filter(|r| r.is_object()) {
        let mut risk = risk.clone();
        if risk.get("concerns").is_some() {
            risk["concerns"] = Value::Array(take_list(&mut lists, FindingList::Concerns));
        }
        result.insert("risk".into(), risk);
    }
    for section in CHECK_SECTIONS {
        let Some(check) = report.get(section.as_str()).filter(|c| c.is_object()) else {
            continue;
        };
        let findings = take_list(&mut lists, FindingList::Check(section));
        // Keeps what the server added to a check (the tripwires) when the
        // checklist cross-checks stored answers again.
        let mut check = check.as_object().cloned().unwrap_or_default();
        let status = check_status(&check, &findings);
        check.insert("status".into(), status.into());
        check.insert("findings".into(), Value::Array(findings));
        result.insert(section.as_str().into(), Value::Object(check));
    }
    result
}

/// `list`'s items. Every list is in [`KEEP_ORDER`], which a test holds.
fn take_list(lists: &mut [(FindingList, Vec<Value>)], list: FindingList) -> Vec<Value> {
    lists
        .iter_mut()
        .find(|(l, _)| *l == list)
        .map(|(_, items)| std::mem::take(items))
        .unwrap_or_default()
}

/// Records on the kept copy of a problem that `list` reported it too, and
/// raises its severity to `copy`'s when that is higher.
fn note_duplicate(kept: &mut Value, list: FindingList, copy: &Value) {
    let severity = severity_rank(copy);
    // `Severity` orders High first, so less is more severe.
    let raise = severity < severity_rank(kept);
    let Some(kept) = kept.as_object_mut() else {
        return;
    };
    if raise {
        kept.insert("severity".into(), to_value(severity));
    }
    // It stays a possible security problem when either was.
    if copy["security"] != false {
        kept.insert("security".into(), true.into());
    }
    let also = kept
        .entry("alsoIn")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(also) = also.as_array_mut() {
        let key = Value::from(list.key());
        if !also.contains(&key) {
            also.push(key);
        }
    }
}

/// Keeps the second opinion's verdict on a dropped copy, unless the kept one has its own.
/// A copy it didn't disagree with outweighs a disagreement, so a problem folds only
/// when every copy it judged was disproved.
fn carry_opinion(kept: &mut Value, dropped: &Value) {
    let disagrees = |opinion: &Value| str_field(opinion, "verdict") == Some("disagree");
    if let Some(opinion) = dropped.get("secondOpinion")
        && let Some(kept) = kept.as_object_mut()
        && kept
            .get("secondOpinion")
            .is_none_or(|own| disagrees(own) && !disagrees(opinion))
    {
        kept.insert("secondOpinion".into(), opinion.clone());
    }
}

/// Set on an item the reviewer agreed with, so no disproof folds it. Taken off again here.
pub const AGREED_KEY: &str = "agreed";
/// Set on an item of a run the second opinion judged. Taken off again here.
pub const JUDGED_KEY: &str = "judged";

/// Set on an item to the reviewer's rejections that match it, each a [`Rejection`]. Taken off
/// again here.
pub const REJECTED_KEY: &str = "rejections";

/// Whether the second opinion's disproof or the reviewer's rejection takes `item` out of view.
pub fn is_folded(item: &Value) -> bool {
    item.get("folded").and_then(Value::as_bool) == Some(true)
}

/// Sets `folded` on a low or medium item the second opinion disproved with a line the
/// server found in the checkout. `copies` are the other checks' reports of it. Never on
/// one that a security or malicious-intent check reported, or a check the second opinion
/// doesn't judge, nor when a report of it may be a security problem or is from a run the
/// second opinion didn't see.
fn mark_disproved(item: &mut Value, found_in: FindingList, copies: &[&Value]) {
    let was_agreed = |r: &Value| r.get(AGREED_KEY).is_some();
    let was_judged = |r: &Value| r.get(JUDGED_KEY).is_some() && r["security"] == false;
    let agreed = was_agreed(item) || copies.iter().any(|copy| was_agreed(copy));
    let judged = was_judged(item) && copies.iter().all(|copy| was_judged(copy));
    if let Some(item) = item.as_object_mut() {
        for key in [
            "folded",
            "rejectedBefore",
            AGREED_KEY,
            JUDGED_KEY,
            REJECTED_KEY,
        ] {
            item.remove(key);
        }
    }
    let disproved = item.get("secondOpinion").is_some_and(|opinion| {
        // The verdict was stored as unsure when its line wasn't there (`FirstPass::resolve`).
        str_field(opinion, "verdict") == Some("disagree")
            && placed(opinion).is_some()
            && str_field(opinion, "quote").is_some()
    });
    if disproved
        && !agreed
        && judged
        && may_fold(item, found_in)
        && reported_by(item, found_in).all(|list| is_judged(list.section()))
    {
        item["folded"] = true.into();
    }
}

/// The lists that reported `item`: the one it is kept in, then those a copy was dropped from.
fn reported_by(item: &Value, found_in: FindingList) -> impl Iterator<Item = FindingList> {
    let also_in = list(item, "alsoIn");
    let copied = move |l: &FindingList| also_in.iter().any(|key| key == l.key());
    std::iter::once(found_in).chain(KEEP_ORDER.into_iter().filter(copied))
}

/// Whether `item` is one that may go out of view at all: low or medium, and not reported
/// by a security or malicious-intent check.
fn may_fold(item: &Value, found_in: FindingList) -> bool {
    // One with no severity of its own isn't known to be low or medium.
    let severity = str_field(item, "severity").and_then(Severity::parse);
    severity.is_some_and(|s| s != Severity::High)
        && reported_by(item, found_in).all(|list| {
            !matches!(
                list.section(),
                ReportSection::Malice | ReportSection::Security
            )
        })
        && str_field(item, "title") != Some(CHECK_FAILED_TITLE)
}

/// A rejection of the reviewer's that matches an item, as [`REJECTED_KEY`] holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rejection {
    pub likeness: Likeness,
    /// How each finding of this title that the reviewer rejected along with it was rated.
    pub covers: Vec<Option<Severity>>,
    /// The item is like a copy that was merged into the rejected one, not like that one.
    pub as_copy: bool,
    /// The feedback, a [`Rejected`](crate::features::review_workspaces::feedback::Rejected).
    pub answer: Value,
}

impl Rejection {
    fn same_title(&self) -> bool {
        self.likeness > Likeness::Similar
    }
}

/// Sets `rejectedBefore` on each item a rejection matches: the reviewer's reason, and the
/// answers to clear to take it back. The closest rejection decides, then the newest. It folds
/// the item (`folds`) when it was of the same finding, or of the same title with no more
/// findings matching now than were rejected then, counting all of them and also only those rated
/// at least as high as the item. The item must also be one that [`may_fold`] and not a possible
/// security problem.
/// `all_rejected` has the items the reviewer rejected under this title, along with every dropped
/// copy: under its own title, or as one the rejected card named. So none folds along with a
/// problem they never answered, or agreed with.
fn mark_rejected(
    lists: &mut [(FindingList, Vec<Value>)],
    mut rejections: Vec<((usize, usize), Rejection)>,
    all_rejected: &HashSet<(usize, usize)>,
) {
    let id = |r: &Rejection| r.answer["id"].to_string();
    let mut closest: HashMap<String, Likeness> = HashMap::new();
    for (_, r) in &rejections {
        let best = closest.entry(id(r)).or_insert(r.likeness);
        *best = r.likeness.max(*best);
    }
    rejections.retain(|(_, r)| closest[&id(r)] == r.likeness);
    // Two checks' copies of one problem match the same rejection.
    let mut seen = HashSet::new();
    rejections.retain(|(at, r)| seen.insert((*at, id(r))));

    let ratings: Vec<Vec<Severity>> = lists
        .iter()
        .map(|(_, items)| items.iter().map(severity_rank).collect())
        .collect();

    for (list_at, (found_in, items)) in lists.iter_mut().enumerate() {
        for (item_at, item) in items.iter_mut().enumerate() {
            let of_item = rejections
                .iter()
                .filter(|(at, _)| *at == (list_at, item_at));
            let mut held: Vec<&Rejection> = of_item.map(|(_, r)| r).collect();
            held.sort_by_key(|r| std::cmp::Reverse((r.likeness, r.answer["at"].as_str())));
            let Some(first) = held.first() else {
                continue;
            };
            let matching = rejections.iter().filter(|(_, r)| id(r) == id(first));
            let matching: Vec<Severity> = matching.map(|((l, i), _)| ratings[*l][*i]).collect();
            // `Severity` orders High first, so less is more severe.
            let as_high = |rated: &Severity| *rated <= ratings[list_at][item_at];
            let now = matching.iter().filter(|rated| as_high(rated)).count();
            let then = first.covers.iter().flatten().filter(|rated| as_high(rated));
            let folds = all_rejected.contains(&(list_at, item_at))
                && first.same_title()
                && matching.len() <= first.covers.len()
                && now <= then.count()
                && item["security"] == false
                && may_fold(item, *found_in);
            // One that is only similar may be about another finding, so it isn't taken back here.
            let same = held.iter().filter(|r| r.same_title());
            let answers = same.map(|r| {
                let part = |key: &str| r.answer[key].clone();
                json!({
                    "runId": part("runId"), "section": part("section"), "kind": part("kind"),
                    "itemKey": part("itemKey"), "item": part("item"),
                })
            });
            let mut before = json!({
                "reason": first.answer["reason"],
                "answers": answers.collect::<Vec<_>>(),
            });
            if folds {
                before["folds"] = true.into();
                item["folded"] = true.into();
            }
            item["rejectedBefore"] = before;
        }
    }
}

/// Whether the reviewer's rejection is what folded `item`.
pub fn is_rejected(item: &Value) -> bool {
    item.get("rejectedBefore")
        .is_some_and(|before| before["folds"] == true)
}

/// Sets `coveredBy` on an unmet claim to the first list holding a finding in
/// the same file with a similar title. A copy dropped as a duplicate counts
/// too, under the list its problem is kept in. The finding must be at least
/// as severe as the claim is drafted (medium for partial, high otherwise) and
/// not a follow-up idea, so skipping the claim's own draft never softens what
/// the reviewer is shown. The second opinion's findings don't count either: they
/// may only add to the report. One a stored answer carries is dropped first, since
/// the finding it named may since have moved or gone.
fn mark_covered_claim(claim: &mut Value, covering: &[(FindingList, &Value)]) {
    if let Some(claim) = claim.as_object_mut() {
        claim.remove("coveredBy");
    }
    if !is_unmet_claim(str_field(claim, "status").unwrap_or_default()) {
        return;
    }
    let Some(path) = str_field(claim, "path").filter(|p| !p.is_empty()) else {
        return;
    };
    let text = str_field(claim, "claim").unwrap_or_default();
    let weight = if str_field(claim, "status") == Some("partial") {
        Severity::Medium
    } else {
        Severity::High
    };
    let covering = covering.iter().find(|(list, f)| {
        !matches!(
            list,
            FindingList::Check(ReportSection::Improvements | ReportSection::SecondOpinion)
        ) && severity_rank(f) <= weight
            && str_field(f, "path") == Some(path)
            && similar_titles(str_field(f, "title").unwrap_or_default(), text)
    });
    if let Some((list, _)) = covering {
        claim["coveredBy"] = list.key().into();
    }
}

/// Something a finding, concern or high-impact change cites.
struct Cited<'a> {
    path: Option<&'a str>,
    line: Option<u64>,
    title: &'a str,
}

/// Removes must-read flags a finding, gap or risk concern already reports, by the
/// same rule [`dedupe_findings`] uses, so one problem isn't shown twice on the
/// same or a nearby line, then keeps the first [`MAX_MUST_READ_FLAGS`]. The
/// finding or concern is kept, since it carries a detail.
fn drop_covered_flags(must_read: &Value, cited: &[Cited<'_>], audit: &mut ReportAudit) -> Value {
    let Some(entries) = must_read.as_array() else {
        return Value::Array(Vec::new());
    };
    let entries = entries
        .iter()
        .map(|entry| {
            let Some(flags) = entry.get("flags").and_then(Value::as_array) else {
                return entry.clone();
            };
            let path = str_field(entry, "path").unwrap_or_default();
            let kept: Vec<Value> = flags
                .iter()
                .filter(|flag| {
                    let Some(line) = line_field(flag) else {
                        return true;
                    };
                    let note = str_field(flag, "note").unwrap_or_default();
                    let covered = cited.iter().any(|c| {
                        c.path == Some(path)
                            && c.line.is_some_and(|l| l.abs_diff(line) <= NEARBY_LINES)
                            && similar_titles(c.title, note)
                    });
                    if covered {
                        audit.dropped_flags.push(DroppedFlag {
                            path: path.to_string(),
                            line,
                            note: note.to_string(),
                        });
                    }
                    !covered
                })
                .take(MAX_MUST_READ_FLAGS)
                .cloned()
                .collect();
            let mut entry = entry.clone();
            entry["flags"] = Value::Array(kept);
            entry
        })
        .collect();
    Value::Array(entries)
}

/// Shows each problem once across sections: a problem two sections reported
/// stays in one ([`dedupe_findings`]), and a must-read flag a finding, gap or
/// risk concern already reports is dropped. Keeps only the report's sections,
/// in report order. What it takes out goes into `audit`.
pub fn cross_check(report: &Report, audit: &mut ReportAudit) -> Report {
    let mut deduped = dedupe_findings(report, audit);
    let mut out = Report::new();
    if let Some(summary) = report.get("summary").filter(|s| !s.is_null()) {
        let empty = Vec::new();
        let risk = deduped.get("risk");
        let concerns = risk
            .and_then(|r| r.get("concerns"))
            .and_then(Value::as_array)
            .unwrap_or(&empty);
        let gaps = deduped
            .get("claims")
            .and_then(|c| c.get("gaps"))
            .and_then(Value::as_array)
            .unwrap_or(&empty);
        let changes = risk
            .and_then(|r| r.get("impact"))
            .and_then(|i| i.get("changes"))
            .and_then(Value::as_array)
            .unwrap_or(&empty);
        let high_changes = changes.iter().filter(|c| {
            c.get("band")
                .and_then(Value::as_u64)
                .is_some_and(|b| b >= u64::from(ATTENTION_BAND))
        });
        let findings = CHECK_SECTIONS.iter().flat_map(|s| {
            deduped
                .get(s.as_str())
                .and_then(|c| c.get("findings"))
                .and_then(Value::as_array)
                .unwrap_or(&empty)
        });
        let cited: Vec<Cited<'_>> = concerns
            .iter()
            .chain(gaps)
            .chain(high_changes)
            .chain(findings)
            // A disproved one is out of view, so the flag is what is left to read. One the
            // reviewer rejected takes its flag along: they have read it.
            .filter(|c| !is_folded(c) || is_rejected(c))
            .map(|c| Cited {
                path: str_field(c, "path"),
                line: line_field(c),
                title: str_field(c, "title").unwrap_or_default(),
            })
            .collect();
        let must_read = report.get("mustRead").unwrap_or(&Value::Null);
        out.insert("summary".into(), summary.clone());
        out.insert(
            "mustRead".into(),
            drop_covered_flags(must_read, &cited, audit),
        );
    }
    // Taken out of `deduped`, so the extend below adds only the checks, after them.
    for key in ["changeMap", "claims", "risk"] {
        let value = deduped
            .remove(key)
            .or_else(|| report.get(key).filter(|v| !v.is_null()).cloned());
        if let Some(value) = value {
            out.insert(key.into(), value);
        }
    }
    out.extend(deduped);
    for key in ["approach", "flow"] {
        if let Some(value) = report.get(key).filter(|v| !v.is_null()) {
            out.insert(key.into(), value.clone());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// One section's answer
// ---------------------------------------------------------------------------

const LEVEL_FOR_BAND: [RiskLevel; 5] = [
    RiskLevel::Low,
    RiskLevel::Low,
    RiskLevel::Medium,
    RiskLevel::High,
    RiskLevel::High,
];

fn level_for_band(band: ImpactBand) -> RiskLevel {
    LEVEL_FOR_BAND[usize::from(band.clamp(1, 5)) - 1]
}

/// Shown for a high change the agent gave nothing to check on, so the reader still has a prompt.
pub const MISSING_CHECK: &str = "No check given: read this change.";

#[derive(Clone)]
struct Indexed {
    change: ClassifiedChange,
    index: usize,
}

impl crate::features::verify::impact::Classified for Indexed {
    fn change(&self) -> &ClassifiedChange {
        &self.change
    }
}

fn classified(change: &Change, evidence: Evidence) -> ClassifiedChange {
    ClassifiedChange {
        kind: change.kind,
        reach: change.reach,
        evidence,
        sensitive: Some(change.sensitive),
        internal: Some(change.internal),
        count: Some(change.count as i64),
    }
}

/// The agent classifies the changes and `score_impact` scores them. The level
/// is the stricter of the band's and the agent's own, which also covers what
/// the band can't see: a failing CI check, or a group whose agent failed and
/// listed nothing. Unlike `/verify-pr`'s report, nothing here checks a
/// `proven` claim against coverage, so the band is for the reader and must not
/// decide a merge as it stands.
fn risk_report(mut risk: RiskInput) -> Value {
    risk.concerns.sort_by_key(|c| (c.no_line, c.severity));
    let indexed = |evidence: Option<Evidence>| -> Vec<Indexed> {
        risk.changes
            .iter()
            .enumerate()
            .map(|(index, c)| Indexed {
                change: classified(c, evidence.unwrap_or(c.evidence)),
                index,
            })
            .collect()
    };
    let mut out = json!({
        "level": risk.level,
        "clientImpact": risk.client_impact,
        "mitigations": risk.mitigations,
        "concerns": risk.concerns,
    });
    let Some(impact) = score_impact(&indexed(None)) else {
        return out;
    };
    // The band the PR would score if none of its changes were proven: the risk
    // before its tests count. Next to the band, it shows how much the tests take off.
    let potential = score_impact(&indexed(Some(Evidence::Unproven))).map(|i| i.band);
    let changes: Vec<Value> = impact
        .changes
        .iter()
        .map(|Scored { item, band }| {
            let mut change = risk.changes[item.index].clone();
            if *band >= ATTENTION_BAND && change.check.is_empty() {
                change.check = MISSING_CHECK.into();
            }
            let mut value = to_value(change);
            value["band"] = json!(band);
            value
        })
        .collect();
    let counts: Map<String, Value> = crate::features::verify::impact::CHANGE_KINDS
        .iter()
        .zip(impact.counts)
        .map(|(kind, n)| (to_value(kind).as_str().unwrap_or_default().into(), n.into()))
        .collect();
    // Attention isn't stored: it is the changes at or above a band, which the view filters for.
    let mut score = json!({
        "band": impact.band,
        "highestChangeBand": impact.highest_change_band,
        "load": impact.load,
        "raisedByVolume": impact.raised_by_volume,
        "counts": counts,
        "changes": changes,
    });
    if let Some(potential) = potential {
        score["potentialBand"] = json!(potential);
    }
    out["level"] = to_value(risk.level.max(level_for_band(impact.band)));
    out["impact"] = score;
    out
}

/// The change map: what the PR is for, and its changes grouped into themes a
/// reviewer can take one at a time, core first and riskiest first within each.
/// Only changed paths are kept. A file can sit under two themes, since an
/// outlier is often a few lines in a file the core also changes, and any
/// changed file no theme names is listed in `unmapped`, so a reader can see
/// what the map leaves out.
fn change_map_report(input: ChangeMapInput, limits: &ReportLimits) -> Value {
    let mut mapped: HashSet<String> = HashSet::new();
    let mut themes: Vec<Theme> = input
        .themes
        .into_iter()
        .filter_map(|mut theme| {
            let mut seen = HashSet::new();
            theme.files = theme
                .files
                .into_iter()
                .map(|f| ThemeFile {
                    path: limits.repo_path(&f.path),
                    ..f
                })
                .filter(|f| {
                    let key = (f.path.clone(), f.lines.map(|l| (l.start, l.end)));
                    limits.changed_paths.contains(&f.path) && seen.insert(key)
                })
                .collect();
            if theme.files.is_empty() {
                return None;
            }
            mapped.extend(theme.files.iter().map(|f| f.path.clone()));
            // A question on any other theme isn't one to put to the author; an
            // outlier without one still gets one, so it can be asked about.
            if theme.cohesion != Cohesion::Outlier {
                theme.question.clear();
            } else if theme.question.is_empty() {
                theme.question = format!("Why is \"{}\" part of this PR?", theme.title);
            }
            for proof in &mut theme.proofs {
                if let Some(path) = &proof.path {
                    proof.path = Some(limits.repo_path(path));
                }
            }
            Some(theme)
        })
        .collect();
    themes.sort_by_key(|t| (t.cohesion, t.risk));
    let unmapped: Vec<&String> = limits
        .changed_paths
        .iter()
        .filter(|p| !mapped.contains(*p))
        .collect();
    json!({ "intent": input.intent, "themes": themes, "unmapped": unmapped })
}

/// The claim ledger, already settled by the server; `gaps` is unfinished work
/// the claims don't cover.
fn claims_report(input: ClaimsInput) -> Value {
    json!({
        "items": input.items,
        "gaps": input.gaps,
        "unclaimed": input.unclaimed,
        "claimsNotMatched": input.claims_not_matched,
        "blindNotes": input.blind_notes,
    })
}

/// `reason` up to the end of its first question, so a must-read asks one
/// thing. A `?` inside a code span isn't the end of one.
fn first_question(reason: &str) -> String {
    let end = reason.match_indices('?').map(|(i, _)| i + 1).find(|end| {
        let (before, rest) = reason.split_at(*end);
        let in_code = before.matches('`').count() % 2 == 1;
        !in_code && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    });
    end.map_or(reason, |end| &reason[..end]).to_string()
}

fn must_read_report(
    entries: Vec<MustRead>,
    limits: &ReportLimits,
    audit: &mut ReportAudit,
) -> Value {
    let mut seen = HashSet::new();
    let kept: Vec<MustRead> = entries
        .into_iter()
        .map(|e| MustRead {
            path: limits.repo_path(&e.path),
            reason: first_question(&e.reason),
            ..e
        })
        .filter(|e| {
            if !limits.changed_paths.contains(&e.path) {
                audit.dropped_must_reads.push(e.path.clone());
                return false;
            }
            seen.insert(e.path.clone())
        })
        .take(limits.must_read_max)
        .collect();
    to_value(kept)
}

/// The flow as the report keeps it, its `graph` not yet checked against the diff (see
/// [`mark_changed_steps`]) and left out when there was no flow to draw. An arrow to or from a step
/// the answer doesn't list is dropped, since the graph would add a step of that name.
fn flow_report(answer: FlowAnswer, limits: &ReportLimits) -> Value {
    let line = |n: Option<u64>| n.and_then(|n| i64::try_from(n).ok());
    let nodes: Vec<GraphNode> = answer
        .nodes
        .into_iter()
        .filter(|step| !step.id.is_empty())
        .map(|step| GraphNode {
            file: step.file.map(|file| limits.repo_path(&file)),
            line: line(step.line),
            end_line: line(step.end_line),
            ..GraphNode::new(step.id, step.kind)
        })
        .collect();
    let listed = |id: &String| nodes.iter().any(|node| node.id == *id);
    let edges = answer
        .edges
        .into_iter()
        .filter(|link| listed(&link.from) && listed(&link.to))
        .map(|link| GraphEdge::new(link.from, link.to, link.kind))
        .collect();
    // Older reports hold a Mermaid drawing in `mermaid`, and the Mac app needs the field to be there.
    let mut flow =
        json!({ "title": answer.title, "explanation": answer.explanation, "mermaid": "" });
    if !nodes.is_empty() {
        flow["graph"] = to_value(GraphSnapshot { nodes, edges });
    }
    flow
}

/// Marks the steps of a report's flow that the diff changes, from the lines it changes by path.
/// A step in one of `partial_diffs`, the files whose diff is missing or cut short, is left
/// unmarked unless it is on a line known to change, so it doesn't read as unchanged.
pub fn mark_changed_steps(
    flow: &mut Value,
    changed_lines: &HashMap<String, Vec<LineRange>>,
    partial_diffs: &HashSet<String>,
) -> Result<(), String> {
    if let Some(graph) = flow.get("graph") {
        let graph: GraphSnapshot = parse("flow", graph)?;
        let mut graph = CodeGraph::from(graph).snapshot(changed_lines);
        for step in &mut graph.nodes {
            let partial = step
                .file
                .as_ref()
                .is_some_and(|f| partial_diffs.contains(f));
            if partial && step.changed == Some(false) {
                step.changed = None;
            }
        }
        flow["graph"] = to_value(graph);
    }
    Ok(())
}

/// One section's field (or, for the summary, the summary and its must-reads)
/// as the report keeps it.
fn section_fields(
    section: ReportSection,
    answer: &Value,
    limits: &ReportLimits,
    audit: &mut ReportAudit,
) -> Result<Vec<(&'static str, Value)>, String> {
    use ReportSection as S;
    let name = section.as_str();
    if section == S::Summary {
        let summary: String = parse("summary", answer.get("summary").unwrap_or(&Value::Null))?;
        let must_read: Vec<MustRead> = parse_list::<MustRead, MAX_MUST_READ>(
            "mustRead",
            answer.get("mustRead").unwrap_or(&Value::Null),
        )?;
        return Ok(vec![
            ("summary", clip_words(&summary, limits.summary_words).into()),
            ("mustRead", must_read_report(must_read, limits, audit)),
        ]);
    }
    let Some(value) = answer.get(name).filter(|v| !v.is_null()) else {
        return Err(format!("{name}: missing"));
    };
    let mut field = match section {
        S::Summary => unreachable!("handled above"),
        S::ChangeMap => change_map_report(parse(name, value)?, limits),
        S::Claims => claims_report(parse(name, value)?),
        S::Risk => risk_report(parse(name, value)?),
        S::RepoVerify => to_value(parse::<RepoCheckAnswer>(name, value)?),
        S::PlaybookVerify => to_value(parse::<InstructedCheckAnswer>(name, value)?),
        S::SecondOpinion => to_value(parse::<SecondOpinionAnswer>(name, value)?),
        S::Approach => to_value(parse::<Approach>(name, value)?),
        S::Flow => flow_report(parse(name, value)?, limits),
        S::Malice
        | S::Security
        | S::Rollout
        | S::ExternalServices
        | S::Bugs
        | S::Tests
        | S::Performance
        | S::Complexity
        | S::Comments
        | S::Observability
        | S::Quality
        | S::Improvements => to_value(parse::<CheckAnswer>(name, value)?),
    };
    if let Some(items) = findings_key(section)
        .and_then(|key| field.get_mut(key))
        .and_then(Value::as_array_mut)
    {
        *items = ranked_and_cut(std::mem::take(items), section, MAX_FINDINGS);
    }
    Ok(vec![(name, field)])
}

fn parse_list<T: DeserializeOwned, const N: usize>(
    name: &str,
    value: &Value,
) -> Result<Vec<T>, String> {
    let mut items: Vec<T> = parse(name, value)?;
    items.truncate(N);
    Ok(items)
}

fn relative_path(item: &mut Value, limits: &ReportLimits) {
    if let Some(path) = str_field(item, "path").filter(|p| !p.is_empty()) {
        item["path"] = limits.repo_path(path).into();
    }
}

fn relative_paths(list: Option<&mut Value>, limits: &ReportLimits) {
    if let Some(items) = list.and_then(Value::as_array_mut) {
        for item in items {
            relative_path(item, limits);
        }
    }
}

/// Paths an agent cites under the checkout, as the repo knows them. Agents
/// sometimes cite the absolute path Read showed them, which would match no
/// other check's finding.
fn relative_report_paths(report: &mut Report, limits: &ReportLimits) {
    for section in CHECK_SECTIONS {
        relative_paths(
            report
                .get_mut(section.as_str())
                .and_then(|c| c.get_mut("findings")),
            limits,
        );
    }
    if let Some(second) = report.get_mut(ReportSection::SecondOpinion.as_str()) {
        relative_paths(second.get_mut("verdicts"), limits);
    }
    if let Some(claims) = report.get_mut("claims") {
        relative_paths(claims.get_mut("items"), limits);
        relative_paths(claims.get_mut("gaps"), limits);
    }
    if let Some(risk) = report.get_mut("risk") {
        relative_paths(risk.get_mut("concerns"), limits);
        relative_paths(risk.get_mut("mitigations"), limits);
        if let Some(changes) = risk
            .get_mut("impact")
            .and_then(|i| i.get_mut("changes"))
            .and_then(Value::as_array_mut)
        {
            for change in changes {
                relative_path(change, limits);
                if let Some(proof) = change.get_mut("proof") {
                    relative_path(proof, limits);
                }
            }
        }
    }
    if let Some(approach) = report.get_mut("approach") {
        relative_path(approach, limits);
    }
}

/// A run's whole answer as the report keeps it: each asked-for section held to
/// the PR's limits, any other section dropped unread, so a malformed extra
/// can't fail the run, and each problem shown once. Errs when an asked-for
/// section is missing or doesn't fit its shape. What it takes out goes into
/// `audit`.
pub fn parse_report(
    answer: &Value,
    limits: &ReportLimits,
    audit: &mut ReportAudit,
) -> Result<Report, String> {
    if !answer.is_object() {
        return Err("the answer is not an object".into());
    }
    let mut report = Report::new();
    for section in &limits.sections {
        for (key, value) in section_fields(*section, answer, limits, audit)? {
            report.insert(key.into(), value);
        }
    }
    relative_report_paths(&mut report, limits);
    Ok(cross_check(&report, audit))
}

/// Checks one part's answer: its agent's JSON object, which is the section's
/// field (both `summary` and `mustRead` for the summary). The approach agent
/// may not answer `unrated`.
pub fn check_section_answer(section: ReportSection, answer: &Value) -> Result<(), String> {
    use ReportSection as S;
    let name = section.as_str();
    match section {
        S::Summary => parse::<SummaryInput>(name, answer).map(drop),
        S::ChangeMap => parse::<ChangeMapInput>(name, answer).map(drop),
        S::Claims => parse::<MatcherAnswer>(name, answer).map(drop),
        S::Risk => parse::<RiskInput>(name, answer).map(drop),
        S::RepoVerify => parse::<RepoCheckAnswer>(name, answer).map(drop),
        S::PlaybookVerify => parse::<InstructedCheckAnswer>(name, answer).map(drop),
        S::SecondOpinion => parse::<SecondOpinionAnswer>(name, answer).map(drop),
        S::Approach => parse::<ApproachAnswer>(name, answer).map(drop),
        S::Flow => parse::<FlowAnswer>(name, answer).map(drop),
        S::Malice
        | S::Security
        | S::Rollout
        | S::ExternalServices
        | S::Bugs
        | S::Tests
        | S::Performance
        | S::Complexity
        | S::Comments
        | S::Observability
        | S::Quality
        | S::Improvements => parse::<CheckAnswer>(name, answer).map(drop),
    }
}

fn schema_of<T: schemars::JsonSchema>() -> Value {
    let mut schema = yarvis_llm::schema::input_schema::<T>();
    if let Some(root) = schema.as_object_mut() {
        root.remove("$schema");
    }
    schema
}

fn summary_schemas(summary_words: usize) -> [(&'static str, Value); 2] {
    let must_read = schema_of::<SummaryInput>()["properties"]["mustRead"].clone();
    [
        (
            "summary",
            json!({ "type": "string", "description": format!("At most {summary_words} words.") }),
        ),
        ("mustRead", must_read),
    ]
}

/// Asks for the fields `wanted` names, given each object's properties, wherever
/// in `schema` it is. The answer still parses without them.
fn require(schema: &mut Value, wanted: &dyn Fn(&Map<String, Value>) -> Vec<String>) {
    match schema {
        Value::Array(items) => items.iter_mut().for_each(|item| require(item, wanted)),
        Value::Object(object) => {
            let properties = object.get("properties").and_then(Value::as_object);
            let wanted_here = properties.map(wanted).unwrap_or_default();
            if let Some(required) = object.get_mut("required").and_then(Value::as_array_mut) {
                for key in wanted_here {
                    if !required.iter().any(|r| *r == key) {
                        required.push(key.into());
                    }
                }
            }
            let inside = object.values_mut();
            inside.for_each(|value| require(value, wanted));
        }
        _ => {}
    }
}

/// The schema an agent answers `T` in, every field asked for. The answer still
/// parses without the ones that may be missing.
pub(super) fn answer_schema<T: schemars::JsonSchema>() -> Value {
    let mut schema = schema_of::<T>();
    require(&mut schema, &|properties| {
        properties.keys().cloned().collect()
    });
    schema
}

/// Asks for every part of a citation, so a finding that lacks one is asked for
/// again rather than failing the run.
fn require_citations(schema: &mut Value) {
    require(schema, &|properties| {
        let parts: &[&str] = match properties.get("quote") {
            Some(_) => &["fix", "path", "line", "quote", "security"],
            None => &[],
        };
        let asked = parts.iter().filter(|part| properties.contains_key(**part));
        asked.map(|part| part.to_string()).collect()
    });
}

/// A section's field schema, for every section but the summary.
fn field_schema(section: ReportSection) -> Value {
    let mut schema = plain_field_schema(section);
    require_citations(&mut schema);
    schema
}

fn plain_field_schema(section: ReportSection) -> Value {
    use ReportSection as S;
    match section {
        S::Summary => unreachable!("the summary is two fields"),
        S::ChangeMap => schema_of::<ChangeMapInput>(),
        S::Claims => schema_of::<ClaimsInput>(),
        S::Risk => schema_of::<RiskInput>(),
        S::RepoVerify => schema_of::<RepoCheckAnswer>(),
        S::PlaybookVerify => schema_of::<InstructedCheckAnswer>(),
        S::SecondOpinion => schema_of::<SecondOpinionAnswer>(),
        S::Approach => schema_of::<Approach>(),
        S::Flow => answer_schema::<FlowAnswer>(),
        _ => schema_of::<CheckAnswer>(),
    }
}

/// The JSON schema one part of a section's run answers in, as Claude Code is
/// handed it.
pub fn section_answer_schema(section: ReportSection, limits: &ReportLimits) -> Value {
    match section {
        ReportSection::Summary => object_schema(summary_schemas(limits.summary_words).into()),
        ReportSection::Approach => schema_of::<ApproachAnswer>(),
        ReportSection::Claims => answer_schema::<MatcherAnswer>(),
        _ => field_schema(section),
    }
}

fn object_schema(fields: Vec<(&'static str, Value)>) -> Value {
    let required: Vec<&str> = fields.iter().map(|(k, _)| *k).collect();
    let properties: Map<String, Value> = fields.into_iter().map(|(k, v)| (k.into(), v)).collect();
    json!({ "type": "object", "properties": properties, "required": required })
}

/// The report's schema for one PR: only the asked-for sections, all required.
/// Built per run because its bounds come from the PR: the summary's word cap
/// from the diff size, and its sections from what the reviewer picked.
pub fn report_schema(limits: &ReportLimits) -> Value {
    let mut fields = Vec::new();
    for section in &limits.sections {
        if *section == ReportSection::Summary {
            fields.extend(summary_schemas(limits.summary_words));
        } else {
            fields.push((section.as_str(), field_schema(*section)));
        }
    }
    object_schema(fields)
}

// ---------------------------------------------------------------------------
// A section's parts put together
// ---------------------------------------------------------------------------

/// Where a check's stored answer lists the changed files it was given and
/// never finished reading. The server's own count, beside `coverage`.
pub const UNREAD_KEY: &str = "unread";

pub const CHECK_FAILED_TITLE: &str = "Check did not complete";
pub const CHECK_FAILED_DETAIL: &str =
    "This check failed to produce an answer; review this area by hand.";

/// What a reading group's process answers when it fails twice while other
/// groups answered: a finding (for risk, a concern at medium) saying the check
/// didn't complete, which the merge always keeps. A section run as one process
/// has no fallback: its run fails instead, and the section keeps its last good
/// result.
pub fn check_fallback() -> Value {
    json!({
        "status": "issues",
        "findings": [{ "title": CHECK_FAILED_TITLE, "detail": CHECK_FAILED_DETAIL, "severity": "low" }],
    })
}

pub fn risk_fallback() -> Value {
    json!({
        "level": "medium",
        "clientImpact": "",
        "mitigations": [],
        "concerns": [{ "title": CHECK_FAILED_TITLE, "detail": CHECK_FAILED_DETAIL }],
        "changes": [],
    })
}

/// The repo check with the commands it asked for: each failed one is a
/// medium finding of the server's own.
pub fn with_command_results(
    check: &mut Map<String, Value>,
    results: &[crate::features::review_workspaces::repo_commands::RepoCommandResult],
) {
    use crate::features::review_workspaces::repo_commands::command_failures;
    let mut findings: Vec<Value> = list(&Value::Object(check.clone()), "findings").to_vec();
    findings.extend(
        command_failures(results)
            .into_iter()
            .map(|f| json!({ "title": f.title, "detail": f.detail, "severity": "medium" })),
    );
    findings.sort_by_key(rank);
    check.insert("commands".into(), json!(results));
    let status = check_status(check, &findings);
    check.insert("status".into(), status.into());
    check.insert("findings".into(), Value::Array(findings));
}

/// A finding's or concern's severity rank; one that gives none counts as medium, as the schema reads it.
pub(super) fn severity_rank(item: &Value) -> Severity {
    str_field(item, "severity")
        .and_then(Severity::parse)
        .unwrap_or(Severity::Medium)
}

fn no_line(item: &Value) -> bool {
    item.get("noLine").and_then(Value::as_bool).unwrap_or(false)
}

/// Findings that cite a line first, then by severity: one that doesn't can't
/// be checked or commented on, however severe it says it is.
fn rank(item: &Value) -> (bool, Severity) {
    (no_line(item), severity_rank(item))
}

/// Whether `item` stays past the limit: a severe, security or
/// malicious-intent finding is never left out for want of room.
fn always_kept(section: ReportSection, item: &Value) -> bool {
    severity_rank(item) == Severity::High
        || matches!(section, ReportSection::Malice | ReportSection::Security)
}

/// The field of a section's answer that lists its findings, or `None` for a section with none.
pub fn findings_key(section: ReportSection) -> Option<&'static str> {
    match section {
        ReportSection::Claims => Some("gaps"),
        ReportSection::Risk => Some("concerns"),
        s if CHECK_SECTIONS.contains(&s) => Some("findings"),
        _ => None,
    }
}

pub(in crate::features::review_workspaces) fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The answered groups, and the first fallback's first item (a finding or a
/// concern) to keep for every group that fell back.
fn split_fallbacks<'a>(
    answers: &'a [Value],
    fell_back: &[bool],
    key: &str,
) -> (Vec<&'a Value>, Vec<Value>) {
    let failed = |i: usize| fell_back.get(i).copied().unwrap_or(false);
    let answered = answers
        .iter()
        .enumerate()
        .filter(|(i, _)| !failed(*i))
        .map(|(_, a)| a)
        .collect();
    let gap = answers
        .iter()
        .enumerate()
        .find(|(i, _)| failed(*i))
        .and_then(|(_, a)| list(a, key).first().cloned())
        .into_iter()
        .collect();
    (answered, gap)
}

/// Whether two items are about the same thing in the same file, wherever in it. For what the
/// reviewer agreed with, since a later commit moves its line.
pub fn alike(a: &Value, b: &Value) -> bool {
    let title = |v| str_field(v, "title").unwrap_or_default().to_string();
    let (x, y) = (title(a), title(b));
    str_field(a, "path") == str_field(b, "path") && (x == y || similar_titles(&x, &y))
}

/// How closely an item matches one the reviewer answered, closest last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Likeness {
    /// Its title is about the same thing.
    Similar,
    SameTitle,
    /// The very finding they answered, in the run they answered it on.
    SameFinding,
}

/// Whether two items in the same file have one title, but for its case, quoting and spacing.
pub fn same_title(a: &Value, b: &Value) -> bool {
    let plain = |v| {
        let title = str_field(v, "title").unwrap_or_default().to_lowercase();
        let title = title.replace(['`', '"', '\''], "");
        let words: Vec<&str> = title.split_whitespace().collect();
        words.join(" ").trim_end_matches('.').to_string()
    };
    str_field(a, "path") == str_field(b, "path") && plain(a) == plain(b)
}

/// How closely `item` matches what the reviewer `answered`. Lines count only against what was
/// on the page then: within `same_run` they tell findings of one title apart, and one from
/// another check that was `beside` it has to be a copy of it. A later commit moves them.
pub fn likeness(item: &Value, answered: &Value, same_run: bool, beside: bool) -> Option<Likeness> {
    let titled = same_title(item, answered);
    if same_run {
        return (titled && line_field(item) == line_field(answered))
            .then_some(Likeness::SameFinding);
    }
    if beside && !same_item(item, answered) {
        return None;
    }
    if titled {
        Some(Likeness::SameTitle)
    } else {
        alike(item, answered).then_some(Likeness::Similar)
    }
}

/// Whether two answers report the same thing: the same place, or neither with
/// one, under titles about the same thing.
pub fn same_item(a: &Value, b: &Value) -> bool {
    let near = match (placed(a), placed(b)) {
        (Some((x, i)), Some((y, j))) => x == y && i.abs_diff(j) <= NEARBY_LINES,
        (None, None) => str_field(a, "path") == str_field(b, "path"),
        _ => false,
    };
    let (x, y) = (
        str_field(a, "title").unwrap_or_default(),
        str_field(b, "title").unwrap_or_default(),
    );
    // A title of a word or two is too short to be similar even to itself.
    near && ((!x.is_empty() && x == y) || similar_titles(x, y))
}

/// Every answer's items under `key`, each problem once. A follow-up pass over
/// what its group left unread can report again what the first pass saw. The
/// earlier copy's place in the list goes to whichever is more severe, which stays
/// a possible security problem when either was, and an answer's own items are never
/// compared with each other.
fn distinct_items<'a>(answers: impl Iterator<Item = &'a Value>, key: &str) -> Vec<Value> {
    let mut kept: Vec<Value> = Vec::new();
    for answer in answers {
        let earlier = kept.len();
        for item in list(answer, key) {
            let Some(i) = kept[..earlier].iter().position(|k| same_item(k, item)) else {
                kept.push(item.clone());
                continue;
            };
            let harmless = kept[i]["security"] == false && item["security"] == false;
            if severity_rank(item) < severity_rank(&kept[i]) {
                kept[i] = item.clone();
            }
            if !harmless && kept[i]["security"] == false {
                kept[i]["security"] = true.into();
            }
        }
    }
    kept
}

/// Ranked ([`rank`]), the given order breaking ties, and cut to `room` but for what is [`always_kept`].
fn ranked_and_cut(mut items: Vec<Value>, section: ReportSection, room: usize) -> Vec<Value> {
    items.sort_by_key(rank);
    items
        .into_iter()
        .enumerate()
        .filter(|(i, item)| *i < room || always_kept(section, item))
        .map(|(_, item)| item)
        .collect()
}

fn level_of(answer: &Value) -> RiskLevel {
    str_field(answer, "level")
        .and_then(RiskLevel::parse)
        .unwrap_or(RiskLevel::Low)
}

/// The first answer with the highest level, as a reduce keeping the earlier one on a tie would.
fn highest<'a>(answers: &[&'a Value]) -> &'a Value {
    answers
        .iter()
        .copied()
        .fold(None::<&Value>, |best, a| match best {
            Some(b) if level_of(a) <= level_of(b) => Some(b),
            _ => Some(a),
        })
        .expect("at least one answer")
}

/// Risk across groups: the highest level any group gave, a fallen-back group's
/// medium included; the client impact of the highest answered group; the first
/// [`MAX_MITIGATIONS`] mitigations; the first [`MAX_FINDINGS`] concerns by
/// [`rank`] and any [`always_kept`], the highest answered group's first within a severity, keeping the "did not
/// complete" one when a group fell back; and every answered group's changes,
/// since the impact score is over the whole list.
fn combine_risk(answers: &[Value], fell_back: &[bool]) -> Value {
    let (answered, gap) = split_fallbacks(answers, fell_back, "concerns");
    // The fan-out run fails when every group failed, so one answered; this keeps
    // the merge total anyway.
    let real: Vec<&Value> = if answered.is_empty() {
        answers.iter().collect()
    } else {
        answered
    };
    let all: Vec<&Value> = answers.iter().collect();
    let top = highest(&real);
    let top_first =
        std::iter::once(top).chain(real.iter().copied().filter(|a| !std::ptr::eq(*a, top)));
    let mut concerns = ranked_and_cut(
        distinct_items(top_first, "concerns"),
        ReportSection::Risk,
        MAX_FINDINGS - gap.len(),
    );
    concerns.extend(gap);
    let mitigations: Vec<Value> = real
        .iter()
        .flat_map(|a| list(a, "mitigations"))
        .take(MAX_MITIGATIONS)
        .cloned()
        .collect();
    let changes = distinct_items(real.iter().copied(), "changes");
    json!({
        "level": highest(&all)["level"],
        "clientImpact": top["clientImpact"],
        "mitigations": mitigations,
        "concerns": concerns,
        "changes": changes,
    })
}

/// The sections that run one process per reading group; the rest run one for
/// the whole PR. A repo or playbook check follows its instructions over the
/// whole change, and the second opinion judges findings from all of it, so
/// they aren't split.
pub fn is_grouped(section: ReportSection) -> bool {
    section == ReportSection::Risk
        || (CHECK_SECTIONS.contains(&section)
            && section != ReportSection::SecondOpinion
            && !section.is_repo_section())
}

/// Puts a section's answers, one per reading group in group order, together
/// into the report's fields for that section, without rewording anything.
/// `fell_back[i]` marks a group whose answer is its fallback.
///
/// - A check: every answered group's findings, most severe first (in group
///   order within a severity) and ones citing no line last, the
///   [`MAX_FINDINGS`] first kept (see [`always_kept`]), with
///   one "did not complete" finding kept whatever its severity when a group
///   fell back, so the gap can't be crowded out.
/// - Risk: see [`combine_risk`].
///
/// A section that runs once just has its answer moved into place. Duplicates
/// across sections and length limits are handled by [`parse_report`].
pub fn combine_section_answers(
    section: ReportSection,
    answers: &[Value],
    fell_back: &[bool],
) -> Value {
    let first = answers.first().cloned().unwrap_or(Value::Null);
    if section == ReportSection::Summary {
        return first;
    }
    let name = section.as_str();
    if section == ReportSection::Risk {
        return json!({ name: combine_risk(answers, fell_back) });
    }
    if !is_grouped(section) {
        return json!({ name: first });
    }
    let (answered, gap) = split_fallbacks(answers, fell_back, "findings");
    let mut findings = ranked_and_cut(
        distinct_items(answered.iter().copied(), "findings"),
        section,
        MAX_FINDINGS - gap.len(),
    );
    findings.extend(gap);
    json!({ name: { "status": status_for(&findings), "findings": findings } })
}

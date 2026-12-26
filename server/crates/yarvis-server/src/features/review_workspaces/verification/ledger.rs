//! The claim ledger, which fills the report's claims section. One agent lists
//! what the PR says it does, without the code. Others work out what the code
//! does, without what the PR says. A last one matches the two lists and checks
//! each claim against the code. The server gives every claim and behaviour an
//! id, keeps the first two agents' words as they wrote them, and works out
//! itself which behaviours no claim accounts for.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use schemars::JsonSchema;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::ReportSection;
use super::answer::{
    Behaviour, Claim, ClaimStatus, ListedClaim, ListerAnswer, MAX_BEHAVIOURS, MAX_CLAIMS,
    MatchedClaim, MatcherAnswer, Place, ProofTest, ReaderAnswer, SeenBehaviour, Support,
};
use super::citations::Citations;
use super::material::{VerificationInput, build_verification_material};
use super::report::{ReportAudit, list, require, schema_of};
use crate::features::agent_runs::service::{OutputSpec, PartOwn, RunPart, spotlight};
use crate::features::review_workspaces::agent_context::plural;
use crate::features::review_workspaces::blind_copy::{COPY, blind_sources, copy_checkout};
use crate::features::review_workspaces::coverage::{Where, unread_items};
use crate::features::review_workspaces::patch_files::{
    GroupItem, PatchIndexEntry, PatchSource, ReadingGroup, WriteOptions, write_patch_files,
};
use yarvis_agent_cli::stream_json::FileRead;

/// Where the claims and behaviours to match are written, in the run's context folder.
pub const LEDGER_FILE: &str = "ledger.md";

const LISTER: &str = "yarvis-review:claims-lister";
pub const READER: &str = "yarvis-review:behaviour-reader";

/// Most file names one note gives.
const MAX_NAMED: usize = 3;

/// The schema an agent answers `T` in, every field asked for. The answer still
/// parses without the ones that may be missing.
pub fn answer_schema<T: JsonSchema>() -> Value {
    let mut schema = schema_of::<T>();
    require(&mut schema, &|properties| {
        properties.keys().cloned().collect()
    });
    schema
}

/// What the first two agents found, each item under its id.
struct Listed {
    claims: Vec<(String, ListedClaim)>,
    behaviours: Vec<(String, SeenBehaviour)>,
    /// Claims past the most that are checked.
    claims_left_out: usize,
    /// Behaviours past the most one answer may list.
    behaviours_left_out: usize,
    /// Behaviours in a file nobody has.
    unplaced: Vec<String>,
}

/// One ledger run's folders and what its agents are checked against. The
/// folders go when it is dropped, if [`Ledger::remove`] hasn't removed them.
pub struct Ledger {
    dir: Mutex<Option<TempDir>>,
    root: PathBuf,
    /// The blind readers' patches and reading groups.
    pub index: Vec<PatchIndexEntry>,
    pub groups: Vec<ReadingGroup>,
    /// The blind readers' task, before its GROUP line.
    pub task: String,
    not_blanked: Arc<Mutex<BTreeSet<String>>>,
    /// The matcher's citations, looked up in the real checkout.
    real: Arc<Citations>,
    blind: Citations,
}

impl Ledger {
    /// Writes each agent's folder: the lister's holds only `story` (`pr.md`),
    /// and the blind readers' nothing that came from it.
    pub async fn prepare(
        root: &Path,
        worktree: &Path,
        sources: Vec<PatchSource>,
        head_sha: &str,
        story: &str,
        real: Arc<Citations>,
    ) -> Result<Self, String> {
        let io = |e: std::io::Error| format!("could not write the claim ledger's folders: {e}");
        let copied = copy_checkout(worktree, root).await?;
        let dir = copied.path();
        let claims = dir.join("claims");
        std::fs::create_dir(&claims).map_err(io)?;
        std::fs::write(claims.join("pr.md"), story).map_err(io)?;

        let blind = blind_sources(worktree, sources);
        let context = dir.join("context");
        std::fs::create_dir_all(context.join("groups")).map_err(io)?;
        let index = write_patch_files(&context, blind.sources, WriteOptions::new("diff"))
            .await
            .map_err(|e| e.to_string())?;
        let material = build_verification_material(
            VerificationInput {
                head_sha,
                detail: None,
                tickets: None,
                fallback_title: "",
                index: &index,
                sections: &[ReportSection::Claims],
            },
            &context.to_string_lossy(),
        );
        // Not its `context_file`, which is `pr.md`.
        std::fs::write(context.join("index.md"), &material.index_file).map_err(io)?;
        for (i, group) in material.group_files.iter().enumerate() {
            std::fs::write(context.join(format!("groups/{}.md", i + 1)), group).map_err(io)?;
        }
        Ok(Self {
            blind: Citations::new(&dir.join(COPY), &context, &index),
            root: dir.to_path_buf(),
            dir: Mutex::new(Some(copied)),
            index,
            groups: material.groups,
            task: material.task,
            not_blanked: blind.not_blanked,
            real,
        })
    }

    /// Removes the folders and waits for it: a stopped replay exits right after
    /// its runs end, which would cut short a removal in the background.
    pub async fn remove(&self) {
        let dir = self.dir.lock().expect("ledger folder lock").take();
        // They can hold a copy of a large repo, so this stays off the async workers.
        let _ = tokio::task::spawn_blocking(move || drop(dir)).await;
    }

    fn folder(&self, name: &str) -> String {
        self.root.join(name).to_string_lossy().into_owned()
    }

    pub fn checkout(&self) -> String {
        self.folder(COPY)
    }

    pub fn context(&self) -> String {
        self.folder("context")
    }

    /// Where a blind reader runs, which is all it can read.
    pub fn reader_place(&self) -> PartOwn {
        PartOwn {
            cwd: self.checkout(),
            add_dirs: vec![self.context()],
            answer: OutputSpec::parsed_as::<ReaderAnswer>(answer_schema::<ReaderAnswer>()),
        }
    }

    /// The lister, then a blind reader per reading group.
    pub fn parts(&self) -> Vec<RunPart> {
        let claims = self.folder("claims");
        let lister = RunPart {
            description: "what the PR says".into(),
            agent: LISTER.into(),
            prompt: format!("REVIEW_CONTEXT={claims}"),
            fallback: None,
            own: Some(PartOwn {
                cwd: claims,
                add_dirs: vec![],
                answer: OutputSpec::parsed_as::<ListerAnswer>(answer_schema::<ListerAnswer>()),
            }),
        };
        let total = self.groups.len();
        let readers = (1..=total).map(|i| RunPart {
            description: format!("what the code does, group {i} of {total}"),
            agent: READER.into(),
            prompt: format!("{}\nGROUP={i}", self.task),
            fallback: Some(json!({ "behaviours": [] })),
            own: Some(self.reader_place()),
        });
        std::iter::once(lister).chain(readers).collect()
    }

    /// `answers` are the lister's, then the readers'.
    fn listed(&self, answers: &[Value]) -> Listed {
        let claims = answers.first().map_or(&[][..], |a| list(a, "claims"));
        let mut behaviours: Vec<SeenBehaviour> = Vec::new();
        let mut unplaced = Vec::new();
        let mut behaviours_left_out = 0;
        for answer in answers.iter().skip(1) {
            let given = list(answer, "behaviours");
            behaviours_left_out += given.len().saturating_sub(MAX_BEHAVIOURS);
            for item in given.iter().take(MAX_BEHAVIOURS) {
                let Ok(given) = serde_json::from_value::<Behaviour>(item.clone()) else {
                    continue;
                };
                let Some(path) = self.blind.file(item) else {
                    unplaced.push(given.behaviour);
                    continue;
                };
                let seen = SeenBehaviour {
                    behaviour: given.behaviour,
                    path,
                    line: self.blind.found(item).map(|place| place.line),
                    minor: given.minor,
                };
                // A follow-up pass can say again what the first one said.
                if !behaviours.contains(&seen) {
                    behaviours.push(seen);
                }
            }
        }
        Listed {
            claims_left_out: claims.len().saturating_sub(MAX_CLAIMS),
            claims: claims
                .iter()
                .take(MAX_CLAIMS)
                .filter_map(|c| serde_json::from_value(c.clone()).ok())
                .zip(1..)
                .map(|(claim, i)| (format!("C{i}"), claim))
                .collect(),
            behaviours: behaviours
                .into_iter()
                .zip(1..)
                .map(|(behaviour, i)| (format!("B{i}"), behaviour))
                .collect(),
            behaviours_left_out,
            unplaced,
        }
    }

    /// `ledger.md`: both lists, one JSON object a line, so an item's text can't
    /// pass for another item. Fenced, since the words come from what the PR's author wrote.
    pub fn file(&self, answers: &[Value]) -> String {
        let listed = self.listed(answers);
        let lines = |items: Vec<Value>| -> String {
            let lines: Vec<String> = items.iter().map(Value::to_string).collect();
            lines.join("\n")
        };
        let claims = listed
            .claims
            .iter()
            .map(|(id, c)| json!({ "id": id, "source": c.source, "claim": c.claim }));
        let behaviours = listed.behaviours.iter().map(
            |(id, b)| json!({ "id": id, "behaviour": b.behaviour, "path": b.path, "line": b.line }),
        );
        format!(
            "# The PR's claims\n\n{}\n\n# What the code does\n\n{}\n",
            spotlight("claims", &lines(claims.collect())),
            spotlight("behaviours", &lines(behaviours.collect())),
        )
    }

    /// The claims section from every agent's answer, the matcher's last. A
    /// claim keeps the lister's words, and one the matcher passed over stays
    /// in the list as not checked.
    pub fn settle(&self, answers: &[Value], audit: &mut ReportAudit) -> Value {
        let (matcher, first) = answers.split_last().expect("the matcher answered");
        let listed = self.listed(first);
        let matched = serde_json::from_value::<MatcherAnswer>(matcher.clone())
            .map(|m| m.claims)
            .unwrap_or_default();
        let mut unclaimed = listed.behaviours;
        let mut skipped = 0;
        let mut items: Vec<Claim> = Vec::new();
        for (id, claim) in &listed.claims {
            let verdict = matched.iter().find(|m| m.id == *id);
            skipped += usize::from(verdict.is_none());
            let mut checked = self.checked(claim, verdict, audit);
            // Only a claim that holds accounts for what the code does.
            if let Some(verdict) = verdict
                && matches!(checked.status, ClaimStatus::Verified | ClaimStatus::Partial)
            {
                let tied = unclaimed.extract_if(.., |(id, _)| verdict.behaviours.contains(id));
                checked.behaviours = tied.map(|(_, behaviour)| behaviour).collect();
            }
            items.push(checked);
        }
        let mut notes = Vec::new();
        let mut note = |n: usize, text: String| {
            if n > 0 {
                notes.push(text);
            }
        };
        let left_out = listed.claims_left_out;
        note(
            left_out,
            format!(
                "The PR makes {} more than the {MAX_CLAIMS} checked.",
                plural(left_out, "claim")
            ),
        );
        let left_out_behaviours = listed.behaviours_left_out;
        note(
            left_out_behaviours,
            format!(
                "The blind reader listed {} more than there is room for.",
                plural(left_out_behaviours, "behaviour")
            ),
        );
        note(
            listed.unplaced.len(),
            format!(
                "The blind reader listed {} in files that aren't there.",
                plural(listed.unplaced.len(), "behaviour")
            ),
        );
        audit.unplaced_behaviours.extend(listed.unplaced);
        let unclaimed: Vec<SeenBehaviour> = unclaimed.into_iter().map(|(_, b)| b).collect();
        json!({
            "items": items,
            "gaps": matcher["gaps"],
            "unclaimed": unclaimed,
            "claimsNotMatched": left_out + skipped,
            "blindNotes": notes,
        })
    }

    /// `claim` with the matcher's verdict, held to what its citations show: a
    /// description that tells the agent everything is done can't turn into a
    /// list of ticks with nothing behind them. A claim counts as verified only
    /// with a line that is there. A problem stays one without it, marked unverified.
    fn checked(
        &self,
        claim: &ListedClaim,
        matched: Option<&MatchedClaim>,
        audit: &mut ReportAudit,
    ) -> Claim {
        let mut checked = Claim {
            claim: claim.claim.clone(),
            source: claim.source.clone(),
            status: ClaimStatus::Unverifiable,
            evidence: "Not checked: the matching step gave no answer for it.".into(),
            path: None,
            line: None,
            support: Some(Support::Unverified),
            test: None,
            proof_test: None,
            behaviours: vec![],
        };
        let Some(matched) = matched else {
            return checked;
        };
        let cited = json!({ "path": matched.path, "line": matched.line, "quote": matched.quote });
        let code = self.real.found(&cited);
        checked.status = matched.status;
        checked.evidence = matched.evidence.clone();
        checked.path = self.real.file(&cited);
        checked.line = code.as_ref().map(|place| place.line);
        match matched.status {
            // Nothing in the code to cite.
            ClaimStatus::Missing | ClaimStatus::Unverifiable => {}
            status if code.is_none() => {
                audit.unplaced_claims.push(claim.claim.clone());
                if status == ClaimStatus::Verified {
                    checked.status = ClaimStatus::Unverifiable;
                }
            }
            ClaimStatus::Contradicted => checked.support = Some(Support::Argued),
            ClaimStatus::Verified | ClaimStatus::Partial => {
                checked.test = self.test_of(matched);
                // A partial claim stays a problem whatever its test says.
                if matched.status == ClaimStatus::Verified
                    && let Some(test) = &checked.test
                    && let Some(name) = self.real.test_at(test, &matched.test_name)
                {
                    checked.proof_test = Some(ProofTest {
                        name,
                        reason: matched.test_reason.clone(),
                        slow: matched.test_slow,
                        keeps_behaviour: matched.keeps_behaviour,
                    });
                }
                checked.support = Some(match checked.test {
                    Some(_) => Support::Tested,
                    None => Support::Argued,
                });
            }
        }
        checked
    }

    fn test_of(&self, matched: &MatchedClaim) -> Option<Place> {
        self.real.found(&json!({
            "path": matched.test_path,
            "line": matched.test_line,
            "quote": matched.test_quote,
        }))
    }

    /// What the blind readers couldn't read blind, or never read.
    pub fn blind_notes(&self, reads: &[FileRead]) -> Vec<String> {
        let (checkout, context) = (self.checkout(), self.context());
        let at = Where {
            cwd: &checkout,
            context_dir: &context,
        };
        let given: Vec<GroupItem> = self.groups.iter().flat_map(|g| g.items.clone()).collect();
        let unread: BTreeSet<String> = unread_items(&given, &self.index, reads, at)
            .into_iter()
            .map(|item| item.path)
            .collect();
        let not_blanked = self.not_blanked.lock().expect("not blanked lock").clone();
        [
            (
                "Comments couldn't be removed for the blind reader from",
                not_blanked.into_iter().collect(),
            ),
            (
                "The blind reader didn't finish reading",
                unread.into_iter().collect::<Vec<_>>(),
            ),
        ]
        .into_iter()
        .filter(|(_, paths)| !paths.is_empty())
        .map(|(what, paths)| format!("{what} {}.", named(&paths)))
        .collect()
    }
}

/// The first few of `paths`, and how many more there are.
fn named(paths: &[String]) -> String {
    let shown = paths[..paths.len().min(MAX_NAMED)].join(", ");
    match paths.len().saturating_sub(MAX_NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

impl Drop for Ledger {
    /// Off the async workers, as in [`Ledger::remove`].
    fn drop(&mut self) {
        let dir = self.dir.lock().expect("ledger folder lock").take();
        if let Some(dir) = dir
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn_blocking(move || drop(dir));
        }
    }
}

#[cfg(test)]
#[path = "ledger_tests.rs"]
mod tests;

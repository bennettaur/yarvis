//! The claim ledger, which fills the report's claims section. One agent lists
//! what the PR says it does, without the code. Others work out what the code
//! does, without what the PR says. A last one matches the two lists and checks
//! each claim against the code. The server gives every claim and behaviour an
//! id, keeps the first two agents' words as they wrote them, and works out
//! itself which behaviours no claim accounts for.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::answer::{
    Claim, ClaimStatus, ListedClaim, ListerAnswer, MAX_CLAIMS, MatchedClaim, MatcherAnswer, Place,
    ProofTest, SeenBehaviour, Support,
};
use super::blind_side::{BlindSide, fenced};
use super::citations::Citations;
use super::report::{ReportAudit, answer_schema, list};
use crate::features::agent_runs::service::{OutputSpec, PartOwn, RunPart};
use crate::features::review_workspaces::agent_context::plural;
use crate::features::review_workspaces::blind_copy::tracked_files;
use crate::features::review_workspaces::patch_files::PatchSource;

/// Where the claims and behaviours to match are written, in the run's context folder.
pub const LEDGER_FILE: &str = "ledger.md";

const LISTER: &str = "yarvis-review:claims-lister";

fn given_claims(answers: &[Value]) -> &[Value] {
    answers.first().map_or(&[][..], |a| list(a, "claims"))
}

/// The lister's claims, each under its id.
fn numbered_claims(answers: &[Value]) -> impl Iterator<Item = (String, ListedClaim)> {
    given_claims(answers)
        .iter()
        .take(MAX_CLAIMS)
        .filter_map(|c| serde_json::from_value(c.clone()).ok())
        .zip(1..)
        .map(|(claim, i)| (format!("C{i}"), claim))
}

/// The blind readers' answers, which come after the lister's.
fn readers(answers: &[Value]) -> &[Value] {
    answers.get(1..).unwrap_or_default()
}

/// One ledger run's folders and what its agents are checked against.
pub struct Ledger {
    pub blind: BlindSide,
    /// The lister's folder, which holds only what the PR says.
    claims: String,
    /// The matcher's citations, looked up in the real checkout.
    real: Arc<Citations>,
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
        let files = tracked_files(worktree).await?;
        let blind = BlindSide::prepare(root, worktree, files, sources, head_sha).await?;
        let claims = blind.folder_outside_readers("claims");
        std::fs::create_dir(&claims)
            .and_then(|()| std::fs::write(claims.join("pr.md"), story))
            .map_err(|e| format!("could not write the claim ledger's folders: {e}"))?;
        Ok(Self {
            blind,
            claims: claims.to_string_lossy().into_owned(),
            real,
        })
    }

    /// The folders the server wrote for its processes, the copied checkout aside.
    pub fn given(&self) -> [String; 2] {
        [self.claims.clone(), self.blind.context()]
    }

    /// The lister, then a blind reader per reading group.
    pub fn parts(&self) -> Vec<RunPart> {
        let lister = RunPart {
            description: "what the PR says".into(),
            agent: Some(LISTER.into()),
            prompt: format!("REVIEW_CONTEXT={}", self.claims),
            fallback: None,
            own: Some(PartOwn {
                cwd: self.claims.clone(),
                add_dirs: vec![],
                answer: OutputSpec::parsed_as::<ListerAnswer>(answer_schema::<ListerAnswer>()),
            }),
        };
        std::iter::once(lister)
            .chain(self.blind.readers())
            .collect()
    }

    /// `ledger.md`: both lists. `answers` are the lister's, then the readers'.
    pub fn file(&self, answers: &[Value]) -> String {
        let claims = numbered_claims(answers);
        let claims =
            claims.map(|(id, c)| json!({ "id": id, "source": c.source, "claim": c.claim }));
        format!(
            "# The PR's claims\n\n{}\n\n# What the code does\n\n{}\n",
            fenced("claims", claims),
            self.blind.seen(readers(answers)).fenced(),
        )
    }

    /// The claims section from every agent's answer, the matcher's last. A
    /// claim keeps the lister's words, and one the matcher passed over stays
    /// in the list as not checked.
    pub fn settle(&self, answers: &[Value], audit: &mut ReportAudit) -> Value {
        let (matcher, first) = answers.split_last().expect("the matcher answered");
        let claims_left_out = given_claims(first).len().saturating_sub(MAX_CLAIMS);
        let seen = self.blind.seen(readers(first));
        let matched = serde_json::from_value::<MatcherAnswer>(matcher.clone())
            .map(|m| m.claims)
            .unwrap_or_default();
        let blind_notes = seen.notes();
        let mut unclaimed = seen.behaviours;
        let mut skipped = 0;
        let mut items: Vec<Claim> = Vec::new();
        for (id, claim) in numbered_claims(first) {
            let verdict = matched.iter().find(|m| m.id == id);
            skipped += usize::from(verdict.is_none());
            let mut checked = self.checked(&claim, verdict, audit);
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
        if claims_left_out > 0 {
            notes.push(format!(
                "The PR makes {} more than the {MAX_CLAIMS} checked.",
                plural(claims_left_out, "claim")
            ));
        }
        notes.extend(blind_notes);
        audit.unplaced_behaviours.extend(seen.unplaced);
        let unclaimed: Vec<SeenBehaviour> = unclaimed.into_iter().map(|(_, b)| b).collect();
        json!({
            "items": items,
            "gaps": matcher["gaps"],
            "unclaimed": unclaimed,
            "claimsNotMatched": claims_left_out + skipped,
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
}

#[cfg(test)]
#[path = "ledger_tests.rs"]
mod tests;

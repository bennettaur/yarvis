//! What review prep reads from outside the database, behind one trait so
//! tests can fake the provider and the settings.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use super::config::{ReviewPrepConfig, get_review_prep_config};
use super::service::needs_no_review;
use super::size_tier::{SizeTierThresholds, get_size_tier_config};
use crate::AppState;
use crate::features::github::github_client;
use crate::features::github::reviewing::is_review_complete;
use crate::features::pr::guide_run::{GuideKickoff, GuideKickoffOptions, kick_off_guide};
use crate::features::pr::start_review_tools::open_stack_refs;
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::kickoff::KickoffDeps;
use crate::features::review_workspaces::service::locator_for;
use crate::features::workspaces::service::find_repo_for_pr;
use yarvis_forge::github::PrNumberRef;
use yarvis_forge::types::pr::PrInvolvement;

#[async_trait]
pub trait PrepHooks: Send + Sync {
    /// The open PRs in a GitHub PR's stack, bottom first, the PR itself included.
    async fn load_stack(&self, pr: &PrRef) -> Result<Vec<PrRef>, String>;
    async fn prep_config(&self) -> ReviewPrepConfig;
    async fn size_tiers(&self) -> SizeTierThresholds;
    /// Starts the Story walkthrough quietly.
    async fn kick_off_story(&self, pr: &PrRef) -> Result<GuideKickoff, String>;
    /// Which of `refs` don't need the user's review, by ref key: see
    /// [`needs_no_review`]. A backlogged PR in the answer leaves the backlog,
    /// and a stack layer in it isn't started. `None` when the provider can't
    /// be asked.
    async fn not_needing_review(&self, refs: &[PrRef]) -> Result<Option<HashSet<String>>, String>;
    /// Which of `refs` the user is done with, by ref key: merged, closed, or
    /// approved by them last. A PR missing from the answer couldn't be read
    /// and isn't done. `None` when the provider can't be asked.
    async fn done_prs(&self, refs: &[PrRef]) -> Result<Option<HashSet<String>>, String>;
    /// Which of `refs` are merged or closed, by ref key. A PR missing from
    /// the answer is open or couldn't be read. `None` when the provider can't
    /// be asked.
    async fn merged_or_closed_prs(&self, refs: &[PrRef])
    -> Result<Option<HashSet<String>>, String>;
    /// Whether the PR's repo is one the user registered.
    async fn is_registered(&self, pr: &PrRef) -> Result<bool, String>;
    /// Called once a prep's checks are running and it starts waiting for `run_ids` to end.
    fn checks_joined(&self, _pr: &PrRef, _run_ids: &[Uuid]) {}
}

/// The real provider and settings.
pub struct DefaultPrepHooks {
    pub state: AppState,
}

fn github_refs(refs: &[PrRef]) -> Vec<(PrRef, PrNumberRef)> {
    refs.iter()
        .filter_map(|r| match r {
            PrRef::Github {
                owner,
                repo,
                number,
            } => Some((
                r.clone(),
                PrNumberRef {
                    owner: owner.clone(),
                    repo: repo.clone(),
                    number: *number,
                },
            )),
            PrRef::Azure { .. } => None,
        })
        .collect()
}

impl DefaultPrepHooks {
    /// The ref keys of the GitHub PRs in `refs` that `keep` accepts.
    async fn involvement_keys(
        &self,
        refs: &[PrRef],
        keep: impl Fn(&PrInvolvement) -> bool,
    ) -> Result<Option<HashSet<String>>, String> {
        let Some(gh) = github_client(&self.state).await? else {
            return Ok(None);
        };
        let login = gh.viewer().await.map_err(|e| e.to_string())?.login;
        let numbers: Vec<PrNumberRef> = github_refs(refs).into_iter().map(|(_, n)| n).collect();
        let found = gh
            .lookup_involvement(&numbers, &login)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Some(
            found
                .iter()
                .filter(|item| keep(item))
                .map(|item| {
                    PrRef::Github {
                        owner: item.summary.owner.clone(),
                        repo: item.summary.repo.clone(),
                        number: item.summary.number,
                    }
                    .key()
                })
                .collect(),
        ))
    }
}

#[async_trait]
impl PrepHooks for DefaultPrepHooks {
    async fn load_stack(&self, pr: &PrRef) -> Result<Vec<PrRef>, String> {
        open_stack_refs(&self.state, pr).await.map_err(|e| e.0)
    }

    async fn prep_config(&self) -> ReviewPrepConfig {
        get_review_prep_config(&self.state.settings).await
    }

    async fn size_tiers(&self) -> SizeTierThresholds {
        get_size_tier_config(&self.state.settings).await
    }

    async fn kick_off_story(&self, pr: &PrRef) -> Result<GuideKickoff, String> {
        let options = GuideKickoffOptions {
            quiet: true,
            ..GuideKickoffOptions::default()
        };
        kick_off_guide(&self.state, pr, options).await
    }

    async fn not_needing_review(&self, refs: &[PrRef]) -> Result<Option<HashSet<String>>, String> {
        let Some(gh) = github_client(&self.state).await? else {
            return Ok(None);
        };
        let login = gh.viewer().await.map_err(|e| e.to_string())?.login;
        let asked = github_refs(refs);
        let numbers: Vec<PrNumberRef> = asked.iter().map(|(_, n)| n.clone()).collect();
        let found = gh
            .lookup_review_candidates(&numbers, &login)
            .await
            .map_err(|e| e.to_string())?;
        // Keyed by the ref asked about, not the name GitHub answers with, which
        // differs after a rename or in case.
        Ok(Some(
            asked
                .iter()
                .zip(found)
                .filter(|(_, pr)| pr.as_ref().is_some_and(|pr| needs_no_review(pr, &login)))
                .map(|((r, _), _)| r.key())
                .collect(),
        ))
    }

    async fn done_prs(&self, refs: &[PrRef]) -> Result<Option<HashSet<String>>, String> {
        self.involvement_keys(refs, is_review_complete).await
    }

    async fn merged_or_closed_prs(
        &self,
        refs: &[PrRef],
    ) -> Result<Option<HashSet<String>>, String> {
        self.involvement_keys(refs, |item| item.merged || item.summary.state == "closed")
            .await
    }

    async fn is_registered(&self, pr: &PrRef) -> Result<bool, String> {
        let db = self.state.db.pool().map_err(|e| e.to_string())?;
        Ok(find_repo_for_pr(db, &locator_for(pr))
            .await
            .map_err(|e| e.to_string())?
            .is_some())
    }
}

/// The kickoff's review and verification deps, and the hooks above.
#[derive(Clone)]
pub struct ReviewPrepDeps {
    pub kickoff: KickoffDeps,
    pub hooks: Arc<dyn PrepHooks>,
}

impl ReviewPrepDeps {
    /// A test's hooks when it set some on the state, else the real ones.
    pub fn for_state(state: &AppState) -> Self {
        Self {
            kickoff: KickoffDeps::for_state(state),
            hooks: state.review_prep.hooks.clone().unwrap_or_else(|| {
                Arc::new(DefaultPrepHooks {
                    state: state.clone(),
                })
            }),
        }
    }
}

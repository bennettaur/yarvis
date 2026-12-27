//! Puts the parts of one piece of work together: a PR, its ticket, its task and
//! its workspace. Only the links stored for a workspace join them, never a
//! title or branch name that looks alike.

use std::collections::{HashMap, HashSet};

use sqlx::PgPool;
use uuid::Uuid;

use super::service::{DanglingItem, DanglingKind};
use super::sources::issue_key;
use crate::features::workspaces::service::{Repo, workspace_pr_ref};

/// The workspaces each item belongs to, by its lowercased key: GitHub and
/// Azure DevOps ignore case in names, and a clone URL can differ from the API.
pub(super) type StoredLinks = HashMap<String, Vec<Uuid>>;

pub(super) async fn stored_links(db: &PgPool) -> sqlx::Result<StoredLinks> {
    let (repos, prs, issues, tasks, workspaces) = tokio::try_join!(
        sqlx::query_as::<_, Repo>("SELECT * FROM repos").fetch_all(db),
        sqlx::query_as::<_, (Uuid, Uuid, i32)>(
            "SELECT wr.workspace_id, wr.repo_id, pr.pr_number
             FROM workspace_repo_pr pr JOIN workspace_repos wr ON wr.id = pr.workspace_repo_id
             WHERE NOT pr.dismissed",
        )
        .fetch_all(db),
        sqlx::query_as::<_, (Uuid, String, String, String)>(
            "SELECT workspace_id, provider, source_key, external_id FROM issue_links
             WHERE workspace_id IS NOT NULL",
        )
        .fetch_all(db),
        sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT workspace_id, id FROM tasks
             WHERE workspace_id IS NOT NULL AND status = 'open'",
        )
        .fetch_all(db),
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM workspaces").fetch_all(db),
    )?;
    let repos: HashMap<Uuid, Repo> = repos.into_iter().map(|r| (r.id, r)).collect();
    let prs = prs.into_iter().filter_map(|(workspace, repo, number)| {
        let pr = workspace_pr_ref(repos.get(&repo)?, number.into())?;
        Some((workspace, pr.key()))
    });
    let issues = issues
        .into_iter()
        .map(|(workspace, provider, source, id)| (workspace, issue_key(&provider, &source, &id)));
    let tasks = tasks
        .into_iter()
        .map(|(workspace, id)| (workspace, format!("task:{id}")));
    let workspaces = workspaces
        .into_iter()
        .map(|id| (id, format!("workspace:{id}")));

    let mut links = StoredLinks::new();
    for (workspace, key) in prs.chain(issues).chain(tasks).chain(workspaces) {
        links.entry(key.to_lowercase()).or_default().push(workspace);
    }
    Ok(links)
}

#[derive(PartialEq)]
enum Part {
    Pr,
    Issue,
    Task,
    Workspace,
}

fn part(kind: DanglingKind) -> Option<Part> {
    use DanglingKind::*;
    match kind {
        ReviewReady | ReviewRequested | ReviewInProgress | StarredPr | MyPr | GuidedReview => {
            Some(Part::Pr)
        }
        Issue | StarredIssue => Some(Part::Issue),
        Task => Some(Part::Task),
        Workspace => Some(Part::Workspace),
        Question | Todo => None,
    }
}

/// Folds each item into the first earlier one it shares a workspace with.
/// Two of the same sort never fold: two PRs in one workspace are two pieces
/// of work, each needing its own attention.
pub(super) fn group(items: Vec<DanglingItem>, links: &StoredLinks) -> Vec<DanglingItem> {
    let mut leads: Vec<(DanglingItem, HashSet<Uuid>)> = Vec::with_capacity(items.len());
    for item in items {
        let workspaces: HashSet<Uuid> = links
            .get(&item.key.to_lowercase())
            .into_iter()
            .flatten()
            .copied()
            .collect();
        let lead = leads.iter_mut().find(|(lead, theirs)| {
            part(lead.kind) != part(item.kind) && !theirs.is_disjoint(&workspaces)
        });
        match lead {
            Some((lead, _)) => lead.related.push(item),
            None => leads.push((item, workspaces)),
        }
    }
    leads.into_iter().map(|(lead, _)| lead).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str, kind: DanglingKind) -> DanglingItem {
        DanglingItem::new(key, kind, "Same title", "")
    }

    fn shape(items: &[DanglingItem]) -> Vec<(&str, Vec<&str>)> {
        items
            .iter()
            .map(|i| {
                let related = i.related.iter().map(|r| r.key.as_str()).collect();
                (i.key.as_str(), related)
            })
            .collect()
    }

    #[test]
    fn a_pr_leads_the_ticket_and_workspace_linked_to_it() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let links = StoredLinks::from([
            ("gh:me/app/1".into(), vec![a]),
            ("issue:jira:p:p-1".into(), vec![a]),
            ("workspace:a".into(), vec![a]),
            ("workspace:b".into(), vec![b]),
        ]);
        let grouped = group(
            vec![
                item("gh:Me/App/1", DanglingKind::MyPr),
                item("issue:jira:P:P-1", DanglingKind::Issue),
                item("workspace:a", DanglingKind::Workspace),
                item("workspace:b", DanglingKind::Workspace),
            ],
            &links,
        );
        assert_eq!(
            shape(&grouped),
            [
                ("gh:Me/App/1", vec!["issue:jira:P:P-1", "workspace:a"]),
                ("workspace:b", vec![]),
            ]
        );
    }

    #[test]
    fn unlinked_items_with_the_same_title_and_two_prs_in_one_workspace_stay_apart() {
        let a = Uuid::new_v4();
        let links = StoredLinks::from([
            ("gh:me/app/1".into(), vec![a]),
            ("gh:me/app/2".into(), vec![a]),
        ]);
        let grouped = group(
            vec![
                item("gh:me/app/1", DanglingKind::MyPr),
                item("gh:me/app/2", DanglingKind::MyPr),
                item("issue:jira:P:P-1", DanglingKind::Issue),
            ],
            &links,
        );
        assert_eq!(grouped.len(), 3);
    }
}

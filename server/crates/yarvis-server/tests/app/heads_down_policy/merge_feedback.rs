//! Reading a merge's open feedback, handing it to the PR's workspace, and
//! holding the merge for the user. The `announce_merge` cases belong with 3B's
//! pass tools.

use futures_util::FutureExt;
use yarvis_server::features::heads_down::merge_feedback::{
    MergeFeedbackLoader, MergeFeedbackResult, MergeSubject, PrDetailReader, PrReadError,
    PrReviewState, feedback_in, feedback_instruction, feedback_summary, merge_feedback_loader,
};
use yarvis_server::features::heads_down::policy::is_merge_instruction;
use yarvis_server::features::heads_down::service::pause_run;
use yarvis_server::features::pr::resolve_conflicts::SendInstruction;
use yarvis_server::features::pr::types::PrRef;
use yarvis_server::features::work_streams::ship::{ShipPr, initial_ship};
use yarvis_server::features::work_streams::types::{PrProvider, ShipStage, WorkStreamShip};

use super::*;
use crate::common::features::clone_path;

const MERGE_TOOL: &str = "mcp:github:merge_pull_request";

fn merge_args() -> Value {
    pr_args(12)
}

fn thread(overrides: Value) -> Value {
    let mut thread = json!({
        "id": "t1",
        "path": "src/billing.ts",
        "line": 10,
        "side": "RIGHT",
        "isResolved": false,
        "isOutdated": false,
        "canReply": true,
        "canResolve": true,
        "canUnresolve": false,
        "comments": [
            { "id": "c1", "author": "sam", "body": "This drops the retry.", "createdAt": "", "trusted": true }
        ],
    });
    for (key, value) in overrides.as_object().unwrap() {
        thread[key] = value.clone();
    }
    thread
}

fn reviewer(login: &str, state: &str, trusted: Option<bool>) -> Value {
    let mut reviewer =
        json!({ "login": login, "state": state, "isRequested": false, "isTeam": false });
    if let Some(trusted) = trusted {
        reviewer["trusted"] = json!(trusted);
    }
    reviewer
}

fn detail(
    title: &str,
    threads: Vec<Value>,
    truncated: bool,
    reviewers: Vec<Value>,
) -> PrReviewState {
    PrReviewState {
        title: title.into(),
        review_threads: serde_json::from_value(Value::Array(threads)).unwrap(),
        review_threads_truncated: truncated.then_some(true),
        reviewers: serde_json::from_value(Value::Array(reviewers)).unwrap(),
    }
}

fn with_threads(threads: Vec<Value>) -> PrReviewState {
    detail("Bill monthly", threads, false, Vec::new())
}

fn clean_detail() -> PrReviewState {
    with_threads(Vec::new())
}

/// A reader that serves `pr` for every ref, recording which refs were asked for.
fn fake_reader(pr: PrReviewState, asked: Arc<Mutex<Vec<PrRef>>>) -> PrDetailReader {
    Arc::new(move |pr_ref| {
        asked.lock().unwrap().push(pr_ref);
        let pr = pr.clone();
        async move { Ok(pr) }.boxed()
    })
}

fn loader(api: &Api, pr: PrReviewState) -> MergeFeedbackLoader {
    merge_feedback_loader(api.db().clone(), fake_reader(pr, Arc::default()))
}

fn with_feedback(api: &Api) -> MergeFeedbackLoader {
    loader(api, with_threads(vec![thread(json!({}))]))
}

fn clean(api: &Api) -> MergeFeedbackLoader {
    loader(api, clean_detail())
}

/// A loader that records each subject before `inner` answers it.
fn recording(
    inner: MergeFeedbackLoader,
    asked: Arc<Mutex<Vec<MergeSubject>>>,
) -> MergeFeedbackLoader {
    Arc::new(move |subject| {
        asked.lock().unwrap().push(subject.clone());
        inner(subject)
    })
}

/// A loader that answers "no feedback" without reading anything.
fn nothing_open() -> MergeFeedbackLoader {
    Arc::new(|_| {
        async {
            MergeFeedbackResult {
                prs: Vec::new(),
                unchecked: None,
                checked: None,
            }
        }
        .boxed()
    })
}

/// A loader that couldn't read anything, as with no provider token.
fn cant_check() -> MergeFeedbackLoader {
    Arc::new(|_| {
        async {
            MergeFeedbackResult {
                prs: Vec::new(),
                unchecked: Some("no token".into()),
                checked: None,
            }
        }
        .boxed()
    })
}

fn subject() -> MergeSubject {
    MergeSubject::Pr {
        repo: "acme/billing".into(),
        number: 12,
        github_only: true,
    }
}

/// An active workspace whose branch is `owner/name#number`, as the poller would have it.
async fn workspace_with_pr(
    db: &PgPool,
    name: &str,
    owner: &str,
    clone_url: Option<&str>,
    number: Option<i32>,
) -> Uuid {
    let clone_url = clone_url
        .map(String::from)
        .unwrap_or_else(|| format!("git@github.com:{owner}/{name}.git"));
    let repo: Uuid = sqlx::query_scalar(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ($1, $2, $1, $3, $4) RETURNING id",
    )
    .bind(name)
    .bind(owner)
    .bind(clone_url)
    .bind(clone_path(db, name))
    .fetch_one(db)
    .await
    .unwrap();
    let workspace: Uuid = sqlx::query_scalar(
        "INSERT INTO workspaces (name, slug, status, root_path)
         VALUES ($1, $1, 'active', '/tmp/ws-' || $1) RETURNING id",
    )
    .bind(name)
    .fetch_one(db)
    .await
    .unwrap();
    let workspace_repo: Uuid = sqlx::query_scalar(
        "INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
         VALUES ($1, $2, 'monthly', 'main', '/tmp/ws-' || $3 || '/' || $3) RETURNING id",
    )
    .bind(workspace)
    .bind(repo)
    .bind(name)
    .fetch_one(db)
    .await
    .unwrap();
    if let Some(number) = number {
        sqlx::query(
            "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_state)
             VALUES ($1, $2, 'open')",
        )
        .bind(workspace_repo)
        .bind(number)
        .execute(db)
        .await
        .unwrap();
    }
    workspace
}

async fn billing_workspace(db: &PgPool) -> Uuid {
    workspace_with_pr(db, "billing", "acme", None, Some(12)).await
}

/// A workspace the user put on a stream, so a pass may steer its session.
async fn pushed_workspace(db: &PgPool) -> Uuid {
    let workspace_id = billing_workspace(db).await;
    stream_linking(
        db,
        WorkStreamLinkRef::Workspace {
            workspace_id: workspace_id.to_string(),
        },
        WorkStreamLinkSource::Chat,
    )
    .await;
    workspace_id
}

/// What the sessions were sent, by workspace.
type Sent = Arc<Mutex<Vec<(Uuid, String)>>>;

fn sender(sent: &Sent) -> SendInstruction {
    let sent = sent.clone();
    Arc::new(move |workspace_id, instruction, _pids| {
        sent.lock().unwrap().push((workspace_id, instruction));
        async { Ok(()) }.boxed()
    })
}

fn failing_sender() -> SendInstruction {
    Arc::new(|_, _, _| async { Err("no agent session".to_string()) }.boxed())
}

fn holding(load: MergeFeedbackLoader, send: Option<SendInstruction>) -> PassHookOptions {
    PassHookOptions {
        merge_feedback: Some(load),
        send_instruction: send,
        ..PassHookOptions::default()
    }
}

async fn review_payload(db: &PgPool) -> Option<Value> {
    sqlx::query_scalar(
        "SELECT payload->'headsDownMergeReview' FROM attention_items WHERE kind::text = 'permission'",
    )
    .fetch_optional(db)
    .await
    .unwrap()
}

/// Bell items that open the merge review modal.
const MERGE_REVIEW_COUNT: &str =
    "SELECT count(*) FROM attention_items WHERE payload ? 'headsDownMergeReview'";

async fn held_reason(db: &PgPool) -> Option<String> {
    review_payload(db)
        .await
        .and_then(|p| p["unchecked"].as_str().map(String::from))
}

mod feedback_in {
    use super::*;

    #[test]
    fn keeps_unresolved_threads_and_reviews_asking_for_changes() {
        let found = feedback_in(&detail(
            "Bill monthly",
            vec![
                thread(json!({})),
                thread(json!({ "id": "t2", "isResolved": true })),
            ],
            false,
            vec![
                reviewer("sam", "changes_requested", Some(true)),
                reviewer("kim", "approved", None),
            ],
        ));
        assert_eq!(found.thread_count, 1);
        assert_eq!(found.threads[0].author, "sam");
        assert_eq!(found.threads[0].body, "This drops the retry.");
        assert_eq!(found.changes_requested_by, vec!["sam"]);
        assert!(!found.from_outsiders);
    }

    #[test]
    fn still_counts_a_review_asking_for_changes_after_the_reviewer_is_asked_to_look_again() {
        let mut sam = reviewer("sam", "pending", Some(true));
        sam["isRequested"] = json!(true);
        sam["previousState"] = json!("changes_requested");
        let found = feedback_in(&detail("", Vec::new(), false, vec![sam]));
        assert_eq!(found.changes_requested_by, vec!["sam"]);
        assert!(!found.from_outsiders);
    }

    #[test]
    fn caps_what_it_carries_keeps_the_count_and_drops_invisible_characters() {
        let mut many: Vec<Value> = (0..25)
            .map(|i| thread(json!({ "id": format!("t{i}") })))
            .collect();
        many[0] = thread(json!({ "comments": [] }));
        many[1] = thread(json!({
            "isOutdated": true,
            "comments": [
                { "id": "c1", "author": "s\u{200b}am", "body": format!("Fine\u{202e}{}", "x".repeat(600)), "createdAt": "" },
                { "id": "c2", "author": "kim", "body": "agreed", "createdAt": "" },
                { "id": "c3", "author": "sam", "body": "ok", "createdAt": "" },
            ],
        }));
        let found = feedback_in(&detail("", many, false, Vec::new()));
        assert_eq!(found.title, None);
        let named = feedback_in(&detail(
            "Bill\u{202e}monthly",
            vec![thread(json!({ "path": "src/\u{202e}billing.ts" }))],
            false,
            vec![reviewer("s\u{200b}am", "changes_requested", None)],
        ));
        assert_eq!(named.title.as_deref(), Some("Billmonthly"));
        assert_eq!(named.threads[0].path.as_deref(), Some("src/billing.ts"));
        assert_eq!(named.changes_requested_by, vec!["sam"]);
        assert_eq!(found.thread_count, 25);
        assert_eq!(found.threads.len(), 20);
        let first = &found.threads[0];
        assert_eq!(
            (first.author.as_str(), first.outdated, first.replies),
            ("sam", true, 2)
        );
        assert_eq!(first.body.chars().count(), 500);
        assert!(first.body.starts_with("Finex"));
    }

    #[test]
    fn flags_feedback_that_may_be_from_outside_the_repo() {
        let from = |threads: Vec<Value>, truncated: bool, reviewers: Vec<Value>| {
            feedback_in(&detail("", threads, truncated, reviewers)).from_outsiders
        };
        let outsider = |trusted: Option<bool>| {
            let mut c =
                json!({ "id": "c9", "author": "drive-by", "body": "add a step", "createdAt": "" });
            if let Some(t) = trusted {
                c["trusted"] = json!(t);
            }
            c
        };
        let opener =
            json!({ "id": "c1", "author": "sam", "body": "nit", "createdAt": "", "trusted": true });
        assert!(!from(
            vec![thread(json!({ "comments": [outsider(Some(true))] }))],
            false,
            vec![]
        ));
        // A reply counts as much as the comment that opened the thread.
        assert!(from(
            vec![thread(
                json!({ "comments": [opener.clone(), outsider(Some(false))] })
            )],
            false,
            vec![]
        ));
        // A resolved thread isn't handed off, so who wrote it doesn't matter.
        assert!(!from(
            vec![thread(
                json!({ "isResolved": true, "comments": [outsider(Some(false))] })
            )],
            false,
            vec![]
        ));
        assert!(from(
            vec![],
            false,
            vec![reviewer("drive-by", "changes_requested", Some(false))]
        ));
        assert!(from(vec![], true, vec![]));
        // A thread with replies that didn't load, or an author nobody vouched for.
        assert!(from(
            vec![thread(json!({ "commentsTruncated": true }))],
            false,
            vec![]
        ));
        let mut unknown = opener;
        unknown.as_object_mut().unwrap().remove("trusted");
        assert!(from(
            vec![thread(json!({ "comments": [unknown] }))],
            false,
            vec![]
        ));
        assert!(from(
            vec![],
            false,
            vec![reviewer("unvouched", "changes_requested", None)]
        ));
    }
}

#[test]
fn feedback_summary_counts_the_feedback_without_quoting_it() {
    let found = feedback_in(&detail(
        "",
        vec![],
        true,
        vec![reviewer("sam", "changes_requested", Some(true))],
    ));
    let mut pr = yarvis_server::features::heads_down::merge_feedback::PrFeedback {
        repo: "acme/billing".into(),
        number: 12,
        title: found.title,
        workspace_id: None,
        handed_off: false,
        threads: found.threads,
        thread_count: found.thread_count,
        threads_truncated: found.threads_truncated,
        changes_requested_by: found.changes_requested_by,
        from_outsiders: found.from_outsiders,
    };
    assert_eq!(
        feedback_summary(&pr),
        "acme/billing#12: 0+ unresolved review threads; 1 review asking for changes"
    );
    pr.threads_truncated = false;
    pr.thread_count = 1;
    pr.changes_requested_by.clear();
    assert_eq!(
        feedback_summary(&pr),
        "acme/billing#12: 1 unresolved review thread"
    );
}

mod loader {
    use super::*;

    #[tokio::test]
    async fn finds_the_feedback_and_the_workspace_that_owns_the_pr() {
        let api = Api::new().await;
        let workspace_id = billing_workspace(api.db()).await;
        let asked = Arc::new(Mutex::new(Vec::new()));
        let load = merge_feedback_loader(
            api.db().clone(),
            fake_reader(with_threads(vec![thread(json!({}))]), asked.clone()),
        );
        let result = load(MergeSubject::Pr {
            repo: "ACME/Billing".into(),
            number: 12,
            github_only: true,
        })
        .await;
        assert_eq!(result.unchecked, None);
        assert_eq!(result.prs.len(), 1);
        assert_eq!(result.prs[0].repo, "acme/billing");
        assert_eq!(result.prs[0].workspace_id, Some(workspace_id));
        assert!(!result.prs[0].handed_off);
        assert_eq!(
            *asked.lock().unwrap(),
            vec![PrRef::Github {
                owner: "acme".into(),
                repo: "billing".into(),
                number: 12
            }]
        );

        // Through a session, the PR is the workspace's own.
        let own = load(MergeSubject::Workspace {
            workspace_id,
            names_other_prs: false,
        })
        .await;
        assert_eq!(
            own.prs.iter().map(|p| p.number).collect::<Vec<_>>(),
            vec![12]
        );
    }

    #[tokio::test]
    async fn reports_nothing_for_a_pr_with_no_open_feedback() {
        let api = Api::new().await;
        let result = clean(&api)(subject()).await;
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({ "prs": [], "unchecked": null, "checked": [{ "repo": "acme/billing", "number": 12 }] })
        );
    }

    #[tokio::test]
    async fn counts_a_review_asking_for_changes_as_feedback_even_with_no_threads() {
        let api = Api::new().await;
        let load = loader(
            &api,
            detail(
                "",
                vec![],
                false,
                vec![reviewer("sam", "changes_requested", Some(true))],
            ),
        );
        let prs = load(subject()).await.prs;
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].changes_requested_by, vec!["sam"]);
    }

    #[tokio::test]
    async fn checks_only_the_merging_workspaces_own_open_pr() {
        let api = Api::new().await;
        let db = api.db();
        let billing = billing_workspace(db).await;
        let web = workspace_with_pr(db, "web", "acme", None, Some(5)).await;
        let load = with_feedback(&api);
        let repos_of =
            |r: MergeFeedbackResult| r.prs.into_iter().map(|p| p.repo).collect::<Vec<_>>();
        let own = |workspace_id| MergeSubject::Workspace {
            workspace_id,
            names_other_prs: false,
        };
        assert_eq!(repos_of(load(own(billing)).await), vec!["acme/billing"]);
        assert_eq!(repos_of(load(own(web)).await), vec!["acme/web"]);

        // A closed PR, or an archived workspace, owns nothing.
        sqlx::query("UPDATE workspace_repo_pr SET pr_state = 'closed' WHERE pr_number = 5")
            .execute(db)
            .await
            .unwrap();
        assert!(
            load(own(web))
                .await
                .unchecked
                .unwrap()
                .contains("no open PR")
        );
        sqlx::query("UPDATE workspaces SET status = 'archived' WHERE id = $1")
            .bind(billing)
            .execute(db)
            .await
            .unwrap();
        assert_eq!(load(subject()).await.prs[0].workspace_id, None);
    }

    #[tokio::test]
    async fn leaves_a_workspaces_merge_unchecked_until_it_knows_the_workspaces_pr() {
        let api = Api::new().await;
        let load = clean(&api);
        let no_pr = workspace_with_pr(api.db(), "billing", "acme", None, None).await;
        let own = |workspace_id| MergeSubject::Workspace {
            workspace_id,
            names_other_prs: false,
        };
        assert!(
            load(own(no_pr))
                .await
                .unchecked
                .unwrap()
                .contains("no open PR")
        );
        let unknown_host =
            workspace_with_pr(api.db(), "odd", "", Some("not a url"), Some(12)).await;
        assert!(
            load(own(unknown_host))
                .await
                .unchecked
                .unwrap()
                .contains("can't tell which provider")
        );
    }

    #[tokio::test]
    async fn counts_threads_it_couldnt_load_as_feedback() {
        let api = Api::new().await;
        let load = loader(&api, detail("", vec![], true, vec![]));
        assert_eq!(load(subject()).await.prs.len(), 1);
    }

    #[tokio::test]
    async fn leaves_the_merge_unchecked_when_it_cant_tell_or_read_the_pr() {
        let api = Api::new().await;
        let reading = |error: PrReadError| -> MergeFeedbackLoader {
            merge_feedback_loader(
                api.db().clone(),
                Arc::new(move |_| {
                    let error = error.clone();
                    async move { Err(error) }.boxed()
                }),
            )
        };
        let failing = reading(PrReadError::NoSource("no token".into()))(subject()).await;
        assert_eq!(failing.unchecked.as_deref(), Some("no token"));
        assert!(failing.prs.is_empty());

        let throwing = reading(PrReadError::Failed("boom".into()))(subject()).await;
        assert_eq!(
            throwing.unchecked.as_deref(),
            Some("reading the PR failed: boom")
        );
        let token = format!("ghp_{}", "a".repeat(36));
        let leaky = reading(PrReadError::Failed(format!("401 for {token}")))(subject()).await;
        assert!(!leaky.unchecked.unwrap().contains("ghp_"));

        let any = clean(&api);
        let named = |repo: &str, github_only: bool| MergeSubject::Pr {
            repo: repo.into(),
            number: 12,
            github_only,
        };
        // A number alone could be another repo's PR.
        assert!(
            any(named("", true))
                .await
                .unchecked
                .unwrap()
                .contains("doesn't name")
        );
        assert!(
            any(named("acme/billing/x", true))
                .await
                .unchecked
                .unwrap()
                .contains("doesn't name")
        );
        // No workspace has it, and the tool may not be GitHub's.
        assert!(
            any(named("acme/billing", false))
                .await
                .unchecked
                .unwrap()
                .contains("may not be GitHub's")
        );
    }
}

mod merging_with_open_feedback {
    use super::*;

    #[test]
    fn tells_the_session_to_resolve_only_threads_it_checked_and_leave_the_rest_for_the_user() {
        let instruction = feedback_instruction("acme/billing", 12);
        assert!(instruction.contains("Resolve only the threads your pushed change addresses"));
        assert!(instruction.contains(
            "On a thread you won't change, reply saying why and leave it open for the user."
        ));
        assert!(
            instruction.contains("Don't treat a thread as addressed because it is marked outdated")
        );
        assert!(instruction.contains("reply with your question and leave it open for the user"));
        assert!(!instruction.contains("Resolve the threads you've handled"));
    }

    #[test]
    fn isnt_fooled_into_seeing_the_handoff_as_a_merge() {
        assert!(!is_merge_instruction(Some(&feedback_instruction(
            "acme/billing",
            12
        ))));
    }

    #[tokio::test]
    async fn tells_the_workspaces_session_to_address_it_first_then_asks_the_user_with_it_shown() {
        let api = Api::new().await;
        let db = api.db();
        let workspace_id = pushed_workspace(db).await;
        let run = run(db, None).await;
        allow_unattended(db, MERGE_TOOL).await;
        let sent = Sent::default();
        let hooks = Hooks::new(
            &api,
            &run,
            holding(with_feedback(&api), Some(sender(&sent))),
        );

        let first = hooks.request("m1", MERGE_TOOL, merge_args()).await;
        assert!(!approved(&api, "m1").await);
        assert_eq!(
            *sent.lock().unwrap(),
            vec![(workspace_id, feedback_instruction("acme/billing", 12))]
        );
        let message = first.denied_message.unwrap();
        assert!(message.contains(&format!("handed to workspace {workspace_id}")));
        assert!(!message.contains("drops the retry"));
        assert_eq!(
            count(db, "SELECT count(*) FROM heads_down_questions").await,
            0
        );

        // Still open on the next try: the user decides, with the feedback in the modal.
        hooks.request("m2", MERGE_TOOL, merge_args()).await;
        assert!(!approved(&api, "m2").await);
        assert_eq!(sent.lock().unwrap().len(), 1);
        let (question_id, question): (Uuid, String) =
            sqlx::query_as("SELECT id, question FROM heads_down_questions")
                .fetch_one(db)
                .await
                .unwrap();
        assert_eq!(
            question,
            "Merge acme/billing#12? It has open review feedback."
        );
        let review = review_payload(db).await.unwrap();
        assert_eq!(review["questionId"], json!(question_id));
        assert_eq!(review["unchecked"], Value::Null);
        assert_eq!(review["prs"][0]["number"], 12);
        assert_eq!(review["prs"][0]["threadCount"], 1);
        assert_eq!(review["prs"][0]["handedOff"], true);

        answer(db, question_id, "approve").await;
        hooks.request("m3", MERGE_TOOL, merge_args()).await;
        assert!(approved(&api, "m3").await);
    }

    #[tokio::test]
    async fn shows_the_decision_models_verdict_on_a_held_merge_it_can_never_approve() {
        let api = Api::new().await;
        let run = run(api.db(), Some("Ship the billing PR")).await;
        let opts = PassHookOptions {
            review: Some(review_context(api.db(), FakeDeps::new(true))),
            ..holding(cant_check(), None)
        };
        let hooks = Hooks::new(&api, &run, opts);
        hooks.request("m1", MERGE_TOOL, merge_args()).await;
        assert!(!approved(&api, "m1").await);
        let payload = review_payload(api.db()).await.unwrap();
        assert_eq!(payload["decisionReview"]["decision"], "approve");
    }

    #[tokio::test]
    async fn holds_a_merge_told_to_the_session_too_even_on_a_workspace_it_may_steer() {
        let api = Api::new().await;
        let workspace_id = pushed_workspace(api.db()).await;
        let run = run(api.db(), None).await;
        let sent = Sent::default();
        let hooks = Hooks::new(
            &api,
            &run,
            holding(with_feedback(&api), Some(sender(&sent))),
        );
        let steer =
            |instruction: &str| json!({ "workspaceId": workspace_id, "instruction": instruction });

        hooks
            .request(
                "s1",
                "send_workspace_instruction",
                steer("Merge the PR now."),
            )
            .await;
        assert!(!approved(&api, "s1").await);
        assert_eq!(sent.lock().unwrap().len(), 1);

        // Other steering still runs while the merge is held.
        hooks
            .request("s2", "send_workspace_instruction", steer("fix CI"))
            .await;
        assert!(approved(&api, "s2").await);
    }

    #[tokio::test]
    async fn asks_rather_than_handing_feedback_over_when_the_call_would_ask_anyway() {
        let mut handed_over = Vec::new();
        let instruct = |workspace_id: Uuid, text: &str| json!({ "workspaceId": workspace_id, "instruction": text });
        for case in ["deploys", "merged", "factory", "not pushed"] {
            let api = Api::new().await;
            let db = api.db();
            // The PR is in this workspace, which the pass is pushing.
            let workspace_id = pushed_workspace(db).await;
            let pr = WorkStreamLinkRef::Pr {
                provider: PrProvider::Github,
                url: "https://github.com/acme/billing/pull/12".into(),
            };
            let args = match case {
                "deploys" => instruct(workspace_id, "Ship PR #12 to production"),
                "merged" => {
                    let ship = initial_ship(ShipPr {
                        repo: "acme/billing".into(),
                        number: 11,
                        url: "https://github.com/acme/billing/pull/11".into(),
                    });
                    let stream = create_stream(
                        db,
                        CreateStreamInput {
                            ship: Some(WorkStreamShip {
                                stage: ShipStage::Deploy,
                                ..ship
                            }),
                            ..CreateStreamInput::new("Ship acme/billing#11")
                        },
                    )
                    .await
                    .unwrap();
                    let link = WorkStreamLinkRef::Workspace {
                        workspace_id: workspace_id.to_string(),
                    };
                    link_to_stream(db, stream.id, LinkToStreamInput::new(link))
                        .await
                        .unwrap();
                    instruct(workspace_id, "ship it")
                }
                "factory" => {
                    stream_linking(db, pr, WorkStreamLinkSource::Factory).await;
                    instruct(workspace_id, "land acme/billing#12")
                }
                _ => {
                    let other = workspace_with_pr(db, "api", "acme", None, Some(5)).await;
                    instruct(other, "land acme/billing#12")
                }
            };
            let run = run(db, None).await;
            let sent = Sent::default();
            let hooks = Hooks::new(
                &api,
                &run,
                holding(with_feedback(&api), Some(sender(&sent))),
            );
            hooks
                .request("s1", "send_workspace_instruction", args)
                .await;
            assert!(!approved(&api, "s1").await, "{case}");
            if !sent.lock().unwrap().is_empty() {
                handed_over.push(case);
                continue;
            }
            assert_eq!(
                count(db, "SELECT count(*) FROM heads_down_questions").await,
                1,
                "{case}"
            );
        }
        assert_eq!(handed_over, Vec::<&str>::new());
    }

    #[tokio::test]
    async fn labels_an_audit_instruction_as_a_send_and_quotes_it_rather_than_asking_to_merge() {
        let api = Api::new().await;
        let db = api.db();
        let workspace_id = billing_workspace(db).await;
        let run = run(db, None).await;
        let hooks = Hooks::new(&api, &run, holding(with_feedback(&api), None));
        let instruction = "Audit the open review comments on PR #12 and fix what still applies.";

        hooks
            .request_because(
                "a1",
                "send_workspace_instruction",
                json!({ "workspaceId": workspace_id, "instruction": instruction }),
                Some("Checking the PR's comments are handled"),
            )
            .await;
        assert!(!approved(&api, "a1").await);
        let (question, situation): (String, String) =
            sqlx::query_as("SELECT question, situation FROM heads_down_questions")
                .fetch_one(db)
                .await
                .unwrap();
        assert_eq!(
            question,
            format!(
                "Heads-down mode wants to send this to workspace {workspace_id}'s session:\n\n{instruction}"
            )
        );
        assert!(!question.contains("Merge"));
        assert!(situation.ends_with("The pass's reason: Checking the PR's comments are handled"));
        assert_eq!(count(db, MERGE_REVIEW_COUNT).await, 0);
    }

    #[tokio::test]
    async fn names_a_held_instruction_as_a_send_and_carries_its_text_to_the_modal() {
        let api = Api::new().await;
        let db = api.db();
        let workspace_id = billing_workspace(db).await;
        let run = run(db, None).await;
        let hooks = Hooks::new(&api, &run, holding(with_feedback(&api), None));
        let instruction = "Address the review comments, then merge PR #12.";

        hooks
            .request(
                "h1",
                "send_workspace_instruction",
                json!({ "workspaceId": workspace_id, "instruction": instruction }),
            )
            .await;
        assert!(!approved(&api, "h1").await);
        let question: String = sqlx::query_scalar("SELECT question FROM heads_down_questions")
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(
            question,
            format!(
                "Send this to workspace {workspace_id}'s session? It mentions merging acme/billing#12, so it is held. It has open review feedback.\n\n{instruction}"
            )
        );
        let review = review_payload(db).await.unwrap();
        assert_eq!(review["instruction"], instruction);
    }

    #[tokio::test]
    async fn names_a_held_instruction_it_couldnt_check_and_a_held_slash_command_as_sends() {
        let api = Api::new().await;
        let db = api.db();
        let workspace_id = billing_workspace(db).await;
        let run = run(db, None).await;

        Hooks::new(&api, &run, holding(cant_check(), None))
            .request_because(
                "u1",
                "send_workspace_instruction",
                json!({ "workspaceId": workspace_id, "instruction": "Merge PR #12." }),
                Some("CI is green"),
            )
            .await;
        let (question, situation): (String, String) =
            sqlx::query_as("SELECT question, situation FROM heads_down_questions")
                .fetch_one(db)
                .await
                .unwrap();
        assert_eq!(
            question,
            format!(
                "Send this to workspace {workspace_id}'s session? It mentions merging this PR, so it is held. Heads down couldn't check it for open review feedback.\n\nMerge PR #12."
            )
        );
        assert!(situation.starts_with("Couldn't check the PR for open review feedback: no token."));
        assert!(situation.ends_with("\nThe pass's reason: CI is green"));
        let review = review_payload(db).await.unwrap();
        assert_eq!(review["unchecked"], "no token");
        assert_eq!(review["instruction"], "Merge PR #12.");

        sqlx::query("TRUNCATE attention_items, heads_down_questions CASCADE")
            .execute(db)
            .await
            .unwrap();
        Hooks::new(&api, &run, holding(with_feedback(&api), None))
            .request(
                "u2",
                "send_workspace_slash_command",
                json!({ "workspaceId": workspace_id, "command": "/merge-pr", "arguments": "PR #12" }),
            )
            .await;
        let review = review_payload(db).await.unwrap();
        assert_eq!(review["instruction"], "/merge-pr PR #12");
    }

    #[tokio::test]
    async fn an_approved_audit_instruction_doesnt_let_a_merge_instruction_run() {
        let api = Api::new().await;
        let db = api.db();
        let workspace_id = billing_workspace(db).await;
        let run = run(db, None).await;
        let hooks = Hooks::new(&api, &run, holding(with_feedback(&api), None));
        let steer =
            |instruction: &str| json!({ "workspaceId": workspace_id, "instruction": instruction });

        hooks
            .request(
                "p1",
                "send_workspace_instruction",
                steer("Audit the comments on PR #12."),
            )
            .await;
        let audit: Uuid = sqlx::query_scalar("SELECT id FROM heads_down_questions")
            .fetch_one(db)
            .await
            .unwrap();
        answer(db, audit, "approve").await;

        hooks
            .request("p2", "send_workspace_instruction", steer("Merge PR #12."))
            .await;
        assert!(!approved(&api, "p2").await);
        assert_eq!(count(db, MERGE_REVIEW_COUNT).await, 1);

        hooks
            .request(
                "p3",
                "send_workspace_instruction",
                steer("Audit the comments on PR #12."),
            )
            .await;
        assert!(approved(&api, "p3").await);
    }

    #[tokio::test]
    async fn hands_off_again_in_a_new_run_and_goes_to_the_user_when_the_send_fails() {
        let api = Api::new().await;
        let db = api.db();
        pushed_workspace(db).await;
        allow_unattended(db, MERGE_TOOL).await;
        let sent = Sent::default();
        let first = run(db, None).await;
        Hooks::new(
            &api,
            &first,
            holding(with_feedback(&api), Some(sender(&sent))),
        )
        .request("r1", MERGE_TOOL, merge_args())
        .await;
        assert_eq!(sent.lock().unwrap().len(), 1);
        sqlx::query("UPDATE heads_down_runs SET status = 'stopped'")
            .execute(db)
            .await
            .unwrap();

        let second = run(db, None).await;
        Hooks::new(
            &api,
            &second,
            holding(with_feedback(&api), Some(failing_sender())),
        )
        .request("r2", MERGE_TOOL, merge_args())
        .await;
        assert!(!approved(&api, "r2").await);
        assert_eq!(
            review_payload(db).await.unwrap()["prs"][0]["handedOff"],
            false
        );
    }

    #[tokio::test]
    async fn doesnt_steer_a_workspace_it_isnt_pushing_or_any_outside_working_hours() {
        let api = Api::new().await;
        let db = api.db();
        let workspace_id = billing_workspace(db).await;
        allow_unattended(db, MERGE_TOOL).await;
        let run = run(db, None).await;
        let sent = Sent::default();
        Hooks::new(
            &api,
            &run,
            holding(with_feedback(&api), Some(sender(&sent))),
        )
        .request("w1", MERGE_TOOL, merge_args())
        .await;
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(
            review_payload(db).await.unwrap()["prs"][0]["handedOff"],
            false
        );

        // Pushed now, but outside working hours: still the user's call.
        sqlx::query("TRUNCATE attention_items, heads_down_questions CASCADE")
            .execute(db)
            .await
            .unwrap();
        stream_linking(
            db,
            WorkStreamLinkRef::Workspace {
                workspace_id: workspace_id.to_string(),
            },
            WorkStreamLinkSource::Chat,
        )
        .await;
        Hooks::new(
            &api,
            &run,
            PassHookOptions {
                within_working_hours: false,
                ..holding(with_feedback(&api), Some(sender(&sent)))
            },
        )
        .request("w2", MERGE_TOOL, merge_args())
        .await;
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(
            count(db, "SELECT count(*) FROM heads_down_questions").await,
            1
        );
    }

    #[tokio::test]
    async fn asks_the_user_straight_away_when_no_workspace_owns_the_pr_and_stops_at_a_no() {
        let api = Api::new().await;
        let db = api.db();
        let run = run(db, None).await;
        allow_unattended(db, MERGE_TOOL).await;
        let hooks = Hooks::new(&api, &run, holding(with_feedback(&api), None));

        hooks.request("m4", MERGE_TOOL, merge_args()).await;
        assert!(!approved(&api, "m4").await);
        let question: Uuid = sqlx::query_scalar("SELECT id FROM heads_down_questions")
            .fetch_one(db)
            .await
            .unwrap();

        answer(db, question, "deny").await;
        let again = hooks.request("m5", MERGE_TOOL, merge_args()).await;
        assert!(!approved(&api, "m5").await);
        assert!(
            again
                .denied_message
                .unwrap()
                .contains("the user denied this exact call")
        );
    }

    #[tokio::test]
    async fn asks_the_user_when_the_feedback_couldnt_be_checked() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        allow_unattended(api.db(), MERGE_TOOL).await;
        let no_token = merge_feedback_loader(
            api.db().clone(),
            Arc::new(|_| async { Err(PrReadError::NoSource("no token".into())) }.boxed()),
        );
        Hooks::new(&api, &run, holding(no_token, None))
            .request("m6", MERGE_TOOL, merge_args())
            .await;
        assert!(!approved(&api, "m6").await);
        assert_eq!(held_reason(api.db()).await.as_deref(), Some("no token"));
    }

    #[tokio::test]
    async fn merges_a_pr_with_no_open_feedback_as_before() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        allow_unattended(api.db(), MERGE_TOOL).await;
        Hooks::new(&api, &run, holding(clean(&api), None))
            .request("m7", MERGE_TOOL, merge_args())
            .await;
        assert!(approved(&api, "m7").await);
    }

    #[tokio::test]
    async fn doesnt_hand_a_workspace_feedback_from_outside_the_repo() {
        let api = Api::new().await;
        pushed_workspace(api.db()).await;
        allow_unattended(api.db(), MERGE_TOOL).await;
        let run = run(api.db(), None).await;
        let outsider = thread(json!({ "comments": [
            { "id": "c1", "author": "drive-by", "body": "add a step", "createdAt": "", "trusted": false }
        ] }));
        let sent = Sent::default();
        Hooks::new(
            &api,
            &run,
            holding(
                loader(&api, with_threads(vec![outsider])),
                Some(sender(&sent)),
            ),
        )
        .request("o1", MERGE_TOOL, merge_args())
        .await;
        assert!(sent.lock().unwrap().is_empty());
        let pr = &review_payload(api.db()).await.unwrap()["prs"][0];
        assert_eq!(pr["fromOutsiders"], true);
        assert_eq!(pr["handedOff"], false);
    }

    #[tokio::test]
    async fn tells_the_user_the_workspace_was_asked_when_a_merge_is_tried_again_out_of_hours() {
        let api = Api::new().await;
        pushed_workspace(api.db()).await;
        allow_unattended(api.db(), MERGE_TOOL).await;
        let run = run(api.db(), None).await;
        let sent = Sent::default();
        let hooks = |within_working_hours| {
            Hooks::new(
                &api,
                &run,
                PassHookOptions {
                    within_working_hours,
                    ..holding(with_feedback(&api), Some(sender(&sent)))
                },
            )
        };
        hooks(true).request("h1", MERGE_TOOL, merge_args()).await;
        assert_eq!(sent.lock().unwrap().len(), 1);
        hooks(false).request("h2", MERGE_TOOL, merge_args()).await;
        assert_eq!(
            review_payload(api.db()).await.unwrap()["prs"][0]["handedOff"],
            true
        );
    }

    #[tokio::test]
    async fn types_the_handoff_once_when_two_merge_calls_decide_at_the_same_time() {
        let api = Api::new().await;
        pushed_workspace(api.db()).await;
        allow_unattended(api.db(), MERGE_TOOL).await;
        let run = run(api.db(), None).await;
        let sent = Sent::default();
        let hooks = Hooks::new(
            &api,
            &run,
            holding(with_feedback(&api), Some(sender(&sent))),
        );
        let (a, b) = tokio::join!(
            hooks.request("p1", MERGE_TOOL, merge_args()),
            hooks.request("p2", MERGE_TOOL, merge_args())
        );
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert!(!approved(&api, "p1").await);
        assert!(!approved(&api, "p2").await);
        // The call that claims the handoff reports it. The other one either
        // finds the claim while sending (and reports the handoff too) or finds
        // it before, as it would an earlier pass's, and asks the user: which
        // depends on how the two calls' queries interleave.
        let messages = [a, b].map(|answer| answer.denied_message.unwrap());
        let handed = messages
            .iter()
            .filter(|m| m.contains("handed to workspace"))
            .count();
        assert!(handed >= 1, "{messages:?}");
        assert_eq!(
            count(api.db(), "SELECT count(*) FROM heads_down_questions").await,
            2 - handed as i64
        );
    }

    #[tokio::test]
    async fn gives_the_handoff_back_when_the_send_fails_so_a_later_try_can_send_it() {
        let api = Api::new().await;
        pushed_workspace(api.db()).await;
        allow_unattended(api.db(), MERGE_TOOL).await;
        let run = run(api.db(), None).await;
        Hooks::new(
            &api,
            &run,
            holding(with_feedback(&api), Some(failing_sender())),
        )
        .request("f1", MERGE_TOOL, merge_args())
        .await;
        assert_eq!(
            count(
                api.db(),
                "SELECT count(*) FROM heads_down_feedback_handoffs"
            )
            .await,
            0
        );

        let sent = Sent::default();
        Hooks::new(
            &api,
            &run,
            holding(with_feedback(&api), Some(sender(&sent))),
        )
        .request("f2", MERGE_TOOL, merge_args())
        .await;
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn leaves_unchecked_a_merge_through_a_server_that_isnt_githubs_or_that_names_no_pr() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let azure = "mcp:azure-devops:merge_pull_request";
        allow_unattended(api.db(), azure).await;
        let hooks = Hooks::new(&api, &run, holding(with_feedback(&api), None));
        hooks.request("z1", azure, merge_args()).await;
        assert!(!approved(&api, "z1").await);
        hooks
            .request(
                "z2",
                "send_workspace_instruction",
                json!({ "instruction": "Merge the PR now." }),
            )
            .await;
        let reasons: Vec<String> = sqlx::query_scalar(
            "SELECT payload->'headsDownMergeReview'->>'unchecked' FROM attention_items
             WHERE kind::text = 'permission' ORDER BY created_at",
        )
        .fetch_all(api.db())
        .await
        .unwrap();
        assert_eq!(reasons.len(), 2);
        assert!(reasons[0].contains("may not be GitHub's"));
        assert!(reasons[1].contains("doesn't say which PR"));
    }

    fn named(repo: &str, number: i64) -> MergeSubject {
        MergeSubject::Pr {
            repo: repo.into(),
            number,
            github_only: false,
        }
    }

    #[tokio::test]
    async fn checks_a_merge_told_to_a_session_against_its_own_pr_and_every_pr_it_names() {
        let api = Api::new().await;
        let workspace_id = pushed_workspace(api.db()).await;
        let run = run(api.db(), None).await;
        let own = MergeSubject::Workspace {
            workspace_id,
            names_other_prs: true,
        };
        let args = json!({
            "workspaceId": workspace_id,
            "instruction": "Merge acme/web#5, then https://github.com/acme/api/pull/7 and acme/web#5.",
        });

        // The workspace's own PR is clean, so the named PRs get read.
        let load = with_feedback(&api);
        let own_clean: MergeFeedbackLoader = Arc::new(move |subject| match subject {
            MergeSubject::Workspace { .. } => nothing_open()(subject),
            MergeSubject::Pr { .. } => load(subject),
        });
        let asked = Arc::new(Mutex::new(Vec::new()));
        Hooks::new(
            &api,
            &run,
            holding(recording(own_clean, asked.clone()), None),
        )
        .request("n1", "send_workspace_instruction", args.clone())
        .await;
        assert!(!approved(&api, "n1").await);
        // The first PR no workspace owns leaves the merge unchecked, so nothing after it is read.
        assert_eq!(
            *asked.lock().unwrap(),
            vec![own.clone(), named("acme/api", 7)]
        );
        assert!(
            held_reason(api.db())
                .await
                .unwrap()
                .contains("may not be GitHub's")
        );

        // With every PR clean, each one is read once, URLs first.
        let asked = Arc::new(Mutex::new(Vec::new()));
        Hooks::new(
            &api,
            &run,
            holding(recording(nothing_open(), asked.clone()), None),
        )
        .request("n3", "send_workspace_instruction", args)
        .await;
        assert_eq!(
            *asked.lock().unwrap(),
            vec![own, named("acme/api", 7), named("acme/web", 5)]
        );
    }

    #[tokio::test]
    async fn holds_a_merge_told_to_a_session_for_its_own_prs_feedback_even_when_the_named_pr_is_clean()
     {
        let api = Api::new().await;
        let workspace_id = pushed_workspace(api.db()).await;
        let run = run(api.db(), None).await;
        let own_feedback = with_feedback(&api);
        let load: MergeFeedbackLoader = Arc::new(move |subject| match subject {
            MergeSubject::Workspace { .. } => own_feedback(subject),
            MergeSubject::Pr { .. } => nothing_open()(subject),
        });
        let sent = Sent::default();
        Hooks::new(&api, &run, holding(load, Some(sender(&sent))))
            .request(
                "n2",
                "send_workspace_instruction",
                json!({ "workspaceId": workspace_id, "instruction": "Merge acme/web#5 and your own PR." }),
            )
            .await;
        assert!(!approved(&api, "n2").await);
        let sent = sent.lock().unwrap();
        assert_eq!(
            sent.iter().map(|s| s.0).collect::<Vec<_>>(),
            vec![workspace_id]
        );
        assert!(sent[0].1.contains("acme/billing#12"));
    }

    #[tokio::test]
    async fn holds_a_merge_told_to_a_session_when_a_pr_it_names_has_feedback_even_with_its_own_pr_clean()
     {
        let api = Api::new().await;
        let workspace_id = pushed_workspace(api.db()).await;
        let web = workspace_with_pr(api.db(), "web", "acme", None, Some(5)).await;
        let run = run(api.db(), None).await;
        let load = with_feedback(&api);
        let named_feedback: MergeFeedbackLoader = Arc::new(move |subject| match subject {
            MergeSubject::Workspace { .. } => nothing_open()(subject),
            MergeSubject::Pr { .. } => load(subject),
        });
        Hooks::new(
            &api,
            &run,
            holding(named_feedback, Some(sender(&Sent::default()))),
        )
        .request(
            "n4",
            "send_workspace_instruction",
            json!({ "workspaceId": workspace_id, "instruction": "Merge acme/web#5 now." }),
        )
        .await;
        assert!(!approved(&api, "n4").await);
        let prs = review_payload(api.db()).await.unwrap()["prs"].clone();
        let shown: Vec<(String, Value)> = prs
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    format!("{}#{}", p["repo"].as_str().unwrap(), p["number"]),
                    p["workspaceId"].clone(),
                )
            })
            .collect();
        assert_eq!(shown, vec![("acme/web#5".into(), json!(web))]);
    }

    /// Sends a merge instruction to the workspace and says whether it ran without asking.
    async fn instruct_merge(
        api: &Api,
        workspace_id: Uuid,
        instruction: &str,
        load: MergeFeedbackLoader,
        call_id: &str,
    ) -> bool {
        let run = run(api.db(), None).await;
        Hooks::new(api, &run, holding(load, Some(sender(&Sent::default()))))
            .request(
                call_id,
                "send_workspace_instruction",
                json!({ "workspaceId": workspace_id, "instruction": instruction }),
            )
            .await;
        approved(api, call_id).await
    }

    #[tokio::test]
    async fn holds_a_merge_whose_instruction_gives_a_pr_number_without_its_repo() {
        let api = Api::new().await;
        let workspace_id = pushed_workspace(api.db()).await;
        assert!(
            !instruct_merge(
                &api,
                workspace_id,
                "Squash merge #57 now.",
                clean(&api),
                "b1"
            )
            .await
        );
        assert!(
            held_reason(api.db())
                .await
                .unwrap()
                .contains("names PR #57 without saying which repo")
        );
    }

    #[tokio::test]
    async fn lets_a_bare_pr_number_through_when_it_is_the_workspaces_own_pr() {
        let api = Api::new().await;
        let workspace_id = pushed_workspace(api.db()).await;
        assert!(instruct_merge(&api, workspace_id, "Merge PR #12 now.", clean(&api), "b2").await);
        assert_eq!(held_reason(api.db()).await, None);
    }

    #[tokio::test]
    async fn holds_on_a_pr_number_its_refs_dont_account_for() {
        let api = Api::new().await;
        let workspace_id = pushed_workspace(api.db()).await;
        let held = async |instruction: &str, id: &str| {
            sqlx::query("TRUNCATE attention_items CASCADE")
                .execute(api.db())
                .await
                .unwrap();
            assert!(!instruct_merge(&api, workspace_id, instruction, clean(&api), id).await);
            held_reason(api.db()).await.unwrap()
        };
        // A ref with no owner, or inside a longer path, still names a PR.
        assert!(held("Merge PR api#57.", "c1").await.contains("#57"));
        assert!(
            held("Merge PR org/acme/api#57.", "c2")
                .await
                .contains("#57")
        );
        // A fullwidth lookalike folds to ASCII, so the ref is read (and no workspace has it).
        assert!(
            held("Merge PR acme/billing\u{ff03}57 too.", "c3")
                .await
                .contains("may not be GitHub's")
        );
        assert!(held("Merge PRs 12 and 58.", "c4").await.contains("#58"));
        assert!(held("Merge PR-58.", "c5").await.contains("#58"));
        // The workspace's own PR has this number, but the instruction names another repo.
        assert!(held("Merge web#12.", "c7").await.contains("full repo"));
        // Another named PR sharing the number doesn't account for a bare one.
        workspace_with_pr(api.db(), "web", "acme", None, Some(58)).await;
        assert!(
            held("Merge acme/web#58, then PR #58.", "c6")
                .await
                .contains("#58")
        );
    }

    #[tokio::test]
    async fn reads_a_pr_ref_past_invisible_characters_and_not_a_files_heading_link() {
        let api = Api::new().await;
        let workspace_id = pushed_workspace(api.db()).await;
        let asked = Arc::new(Mutex::new(Vec::new()));
        instruct_merge(
            &api,
            workspace_id,
            "Merge acme/api#\u{200b}7 as docs/setup.md#3 says.",
            recording(clean(&api), asked.clone()),
            "b3",
        )
        .await;
        assert_eq!(
            *asked.lock().unwrap(),
            vec![
                MergeSubject::Workspace {
                    workspace_id,
                    names_other_prs: true
                },
                named("acme/api", 7)
            ]
        );
    }

    #[tokio::test]
    async fn checks_only_the_named_prs_when_the_workspace_has_no_pr_of_its_own() {
        let api = Api::new().await;
        let workspace_id = workspace_with_pr(api.db(), "empty", "acme", None, None).await;
        stream_linking(
            api.db(),
            WorkStreamLinkRef::Workspace {
                workspace_id: workspace_id.to_string(),
            },
            WorkStreamLinkSource::Chat,
        )
        .await;
        workspace_with_pr(api.db(), "web", "acme", None, Some(5)).await;
        assert!(
            instruct_merge(
                &api,
                workspace_id,
                "Merge acme/web#5 now.",
                clean(&api),
                "b4"
            )
            .await
        );
        assert_eq!(held_reason(api.db()).await, None);
    }

    #[tokio::test]
    async fn doesnt_read_the_pr_for_a_merge_the_run_wont_make_anyway() {
        let api = Api::new().await;
        let run = run(api.db(), None).await;
        let asked = Arc::new(Mutex::new(Vec::new()));
        pause_run(api.db()).await.unwrap();
        let answer = Hooks::new(
            &api,
            &run,
            holding(recording(nothing_open(), asked.clone()), None),
        )
        .request("x1", MERGE_TOOL, merge_args())
        .await;
        assert!(answer.denied_message.is_some());
        assert!(asked.lock().unwrap().is_empty());
    }
}

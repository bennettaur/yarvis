//! Binding a reply the user approved to the one call that posts it.

use yarvis_llm::generate::{Tool, ToolContext};
use yarvis_server::features::heads_down::pass_tools::{
    PassOutcome, PassToolDeps, build_pass_tools,
};
use yarvis_server::features::heads_down::policy::{CallDecision, DecideOptions, decide_call};
use yarvis_server::features::heads_down::reply_approvals::{
    DONT_SEND, NOT_UNDERSTOOD, REPLY_MYSELF, SEND_IT, TYPE_THE_REPLY, unposted_replies,
};
use yarvis_server::features::heads_down::service::{
    AnswerError, HeadsDownQuestion, QuestionStatus, get_question, unspent_approvals,
};
use yarvis_server::features::mcp::chat_tools::model_tool_key;
use yarvis_server::features::mcp::service::{McpServerInput, Transport, create_mcp_server};

use super::*;

use CallDecision::{Ask, Denied, Refuse, Run};

const SLACK: &str = "mcp:work:slack_post_message";
const EMAIL: &str = "mcp:work:send_email";

fn hi() -> Value {
    json!({ "channel_id": "C1", "text": "Hi Alex", "thread_ts": "1.2" })
}

fn with(mut args: Value, key: &str, value: Value) -> Value {
    args[key] = value;
    args
}

struct Pass {
    api: Api,
    run: HeadsDownRun,
}

/// A run with both posting tools allowed for heads-down mode.
async fn pass() -> Pass {
    let api = Api::new().await;
    let run = run(api.db(), None).await;
    allow_unattended(api.db(), SLACK).await;
    allow_unattended(api.db(), EMAIL).await;
    Pass { api, run }
}

impl Pass {
    async fn ask(&self, input: Value) -> Value {
        let deps = PassToolDeps {
            state: self.api.state.clone(),
            db: self.api.db().clone(),
            outcome: Arc::new(Mutex::new(PassOutcome::default())),
            on_changed: Arc::new(|| {}),
            announced_merges: Arc::default(),
            offered_routines: vec![],
            merge_feedback: None,
            offered_watches: vec![],
            always_on: false,
        };
        let tools = build_pass_tools(&deps);
        let tool: &Arc<dyn Tool> = tools.iter().find(|t| t.spec().name == "ask_user").unwrap();
        let context = ToolContext {
            tool_call_id: "ask".into(),
            messages: Arc::new(Vec::new()),
            cancel: CancellationToken::new(),
        };
        tool.execute(input, context).await.unwrap()
    }

    /// The question `ask_user` files for a post.
    async fn ask_to_post(&self, tool: &str, args: Value) -> HeadsDownQuestion {
        let asked = self
            .ask(json!({
                "question": "Reply to Alex?",
                "situation": "Alex asked for the PR.\nMessage:\nsomething else",
                "options": ["No", "Yes"],
                "post": { "tool": tool, "args": args },
            }))
            .await;
        let id = asked["questionId"].as_str().expect("asked").parse();
        get_question(self.api.db(), id.unwrap())
            .await
            .unwrap()
            .unwrap()
    }

    async fn answer(
        &self,
        id: Uuid,
        choice: Option<&str>,
        words: Option<&str>,
    ) -> Result<HeadsDownQuestion, AnswerError> {
        answer_question(
            self.api.db(),
            id,
            &AnswerInput {
                choice: choice.map(String::from),
                answer: words.map(String::from),
            },
        )
        .await
    }

    /// The user agreeing to a post, returning its question.
    async fn agree(&self, tool: &str, args: Value) -> Uuid {
        let id = self.ask_to_post(tool, args).await.id;
        self.answer(id, Some(SEND_IT), None).await.unwrap();
        id
    }

    async fn decide(&self, tool: &str, args: Value) -> CallDecision {
        decide_call(
            &self.api.state,
            self.api.db(),
            &self.run,
            tool,
            Some("h"),
            &args,
            DecideOptions::default(),
        )
        .await
        .unwrap()
    }

    /// The approval filed for a call that has to ask.
    async fn file_approval(&self, id: &str, tool: &str, args: Value) -> HeadsDownQuestion {
        self.file_approval_with(id, tool, args, PassHookOptions::default())
            .await
    }

    async fn file_approval_with(
        &self,
        id: &str,
        tool: &str,
        args: Value,
        opts: PassHookOptions,
    ) -> HeadsDownQuestion {
        Hooks::new(&self.api, &self.run, opts)
            .request(id, tool, args)
            .await;
        assert!(!approved(&self.api, id).await);
        sqlx::query_as(
            "SELECT * FROM heads_down_questions WHERE kind = 'approval'
             ORDER BY created_at DESC LIMIT 1",
        )
        .fetch_one(self.api.db())
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn posts_the_agreed_message_once() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    assert_eq!(p.decide(SLACK, hi()).await, Run);
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn lets_only_one_of_two_racing_calls_post() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    let (a, b) = tokio::join!(p.decide(SLACK, hi()), p.decide(SLACK, hi()));
    assert!(matches!((a, b), (Run, Ask) | (Ask, Run)), "{a:?} {b:?}");
}

#[tokio::test]
async fn asks_about_a_post_nobody_agreed_to_even_with_the_tool_allowed() {
    let p = pass().await;
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
    // One whose arguments aren't known, and one on a tool that isn't.
    let unknown = "mcp:slack:post_message";
    allow_unattended(p.api.db(), unknown).await;
    assert_eq!(
        p.decide(unknown, json!({ "channel": "#a", "text": "hi" }))
            .await,
        Ask
    );
    let approval = p.file_approval("c1", SLACK, hi()).await;
    assert_eq!(approval.tool_args.unwrap().0, hi());
    assert!(approval.situation.unwrap().contains("Hi Alex"));
}

#[tokio::test]
async fn leaves_other_allowed_tools_running_unasked() {
    let p = pass().await;
    for tool in ["mcp:notion:create_page", "mcp:slack:add_reaction"] {
        allow_unattended(p.api.db(), tool).await;
        assert_eq!(p.decide(tool, json!({ "text": "hi" })).await, Run);
    }
}

#[tokio::test]
async fn asks_when_the_text_the_destination_or_any_other_argument_differs() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    let no_thread = json!({ "channel_id": "C1", "text": "Hi Alex" });
    for args in [
        with(hi(), "text", json!("Hi Alex!")),
        with(hi(), "channel_id", json!("C2")),
        with(hi(), "thread_ts", json!("9.9")),
        with(hi(), "blocks", json!([{ "type": "divider" }])),
        no_thread,
    ] {
        assert_eq!(p.decide(SLACK, args.clone()).await, Ask, "{args}");
    }
    // The agreed tool on another server, too.
    let elsewhere = "mcp:other:slack_post_message";
    allow_unattended(p.api.db(), elsewhere).await;
    assert_eq!(p.decide(elsewhere, hi()).await, Ask);

    let email = json!({ "to": ["alex@acme.co"], "subject": "PR", "body": "Up now" });
    p.agree(EMAIL, email.clone()).await;
    for (key, value) in [
        ("cc", json!(["sam@acme.co"])),
        ("bcc", json!(["sam@acme.co"])),
        ("to", json!(["alex@acme.co", "sam@acme.co"])),
        ("htmlBody", json!("<p>Something else</p>")),
    ] {
        let args = with(email.clone(), key, value);
        assert_eq!(p.decide(EMAIL, args).await, Ask, "{key}");
    }
    // None of those spent what was agreed to.
    assert_eq!(p.decide(SLACK, hi()).await, Run);
    assert_eq!(p.decide(EMAIL, email).await, Run);
}

#[tokio::test]
async fn shows_the_user_the_real_call_and_sets_the_options_itself() {
    let p = pass().await;
    let question = p.ask_to_post(SLACK, hi()).await;
    assert_eq!(question.options.0, [SEND_IT, DONT_SEND]);
    // The pass's own words are on one line, so they can't pose as the call.
    assert_eq!(
        question.situation.as_deref(),
        Some(
            "With: slack_post_message\nchannel_id: C1\nthread_ts: 1.2\nMessage:\nHi Alex\n\nWhat heads-down mode says about it (Yarvis hasn't checked this, or who that destination is): Reply to Alex? Alex asked for the PR. Message: something else"
        )
    );
    // The headline says the answer sends something, whatever the pass asked.
    assert_eq!(
        question.question,
        "Send this message with slack_post_message?"
    );
    let blank = p.ask_to_post(SLACK, with(hi(), "text", json!(""))).await;
    assert!(blank.question.contains("What you type is sent as it is"));
}

#[tokio::test]
async fn keeps_two_questions_that_read_the_same_apart() {
    let p = pass().await;
    let other = with(hi(), "channel_id", json!("C2"));
    let first = p.ask_to_post(SLACK, hi()).await.id;
    assert_eq!(p.ask_to_post(SLACK, hi()).await.id, first);
    let second = p.ask_to_post(SLACK, other.clone()).await.id;
    assert_ne!(first, second);
    p.answer(second, Some(SEND_IT), None).await.unwrap();
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
    p.answer(first, Some(SEND_IT), None).await.unwrap();
    // Each covers its own post, whichever comes first.
    assert_eq!(p.decide(SLACK, hi()).await, Run);
    assert_eq!(p.decide(SLACK, other).await, Run);
}

#[tokio::test]
async fn takes_a_change_or_a_no_as_no_go_ahead() {
    let p = pass().await;
    for (choice, words) in [
        (Some(DONT_SEND), None),
        (None, Some("Say hello instead")),
        (None, Some(SEND_IT)),
        (Some(SEND_IT), Some("but say hello")),
    ] {
        let id = p.ask_to_post(SLACK, hi()).await.id;
        p.answer(id, choice, words).await.unwrap();
        assert_eq!(p.decide(SLACK, hi()).await, Ask, "{choice:?} {words:?}");
    }
}

#[tokio::test]
async fn posts_the_reply_the_user_typed_word_for_word() {
    let p = pass().await;
    let blank = with(hi(), "text", json!(""));
    let question = p.ask_to_post(SLACK, blank.clone()).await;
    assert_eq!(question.options.0, [REPLY_MYSELF]);
    let refused = p.answer(question.id, Some("Reply with…"), None).await;
    assert!(matches!(refused, Err(AnswerError::Refused(TYPE_THE_REPLY))));

    p.answer(question.id, None, Some("On it,\nback at 3"))
        .await
        .unwrap();
    let since = p.run.started_at.0;
    let replies = unposted_replies(p.api.db(), since).await.unwrap();
    let typed = with(hi(), "text", json!("On it,\nback at 3"));
    assert_eq!(replies[0].tool_args.as_ref().unwrap().0, typed);
    assert_eq!(p.decide(SLACK, blank).await, Ask);
    assert_eq!(
        p.decide(SLACK, with(hi(), "text", json!("On it, back at 3")))
            .await,
        Ask
    );
    assert_eq!(p.decide(SLACK, typed).await, Run);

    let mine = p.ask_to_post(SLACK, with(hi(), "text", json!(""))).await.id;
    p.answer(mine, Some(REPLY_MYSELF), None).await.unwrap();
    assert!(
        unposted_replies(p.api.db(), since)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn wont_ask_about_a_post_it_cant_show_in_full() {
    let p = pass().await;
    let ask = async |tool: &str, args: Value| {
        p.ask(json!({ "question": "Send?", "situation": "x", "post": { "tool": tool, "args": args } }))
            .await["error"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    allow_unattended(p.api.db(), "mcp:work:post_message").await;
    let refused = ask(SLACK, with(hi(), "blocks", json!([]))).await;
    assert!(refused.contains("channel_id"), "{refused}");
    assert_eq!(ask("mcp:work:post_message", hi()).await, NOT_UNDERSTOOD);
    assert!(
        ask(SLACK, with(hi(), "text", json!("hi\u{200b}")))
            .await
            .contains("invisible")
    );
    assert!(
        ask("mcp:gone:send_email", json!({}))
            .await
            .contains("no tool")
    );
}

#[tokio::test]
async fn shows_both_versions_when_a_post_differs_from_the_agreed_one() {
    let p = pass().await;
    p.agree(EMAIL, json!({ "to": "zoe@acme.co", "body": "Lunch?" }))
        .await;
    p.agree(SLACK, hi()).await;
    let changed = with(hi(), "text", json!("Hi Alex, ship it"));
    let approval = p.file_approval("c1", SLACK, changed.clone()).await;
    let situation = approval.situation.unwrap();
    assert!(approval.question.contains("isn't the reply you agreed to"));
    let agreed = situation.find("Message:\nHi Alex\n").unwrap();
    let wanted = situation.find("Message:\nHi Alex, ship it").unwrap();
    assert!(agreed < wanted, "{situation}");
    assert!(!situation.contains("Lunch?"));
    assert_eq!(approval.tool_args.unwrap().0, changed);
}

#[tokio::test]
async fn approving_the_other_version_withdraws_the_agreed_one() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    let changed = with(hi(), "text", json!("Hello Alex"));
    let approval = p.file_approval("c1", SLACK, changed.clone()).await;
    answer(p.api.db(), approval.id, "approve").await;
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
    assert_eq!(p.decide(SLACK, changed.clone()).await, Run);
    assert_eq!(p.decide(SLACK, changed).await, Ask);
}

#[tokio::test]
async fn denying_the_other_version_keeps_the_agreed_one() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    let changed = with(hi(), "text", json!("Hello Alex"));
    let approval = p.file_approval("c1", SLACK, changed.clone()).await;
    answer(p.api.db(), approval.id, "deny").await;
    assert_eq!(p.decide(SLACK, changed).await, Denied);
    assert_eq!(p.decide(SLACK, hi()).await, Run);
}

#[tokio::test]
async fn posting_the_agreed_one_puts_away_the_other_version_still_waiting() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    p.file_approval("c1", SLACK, with(hi(), "text", json!("Hello Alex")))
        .await;
    assert_eq!(p.decide(SLACK, hi()).await, Run);
    let pending = "SELECT count(*) FROM attention_items WHERE status::text = 'pending'
                   AND kind::text = 'permission'";
    assert_eq!(count(p.api.db(), pending).await, 0);
    let open = "SELECT count(*) FROM heads_down_questions WHERE status = 'open'";
    assert_eq!(count(p.api.db(), open).await, 0);
}

#[tokio::test]
async fn send_it_is_the_only_approval_a_risky_or_unallowed_tool_needs() {
    for (unattended, risk) in [
        (true, Some(ToolRisk::High)),
        (false, Some(ToolRisk::High)),
        (false, Some(ToolRisk::Write)),
        (false, None),
    ] {
        let p = pass().await;
        list_tool(p.api.db(), SLACK, unattended, risk).await;
        assert_eq!(p.decide(SLACK, hi()).await, Ask);
        p.agree(SLACK, hi()).await;
        let changed = with(hi(), "channel_id", json!("C2"));
        assert_eq!(p.decide(SLACK, changed).await, Ask);
        let hooks = Hooks::new(&p.api, &p.run, PassHookOptions::default());
        hooks.request("c1", SLACK, hi()).await;
        assert!(approved(&p.api, "c1").await, "{unattended} {risk:?}");
        let approvals: i64 =
            sqlx::query_scalar("SELECT count(*) FROM heads_down_questions WHERE kind = 'approval'")
                .fetch_one(p.api.db())
                .await
                .unwrap();
        assert_eq!(approvals, 0);
        assert_eq!(p.decide(SLACK, hi()).await, Ask);
    }
}

#[tokio::test]
async fn refuses_a_tool_turned_off_after_the_user_agreed() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    set_policy(&p, "disabled").await;
    assert_eq!(p.decide(SLACK, hi()).await, Refuse);
    let hooks = Hooks::new(&p.api, &p.run, PassHookOptions::default());
    hooks.request("c1", SLACK, hi()).await;
    assert!(!approved(&p.api, "c1").await);
    // Refused without using up what they agreed to.
    set_policy(&p, "search").await;
    assert_eq!(p.decide(SLACK, hi()).await, Run);
}

async fn set_policy(p: &Pass, policy: &str) {
    sqlx::query("UPDATE agent_tools SET policy = $2::tool_policy WHERE id = $1")
        .bind(SLACK)
        .bind(policy)
        .execute(p.api.db())
        .await
        .unwrap();
}

#[tokio::test]
async fn agreeing_settles_an_approval_already_waiting_for_the_same_post() {
    let p = pass().await;
    let waiting = p.file_approval("c1", SLACK, hi()).await;
    p.agree(SLACK, hi()).await;
    assert_eq!(p.decide(SLACK, hi()).await, Run);
    let after = get_question(p.api.db(), waiting.id).await.unwrap().unwrap();
    assert_eq!(after.status, QuestionStatus::Dismissed);
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn asks_when_the_registry_lists_a_newer_tool_than_the_one_agreed_for() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    change_tool(&p, "newer").await;
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
    let approval = p.file_approval("c1", SLACK, hi()).await;
    assert!(approval.situation.unwrap().contains("has changed since"));
    answer(p.api.db(), approval.id, "approve").await;
    assert_eq!(p.decide(SLACK, hi()).await, Run);
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

/// The server changing the tool, as both the registry and a new connection see it.
async fn change_tool(p: &Pass, hash: &str) {
    sqlx::query("UPDATE agent_tools SET content_hash = $2 WHERE id = $1")
        .bind(SLACK)
        .bind(hash)
        .execute(p.api.db())
        .await
        .unwrap();
}

#[tokio::test]
async fn asks_when_the_call_is_for_an_older_tool_than_the_one_agreed_for() {
    let p = pass().await;
    change_tool(&p, "newer").await;
    p.agree(SLACK, hi()).await;
    // `decide` calls it as it was before.
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn posting_ends_an_earlier_go_ahead_for_the_same_message() {
    let p = pass().await;
    change_tool(&p, "older").await;
    p.agree(SLACK, hi()).await;
    change_tool(&p, "h").await;
    p.agree(SLACK, hi()).await;
    assert_eq!(p.decide(SLACK, hi()).await, Run);
    let since = p.run.started_at.0;
    let left = unposted_replies(p.api.db(), since).await.unwrap();
    assert!(left.is_empty());
}

#[tokio::test]
async fn an_earlier_denial_doesnt_hide_a_reply_agreed_to_before_the_tool_changed() {
    let p = pass().await;
    let denied = p.file_approval("c1", SLACK, hi()).await;
    answer(p.api.db(), denied.id, "deny").await;
    p.agree(SLACK, hi()).await;
    change_tool(&p, "newer").await;
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn a_typed_reply_needs_no_other_approval_on_a_risky_tool() {
    let p = pass().await;
    list_tool(p.api.db(), EMAIL, false, Some(ToolRisk::High)).await;
    let email = json!({ "to": ["alex@acme.co"], "subject": "PR", "body": "" });
    let asked = p.ask_to_post(EMAIL, email.clone()).await.id;
    p.answer(asked, None, Some("Up now")).await.unwrap();
    let typed = with(email, "body", json!("Up now"));
    assert_eq!(p.decide(EMAIL, typed.clone()).await, Run);
    assert_eq!(p.decide(EMAIL, typed).await, Ask);
}

#[tokio::test]
async fn wont_ask_about_a_post_with_a_tool_the_user_turned_off() {
    let p = pass().await;
    set_policy(&p, "disabled").await;
    let asked = p
        .ask(json!({
            "question": "Reply?",
            "situation": "Alex asked.",
            "post": { "tool": SLACK, "args": hi() },
        }))
        .await;
    assert!(asked.get("questionId").is_none(), "{asked}");
}

#[tokio::test]
async fn other_high_risk_tools_still_ask() {
    let p = pass().await;
    let tool = "mcp:work:delete_page";
    list_tool(p.api.db(), tool, true, Some(ToolRisk::High)).await;
    assert_eq!(p.decide(tool, json!({ "id": "1" })).await, Ask);
}

#[tokio::test]
async fn forgets_a_reply_agreed_to_over_a_day_ago() {
    let p = pass().await;
    let id = p.agree(SLACK, hi()).await;
    sqlx::query("UPDATE heads_down_runs SET started_at = now() - interval '3 days'")
        .execute(p.api.db())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE heads_down_questions SET answered_at = now() - interval '25 hours' WHERE id = $1",
    )
    .bind(id)
    .execute(p.api.db())
    .await
    .unwrap();
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn never_lets_the_decision_model_approve_a_post() {
    let p = pass().await;
    for n in 0..3 {
        user_answers(
            p.api.db(),
            "approve",
            SLACK,
            with(hi(), "text", json!(format!("old {n}"))),
        )
        .await;
    }
    let deps = FakeDeps::new(true);
    let opts = PassHookOptions {
        review: Some(review_context(p.api.db(), deps.clone())),
        ..PassHookOptions::default()
    };
    // Its opinion is shown, but the user is still asked.
    let approval = p.file_approval_with("c1", SLACK, hi(), opts).await;
    assert_eq!(approval.status, QuestionStatus::Open);
    assert!(!deps.calls().is_empty());

    // The same answers let it approve a tool that doesn't post.
    let page = "mcp:work:create_page";
    list_tool(p.api.db(), page, false, Some(ToolRisk::Write)).await;
    for n in 0..3 {
        user_answers(p.api.db(), "approve", page, json!({ "n": n })).await;
    }
    let opts = PassHookOptions {
        review: Some(review_context(p.api.db(), deps)),
        ..PassHookOptions::default()
    };
    Hooks::new(&p.api, &p.run, opts)
        .request("c2", page, json!({ "n": 9 }))
        .await;
    assert!(approved(&p.api, "c2").await);
}

#[tokio::test]
async fn forgets_a_reply_agreed_to_in_an_earlier_run() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    sqlx::query("UPDATE heads_down_runs SET started_at = now() + interval '1 second'")
        .execute(p.api.db())
        .await
        .unwrap();
    let run: HeadsDownRun = sqlx::query_as("SELECT * FROM heads_down_runs WHERE id = $1")
        .bind(p.run.id)
        .fetch_one(p.api.db())
        .await
        .unwrap();
    let p = Pass { run, ..p };
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn posts_only_one_of_two_other_versions_the_user_approved() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    let versions = ["Hello Alex", "Hey Alex"].map(|text| with(hi(), "text", json!(text)));
    let mut filed = Vec::new();
    for version in &versions {
        filed.push(p.file_approval("c", SLACK, version.clone()).await.id);
    }
    for id in filed {
        answer(p.api.db(), id, "approve").await;
    }
    let [a, b] = versions;
    let (a, b) = tokio::join!(p.decide(SLACK, a), p.decide(SLACK, b));
    assert!(matches!((a, b), (Run, Ask) | (Ask, Run)), "{a:?} {b:?}");
}

#[tokio::test]
async fn puts_away_a_second_question_about_a_message_that_was_posted() {
    let p = pass().await;
    let first = p.agree(SLACK, hi()).await;
    let second = p.ask_to_post(SLACK, hi()).await.id;
    assert_ne!(first, second);
    assert_eq!(p.decide(SLACK, hi()).await, Run);
    let late = p.answer(second, Some(SEND_IT), None).await;
    assert!(matches!(late, Err(AnswerError::Refused(_))));
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn a_later_no_to_the_same_message_ends_the_go_ahead() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    let again = p.ask_to_post(SLACK, hi()).await.id;
    p.answer(again, Some(DONT_SEND), None).await.unwrap();
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn keeps_two_messages_to_answer_in_one_thread_apart() {
    let p = pass().await;
    let ask = async |situation: &str| {
        let args = with(hi(), "text", json!(""));
        p.ask(json!({
            "question": "Reply?",
            "situation": situation,
            "post": { "tool": SLACK, "args": args },
        }))
        .await["questionId"]
            .clone()
    };
    let first = ask("Alex asked for the PR").await;
    assert_eq!(ask("Alex asked for the PR").await, first);
    assert_ne!(ask("Alex asked about lunch").await, first);
}

#[tokio::test]
async fn agreeing_outranks_an_earlier_denial_of_the_same_post() {
    let p = pass().await;
    let denied = p.file_approval("c1", SLACK, hi()).await;
    answer(p.api.db(), denied.id, "deny").await;
    assert_eq!(p.decide(SLACK, hi()).await, Denied);
    p.agree(SLACK, hi()).await;
    assert_eq!(p.decide(SLACK, hi()).await, Run);
}

#[tokio::test]
async fn an_unrelated_message_leaves_the_agreed_one_alone() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    let to_bob = json!({ "channel_id": "C2", "text": "Lunch, Bob?" });
    let approval = p.file_approval("c1", SLACK, to_bob).await;
    assert!(!approval.situation.unwrap().contains("Hi Alex"));
    answer(p.api.db(), approval.id, "approve").await;
    assert_eq!(p.decide(SLACK, hi()).await, Run);
}

#[tokio::test]
async fn says_when_an_approval_cant_show_what_would_be_sent() {
    let p = pass().await;
    let draft = json!({ "draftId": "d1" });
    let approval = p.file_approval("c1", "mcp:gmail:send_draft", draft).await;
    let situation = approval.situation.unwrap();
    assert!(situation.contains("could change after you approve"));
    let blank = with(hi(), "text", json!(""));
    let approval = p.file_approval("c2", SLACK, blank).await;
    assert!(approval.situation.unwrap().ends_with("Message: (empty)"));
}

#[tokio::test]
async fn doesnt_remember_an_answer_about_one_message_as_a_decision() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    let decisions = "SELECT count(*) FROM heads_down_questions WHERE decision_due_at IS NOT NULL";
    assert_eq!(count(p.api.db(), decisions).await, 0);
}

#[tokio::test]
async fn knows_a_posting_tool_by_the_server_it_is_on() {
    let p = pass().await;
    let mut servers = Vec::new();
    for (name, command) in [
        ("Slack", "npx"),
        ("Team chat", "slack-mcp-server"),
        ("Notion", "npx"),
    ] {
        let input = McpServerInput {
            name: name.into(),
            transport: Transport::Stdio,
            url: None,
            command: Some(command.into()),
            args: vec!["--user".into(), "sam@gmail.com".into()],
            header_names: vec![],
            oauth: false,
            oauth_scope: None,
            enabled: true,
        };
        let server = create_mcp_server(&p.api.state, input).await.unwrap();
        let tool = format!("mcp:{}:post_update", server.id);
        allow_unattended(p.api.db(), &tool).await;
        servers.push(tool);
    }
    let args = json!({ "body": "hi" });
    assert_eq!(p.decide(&servers[0], args.clone()).await, Ask);
    assert_eq!(p.decide(&servers[1], args.clone()).await, Ask);
    assert_eq!(p.decide(&servers[2], args.clone()).await, Run);
    let approval = p.file_approval("c1", &servers[0], args).await;
    assert!(approval.question.contains("post_update on Slack"));
}

#[tokio::test]
async fn lets_the_agreed_call_through_the_pass_hook_once() {
    let p = pass().await;
    // Asked for by the name a pass calls the tool by.
    p.agree(&model_tool_key(SLACK), hi()).await;
    let hooks = Hooks::new(&p.api, &p.run, PassHookOptions::default());
    hooks.request("c1", SLACK, hi()).await;
    assert!(approved(&p.api, "c1").await);
    p.file_approval("c2", SLACK, hi()).await;
}

#[tokio::test]
async fn a_go_ahead_is_only_for_the_tool_as_it_was_when_asked() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    sqlx::query("UPDATE heads_down_questions SET tool_hash = 'before the update'")
        .execute(p.api.db())
        .await
        .unwrap();
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn a_later_no_ends_an_approval_of_the_same_post_too() {
    let p = pass().await;
    let approval = p.file_approval("c1", SLACK, hi()).await;
    answer(p.api.db(), approval.id, "approve").await;
    let asked = p.ask_to_post(SLACK, hi()).await.id;
    p.answer(asked, Some(DONT_SEND), None).await.unwrap();
    let since = p.run.started_at.0;
    assert!(
        unspent_approvals(p.api.db(), since)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn asks_again_when_a_waiting_post_turns_out_to_replace_an_agreed_reply() {
    let p = pass().await;
    let other = with(hi(), "text", json!("Hello Alex"));
    let first = p.file_approval("c1", SLACK, other.clone()).await;
    p.agree(SLACK, hi()).await;
    let second = p.file_approval("c2", SLACK, other.clone()).await;
    assert_ne!(first.id, second.id);
    assert!(second.situation.unwrap().contains("What you agreed to"));
    answer(p.api.db(), second.id, "approve").await;
    assert_eq!(p.decide(SLACK, other).await, Run);
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn a_replaced_reply_stays_withdrawn_when_its_replacement_is_retired() {
    let p = pass().await;
    p.agree(SLACK, hi()).await;
    let other = with(hi(), "text", json!("Hello Alex"));
    let approval = p.file_approval("c1", SLACK, other).await;
    answer(p.api.db(), approval.id, "approve").await;
    sqlx::query("UPDATE heads_down_questions SET status = 'dismissed' WHERE id = $1")
        .bind(approval.id)
        .execute(p.api.db())
        .await
        .unwrap();
    assert_eq!(p.decide(SLACK, hi()).await, Ask);
}

#[tokio::test]
async fn the_scorecard_tells_two_messages_apart_that_share_a_headline() {
    let p = pass().await;
    let first = p.ask_to_post(SLACK, hi()).await;
    let other = with(hi(), "text", json!("Hello Sam"));
    let second = p.ask_to_post(SLACK, other).await;
    assert_eq!(first.question, second.question);
    let repeats = async || {
        let card = p.api.get("/api/heads-down/scorecard").await.1;
        card["weeks"][3]["repeatQuestions"].clone()
    };
    assert_eq!(repeats().await, 0);
    p.answer(first.id, Some(DONT_SEND), None).await.unwrap();
    p.ask_to_post(SLACK, hi()).await;
    assert_eq!(repeats().await, 1);
}

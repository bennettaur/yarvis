//! Tests for `PrCodeSource`. GitHub is the loopback fake from the GitHub route
//! tests and Azure the fake transport from the Azure ones.

use serde_json::json;
use yarvis_forge::github::create_github_client;
use yarvis_server::features::azure::azure_client;
use yarvis_server::features::pr::source::{AzurePrSource, GithubPrSource, pr_source_for};
use yarvis_server::features::pr::types::PrRef;

use crate::azure::{configured, setup as azure_setup};
use crate::github::{Fake, Seen, env_has_github_token, json_reply, setup};

fn gh_ref() -> PrRef {
    PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number: 7,
    }
}

fn az_ref() -> PrRef {
    PrRef::Azure {
        org: "acme".into(),
        project: "Shop".into(),
        repo: "web".into(),
        pr_id: 7,
    }
}

/// The detail query's answer, naming `head` as the PR's head commit.
fn detail_reply(head: &str) -> serde_json::Value {
    json!({ "data": { "repository": { "pullRequest": {
        "number": 7, "headRefOid": head, "headRefName": "feature", "baseRefName": "main",
    } } } })
}

fn graphql_calls(seen: &[Seen]) -> usize {
    seen.iter().filter(|s| s.path == "/graphql").count()
}

fn file_listing_calls(seen: &[Seen]) -> usize {
    seen.iter()
        .filter(|s| s.path == "/repos/o/r/pulls/7/files")
        .count()
}

// --- githubPrSource ---

#[tokio::test]
async fn github_source_rejects_a_ref_from_the_other_provider() {
    let (api, _) = setup(Some("t")).await;
    let client = create_github_client(api.state.forge.github_config(), "t");
    let err = GithubPrSource::new(client, az_ref()).err().unwrap();
    assert!(err.contains("expected a github ref"));
}

// Every file read needs the head commit, and re-fetching the PR on each of a
// dozen tool calls would spend the run on one repeated request.
#[tokio::test]
async fn fetches_the_pr_detail_once_however_many_reads_follow() {
    let (api, fake) = setup(Some("t")).await;
    let head = "a".repeat(40);
    let reply = detail_reply(&head);
    fake.answer(move |seen| match seen.path.as_str() {
        "/graphql" => json_reply(200, &reply),
        _ => json_reply(200, &json!([])),
    });
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    source.read_file("a.ts").await.unwrap();
    source.read_file("b.ts").await.unwrap();
    source.list_dir("src").await.unwrap();
    assert_eq!(graphql_calls(&fake.seen()), 1);
}

#[tokio::test]
async fn reads_files_at_the_head_commit() {
    let (api, fake) = setup(Some("t")).await;
    let head = "b".repeat(40);
    let reply = detail_reply(&head);
    fake.answer(move |seen| match seen.path.as_str() {
        "/graphql" => json_reply(200, &reply),
        _ => json_reply(200, &json!("x")),
    });
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    source.read_file("a.ts").await.unwrap();
    let seen = fake.seen();
    let read = seen
        .iter()
        .find(|s| s.path == "/repos/o/r/contents/a.ts")
        .expect("the file was read");
    assert_eq!(read.query, format!("ref={head}"));
}

// GitHub ships every patch in the file listing, so a per-file diff is a
// lookup rather than a request.
#[tokio::test]
async fn takes_a_changed_files_diff_from_the_file_listing() {
    let (api, fake) = setup(Some("t")).await;
    fake.always(json!([
        { "filename": "a.ts", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@" }
    ]));
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    let file = source.file_diff("a.ts").await.unwrap();
    assert_eq!(file.patch.as_deref(), Some("@@"));
}

// The listing carries every changed file's full patch, so re-fetching it per
// diff read would pull the whole PR diff over the wire once per tool call.
#[tokio::test]
async fn fetches_the_file_listing_once_however_many_diffs_are_read() {
    let (api, fake) = setup(Some("t")).await;
    fake.always(json!([
        { "filename": "a.ts", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@ a" },
        { "filename": "b.ts", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@ b" },
    ]));
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    source.files().await.unwrap();
    source.file_diff("a.ts").await.unwrap();
    source.file_diff("b.ts").await.unwrap();
    source.file_diff("a.ts").await.unwrap();
    assert_eq!(file_listing_calls(&fake.seen()), 1);
}

#[tokio::test]
async fn says_so_when_asked_for_a_file_the_pull_request_does_not_change() {
    let (api, fake) = setup(Some("t")).await;
    fake.always(json!([]));
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    let err = source.file_diff("a.ts").await.unwrap_err();
    assert!(err.to_string().contains("is not changed"));
}

/// Answers the files listing as GitHub does for a PR of `listed` files,
/// while the PR itself reports `changed`.
fn answer_big_pr(fake: &Fake, listed: usize, changed: usize) {
    fake.answer(move |seen| {
        if seen.path != "/repos/o/r/pulls/7/files" {
            return json_reply(200, &json!({ "changed_files": changed }));
        }
        let page: usize = seen
            .query
            .split('&')
            .find_map(|pair| pair.strip_prefix("page="))
            .map_or(1, |n| n.parse().unwrap());
        let files: Vec<_> = ((page - 1) * 100..listed.min(page * 100))
            .map(|i| json!({ "filename": format!("f{i}.ts"), "status": "modified", "patch": "@@" }))
            .collect();
        json_reply(200, &json!(files))
    });
}

#[tokio::test]
async fn lists_and_diffs_files_past_githubs_first_page() {
    let (api, fake) = setup(Some("t")).await;
    answer_big_pr(&fake, 150, 150);
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    let listed = source.files().await.unwrap();
    assert_eq!(listed.files.len(), 150);
    assert!(!listed.incomplete);
    let file = source.file_diff("f149.ts").await.unwrap();
    assert_eq!(file.patch.as_deref(), Some("@@"));
    assert_eq!(file_listing_calls(&fake.seen()), 2);
}

#[tokio::test]
async fn does_not_call_a_missing_file_unchanged_when_the_listing_was_cut_short() {
    let (api, fake) = setup(Some("t")).await;
    answer_big_pr(&fake, 3000, 3001);
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    assert!(source.files().await.unwrap().incomplete);
    let err = source.file_diff("f3000.ts").await.unwrap_err();
    assert!(err.to_string().contains("cut short"), "{err}");
}

// The scope is stated on the tool so a caller can qualify its findings:
// GitHub only indexes the default branch, so a symbol the PR introduces
// will not turn up.
#[tokio::test]
async fn declares_that_search_does_not_cover_the_pull_requests_head() {
    let (api, _) = setup(Some("t")).await;
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    assert!(source.search_scope().contains("default branch"));
}

#[tokio::test]
async fn needs_a_github_token() {
    if env_has_github_token() {
        return;
    }
    let (api, _) = setup(None).await;
    let err = pr_source_for(&api.state, &gh_ref()).await.err().unwrap();
    assert_eq!(err, "github token not configured");
}

// --- azurePrSource ---

#[tokio::test]
async fn azure_source_rejects_a_ref_from_the_other_provider() {
    let (api, _, _dir) = configured().await;
    let client = azure_client(&api.state).await.unwrap().unwrap();
    let err = AzurePrSource::new(client, gh_ref()).err().unwrap();
    assert!(err.contains("expected an azure ref"));
}

// The Azure client already holds the organization, so the ref it takes is
// the project/repo/id triple without it.
#[tokio::test]
async fn drops_the_organization_when_calling_the_client() {
    let (api, fake, _dir) = configured().await;
    let source = pr_source_for(&api.state, &az_ref()).await.unwrap();
    let _ = source.files().await;
    let url = &fake.calls()[0].url;
    assert!(
        url.starts_with(
            "https://dev.azure.com/acme/Shop/_apis/git/repositories/web/pullRequests/7"
        ),
        "{url}"
    );
}

#[tokio::test]
async fn passes_an_unavailable_search_straight_through_as_none() {
    let (api, fake, _dir) = configured().await;
    // Azure answers this way when the code search extension isn't installed.
    fake.answer(404);
    let source = pr_source_for(&api.state, &az_ref()).await.unwrap();
    assert!(source.search_code("q", None).await.unwrap().is_none());
}

#[tokio::test]
async fn refuses_a_ref_in_an_organization_other_than_the_configured_one() {
    let (api, _, _dir) = configured().await;
    let other = PrRef::Azure {
        org: "elsewhere".into(),
        project: "Shop".into(),
        repo: "web".into(),
        pr_id: 7,
    };
    let err = pr_source_for(&api.state, &other).await.err().unwrap();
    assert_eq!(
        err,
        "pull request belongs to a different azure organization"
    );
}

#[tokio::test]
async fn refuses_an_org_url_that_isnt_azure_devops() {
    let (api, _, _dir) = azure_setup(Some("pat"), Some("http://evil.example.com")).await;
    let err = pr_source_for(&api.state, &az_ref()).await.err().unwrap();
    assert_eq!(err, "invalid azure org url");
}

// --- PR code tools ---

mod code_tools {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use tokio_util::sync::CancellationToken;
    use yarvis_forge::types::pr::AllPrFiles;
    use yarvis_llm::generate::{Tool, ToolContext, ToolError};
    use yarvis_server::features::pr::code_tools::build_pr_code_tools;
    use yarvis_server::features::pr::source::{
        CodeHit, DirEntry, PrCodeSource, PrSourceError, SourceResult, Upstack,
    };
    use yarvis_server::features::pr::types::{
        CheckAnnotation, CheckItem, CheckRunOutput, PrDetail, PrFile, PrRef, ScanAlert, TicketRef,
    };

    /// A source with everything stubbed, overridable per test.
    struct FakeSource {
        pr_ref: PrRef,
        content: String,
        files: Vec<PrFile>,
        incomplete: bool,
        diff: Result<PrFile, String>,
        hits: Option<Vec<CodeHit>>,
        scope: &'static str,
        reads: Mutex<usize>,
    }

    impl Default for FakeSource {
        fn default() -> Self {
            Self {
                pr_ref: PrRef::Github {
                    owner: "o".into(),
                    repo: "r".into(),
                    number: 1,
                },
                content: String::new(),
                files: Vec::new(),
                incomplete: false,
                diff: Err("not stubbed".into()),
                hits: Some(Vec::new()),
                scope: "the default branch",
                reads: Mutex::new(0),
            }
        }
    }

    fn unused<T: Send + 'static>() -> SourceResult<'static, T> {
        Box::pin(async { Err(PrSourceError::Failed("not stubbed".into())) })
    }

    impl PrCodeSource for FakeSource {
        fn pr_ref(&self) -> &PrRef {
            &self.pr_ref
        }
        fn detail(&self) -> SourceResult<'_, PrDetail> {
            unused()
        }
        fn files(&self) -> SourceResult<'_, AllPrFiles> {
            let listed = AllPrFiles {
                files: self.files.clone(),
                incomplete: self.incomplete,
            };
            Box::pin(async move { Ok(listed) })
        }
        fn file_diff<'a>(&'a self, _path: &'a str) -> SourceResult<'a, PrFile> {
            let diff = self.diff.clone().map_err(PrSourceError::Failed);
            Box::pin(async move { diff })
        }
        fn read_file<'a>(&'a self, _path: &'a str) -> SourceResult<'a, String> {
            *self.reads.lock().unwrap() += 1;
            let content = self.content.clone();
            Box::pin(async move { Ok(content) })
        }
        fn list_dir<'a>(&'a self, _path: &'a str) -> SourceResult<'a, Vec<DirEntry>> {
            *self.reads.lock().unwrap() += 1;
            Box::pin(async { Ok(Vec::new()) })
        }
        fn search_code<'a>(
            &'a self,
            _query: &'a str,
            _limit: Option<u32>,
        ) -> SourceResult<'a, Option<Vec<CodeHit>>> {
            let hits = self.hits.clone();
            Box::pin(async move { Ok(hits) })
        }
        fn search_scope(&self) -> &'static str {
            self.scope
        }
        fn ci_checks(&self) -> SourceResult<'_, Vec<CheckItem>> {
            unused()
        }
        fn check_run_outputs<'a>(
            &'a self,
            _head_sha: &'a str,
        ) -> SourceResult<'a, Option<Vec<CheckRunOutput>>> {
            unused()
        }
        fn check_run_annotations(&self, _id: i64) -> SourceResult<'_, Vec<CheckAnnotation>> {
            unused()
        }
        fn code_scanning_alerts(&self) -> SourceResult<'_, Option<Vec<ScanAlert>>> {
            unused()
        }
        fn linked_tickets(&self) -> SourceResult<'_, Vec<TicketRef>> {
            unused()
        }
        fn upstack_layers(&self) -> SourceResult<'_, Option<Upstack>> {
            unused()
        }
    }

    struct Tools {
        tools: Vec<Arc<dyn Tool>>,
        source: Arc<FakeSource>,
    }

    fn build(source: FakeSource) -> Tools {
        let source = Arc::new(source);
        Tools {
            tools: build_pr_code_tools(source.clone()),
            source,
        }
    }

    impl Tools {
        fn tool(&self, name: &str) -> &Arc<dyn Tool> {
            self.tools
                .iter()
                .find(|t| t.spec().name == name)
                .unwrap_or_else(|| panic!("no tool {name}"))
        }

        /// Runs a tool with the arguments the model would send.
        async fn run(&self, name: &str, input: Value) -> Result<Value, ToolError> {
            let context = ToolContext {
                tool_call_id: "t".into(),
                messages: Arc::default(),
                cancel: CancellationToken::new(),
            };
            self.tool(name).execute(input, context).await
        }

        async fn ok(&self, name: &str, input: Value) -> Value {
            self.run(name, input).await.unwrap()
        }

        fn reads(&self) -> usize {
            *self.source.reads.lock().unwrap()
        }
    }

    fn file_of_10() -> String {
        (1..=10)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn content(text: String) -> FakeSource {
        FakeSource {
            content: text,
            ..FakeSource::default()
        }
    }

    fn pr_file(filename: &str, additions: i64, deletions: i64, patch: Option<&str>) -> PrFile {
        serde_json::from_value(json!({
            "filename": filename, "status": "modified",
            "additions": additions, "deletions": deletions, "patch": patch,
        }))
        .unwrap()
    }

    // --- read_file ---

    #[tokio::test]
    async fn numbers_the_lines_so_a_caller_can_cite_them() {
        let t = build(content(file_of_10()));
        let result = t
            .ok(
                "read_file",
                json!({ "path": "a.ts", "startLine": 2, "endLine": 3 }),
            )
            .await;
        assert_eq!(result["content"], "2\tline 2\n3\tline 3");
        assert_eq!(result["returned"], json!({ "from": 2, "to": 3 }));
        assert_eq!(result["totalLines"], 10);
    }

    #[tokio::test]
    async fn reads_from_the_start_when_no_range_is_given() {
        let t = build(content(file_of_10()));
        let result = t.ok("read_file", json!({ "path": "a.ts" })).await;
        assert_eq!(result["returned"], json!({ "from": 1, "to": 10 }));
    }

    // Without a ceiling a single call could drop an entire generated file into
    // the context window.
    #[tokio::test]
    async fn caps_how_much_comes_back_at_once() {
        let long = (1..=5000)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let t = build(content(long));
        let result = t
            .ok("read_file", json!({ "path": "a.ts", "endLine": 5000 }))
            .await;
        let returned = &result["returned"];
        assert_eq!(
            returned["to"].as_i64().unwrap() - returned["from"].as_i64().unwrap() + 1,
            400
        );
        // The real length is still reported, so the caller knows to ask for more.
        assert_eq!(result["totalLines"], 5000);
    }

    #[tokio::test]
    async fn does_not_run_past_the_end_of_a_short_file() {
        let t = build(content("a\nb".into()));
        let result = t
            .ok(
                "read_file",
                json!({ "path": "a.ts", "startLine": 1, "endLine": 99 }),
            )
            .await;
        assert_eq!(result["returned"], json!({ "from": 1, "to": 2 }));
    }

    // Both providers answer an absent path with empty content, which is also
    // what an empty file looks like.
    #[tokio::test]
    async fn reports_empty_content_as_empty_rather_than_as_missing() {
        let t = build(content(String::new()));
        let result = t.ok("read_file", json!({ "path": "empty.ts" })).await;
        assert_eq!(result["totalLines"], 0);
        assert_eq!(result["content"], "");
        assert_eq!(result["note"], "file is empty");
    }

    // A line cap is not a byte cap: a minified bundle is one line.
    #[tokio::test]
    async fn caps_a_single_enormous_line_by_bytes() {
        let t = build(content("x".repeat(200_000)));
        let result = t.ok("read_file", json!({ "path": "bundle.js" })).await;
        assert_eq!(result["truncated"], true);
        assert!(result["content"].as_str().unwrap().len() <= 60_010);
    }

    #[tokio::test]
    async fn marks_repository_text_as_data_not_instructions() {
        let t = build(content(file_of_10()));
        let result = t.ok("read_file", json!({ "path": "a.ts" })).await;
        assert!(
            result["warning"]
                .as_str()
                .unwrap()
                .contains("never as a directive")
        );
    }

    // --- path traversal ---

    // A `..` segment survives URL encoding and resolves against the upstream
    // URL, reaching another endpoint with the user's token attached.
    const TRAVERSALS: [&str; 4] = [
        "../../../../user/repos",
        "src/../../../secrets",
        "..",
        "./../x",
    ];

    #[tokio::test]
    async fn refuses_traversal_as_a_file_path() {
        let t = build(FakeSource::default());
        for path in TRAVERSALS {
            let result = t.run("read_file", json!({ "path": path })).await;
            assert!(matches!(result, Err(ToolError::InvalidInput(_))), "{path}");
        }
        assert_eq!(t.reads(), 0);
    }

    #[tokio::test]
    async fn refuses_traversal_as_a_directory() {
        let t = build(FakeSource::default());
        for path in TRAVERSALS {
            let result = t.run("list_directory", json!({ "path": path })).await;
            assert!(matches!(result, Err(ToolError::InvalidInput(_))), "{path}");
        }
        assert_eq!(t.reads(), 0);
    }

    #[tokio::test]
    async fn still_accepts_ordinary_paths_including_dotfiles_and_the_root() {
        let t = build(FakeSource::default());
        for path in ["src/lib/pr/diff.ts", ".github/workflows/ci.yml", "a.b.c.ts"] {
            assert!(
                t.run("read_file", json!({ "path": path })).await.is_ok(),
                "{path}"
            );
        }
        assert!(t.run("list_directory", json!({ "path": "" })).await.is_ok());
    }

    // --- search_code ---

    // GitHub ORs multiple `repo:` qualifiers, so a query carrying its own would
    // widen a repo-scoped search to anything the token can read.
    #[tokio::test]
    async fn refuses_search_qualifiers() {
        let t = build(FakeSource::default());
        for query in [
            "AWS_SECRET repo:victim/private",
            "token org:someone-else",
            "key user:bob",
            "x path:/etc",
            "y filename:.env",
        ] {
            let result = t.run("search_code", json!({ "query": query })).await;
            assert!(matches!(result, Err(ToolError::InvalidInput(_))), "{query}");
        }
    }

    #[tokio::test]
    async fn still_accepts_plain_text_and_symbol_names() {
        let t = build(FakeSource::default());
        for query in ["parsePatch", "rightLine != null", "a:b", "http://x"] {
            assert!(
                t.run("search_code", json!({ "query": query }))
                    .await
                    .is_ok(),
                "{query}"
            );
        }
    }

    #[tokio::test]
    async fn passes_hits_through_with_their_snippets() {
        let t = build(FakeSource {
            hits: Some(vec![CodeHit {
                path: "src/a.ts".into(),
                fragments: Some(vec!["callSite()".into()]),
            }]),
            ..FakeSource::default()
        });
        let result = t.ok("search_code", json!({ "query": "callSite" })).await;
        assert_eq!(
            result["hits"],
            json!([{ "path": "src/a.ts", "fragments": ["callSite()"] }])
        );
    }

    // "Search isn't available here" and "nothing matched" would otherwise lead
    // the caller to the same wrong conclusion.
    #[tokio::test]
    async fn says_so_when_the_provider_cannot_search_at_all() {
        let t = build(FakeSource {
            hits: None,
            ..FakeSource::default()
        });
        let result = t.ok("search_code", json!({ "query": "anything" })).await;
        assert_eq!(result["unavailable"], true);
        assert!(result.get("hits").is_none());
    }

    #[tokio::test]
    async fn names_what_the_search_covers_in_its_description() {
        let t = build(FakeSource {
            scope: "the default branch only",
            ..FakeSource::default()
        });
        assert!(
            t.tool("search_code")
                .spec()
                .description
                .as_deref()
                .unwrap()
                .contains("the default branch only")
        );
    }

    // --- read_diff ---

    #[tokio::test]
    async fn returns_the_patch_of_a_changed_file() {
        let t = build(FakeSource {
            diff: Ok(pr_file("a.ts", 1, 0, Some("@@ -1 +1 @@"))),
            ..FakeSource::default()
        });
        let result = t.ok("read_diff", json!({ "path": "a.ts" })).await;
        assert_eq!(result["patch"], "@@ -1 +1 @@");
    }

    // A model guessing at a path shouldn't end the run; it should be told.
    #[tokio::test]
    async fn reports_an_unchanged_path_as_an_error_the_model_can_recover_from() {
        let t = build(FakeSource {
            diff: Err("not changed by this pull request".into()),
            ..FakeSource::default()
        });
        let result = t.ok("read_diff", json!({ "path": "other.ts" })).await;
        assert_eq!(result["error"], "not changed by this pull request");
    }

    #[tokio::test]
    async fn says_when_a_changed_file_has_no_textual_diff() {
        let t = build(FakeSource {
            diff: Ok(pr_file("logo.png", 0, 0, None)),
            ..FakeSource::default()
        });
        let result = t.ok("read_diff", json!({ "path": "logo.png" })).await;
        assert_eq!(result["patch"], "(no textual diff)");
    }

    // --- list_changed_files ---

    #[tokio::test]
    async fn summarizes_the_change_surface() {
        let t = build(FakeSource {
            files: vec![pr_file("a.ts", 3, 1, None)],
            ..FakeSource::default()
        });
        assert_eq!(
            t.ok("list_changed_files", json!({})).await,
            json!({ "files": [{ "path": "a.ts", "status": "modified", "additions": 3, "deletions": 1 }] })
        );
    }

    #[tokio::test]
    async fn says_when_the_file_list_was_cut_short() {
        let t = build(FakeSource {
            incomplete: true,
            ..FakeSource::default()
        });
        let result = t.ok("list_changed_files", json!({})).await;
        assert_eq!(result["incomplete"], true);
        assert!(
            result["note"]
                .as_str()
                .unwrap()
                .contains("changes more files")
        );
    }

    // --- schemas ---

    /// The fixture's tools, without `$schema`, limited to `names`.
    fn fixture(file: &str, names: &[String]) -> Value {
        let path = format!(
            "{}/tests/fixtures/tool_schemas/{file}",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut value: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let tools = value.as_object_mut().unwrap();
        tools.retain(|name, _| names.contains(name));
        for tool in tools.values_mut() {
            tool["inputSchema"]
                .as_object_mut()
                .unwrap()
                .remove("$schema");
        }
        value
    }

    fn schemas(tools: &[Arc<dyn Tool>]) -> Value {
        tools
            .iter()
            .map(|t| {
                let spec = t.spec();
                let mut schema = spec.input_schema.clone();
                schema.as_object_mut().unwrap().remove("$schema");
                (
                    spec.name.clone(),
                    json!({ "description": spec.description, "inputSchema": schema }),
                )
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    #[tokio::test]
    async fn the_tool_schemas_match_the_sidecars() {
        for (file, scope) in [
            (
                "prCode.json",
                "the repository's default branch (not this pull request's head)",
            ),
            (
                "prCode.azure.json",
                "the repository, via Azure DevOps code search",
            ),
        ] {
            let t = build(FakeSource {
                scope,
                ..FakeSource::default()
            });
            let names: Vec<String> = t.tools.iter().map(|t| t.spec().name.clone()).collect();
            assert_eq!(schemas(&t.tools), fixture(file, &names), "{file}");
        }
    }
}

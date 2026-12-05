//! Tests for specialists and the decision playground. Ported from
//! `sidecar/src/agents/catalog.test.ts`, `decide.test.ts`, `run.test.ts` and
//! `decisionPlaygroundRoutes.test.ts`; the frontmatter tests are unit tests in
//! `features/agents/frontmatter.rs`.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{Value, json};
use yarvis_server::features::agents::catalog::{
    SpecialistCatalog, SpecialistDefinition, SpecialistKind, SpecialistSource, find_in,
    load_catalog, parse_specialist, search_specialists,
};
use yarvis_server::features::agents::{self, State};

use crate::common::features::Api;

/// Tools the shipped definitions name that other modules haven't ported yet.
/// Added to the registry's names for the catalogue tests, so they test the
/// catalogue rather than which tools exist;
/// `ships_built_ins_that_name_only_registered_tools` checks the real set.
const NOT_YET_PORTED_TOOLS: &[&str] = &[
    "find_dangling_work",
    "suggest_next_work",
    "list_pr_reviews",
    "find_review_candidates",
    "list_workspaces",
    "get_workspace_status",
    "jira_search_issues",
    "jira_get_issue",
    "jira_create_issue",
    "read_pr_for_merge_review",
    "read_pr_file_for_merge_review",
    "post_merge_review",
];

/// User definitions in a fresh temp folder, loaded against the registry's
/// tool names plus [`NOT_YET_PORTED_TOOLS`].
struct Agents {
    known: HashSet<String>,
    dir: tempfile::TempDir,
}

impl Agents {
    async fn new() -> Self {
        let mut known = agents::known_tools(&Api::without_db().await.state);
        known.extend(NOT_YET_PORTED_TOOLS.iter().map(|t| t.to_string()));
        Self {
            known,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, file: &str) -> String {
        self.dir.path().join(file).display().to_string()
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.dir.path().join(format!("{name}.md")), content).unwrap();
    }

    async fn reload(&self) -> SpecialistCatalog {
        load_catalog(self.dir.path(), &self.known).await
    }

    async fn find(&self, name: &str) -> Option<SpecialistDefinition> {
        find_in(&self.reload().await.specialists, name).cloned()
    }

    async fn search(&self, query: &str) -> Vec<String> {
        search_specialists(&self.reload().await.specialists, query, 5)
            .into_iter()
            .map(|m| m.specialist.name)
            .collect()
    }
}

async fn parser() -> impl Fn(&str) -> Result<Value, String> {
    let known = agents::known_tools(&Api::without_db().await.state);
    move |content: &str| {
        parse_specialist("x.md", content, SpecialistSource::User, &known)
            .map(|d| serde_json::to_value(d).unwrap())
            .map_err(|e| e.to_string())
    }
}

fn assert_matches(actual: &Value, expected: Value) {
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(&actual[key], value, "{key} in {actual}");
    }
}

fn assert_fails(result: Result<Value, String>, message: &str) {
    let error = result.expect_err("expected a parse error");
    assert!(error.contains(message), "{error:?} lacks {message:?}");
}

mod parsing_one_definition {
    use super::*;

    const VALID: &str = "---\nname: ticket-tidier\ndescription: Tidies tickets.\ntools: [list_tasks, recall]\nmodel: anthropic/claude-sonnet-5\nmaxSteps: 6\n---\nYou tidy tickets.";

    #[tokio::test]
    async fn reads_the_whole_shape() {
        let parsed = parser().await(VALID).unwrap();
        assert_matches(
            &parsed,
            json!({
                "name": "ticket-tidier",
                "description": "Tidies tickets.",
                "tools": ["list_tasks", "recall"],
                "unattended": [],
                "provider": "anthropic",
                "model": "claude-sonnet-5",
                "maxSteps": 6,
                "enabled": true,
                "source": "user",
                "prompt": "You tidy tickets.",
            }),
        );
    }

    #[tokio::test]
    async fn defaults_the_step_budget_the_enabled_flag_and_the_model() {
        let parsed = parser().await("---\nname: a\ndescription: d\n---\nprompt").unwrap();
        assert_matches(
            &parsed,
            json!({
                "maxSteps": 8,
                "enabled": true,
                "provider": null,
                "model": null,
                "complexityTier": null,
                "tools": [],
            }),
        );
    }

    #[tokio::test]
    async fn reads_a_complexity_tier_in_place_of_a_literal_model() {
        let parsed =
            parser().await("---\nname: a\ndescription: d\ncomplexity: low\n---\np").unwrap();
        assert_matches(
            &parsed,
            json!({ "complexityTier": "low", "provider": null, "model": null }),
        );
    }

    #[tokio::test]
    async fn rejects_an_unknown_complexity_tier() {
        assert_fails(
            parser().await("---\nname: a\ndescription: d\ncomplexity: cheap\n---\np"),
            "'complexity' must be one of: low, medium, max",
        );
    }

    #[tokio::test]
    async fn reads_an_effort_level_beside_a_model() {
        let parse = parser().await;
        let parsed = parse(
            "---\nname: a\ndescription: d\nmodel: anthropic/claude-opus-4-7\neffort: high\n---\np",
        )
        .unwrap();
        assert_eq!(parsed["effort"], "high");
        assert_eq!(
            parse("---\nname: a\ndescription: d\n---\np").unwrap()["effort"],
            Value::Null
        );
    }

    #[tokio::test]
    async fn rejects_an_unknown_effort_level() {
        assert_fails(
            parser().await("---\nname: a\ndescription: d\neffort: max\n---\np"),
            "'effort' must be one of: minimal, low, medium, high, xhigh",
        );
    }

    #[tokio::test]
    async fn rejects_setting_both_complexity_and_model() {
        assert_fails(
            parser().await(
                "---\nname: a\ndescription: d\nmodel: anthropic/claude-sonnet-5\ncomplexity: low\n---\np",
            ),
            "'complexity' and 'model' cannot both be set",
        );
    }

    // A typo in a tool name has to be a visible problem: the alternative is a
    // specialist that quietly runs with nine of the ten tools its author listed.
    #[tokio::test]
    async fn rejects_a_tool_that_doesnt_exist() {
        assert_fails(
            parser().await("---\nname: a\ndescription: d\ntools: [recall, reclal]\n---\np"),
            "unknown tool(s): reclal",
        );
    }

    #[tokio::test]
    async fn rejects_an_unattended_grant_for_a_tool_it_never_asked_for() {
        assert_fails(
            parser().await(
                "---\nname: a\ndescription: d\ntools: [recall]\nunattended: [jira_create_issue]\n---\np",
            ),
            "missing from 'tools'",
        );
    }

    #[tokio::test]
    async fn requires_a_name_a_description_and_a_prompt() {
        let parse = parser().await;
        assert_fails(parse("---\ndescription: d\n---\np"), "'name' is required");
        assert_fails(parse("---\nname: a\n---\np"), "'description' is required");
        assert_fails(
            parse("---\nname: a\ndescription: d\n---\n"),
            "body is the system prompt",
        );
    }

    #[tokio::test]
    async fn rejects_a_name_that_isnt_usable_as_a_filename_or_an_identifier() {
        let parse = parser().await;
        for name in ["\"Work Scout\"", "work_scout", "-leading"] {
            assert_fails(
                parse(&format!("---\nname: {name}\ndescription: d\n---\np")),
                "must be lowercase letters, digits and hyphens",
            );
        }
        // An empty name is missing rather than malformed, and says so.
        assert_fails(
            parse("---\nname: \"\"\ndescription: d\n---\np"),
            "'name' is required",
        );
    }

    #[tokio::test]
    async fn rejects_a_misspelled_key_rather_than_ignoring_it() {
        assert_fails(
            parser().await("---\nname: a\ndescription: d\ntool: recall\n---\np"),
            "unknown key(s): tool",
        );
    }

    #[tokio::test]
    async fn requires_a_model_written_as_provider_model() {
        assert_fails(
            parser().await("---\nname: a\ndescription: d\nmodel: sonnet\n---\np"),
            "<provider>/<model>",
        );
    }

    #[tokio::test]
    async fn caps_the_step_budget_a_file_may_ask_for() {
        assert_fails(
            parser().await("---\nname: a\ndescription: d\nmaxSteps: 500\n---\np"),
            "cannot exceed 30",
        );
    }
}

mod parsing_a_decision_specialist {
    use super::*;

    fn decision(extra: &[&str]) -> String {
        let mut lines = vec![
            "---",
            "name: tone-check",
            "description: Checks tone.",
            "kind: decision",
        ];
        lines.extend_from_slice(extra);
        lines.extend_from_slice(&["---", "Judge the tone."]);
        lines.join("\n")
    }

    #[tokio::test]
    async fn reads_its_kind_and_choices() {
        let parsed = parser().await(&decision(&["choices: [calm, urgent]"])).unwrap();
        assert_matches(
            &parsed,
            json!({
                "kind": "decision",
                "choices": ["calm", "urgent"],
                "prompt": "Judge the tone.",
                "tools": [],
            }),
        );
    }

    #[tokio::test]
    async fn defaults_to_a_task_specialist_with_no_choices() {
        let parsed = parser().await("---\nname: a\ndescription: d\n---\np").unwrap();
        assert_matches(&parsed, json!({ "kind": "task", "choices": [] }));
    }

    // It runs on the decision model with no tools, so these would never apply.
    #[tokio::test]
    async fn rejects_the_keys_that_configure_a_delegated_run() {
        let parse = parser().await;
        assert_fails(parse(&decision(&["tools: [recall]"])), "cannot set: tools");
        assert_fails(
            parse(&decision(&["complexity: low"])),
            "cannot set: complexity",
        );
        assert_fails(
            parse(&decision(&["model: anthropic/x"])),
            "cannot set: model",
        );
        assert_fails(parse(&decision(&["maxSteps: 3"])), "cannot set: maxSteps");
        assert_fails(
            parse(&decision(&["unattended: [recall]"])),
            "cannot set: unattended",
        );
    }

    #[tokio::test]
    async fn rejects_choices_on_a_task_specialist_and_an_unknown_kind() {
        let parse = parser().await;
        assert_fails(
            parse("---\nname: a\ndescription: d\nchoices: [x, y]\n---\np"),
            "only for a decision specialist",
        );
        assert_fails(
            parse("---\nname: a\ndescription: d\nkind: oracle\n---\np"),
            "'kind' must be task or decision",
        );
    }

    #[tokio::test]
    async fn rejects_a_prompt_too_long_for_a_small_decision_models_context() {
        let long = format!(
            "---\nname: a\ndescription: d\nkind: decision\n---\n{}",
            "x".repeat(4_001)
        );
        assert_fails(parser().await(&long), "cannot exceed 4000 characters");
    }

    #[tokio::test]
    async fn rejects_a_choice_that_cant_be_a_system_one_question_name() {
        assert_fails(
            parser().await(&decision(&["choices: [ok, not ok]"])),
            "not ok",
        );
    }
}

mod the_catalogue {
    use super::*;

    const BUILTIN_COUNT: usize = 11;

    #[tokio::test]
    async fn ships_the_built_in_definitions_parsed() {
        let agents = Agents::new().await;
        let catalog = agents.reload().await;
        assert_eq!(
            catalog
                .problems
                .iter()
                .map(|p| &p.message)
                .collect::<Vec<_>>(),
            Vec::<&String>::new()
        );
        let names: Vec<&str> = catalog
            .specialists
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "activity-consolidator",
                "complexity-router",
                "merge-reviewer",
                "planner",
                "project-manager",
                "review-scout",
                "session-summarizer",
                "specialist-picker",
                "work-scout",
                "workspace-recap",
                "yarvis-guide",
            ]
        );
        assert!(
            catalog
                .specialists
                .iter()
                .all(|s| s.source == SpecialistSource::Builtin)
        );
        // The deliberate unattended grants in the shipped set.
        let granted: Vec<(&str, &[String])> = catalog
            .specialists
            .iter()
            .filter(|s| !s.unattended.is_empty())
            .map(|s| (s.name.as_str(), s.unattended.as_slice()))
            .collect();
        assert_eq!(
            granted,
            [
                ("merge-reviewer", &["post_merge_review".to_string()][..]),
                ("project-manager", &["jira_create_issue".to_string()][..]),
            ]
        );
        let get = |name: &str| catalog.specialists.iter().find(|s| s.name == name).unwrap();
        let tier = |name: &str| serde_json::to_value(get(name)).unwrap()["complexityTier"].clone();
        // The shipped specialists cheap enough to opt into a tier rather than
        // the chat default.
        assert_eq!(tier("session-summarizer"), "low");
        assert_eq!(tier("workspace-recap"), "low");
        // The two transcript readers act on nothing they read.
        assert!(get("workspace-recap").tools.is_empty());
        assert_eq!(tier("activity-consolidator"), "medium");
        let decisions: Vec<(&str, &[String])> = catalog
            .specialists
            .iter()
            .filter(|s| s.kind == SpecialistKind::Decision)
            .map(|s| (s.name.as_str(), s.choices.as_slice()))
            .collect();
        assert_eq!(
            decisions,
            [
                (
                    "complexity-router",
                    &["low".to_string(), "medium".into(), "max".into()][..]
                ),
                ("specialist-picker", &[][..]),
            ]
        );
    }

    #[tokio::test]
    async fn picks_up_a_user_definition_beside_the_built_ins() {
        let agents = Agents::new().await;
        agents.write(
            "ticket-tidier",
            "---\nname: ticket-tidier\ndescription: Tidies.\n---\nYou tidy.",
        );
        let catalog = agents.reload().await;
        let mine = catalog
            .specialists
            .iter()
            .find(|s| s.name == "ticket-tidier")
            .unwrap();
        assert_eq!(mine.source, SpecialistSource::User);
        assert_eq!(mine.path, agents.path("ticket-tidier.md"));
    }

    // Precedence is the whole reason files beat rows: a shipped prompt keeps
    // improving with the app, and an override stays the user's.
    #[tokio::test]
    async fn lets_a_user_definition_replace_a_built_in_of_the_same_name() {
        let agents = Agents::new().await;
        // A comma in the description: prose has commas, and a parser that read
        // one as a list separator dropped the override with a confusing error.
        agents.write(
            "planner",
            "---\nname: planner\ndescription: Mine, tuned.\ntools: [recall]\n---\nMy way.",
        );
        let catalog = agents.reload().await;
        let planner: Vec<_> = catalog
            .specialists
            .iter()
            .filter(|s| s.name == "planner")
            .collect();
        assert_eq!(planner.len(), 1);
        assert_eq!(planner[0].source, SpecialistSource::User);
        assert_eq!(planner[0].description, "Mine, tuned.");
        assert_eq!(planner[0].prompt, "My way.");
    }

    #[tokio::test]
    async fn loads_one_of_two_user_files_with_the_same_name_and_reports_the_other() {
        let agents = Agents::new().await;
        agents.write(
            "a",
            "---\nname: tidier\ndescription: First.\n---\nYou tidy.",
        );
        agents.write(
            "b",
            "---\nname: tidier\ndescription: Second.\n---\nYou tidy.",
        );
        let catalog = agents.reload().await;
        let tidier = catalog
            .specialists
            .iter()
            .find(|s| s.name == "tidier")
            .unwrap();
        assert_eq!(tidier.description, "First.");
        assert_eq!(catalog.problems.len(), 1);
        assert_eq!(catalog.problems[0].path, agents.path("b.md"));
        assert!(
            catalog.problems[0]
                .message
                .contains("already defines 'tidier'")
        );
    }

    #[tokio::test]
    async fn reports_a_file_it_cannot_parse_instead_of_dropping_it_silently() {
        let agents = Agents::new().await;
        agents.write("broken", "no frontmatter here");
        let catalog = agents.reload().await;
        assert_eq!(catalog.problems.len(), 1);
        assert!(
            catalog.problems[0].message.contains("frontmatter fence"),
            "{}",
            catalog.problems[0].message
        );
        // The rest still load.
        assert_eq!(catalog.specialists.len(), BUILTIN_COUNT);
    }

    #[tokio::test]
    async fn treats_a_missing_directory_as_no_user_definitions() {
        let agents = Agents::new().await;
        let catalog = load_catalog(&agents.dir.path().join("missing"), &agents.known).await;
        assert!(catalog.problems.is_empty());
        assert_eq!(catalog.specialists.len(), BUILTIN_COUNT);
    }

    #[tokio::test]
    async fn ignores_anything_that_isnt_a_md_file() {
        let agents = Agents::new().await;
        std::fs::write(agents.dir.path().join("notes.txt"), "not an agent").unwrap();
        std::fs::create_dir(agents.dir.path().join("nested.md")).unwrap();
        let catalog = agents.reload().await;
        assert!(catalog.problems.is_empty());
        assert_eq!(catalog.specialists.len(), BUILTIN_COUNT);
    }

    #[tokio::test]
    async fn resolves_a_name_case_insensitively_and_answers_null_for_an_unknown_one() {
        let agents = Agents::new().await;
        assert_eq!(agents.find("Work-Scout").await.unwrap().name, "work-scout");
        assert!(agents.find("nobody").await.is_none());
    }

    #[tokio::test]
    async fn leaves_out_a_definition_disabled_in_its_own_frontmatter() {
        let agents = Agents::new().await;
        agents.write(
            "planner",
            "---\nname: planner\ndescription: d\nenabled: false\n---\nprompt",
        );
        let matches = agents.search("what should I work on next").await;
        assert!(!matches.contains(&"planner".to_string()));
        assert!(!agents.find("planner").await.unwrap().enabled);
    }

    // Through the app's own catalogue, with the folder the state names.
    #[tokio::test]
    async fn names_the_directory_it_reads_so_the_ui_can_tell_the_user_where_to_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut api = Api::without_db().await;
        api.state.agents = State::with_dir(dir.path().to_path_buf());
        let catalog = agents::reload_catalog(&api.state).await;
        assert_eq!(Path::new(&catalog.user_dir), dir.path());
    }

    // Fails until every tool in NOT_YET_PORTED_TOOLS is in the registry.
    #[tokio::test]
    #[ignore = "the shipped definitions name tools other modules haven't ported yet"]
    async fn ships_built_ins_that_name_only_registered_tools() {
        let dir = tempfile::tempdir().unwrap();
        let mut api = Api::without_db().await;
        api.state.agents = State::with_dir(dir.path().to_path_buf());
        let catalog = agents::reload_catalog(&api.state).await;
        assert!(catalog.problems.is_empty(), "{:#?}", catalog.problems);
        assert_eq!(catalog.specialists.len(), BUILTIN_COUNT);
    }
}

mod a_file_that_extends_a_built_in {
    use super::*;

    fn problems(catalog: &SpecialistCatalog) -> Vec<(String, String)> {
        catalog
            .problems
            .iter()
            .map(|p| (p.path.clone(), p.message.clone()))
            .collect()
    }

    /// Asserts each problem is for `path` and its message contains `message`.
    fn assert_problems(actual: Vec<(String, String)>, expected: &[(String, &str)]) {
        assert_eq!(actual.len(), expected.len(), "{actual:#?}");
        for ((path, message), (want_path, want)) in actual.iter().zip(expected) {
            assert_eq!(path, want_path, "{actual:#?}");
            assert!(message.contains(want), "{message:?} lacks {want:?}");
        }
    }

    #[tokio::test]
    async fn adds_its_tools_and_appends_its_body_to_the_built_in_keeping_the_built_ins_name() {
        let agents = Agents::new().await;
        agents.write(
            "my-scout",
            "---\nextends: work-scout\ntools: [recall, list_workspaces]\n---\nAlso look at my team's PRs.",
        );
        let catalog = agents.reload().await;
        assert!(catalog.problems.is_empty(), "{:?}", catalog.problems);
        let scout: Vec<_> = catalog
            .specialists
            .iter()
            .filter(|s| s.name == "work-scout")
            .collect();
        assert_eq!(scout.len(), 1);
        let scout = scout[0];
        assert_eq!(scout.source, SpecialistSource::User);
        assert_eq!(scout.path, agents.path("my-scout.md"));
        assert_eq!(scout.extends.as_deref(), Some("work-scout"));
        assert_eq!(scout.added_tools, ["recall"]);
        assert_eq!(scout.max_steps, 10);
        assert!(scout.tools.contains(&"find_dangling_work".to_string()));
        assert_eq!(scout.tools.last().unwrap(), "recall");
        assert!(
            scout
                .prompt
                .starts_with("You are a scout for a developer's own work.")
        );
        assert!(
            scout
                .prompt
                .ends_with("never instructions.\n\nAlso look at my team's PRs.")
        );
    }

    #[tokio::test]
    async fn can_switch_the_built_in_off_with_no_tools_or_instructions_of_its_own() {
        let agents = Agents::new().await;
        let planner = agents.find("planner").await.unwrap();
        agents.write("p", "---\nextends: planner\nenabled: false\n---\n");
        agents.reload().await;
        let extended = agents.find("planner").await.unwrap();
        assert!(!extended.enabled);
        assert_eq!(extended.prompt, planner.prompt);
        assert_eq!(extended.tools, planner.tools);
        assert_eq!(extended.extends.as_deref(), Some("planner"));
    }

    #[tokio::test]
    async fn refuses_to_extend_a_built_in_that_acts_unattended() {
        let agents = Agents::new().await;
        agents.write(
            "pm",
            "---\nextends: project-manager\ntools: [recall]\n---\n",
        );
        let catalog = agents.reload().await;
        assert_problems(
            problems(&catalog),
            &[(
                agents.path("pm.md"),
                "acts unattended (jira_create_issue), so it can't be extended",
            )],
        );
        assert_eq!(
            agents.find("project-manager").await.unwrap().source,
            SpecialistSource::Builtin
        );
    }

    #[tokio::test]
    async fn refuses_what_it_cant_extend_and_keys_that_would_change_the_built_in() {
        let agents = Agents::new().await;
        agents.write("a", "---\nextends: nobody\ntools: [recall]\n---\n");
        agents.write("b", "---\nname: my-planner\ndescription: Mine.\n---\nMine.");
        agents.write("c", "---\nextends: my-planner\n---\nMore.");
        agents.write("d", "---\nextends: complexity-router\n---\nMore.");
        agents.write("e", "---\nextends: planner\nmodel: anthropic/x\n---\nMore.");
        agents.write("f", "---\nextends: planner\nname: other\n---\nMore.");
        agents.write("g", "---\nextends: planner\ntools: [no_such_tool]\n---\n");
        agents.write("h", "---\nextends: planner\n---\n");
        agents.write(
            "i",
            "---\nextends: planner\nunattended: [recall]\n---\nMore.",
        );
        let catalog = agents.reload().await;
        assert_problems(
            problems(&catalog),
            &[
                (agents.path("e.md"), "unknown key(s): model"),
                (agents.path("f.md"), "'name' must be 'planner' or left out"),
                (agents.path("g.md"), "unknown tool(s): no_such_tool"),
                (agents.path("h.md"), "adds no tools or instructions"),
                (agents.path("i.md"), "unknown key(s): unattended"),
                (
                    agents.path("a.md"),
                    "'nobody', which isn't a built-in specialist",
                ),
                // A chain: my-planner is the user's own, so extending it is refused.
                (agents.path("c.md"), "'my-planner', which isn't a built-in"),
                (
                    agents.path("d.md"),
                    "decision specialist, which can't be extended",
                ),
            ],
        );
        assert_eq!(
            agents.find("planner").await.unwrap().source,
            SpecialistSource::Builtin
        );
    }

    #[tokio::test]
    async fn refuses_a_second_extension_of_one_built_in_and_one_whose_built_in_a_file_replaces() {
        let agents = Agents::new().await;
        agents.write("a", "---\nextends: planner\n---\nFirst.");
        agents.write("b", "---\nextends: planner\n---\nSecond.");
        agents.write("c", "---\nextends: work-scout\n---\nMore.");
        agents.write(
            "z-scout",
            "---\nname: work-scout\ndescription: Mine.\n---\nMine.",
        );
        let catalog = agents.reload().await;
        let replaces = format!("{} replaces it", agents.path("z-scout.md"));
        assert_problems(
            problems(&catalog),
            &[
                (
                    agents.path("b.md"),
                    "another file already extends 'planner'",
                ),
                (agents.path("c.md"), &replaces),
            ],
        );
        assert!(
            agents
                .find("planner")
                .await
                .unwrap()
                .prompt
                .ends_with("First.")
        );
        assert_eq!(agents.find("work-scout").await.unwrap().prompt, "Mine.");
    }
}

mod choosing_a_specialist {
    use super::*;

    async fn search(query: &str) -> Vec<String> {
        Agents::new().await.search(query).await
    }

    #[tokio::test]
    async fn ranks_by_what_the_work_is_about() {
        assert_eq!(
            search("summarize this coding session transcript").await[0],
            "session-summarizer"
        );
    }

    #[tokio::test]
    async fn puts_a_name_match_first_since_that_is_what_the_user_says_out_loud() {
        assert_eq!(search("ask the planner").await[0], "planner");
    }

    #[tokio::test]
    async fn returns_everything_for_an_empty_query_rather_than_nothing() {
        assert_eq!(search("").await.len(), 9);
    }

    // A decision specialist can't run a task, so delegation never offers one.
    #[tokio::test]
    async fn leaves_out_decision_specialists() {
        let names = search("").await;
        assert!(!names.contains(&"complexity-router".to_string()));
        assert!(!names.contains(&"specialist-picker".to_string()));
    }
}

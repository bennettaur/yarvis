//! Ported from `sidecar/src/workspaces/claudeAssets.test.ts`.

use std::fs;
use std::path::{Path, PathBuf};

use yarvis_server::features::workspaces::claude_assets::*;

struct Workspace {
    _dir: tempfile::TempDir,
    root: PathBuf,
    /// Stands in for `~/.claude`, so a test never reads the user's own.
    global: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        let global = dir.path().join("global-claude");
        fs::create_dir_all(&root).unwrap();
        Self {
            _dir: dir,
            root,
            global,
        }
    }

    fn outside(&self, name: &str) -> PathBuf {
        self._dir.path().join(name)
    }

    fn repo(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// Writes `<repo>/.claude/skills/<name>/SKILL.md`.
    fn write_skill(&self, repo: &str, name: &str) -> PathBuf {
        let dir = self.repo(repo).join(".claude/skills").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: A {name} skill.\n---\n\nBody.\n"),
        )
        .unwrap();
        self.repo(repo)
    }

    /// Writes `<repo>/.claude/agents/<name>.md`.
    fn write_agent(&self, repo: &str, name: &str) -> PathBuf {
        self.write_agent_file(
            repo,
            &format!("{name}.md"),
            &format!("---\nname: {name}\ndescription: A {name} agent.\n---\n"),
        )
    }

    fn write_agent_file(&self, repo: &str, file: &str, content: &str) -> PathBuf {
        let dir = self.repo(repo).join(".claude/agents");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(file), content).unwrap();
        self.repo(repo)
    }

    fn sync(&self, repos: &[PathBuf]) -> CopiedAssets {
        sync_claude_assets_with(&self.root, repos, &self.global)
    }

    fn skills(&self) -> PathBuf {
        self.root.join(".claude/skills")
    }

    fn agents(&self) -> PathBuf {
        self.root.join(".claude/agents")
    }
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

fn repo_assets(prefix: &str, entries: &[(&str, &str)]) -> RepoAssets {
    RepoAssets {
        prefix: prefix.into(),
        source_dir: PathBuf::from(format!("/{prefix}")),
        entries: entries.iter().map(|(e, i)| AssetEntry::new(e, i)).collect(),
    }
}

fn names(copies: &[PlannedCopy]) -> Vec<String> {
    copies.iter().map(|c| c.name.clone()).collect()
}

// ---- planAssetCopies ----

#[test]
fn keeps_the_plain_name_when_only_one_repo_offers_it() {
    let plan = plan_asset_copies(
        &[
            repo_assets("api", &[("deploy", "deploy")]),
            repo_assets("web", &[("lint", "lint")]),
        ],
        &[],
    );
    assert_eq!(names(&plan.copies), vec!["deploy", "lint"]);
    assert!(plan.skipped.is_empty());
}

#[test]
fn prefixes_every_repo_offering_a_contested_name_so_neither_one_wins_by_order() {
    let mut repos = vec![
        repo_assets("api", &[("deploy", "deploy")]),
        repo_assets("web", &[("deploy", "deploy")]),
    ];
    let forwards = sorted(names(&plan_asset_copies(&repos, &[]).copies));
    repos.reverse();
    let backwards = sorted(names(&plan_asset_copies(&repos, &[]).copies));
    assert_eq!(forwards, vec!["api-deploy", "web-deploy"]);
    assert_eq!(backwards, vec!["api-deploy", "web-deploy"]);
}

#[test]
fn gives_way_to_an_entry_already_in_the_destination() {
    let plan = plan_asset_copies(
        &[repo_assets("api", &[("deploy", "deploy")])],
        &[AssetEntry::new("deploy", "deploy")],
    );
    assert_eq!(names(&plan.copies), vec!["api-deploy"]);
}

#[test]
fn skips_rather_than_overwrites_when_the_prefixed_name_is_taken_too() {
    let plan = plan_asset_copies(
        &[repo_assets("api", &[("deploy", "deploy")])],
        &[
            AssetEntry::new("deploy", "deploy"),
            AssetEntry::new("api-deploy", "api-deploy"),
        ],
    );
    assert!(plan.copies.is_empty());
    let skipped: Vec<_> = plan.skipped.iter().map(|c| c.entry.clone()).collect();
    assert_eq!(skipped, vec!["deploy"]);
}

// ---- warnOnShadowedGlobals ----

#[test]
fn names_a_copy_that_takes_the_place_of_one_of_the_users_own() {
    let ws = Workspace::new();
    fs::create_dir_all(ws.global.join("skills/deploy")).unwrap();
    let copy = |name: &str| PlannedCopy {
        prefix: "api".into(),
        source_dir: "/api".into(),
        entry: name.into(),
        id: name.into(),
        declared_id: name.into(),
        name: name.into(),
    };
    let shadowed = warn_on_shadowed_globals(
        AssetKind::Skills,
        &[copy("deploy"), copy("lint")],
        &ws.global,
    );
    assert_eq!(shadowed, vec!["deploy"]);
}

// ---- syncClaudeAssets ----

#[test]
fn copies_a_repos_skills_and_agents_into_the_workspace_root() {
    let ws = Workspace::new();
    let repo = ws.write_skill("api", "deploy");
    ws.write_agent("api", "reviewer");

    let copied = ws.sync(&[repo]);

    assert_eq!(
        copied,
        CopiedAssets {
            skills: vec!["deploy".into()],
            agents: vec!["reviewer.md".into()]
        }
    );
    assert!(read(ws.skills().join("deploy/SKILL.md")).contains("Body."));
    assert!(ws.agents().join("reviewer.md").exists());
}

#[test]
fn prefixes_a_name_two_repos_share_and_renames_the_agent_it_declares() {
    let ws = Workspace::new();
    let api = ws.write_agent("api", "reviewer");
    let web = ws.write_agent("web", "reviewer");
    ws.write_skill("api", "deploy");
    ws.write_skill("web", "deploy");

    let copied = ws.sync(&[api, web]);

    assert_eq!(sorted(copied.skills), vec!["api-deploy", "web-deploy"]);
    assert_eq!(
        sorted(copied.agents),
        vec!["api-reviewer.md", "web-reviewer.md"]
    );
    // An agent is addressed by its frontmatter name, so the file rename alone
    // would leave both copies answering to "reviewer".
    let agent = read(ws.agents().join("api-reviewer.md"));
    assert!(agent.contains("name: api-reviewer"));
    assert!(agent.contains("description: A reviewer agent."));
    assert!(read(ws.skills().join("api-deploy/SKILL.md")).contains("name: api-deploy"));
}

#[test]
fn removes_the_previous_runs_copies_when_a_repo_leaves_the_workspace() {
    let ws = Workspace::new();
    let api = ws.write_skill("api", "deploy");
    let web = ws.write_skill("web", "lint");
    ws.sync(&[api.clone(), web]);

    let copied = ws.sync(&[api]);

    assert_eq!(copied.skills, vec!["deploy"]);
    assert!(!ws.skills().join("lint").exists());
}

#[test]
fn recopies_without_stacking_a_prefix_on_the_second_run() {
    let ws = Workspace::new();
    let api = ws.write_skill("api", "deploy");
    ws.sync(std::slice::from_ref(&api));
    assert_eq!(ws.sync(&[api]).skills, vec!["deploy"]);
}

#[test]
fn leaves_a_skill_the_user_put_in_the_workspace_root_alone() {
    let ws = Workspace::new();
    let repo = ws.write_skill("api", "deploy");
    let own = ws.skills().join("deploy");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("SKILL.md"), "mine").unwrap();

    let copied = ws.sync(&[repo]);

    assert_eq!(copied.skills, vec!["api-deploy"]);
    assert_eq!(read(own.join("SKILL.md")), "mine");
}

#[test]
fn ignores_a_manifest_name_that_would_escape_the_destination_directory() {
    let ws = Workspace::new();
    let repo = ws.write_skill("api", "deploy");
    ws.sync(std::slice::from_ref(&repo));
    let settings = ws.root.join(".claude/settings.json");
    fs::write(&settings, "{}").unwrap();
    fs::write(
        ws.root.join(".claude/.yarvis-copied.json"),
        r#"{"skills":["..",".","deploy"],"agents":[]}"#,
    )
    .unwrap();

    ws.sync(&[repo]);

    // Every manifest name is removed recursively, so `..` would take the whole
    // .claude directory, hooks config included, with it.
    assert!(settings.exists());
}

#[test]
fn copies_normally_when_the_manifest_is_corrupt() {
    let ws = Workspace::new();
    let repo = ws.write_skill("api", "deploy");
    let claude = ws.root.join(".claude");
    for payload in [
        "not json",
        "null",
        "[]",
        r#"{"skills":"deploy"}"#,
        r#"{"skills":[7,""]}"#,
    ] {
        let _ = fs::remove_dir_all(&claude);
        fs::create_dir_all(&claude).unwrap();
        fs::write(claude.join(".yarvis-copied.json"), payload).unwrap();
        assert_eq!(
            ws.sync(std::slice::from_ref(&repo)).skills,
            vec!["deploy"],
            "{payload}"
        );
    }
}

#[test]
fn prefixes_agents_whose_filenames_differ_but_whose_declared_names_collide() {
    let ws = Workspace::new();
    let api = ws.write_agent_file(
        "api",
        "reviewer.md",
        "---\nname: reviewer\ndescription: R.\n---\n",
    );
    let web = ws.write_agent_file(
        "web",
        "code-reviewer.md",
        "---\nname: reviewer\ndescription: R.\n---\n",
    );

    let copied = ws.sync(&[api, web]);

    // Claude Code addresses an agent by its declared name, so matching
    // filenames are neither necessary nor sufficient for a collision.
    assert_eq!(
        sorted(copied.agents),
        vec!["api-reviewer.md", "web-code-reviewer.md"]
    );
    assert!(read(ws.agents().join("api-reviewer.md")).contains("name: api-reviewer"));
    assert!(read(ws.agents().join("web-code-reviewer.md")).contains("name: web-reviewer"));
}

#[test]
fn leaves_an_agents_declared_name_alone_when_only_the_filename_is_shared() {
    let ws = Workspace::new();
    let api = ws.write_agent_file(
        "api",
        "reviewer.md",
        "---\nname: pr-reviewer\ndescription: R.\n---\n",
    );
    let web = ws.write_agent_file(
        "web",
        "reviewer.md",
        "---\nname: web-reviewer\ndescription: R.\n---\n",
    );

    let copied = ws.sync(&[api, web]);

    // Both files must fit in one directory, but the identities never clashed
    // and renaming them would break whatever referenced them.
    assert_eq!(
        sorted(copied.agents),
        vec!["api-reviewer.md", "web-reviewer.md"]
    );
    assert!(read(ws.agents().join("api-reviewer.md")).contains("name: pr-reviewer"));
    assert!(read(ws.agents().join("web-reviewer.md")).contains("name: web-reviewer"));
}

#[test]
fn names_a_copy_that_declares_no_name_of_its_own() {
    let ws = Workspace::new();
    let api = ws.write_agent_file("api", "reviewer.md", "---\ndescription: Reviews.\n---\n");
    let web = ws.write_agent_file("web", "reviewer.md", "---\ndescription: Reviews.\n---\n");

    ws.sync(&[api, web]);

    let copy = read(ws.agents().join("api-reviewer.md"));
    assert!(copy.contains("name: api-reviewer"));
    assert!(copy.contains("description: Reviews."));
}

#[test]
fn renames_a_crlf_definition_without_disturbing_its_body() {
    let ws = Workspace::new();
    let body = "---\r\nname: reviewer\r\ndescription: R.\r\n---\r\nBody\r\n";
    let api = ws.write_agent_file("api", "reviewer.md", body);
    let web = ws.write_agent_file("web", "reviewer.md", body);

    ws.sync(&[api, web]);

    let copy = read(ws.agents().join("web-reviewer.md"));
    assert_eq!(
        copy,
        "---\r\nname: web-reviewer\r\ndescription: R.\r\n---\r\nBody\r\n"
    );
}

#[test]
fn leaves_a_copy_without_frontmatter_untouched() {
    let ws = Workspace::new();
    let api = ws.write_agent_file("api", "reviewer.md", "Just a body.\n");
    let web = ws.write_agent_file("web", "reviewer.md", "Just a body.\n");

    ws.sync(&[api, web]);

    assert_eq!(read(ws.agents().join("api-reviewer.md")), "Just a body.\n");
}

#[test]
fn skips_rather_than_overwriting_when_both_names_are_the_users_own() {
    let ws = Workspace::new();
    let repo = ws.write_skill("api", "deploy");
    for name in ["deploy", "api-deploy"] {
        let dir = ws.skills().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), "mine").unwrap();
    }

    let copied = ws.sync(&[repo]);

    assert!(copied.skills.is_empty());
    assert_eq!(read(ws.skills().join("deploy/SKILL.md")), "mine");
    assert_eq!(read(ws.skills().join("api-deploy/SKILL.md")), "mine");
}

#[test]
fn refuses_a_symlinked_entry_rather_than_writing_through_it() {
    let ws = Workspace::new();
    let victim = ws.outside("victim.md");
    fs::write(&victim, "---\nname: victim\n---\n").unwrap();
    for repo in ["api", "web"] {
        let dir = ws.repo(repo).join(".claude/agents");
        fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("reviewer.md")).unwrap();
    }

    let copied = ws.sync(&[ws.repo("api"), ws.repo("web")]);

    assert!(copied.agents.is_empty());
    assert_eq!(read(&victim), "---\nname: victim\n---\n");
}

#[test]
fn refuses_a_symlinked_skill_md_inside_a_copied_skill_directory() {
    let ws = Workspace::new();
    let victim = ws.outside("skill-victim.md");
    fs::write(&victim, "---\nname: victim\n---\n").unwrap();
    for repo in ["api", "web"] {
        let dir = ws.repo(repo).join(".claude/skills/deploy");
        fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("SKILL.md")).unwrap();
    }

    ws.sync(&[ws.repo("api"), ws.repo("web")]);

    let copied = fs::symlink_metadata(ws.skills().join("api-deploy/SKILL.md")).unwrap();
    assert!(copied.file_type().is_symlink());
    assert_eq!(read(&victim), "---\nname: victim\n---\n");
}

#[test]
fn ignores_entries_that_are_not_shaped_like_the_kind() {
    let ws = Workspace::new();
    let skills = ws.repo("api").join(".claude/skills");
    let agents = ws.repo("api").join(".claude/agents");
    fs::create_dir_all(&skills).unwrap();
    fs::create_dir_all(agents.join("notes")).unwrap();
    fs::write(skills.join("README.md"), "not a skill").unwrap();
    fs::write(agents.join("config.json"), "{}").unwrap();

    assert_eq!(ws.sync(&[ws.repo("api")]), CopiedAssets::default());
}

#[test]
fn writes_an_empty_manifest_for_a_workspace_with_no_repos() {
    let ws = Workspace::new();
    assert_eq!(ws.sync(&[]), CopiedAssets::default());
    assert!(ws.root.join(".claude/.yarvis-copied.json").exists());
}

// ---- userClaudeEntries (covered through routes.test.ts in the sidecar) ----

#[test]
fn lists_what_in_claude_is_the_users_own() {
    let ws = Workspace::new();
    let repo = ws.write_skill("api", "deploy");
    ws.sync(&[repo]);
    fs::write(ws.root.join(".claude/settings.json"), "{}").unwrap();
    fs::write(ws.root.join(".claude/settings.local.json"), "{}").unwrap();
    fs::create_dir_all(ws.skills().join("mine")).unwrap();
    fs::write(ws.root.join(".claude/notes.md"), "x").unwrap();

    let mut entries = user_claude_entries(&ws.root);
    entries.sort();
    assert_eq!(entries, vec!["notes.md", "skills/mine"]);
}

//! Tests for the factory's container runtime support: detecting `container`,
//! building the base image and a repo's layer, and checking whether either
//! is current. `container` itself is a fake ([`Fake`]) that answers each
//! program and records what each build would have built from; git is real,
//! with a local bare repo standing in for the repo's remote.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::Uuid;
use yarvis_git::FakeGitRunner;
use yarvis_git::runner::GitRunResult;
use yarvis_server::auth::Scope;
use yarvis_server::features::factory::containers::State;
use yarvis_server::features::factory::containers::images::{BASE_CONTAINERFILE, base_tag};
use yarvis_server::features::factory::containers::runner::{
    ContainerRunner, Invocation, Output, Program, RunFuture,
};
use yarvis_server::features::factory::containers::store::{claim, finish, get_image, touch};

use crate::common::features::{Api, clone_path};
use crate::common::until;

const CLAUDE: &str = "2.1.3";

/// What one `container build` was given.
#[derive(Debug, Clone)]
struct Built {
    tag: String,
    args: Vec<String>,
    /// Every file in the build context, by path relative to it.
    files: BTreeMap<String, String>,
    /// Paths in the context that are links.
    links: Vec<String>,
}

type Outcome = Box<dyn Fn(&str) -> (bool, String) + Send + Sync>;

struct Fake {
    installed: bool,
    /// Whether `container` is set to build with Rosetta.
    build_rosetta: bool,
    builds: Mutex<Vec<Built>>,
    images: Mutex<HashSet<String>>,
    /// Held by each build until the test releases it, when set.
    gate: Option<Arc<Semaphore>>,
    /// Whether a build of `tag` succeeds, and what it prints.
    outcome: Mutex<Outcome>,
}

impl Fake {
    fn new() -> Self {
        Self {
            installed: true,
            build_rosetta: false,
            builds: Mutex::default(),
            images: Mutex::default(),
            gate: None,
            outcome: Mutex::new(Box::new(|_| (true, "built\n".into()))),
        }
    }

    fn builds(&self) -> Vec<Built> {
        self.builds.lock().unwrap().clone()
    }
}

fn read_context(
    dir: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, String>,
    links: &mut Vec<String>,
) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        let meta = std::fs::symlink_metadata(&path).unwrap();
        if meta.file_type().is_symlink() {
            links.push(name);
        } else if meta.is_dir() {
            read_context(&path, &format!("{name}/"), files, links);
        } else {
            files.insert(name, std::fs::read_to_string(&path).unwrap_or_default());
        }
    }
}

fn ok(stdout: &str) -> Result<Output, String> {
    Ok(Output {
        success: true,
        stdout: stdout.into(),
        stderr: String::new(),
    })
}

fn failed() -> Result<Output, String> {
    Ok(Output::default())
}

impl ContainerRunner for Fake {
    fn run(&self, call: Invocation) -> RunFuture<'_> {
        Box::pin(async move {
            let args: Vec<&str> = call.args.iter().map(String::as_str).collect();
            match (&call.program, args.as_slice()) {
                (Program::Uname, ["-m"]) => ok("arm64\n"),
                (Program::SwVers, ["-productVersion"]) => ok("26.1\n"),
                (Program::Claude(_), ["--version"]) => ok(&format!("{CLAUDE} (Claude Code)\n")),
                (Program::Container, _) if !self.installed => {
                    Err("`container` isn't installed".into())
                }
                (Program::Container, ["--version"]) => ok("container CLI version 1.7.1\n"),
                (Program::Container, ["system", "status"]) => ok("apiserver is running\n"),
                (Program::Container, ["system", "property", "list"]) => ok(&format!(
                    "[build]\ncpus = 2\nrosetta = {}\n\n[machine]\ncpus = 9\n",
                    self.build_rosetta
                )),
                (Program::Container, ["image", "inspect", tag]) => {
                    if self.images.lock().unwrap().contains(*tag) {
                        ok("[]")
                    } else {
                        failed()
                    }
                }
                (Program::Container, ["build", "--tag", tag, ..]) => {
                    let context = Path::new(call.args.last().unwrap());
                    let (mut files, mut links) = (BTreeMap::new(), Vec::new());
                    read_context(context, "", &mut files, &mut links);
                    self.builds.lock().unwrap().push(Built {
                        tag: tag.to_string(),
                        args: call.args.clone(),
                        files,
                        links,
                    });
                    if let Some(gate) = &self.gate {
                        let _held = gate.acquire().await.unwrap();
                    }
                    let (success, stdout) = (self.outcome.lock().unwrap())(tag);
                    if success {
                        self.images.lock().unwrap().insert(tag.to_string());
                    }
                    Ok(Output {
                        success,
                        stdout,
                        stderr: String::new(),
                    })
                }
                other => panic!("unexpected program: {other:?}"),
            }
        })
    }
}

/// Real git without the server's hardening, which refuses the file transport
/// a local origin needs.
fn local_git() -> FakeGitRunner {
    FakeGitRunner::with_options(|args, opts| {
        let mut command = std::process::Command::new("git");
        command.args(args);
        if let Some(cwd) = &opts.cwd {
            command.current_dir(cwd);
        }
        let out = command.output().unwrap();
        GitRunResult {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            exit_code: out.status.code().unwrap_or(-1),
        }
    })
}

fn with_fake(api: &mut Api, fake: Arc<Fake>) {
    api.state.factory_containers = State::with_runner(fake);
    api.state.workspaces = api.state.workspaces.with_git(Arc::new(local_git()));
}

async fn image_row(api: &Api, key: &str) -> Option<Value> {
    let (status, body) = api.get("/api/factory/containers").await;
    assert_eq!(status, StatusCode::OK);
    body["images"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == key)
        .cloned()
}

async fn settled(api: &Api, key: &str) -> Value {
    until(&format!("the {key} build to finish"), || async {
        image_row(api, key)
            .await
            .filter(|row| row["status"] != "building")
    })
    .await
}

/// The row once a build after `before` has finished: a repo layer is claimed
/// only after the route answers, so its old row can still read ready.
async fn rebuilt(api: &Api, key: &str, before: &Value) -> Value {
    until(&format!("the {key} rebuild to finish"), || async {
        image_row(api, key)
            .await
            .filter(|row| row["status"] != "building" && row["finishedAt"] != before["finishedAt"])
    })
    .await
}

async fn output(api: &Api, path: &str) -> Value {
    let (status, body) = api
        .get(&format!("/api/factory/containers/{path}/output"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=tester@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A bare origin whose `main` holds a Rust workspace with a nested one, a
/// Bun project, some source and a link. Returns the origin and a clone of it.
fn origin(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let origin = dir.join("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-q"]);
    git(dir, &["clone", "-q", origin.to_str().unwrap(), "clone"]);
    let clone = dir.join("clone");
    for (path, text) in [
        ("Cargo.toml", "[workspace]\n"),
        ("Cargo.lock", "version = 4\n"),
        ("server/Cargo.lock", "version = 4\n"),
        ("bun.lock", "{}\n"),
        ("package.json", "{}\n"),
        ("src/main.rs", "fn main() {}\n"),
    ] {
        let file = clone.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    std::os::unix::fs::symlink("/etc", clone.join("link")).unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "-q", "-m", "Initial"]);
    git(&clone, &["push", "-q", "origin", "HEAD:main"]);
    (origin, clone)
}

fn push_change(clone: &Path, path: &str, text: &str) -> String {
    std::fs::write(clone.join(path), text).unwrap();
    git(clone, &["add", "-A"]);
    git(clone, &["commit", "-q", "-m", "Change"]);
    git(clone, &["push", "-q", "origin", "HEAD:main"]);
    git(clone, &["rev-parse", "HEAD"])
}

async fn add_repo(api: &Api, origin: &Path, setup: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path, default_branch,
                            playbooks)
         VALUES ('widget', 'acme', 'widget', $1, $3, 'main',
                 jsonb_build_object('containerSetup', $2::text))
         RETURNING id",
    )
    .bind(origin.to_str().unwrap())
    .bind(setup)
    .bind(clone_path(api.db(), "widget"))
    .fetch_one(api.db())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_missing_runtime_is_reported_and_nothing_builds() {
    let mut api = Api::new().await;
    let fake = Arc::new(Fake {
        installed: false,
        ..Fake::new()
    });
    with_fake(&mut api, fake.clone());

    let (status, body) = api.get("/api/factory/containers").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["runtime"]["architecture"], "arm64");
    assert_eq!(body["runtime"]["claudeVersion"], CLAUDE);
    assert_eq!(body["runtime"]["containerVersion"], Value::Null);
    let problems = body["runtime"]["problems"].to_string();
    assert!(problems.contains("isn't installed"), "{problems}");

    let (status, body) = api
        .call("POST", "/api/factory/containers/base/rebuild", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.to_string().contains("isn't installed"), "{body}");
    assert!(fake.builds().is_empty());
    assert!(image_row(&api, "base").await.is_none());
}

#[tokio::test]
async fn the_base_image_builds_from_the_embedded_file_with_the_hosts_claude() {
    let mut api = Api::new().await;
    let fake = Arc::new(Fake::new());
    with_fake(&mut api, fake.clone());

    let (status, body) = api
        .call("POST", "/api/factory/containers/base/check", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "not_built");

    let (status, _) = api
        .call("POST", "/api/factory/containers/base/rebuild", None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let row = settled(&api, "base").await;
    assert_eq!(row["status"], "ready", "{row}");
    let tag = base_tag(CLAUDE);
    assert_eq!(row["tag"], tag);

    let built = fake.builds();
    assert_eq!(built.len(), 1);
    let args = &built[0].args;
    // argv, never a shell line: the version is one argument of its own.
    assert_eq!(&args[..3], ["build", "--tag", tag.as_str()]);
    assert_eq!(args[3], "--file");
    assert!(args[4].ends_with("/Containerfile"));
    assert_eq!(&args[5..7], ["--build-arg", "CLAUDE_CODE_VERSION=2.1.3"]);
    assert_eq!(args.len(), 8);
    assert_eq!(built[0].files["Containerfile"], BASE_CONTAINERFILE);

    let (_, body) = api
        .call("POST", "/api/factory/containers/base/check", None)
        .await;
    assert_eq!(body["state"], "current");
    // The runtime lost the image: built, but missing.
    fake.images.lock().unwrap().clear();
    let (_, body) = api
        .call("POST", "/api/factory/containers/base/check", None)
        .await;
    assert_eq!(body["state"], "missing");
}

#[tokio::test]
async fn one_build_runs_per_image_until_its_claim_goes_stale() {
    let mut api = Api::new().await;
    let gate = Arc::new(Semaphore::new(0));
    let fake = Arc::new(Fake {
        gate: Some(gate.clone()),
        ..Fake::new()
    });
    with_fake(&mut api, fake.clone());

    let (status, _) = api
        .call("POST", "/api/factory/containers/base/rebuild", None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    until("the build to start", || async {
        (!fake.builds().is_empty()).then_some(())
    })
    .await;
    let (status, body) = api
        .call("POST", "/api/factory/containers/base/rebuild", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.to_string().contains("already running"), "{body}");
    gate.add_permits(1);
    assert_eq!(settled(&api, "base").await["status"], "ready");

    // A claim past the takeover window belongs to a server that stopped mid-build.
    sqlx::query(
        "UPDATE factory_container_images
         SET status = 'building', started_at = now() - interval '2 hours'",
    )
    .execute(api.db())
    .await
    .unwrap();
    gate.add_permits(1);
    let (status, _) = api
        .call("POST", "/api/factory/containers/base/rebuild", None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(settled(&api, "base").await["status"], "ready");
}

#[tokio::test]
async fn a_build_whose_claim_was_taken_over_records_nothing() {
    let api = Api::new().await;
    let db = api.db();
    let first = claim(db, "base", None).await.unwrap().unwrap();
    assert!(claim(db, "base", None).await.unwrap().is_none());
    sqlx::query("UPDATE factory_container_images SET started_at = now() - interval '2 hours'")
        .execute(db)
        .await
        .unwrap();
    let second = claim(db, "base", None).await.unwrap().unwrap();

    finish(db, "base", first, Ok(("old:tag".into(), None)), "old")
        .await
        .unwrap();
    let row = get_image(db, "base").await.unwrap().unwrap();
    assert_eq!(row.status, "building");
    assert_eq!(row.tag, None);

    finish(db, "base", second, Ok(("new:tag".into(), None)), "new")
        .await
        .unwrap();
    let row = get_image(db, "base").await.unwrap().unwrap();
    assert_eq!(row.status, "ready");
    assert_eq!(row.tag.as_deref(), Some("new:tag"));
}

#[tokio::test]
async fn a_failed_rebuild_keeps_the_last_image_and_a_redacted_tail() {
    let mut api = Api::new().await;
    let fake = Arc::new(Fake::new());
    with_fake(&mut api, fake.clone());
    api.call("POST", "/api/factory/containers/base/rebuild", None)
        .await;
    assert_eq!(settled(&api, "base").await["status"], "ready");

    let token = format!("ghp_{}", "a1B2".repeat(9));
    let noise = "step output line\n".repeat(2000);
    let printed = format!("{noise}leaked {token}\nERROR: apt-get failed\n");
    *fake.outcome.lock().unwrap() = Box::new(move |_| (false, printed.clone()));
    let (status, _) = api
        .call("POST", "/api/factory/containers/base/rebuild", None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let row = settled(&api, "base").await;
    assert_eq!(row["status"], "failed");
    assert_eq!(row["tag"], base_tag(CLAUDE), "the last image stays usable");
    assert!(
        row.get("output").is_none() && row.get("error").is_none(),
        "{row}"
    );
    let stored = output(&api, "base").await;
    let output = stored["output"].as_str().unwrap();
    assert!(output.len() <= 8 * 1024);
    assert!(output.ends_with("ERROR: apt-get failed\n"), "{output}");
    assert!(!output.contains(&token), "{output}");
    assert!(stored["error"].as_str().unwrap().contains("failed"));
}

#[tokio::test]
async fn a_repo_layer_builds_from_the_default_branch_with_links_left_out() {
    let mut api = Api::new().await;
    let fake = Arc::new(Fake::new());
    with_fake(&mut api, fake.clone());
    let dir = tempfile::tempdir().unwrap();
    let (origin, clone) = origin(dir.path());
    let head = git(&clone, &["rev-parse", "HEAD"]);
    let repo = add_repo(&api, &origin, "apt-get install -y jq").await;

    let (status, _) = api
        .call(
            "POST",
            &format!("/api/factory/containers/repos/{repo}/rebuild"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let row = settled(&api, &format!("repo:{repo}")).await;
    assert_eq!(row["status"], "ready", "{row}");
    assert_eq!(row["baseCommit"], head);
    // The base image was missing, so it was built first.
    assert_eq!(image_row(&api, "base").await.unwrap()["status"], "ready");

    let built = fake.builds();
    assert_eq!(built.len(), 2);
    let layer = &built[1];
    assert_eq!(row["tag"], layer.tag);
    assert!(
        layer
            .tag
            .starts_with(&format!("yarvis-factory-repo-{}:", repo.simple()))
    );
    assert!(!layer.args.iter().any(|a| a == "--build-arg"));
    let containerfile = &layer.files["Containerfile"];
    assert!(containerfile.starts_with(&format!("FROM {} AS base\nFROM base\n", base_tag(CLAUDE))));
    assert!(containerfile.contains("bash -euo pipefail /opt/yarvis/layer/setup.sh"));
    // The repo comes in through a bind mount; the one copy puts the base's
    // own /opt/yarvis back after the setup ran.
    let copies: Vec<&str> = containerfile
        .lines()
        .filter(|l| l.starts_with("COPY"))
        .collect();
    assert_eq!(
        copies,
        ["COPY --from=base --chown=root:root --chmod=755 /opt/yarvis /opt/yarvis"],
        "{containerfile}"
    );
    assert_eq!(layer.files["layer/setup.sh"], "apt-get install -y jq");
    assert_eq!(layer.files["layer/cargo-dirs"], "\nserver\n");
    assert_eq!(layer.files["layer/bun-dirs"], "\n");
    assert!(layer.files["layer/fetch-deps.sh"].contains("--frozen-lockfile --ignore-scripts"));
    assert_eq!(layer.files["repo/src/main.rs"], "fn main() {}\n");
    assert!(layer.links.is_empty(), "{:?}", layer.links);
    assert!(!layer.files.contains_key("repo/link"));
}

#[tokio::test]
async fn a_layer_goes_stale_with_its_lockfiles_and_script_but_not_its_source() {
    let mut api = Api::new().await;
    let fake = Arc::new(Fake::new());
    with_fake(&mut api, fake.clone());
    let dir = tempfile::tempdir().unwrap();
    let (origin, clone) = origin(dir.path());
    let repo = add_repo(&api, &origin, "").await;
    let check = format!("/api/factory/containers/repos/{repo}/check");

    let (_, body) = api.call("POST", &check, None).await;
    assert_eq!(body["state"], "not_built");
    api.call(
        "POST",
        &format!("/api/factory/containers/repos/{repo}/rebuild"),
        None,
    )
    .await;
    let row = settled(&api, &format!("repo:{repo}")).await;
    assert_eq!(row["status"], "ready", "{row}");
    assert!(!fake.builds()[1].files["Containerfile"].contains("setup.sh"));

    let source = push_change(&clone, "src/main.rs", "fn main() { println!(); }\n");
    let (_, body) = api.call("POST", &check, None).await;
    assert_eq!(body["state"], "current", "{body}");
    assert_eq!(body["commit"], source);

    push_change(&clone, "Cargo.lock", "version = 4\n# bumped\n");
    let (_, body) = api.call("POST", &check, None).await;
    assert_eq!(body["state"], "stale");

    let before = image_row(&api, &format!("repo:{repo}")).await.unwrap();
    api.call(
        "POST",
        &format!("/api/factory/containers/repos/{repo}/rebuild"),
        None,
    )
    .await;
    assert_eq!(
        rebuilt(&api, &format!("repo:{repo}"), &before).await["status"],
        "ready"
    );
    let (_, body) = api.call("POST", &check, None).await;
    assert_eq!(body["state"], "current");
    sqlx::query("UPDATE repos SET playbooks = $2 WHERE id = $1")
        .bind(repo)
        .bind(json!({ "containerSetup": "apt-get install -y postgresql" }))
        .execute(api.db())
        .await
        .unwrap();
    let (_, body) = api.call("POST", &check, None).await;
    assert_eq!(body["state"], "stale");
}

#[tokio::test]
async fn rebuilding_an_image_needs_admin() {
    let mut api = Api::new().await;
    let fake = Arc::new(Fake::new());
    with_fake(&mut api, fake.clone());
    let reader = api.token_with(&[Scope::Read]).await;
    let (status, _) = api
        .call_as(
            Some(&reader),
            "POST",
            "/api/factory/containers/base/rebuild",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = api
        .call_as(Some(&reader), "GET", "/api/factory/containers", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    for path in ["base", &format!("repos/{}", Uuid::new_v4())] {
        let (status, _) = api
            .call_as(
                Some(&reader),
                "GET",
                &format!("/api/factory/containers/{path}/output"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    assert!(fake.builds().is_empty());
}

#[tokio::test]
async fn a_layer_is_claimed_only_once_its_base_is_built() {
    let mut api = Api::new().await;
    let gate = Arc::new(Semaphore::new(0));
    let fake = Arc::new(Fake {
        gate: Some(gate.clone()),
        ..Fake::new()
    });
    with_fake(&mut api, fake.clone());
    let dir = tempfile::tempdir().unwrap();
    let (origin, _clone) = origin(dir.path());
    let repo = add_repo(&api, &origin, "").await;
    let key = format!("repo:{repo}");

    let (status, _) = api
        .call(
            "POST",
            &format!("/api/factory/containers/repos/{repo}/rebuild"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    until("the base build to start", || async {
        (!fake.builds().is_empty()).then_some(())
    })
    .await;
    assert_eq!(image_row(&api, "base").await.unwrap()["status"], "building");
    assert!(
        image_row(&api, &key).await.is_none(),
        "claimed during the base build"
    );

    gate.add_permits(2);
    assert_eq!(settled(&api, &key).await["status"], "ready");
    assert_eq!(fake.builds().len(), 2);
}

#[tokio::test]
async fn a_heartbeat_keeps_a_long_build_from_being_taken_over() {
    let api = Api::new().await;
    let db = api.db();
    let build = claim(db, "base", None).await.unwrap().unwrap();
    sqlx::query("UPDATE factory_container_images SET started_at = now() - interval '2 hours'")
        .execute(db)
        .await
        .unwrap();
    touch(db, "base", build).await.unwrap();
    assert!(claim(db, "base", None).await.unwrap().is_none());

    // A heartbeat from a build that lost its claim refreshes nothing.
    sqlx::query("UPDATE factory_container_images SET started_at = now() - interval '2 hours'")
        .execute(db)
        .await
        .unwrap();
    let taker = claim(db, "base", None).await.unwrap().unwrap();
    sqlx::query("UPDATE factory_container_images SET started_at = now() - interval '2 hours'")
        .execute(db)
        .await
        .unwrap();
    touch(db, "base", build).await.unwrap();
    assert!(claim(db, "base", None).await.unwrap().is_some(), "{taker}");
}

#[tokio::test]
async fn a_failed_check_says_nothing_of_the_remote_credentials() {
    let mut api = Api::new().await;
    let fake = Arc::new(Fake::new());
    with_fake(&mut api, fake.clone());
    let repo = add_repo(
        &api,
        Path::new("https://x-access-token:s3cr3tvalue@127.0.0.1:9/acme/widget.git"),
        "",
    )
    .await;
    let (status, body) = api
        .call(
            "POST",
            &format!("/api/factory/containers/repos/{repo}/check"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(!body.to_string().contains("s3cr3tvalue"), "{body}");
}

#[tokio::test]
async fn a_build_that_needs_rosetta_says_how_to_fix_it() {
    let mut api = Api::new().await;
    let fake = Arc::new(Fake::new());
    *fake.outcome.lock().unwrap() = Box::new(|_| {
        (
            false,
            "Error: Error Domain=VZErrorDomain Code=2 \"Rosetta is not installed\"\n".into(),
        )
    });
    with_fake(&mut api, fake.clone());
    api.call("POST", "/api/factory/containers/base/rebuild", None)
        .await;
    assert_eq!(settled(&api, "base").await["status"], "failed");
    let error = output(&api, "base").await["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        error.contains("softwareupdate --install-rosetta"),
        "{error}"
    );
    assert!(error.contains("rosetta = false"), "{error}");
}

#[tokio::test]
async fn a_runtime_set_to_use_a_missing_rosetta_says_how_to_fix_it() {
    let dir = tempfile::tempdir().unwrap();
    for (rosetta_dir, ready) in [
        (dir.path().join("missing"), false),
        (dir.path().into(), true),
    ] {
        let mut api = Api::new().await;
        let fake = Arc::new(Fake {
            build_rosetta: true,
            ..Fake::new()
        });
        with_fake(&mut api, fake.clone());
        api.state.factory_containers = api
            .state
            .factory_containers
            .clone()
            .with_rosetta_dir(rosetta_dir);
        let (_, body) = api.get("/api/factory/containers").await;
        let problems = body["runtime"]["problems"].to_string();
        assert_eq!(
            !problems.contains("softwareupdate --install-rosetta"),
            ready,
            "{problems}"
        );
        let (status, _) = api
            .call("POST", "/api/factory/containers/base/rebuild", None)
            .await;
        if ready {
            assert_eq!(status, StatusCode::ACCEPTED);
            settled(&api, "base").await;
        } else {
            assert_eq!(status, StatusCode::CONFLICT);
            assert!(fake.builds().is_empty());
        }
    }
}

//! A run's build container: made when the build starts, kept across steps
//! and fix rounds, and removed once the run ends ([`super::reconcile`]).
//!
//! Git moves in and out only as bundles. The server bundles what the builder
//! starts from out of the snapshot repo and feeds it to a `git fetch` in the
//! container, and reads the builder's work back as a bundle the publish
//! checks before fetching it ([`super::bundle`]). Every command in the
//! container runs as the builder's numeric id, and everything it prints,
//! exit status included, is the builder's word.

use std::path::{Path, PathBuf};
use std::time::Duration;

use uuid::Uuid;
use yarvis_bridge::image::BUILDER_ID;

use super::runner::{ContainerRunner, Invocation, Output, OutputFile, Pipes, Program};
use crate::AppState;

/// Labels on every build container. `container ls` lists them all, and the
/// reconcile reads the run, the instance and the database from them.
pub const LABEL_FACTORY: &str = "yarvis.factory";
pub const LABEL_RUN: &str = "yarvis.run";
pub const LABEL_INSTANCE: &str = "yarvis.instance";
pub const LABEL_DATABASE: &str = "yarvis.database";

/// What each build container gets. The runtime's own default of 1 GiB runs
/// a Rust build out of memory.
const BUILDER_CPUS: &str = "4";
const BUILDER_MEMORY: &str = "8g";

/// For starting and removing a container, and copying transcripts out.
const RUNTIME_TIMEOUT: Duration = Duration::from_secs(120);
/// For git in the container: the first bundle in carries the repo's whole
/// history.
const GIT_TIMEOUT: Duration = Duration::from_secs(8 * 60);

/// The most a bundle read out of the container may hold.
const MAX_BUNDLE_BYTES: u64 = 256 * 1024 * 1024;
/// The most of the builder's Claude Code transcripts kept when the container
/// goes.
const MAX_TRANSCRIPT_BYTES: u64 = 64 * 1024 * 1024;
/// How much of the builder's stderr reaches a log line or an error.
const MAX_SHOWN_STDERR: usize = 600;

/// Where a bundle is written in the container on its way into git.
const INCOMING_BUNDLE: &str = "/tmp/yarvis-incoming.bundle";

/// The container of the build `build_key` names. This and the functions below
/// take the build's key, which for a run's first ticket is the run's id.
pub fn container_name(build_key: Uuid) -> String {
    format!("yarvis-run-{build_key}")
}

/// Where the builder's checkout of `repo` lives in the container. GitHub
/// repo names are letters, digits, `.`, `-` and `_`; anything else is
/// refused rather than put in a path.
pub fn checkout_dir(repo: &str) -> Result<String, String> {
    let plain = !repo.is_empty()
        && !repo.starts_with('.')
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !plain {
        return Err("the repo's name can't be used as a folder in the container".into());
    }
    Ok(format!("/work/{repo}"))
}

/// The builder's stderr, cut short and with control characters made
/// spaces, for a log line or an error the user reads.
pub fn shown_stderr(stderr: &str) -> String {
    let trimmed = stderr.trim();
    let mut shown: String = trimmed
        .chars()
        .take(MAX_SHOWN_STDERR)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if trimmed.chars().count() > MAX_SHOWN_STDERR {
        shown.push('…');
    }
    shown
}

/// What a new build container is labelled with and runs.
pub struct NewContainer<'a> {
    /// [`FactoryRun::build_key`].
    ///
    /// [`FactoryRun::build_key`]: crate::features::factory::store::FactoryRun::build_key
    pub build_key: Uuid,
    /// The repo's layer image.
    pub image: &'a str,
    /// The server instance that owns the run's bridge and session.
    pub instance: &'a str,
    /// This database's id ([`database_id`]).
    pub database: &'a str,
}

/// The `container run` arguments for `new`: detached, with no network at
/// all (the bridge is the builder's only way out), and an idle init process
/// so it outlives every session started in it.
///
/// The idle process runs as root, and every exec names its own user. That
/// lets [`kill_user`] end every process of the builder, or of the bridge,
/// with one `kill -1` as that user, which can't reach the idle process and
/// so can't stop the container.
fn run_args(new: &NewContainer<'_>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "run".into(),
        "--detach".into(),
        // An init as PID 1 reaps what an in-container deadline kills.
        "--init".into(),
        "--name".into(),
        container_name(new.build_key),
    ];
    for (key, value) in [
        (LABEL_FACTORY, "1".to_string()),
        (LABEL_RUN, new.build_key.to_string()),
        (LABEL_INSTANCE, new.instance.to_string()),
        (LABEL_DATABASE, new.database.to_string()),
    ] {
        args.push("--label".into());
        args.push(format!("{key}={value}"));
    }
    args.extend(
        [
            "--network",
            "none",
            "--cpus",
            BUILDER_CPUS,
            "--memory",
            BUILDER_MEMORY,
            "--user",
            ROOT_ID,
            "--env",
            &format!("PATH={SYSTEM_PATH}"),
            "--",
            new.image,
            IDLE_PROGRAM,
            "infinity",
        ]
        .map(String::from),
    );
    args
}

/// Runs the `container` CLI with `args`, for the runtime's own commands.
async fn run_container_cli(
    runner: &dyn ContainerRunner,
    args: Vec<String>,
) -> Result<Output, String> {
    runner
        .run(Invocation {
            program: Program::Container,
            args,
            cwd: None,
            timeout: RUNTIME_TIMEOUT,
        })
        .await
}

/// Starts build `new.build_key`'s container.
pub async fn create(runner: &dyn ContainerRunner, new: &NewContainer<'_>) -> Result<(), String> {
    let out = run_container_cli(runner, run_args(new)).await?;
    if !out.success {
        return Err(format!(
            "the build container didn't start: {}",
            shown_stderr(&out.stderr)
        ));
    }
    Ok(())
}

/// Removes a build container, running or not. No `container clean` after:
/// on container 1.7.1 it acts only on running containers.
pub async fn remove(runner: &dyn ContainerRunner, name: &str) -> Result<(), String> {
    let out = run_container_cli(
        runner,
        vec!["delete".into(), "--force".into(), "--".into(), name.into()],
    )
    .await?;
    if !out.success {
        return Err(format!(
            "couldn't remove {name}: {}",
            shown_stderr(&out.stderr)
        ));
    }
    Ok(())
}

/// Root in the container, which only the idle process and [`kill_user`] run
/// as.
const ROOT_ID: &str = "0:0";
/// The idle process, by absolute path, so a `sleep` the builder planted in
/// its own folders never runs as root when the container starts again.
const IDLE_PROGRAM: &str = "/usr/bin/sleep";
/// `PATH` for root and the bridge: only the system folders, which the
/// builder can't write. Keep in step with the base image's `ENV PATH`.
pub const SYSTEM_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
/// `PATH` for the builder: its toolchain folders first, which it can write,
/// then the system's. Keep in step with `fetch-deps.sh`.
pub const BUILDER_PATH: &str = "/home/builder/.cargo/bin:/home/builder/.bun/bin:/home/builder/.local/bin:/usr/local/bin:/usr/bin:/bin";
/// For each command that ends a user's processes.
const KILL_TIMEOUT: Duration = Duration::from_secs(15);
/// For writing one of the builder's files.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// The `PATH` a command run as `user` gets.
fn path_for(user: &str) -> &'static str {
    if user == BUILDER_ID {
        BUILDER_PATH
    } else {
        SYSTEM_PATH
    }
}

/// The base image's GNU `timeout`, which kills a command's whole process
/// tree inside the VM.
const IN_CONTAINER_TIMEOUT: &str = "/usr/bin/timeout";

/// A `container exec` running `argv` as the builder, stopped after
/// `timeout` on both sides. Killing the `container exec` CLI on the host
/// leaves the command running in the VM, so it also gets a deadline there.
fn exec_in(container: &str, interactive: bool, timeout: Duration, argv: &[&str]) -> Invocation {
    exec_as(BUILDER_ID, container, interactive, timeout, argv)
}

/// [`exec_in`] as `user`, a numeric `uid:gid`.
fn exec_as(
    user: &str,
    container: &str,
    interactive: bool,
    timeout: Duration,
    argv: &[&str],
) -> Invocation {
    let mut args = vec!["exec".to_string()];
    if interactive {
        args.push("--interactive".into());
    }
    args.extend([
        "--user".into(),
        user.into(),
        "--env".into(),
        format!("PATH={}", path_for(user)),
        container.into(),
    ]);
    args.extend(
        [IN_CONTAINER_TIMEOUT, "-s", "KILL"]
            .map(String::from)
            .into_iter()
            .chain([timeout.as_secs().max(1).to_string()]),
    );
    args.extend(argv.iter().map(|a| (*a).to_string()));
    Invocation {
        program: Program::Container,
        args,
        cwd: None,
        timeout,
    }
}

/// Runs `script` with `sh` in the container as the builder, with `args` as
/// its positional parameters and `bundle` on its stdin. The script is ours
/// and fixed; the values only ever reach it as parameters.
async fn run_script(
    runner: &dyn ContainerRunner,
    container: &str,
    script: &str,
    args: &[&str],
    bundle: &Path,
) -> Result<(), String> {
    run_script_within(runner, container, GIT_TIMEOUT, script, args, bundle).await
}

async fn run_script_within(
    runner: &dyn ContainerRunner,
    container: &str,
    timeout: Duration,
    script: &str,
    args: &[&str],
    bundle: &Path,
) -> Result<(), String> {
    let mut argv = vec!["sh", "-c", script, "sh"];
    argv.extend_from_slice(args);
    let out = runner
        .run_piped(
            exec_in(container, true, timeout, &argv),
            Pipes {
                stdin: Some(bundle.to_path_buf()),
                stdout: None,
            },
        )
        .await?;
    if !out.success {
        return Err(shown_stderr(&out.stderr));
    }
    Ok(())
}

/// Writes stdin to `$1`, readable only by the builder, making its folder
/// first.
const WRITE_SCRIPT: &str = r#"set -eu
umask 077
mkdir -p "$(dirname "$1")"
cat > "$1"
"#;

/// Writes the host file `contents` to `path` in build `build_key`'s container,
/// as the builder.
pub async fn write_file(
    runner: &dyn ContainerRunner,
    build_key: Uuid,
    path: &str,
    contents: &Path,
) -> Result<(), String> {
    run_script_within(
        runner,
        &container_name(build_key),
        WRITE_TIMEOUT,
        WRITE_SCRIPT,
        &[path],
        contents,
    )
    .await
    .map_err(|e| format!("couldn't write {path} in the build container: {e}"))
}

/// Ends every process `user` (a numeric `uid:gid`) runs in build `build_key`'s
/// container. Killing a `container exec` on the host leaves its command
/// running in the VM, so this is how a session or a bridge the host ended
/// is ended there too. `setpriv` drops from root to the user, so the
/// deadline above it survives the kill, and `kill -1` never reaches the
/// process that sends it, so `sh` reports back.
pub async fn kill_user(
    runner: &dyn ContainerRunner,
    build_key: Uuid,
    user: &str,
) -> Result<(), String> {
    let id = |part: &str| part.parse::<u32>().ok().filter(|id| *id != 0);
    let (uid, gid) = user
        .split_once(':')
        .and_then(|(uid, gid)| Some((id(uid)?, id(gid)?)))
        .ok_or_else(|| format!("{user} isn't a numeric user other than root"))?;
    let reuid = format!("--reuid={uid}");
    let regid = format!("--regid={gid}");
    let argv = [
        "/usr/bin/setpriv",
        &reuid,
        &regid,
        "--clear-groups",
        "/bin/sh",
        "-c",
        "kill -s KILL -- -1 2>/dev/null; exit 0",
    ];
    let out = runner
        .run(exec_as(
            ROOT_ID,
            &container_name(build_key),
            false,
            KILL_TIMEOUT,
            &argv,
        ))
        .await?;
    if !out.success {
        return Err(format!(
            "couldn't end user {user}'s processes in the build container: {}",
            shown_stderr(&out.stderr)
        ));
    }
    Ok(())
}

/// A bundle on the host on its way into the builder's checkout, and the ref
/// in it to fetch.
#[derive(Clone, Copy)]
pub struct Incoming<'a> {
    pub bundle: &'a Path,
    pub bundle_ref: &'a str,
}

/// Copies the bundle on stdin into a file, fetches `$3` from it into a
/// private ref, and checks the builder's branch `$4` out at `$5`.
const SEED_SCRIPT: &str = r#"set -eu
cat > "$1"
git init -q "$2"
cd "$2"
git fetch -q --no-tags "$1" "+$3:refs/yarvis/base"
git checkout -q -B "$4" "$5"
git config user.name "Yarvis builder"
git config user.email "builder@yarvis.invalid"
rm -f "$1"
"#;

/// Gives the builder its checkout: `branch` at `commit`, which the incoming
/// bundle's ref points at.
pub async fn seed(
    runner: &dyn ContainerRunner,
    build_key: Uuid,
    repo: &str,
    incoming: Incoming<'_>,
    branch: &str,
    commit: &str,
) -> Result<(), String> {
    let dir = checkout_dir(repo)?;
    run_script(
        runner,
        &container_name(build_key),
        SEED_SCRIPT,
        &[INCOMING_BUNDLE, &dir, incoming.bundle_ref, branch, commit],
        incoming.bundle,
    )
    .await
    .map_err(|e| format!("couldn't set up the builder's checkout: {e}"))
}

/// Fetches `$3` from the bundle on stdin and moves the branch `$4` from the
/// commit the publish read (`$6`) to the one GitHub made (`$5`). Their trees
/// match, so the checkout's files and index already do.
const FOLLOW_SCRIPT: &str = r#"set -eu
cat > "$1"
cd "$2"
git fetch -q --no-tags "$1" "+$3:refs/yarvis/published"
git update-ref "refs/heads/$4" "$5" "$6"
rm -f "$1"
"#;

/// Moves the builder's branch onto `published`, which the incoming bundle's
/// ref points at, if the branch is still at `built`.
pub async fn follow_published(
    runner: &dyn ContainerRunner,
    build_key: Uuid,
    repo: &str,
    incoming: Incoming<'_>,
    branch: &str,
    built: &str,
    published: &str,
) -> Result<(), String> {
    let dir = checkout_dir(repo)?;
    run_script(
        runner,
        &container_name(build_key),
        FOLLOW_SCRIPT,
        &[
            INCOMING_BUNDLE,
            &dir,
            incoming.bundle_ref,
            branch,
            published,
            built,
        ],
        incoming.bundle,
    )
    .await
}

/// Why reading the builder's work out failed.
#[derive(Debug)]
pub enum ReadError {
    /// The branch has nothing past `since`.
    NothingNew,
    Failed(String),
}

/// Writes a bundle of the builder's `branch` past `since` to `dest`, a file
/// that mustn't exist yet. Nothing in it is trusted:
/// [`super::bundle::fetch_build`] checks it before anything reads it.
pub async fn read_build(
    runner: &dyn ContainerRunner,
    build_key: Uuid,
    repo: &str,
    branch: &str,
    since: &str,
    dest: &Path,
) -> Result<(), ReadError> {
    let dir = checkout_dir(repo).map_err(ReadError::Failed)?;
    let tip = format!("refs/heads/{branch}");
    let exclude = format!("^{since}");
    let argv = [
        "git", "-C", &dir, "bundle", "create", "-q", "-", &tip, &exclude,
    ];
    let out = runner
        .run_piped(
            exec_in(&container_name(build_key), false, GIT_TIMEOUT, &argv),
            Pipes {
                stdin: None,
                stdout: Some(OutputFile {
                    path: dest.to_path_buf(),
                    max_bytes: MAX_BUNDLE_BYTES,
                }),
            },
        )
        .await
        .map_err(|e| ReadError::Failed(format!("couldn't read the build out: {e}")))?;
    if out.success {
        return Ok(());
    }
    // git's own words for a branch with nothing new. A builder that prints
    // them otherwise only stops its own publish.
    if out.stderr.contains("Refusing to create empty bundle") {
        return Err(ReadError::NothingNew);
    }
    Err(ReadError::Failed(format!(
        "couldn't read the build out: {}",
        shown_stderr(&out.stderr)
    )))
}

/// Where the builder's transcripts are kept once its container is gone, in
/// a folder the server owns.
pub fn transcript_archive(state: &AppState, build_key: Uuid) -> PathBuf {
    transcripts_folder(state).join(format!("{build_key}.tar"))
}

fn transcripts_folder(state: &AppState) -> PathBuf {
    state
        .settings
        .path()
        .parent()
        .unwrap_or(Path::new("."))
        .join("factory")
        .join("transcripts")
}

/// Copies the builder's Claude Code transcripts out as a tar archive to
/// [`transcript_archive`], replacing an earlier copy. The archive is kept
/// as it came and never unpacked, since its paths are the builder's. It
/// needs the container running: a stopped one (after a reboot, say) keeps
/// its transcripts to itself.
pub async fn copy_transcripts(
    state: &AppState,
    runner: &dyn ContainerRunner,
    build_key: Uuid,
) -> Result<(), String> {
    copy_transcripts_to(runner, build_key, &transcript_archive(state, build_key)).await
}

/// How a transcript archive being written is named, until it is complete.
const PARTIAL_SUFFIX: &str = ".partial";

/// A transcript archive being written, removed if it's dropped before it
/// was renamed into place, whatever stopped the copy.
struct Partial(PathBuf);

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Removes half-written transcript archives a copy left when the server
/// stopped mid-copy. Only ones older than any copy can run, so a copy in
/// progress keeps its file.
pub fn sweep_partial_archives(state: &AppState) {
    let Ok(entries) = std::fs::read_dir(transcripts_folder(state)) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry.metadata().is_ok_and(|meta| {
            meta.is_file()
                && meta
                    .modified()
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > RUNTIME_TIMEOUT * 2)
        });
        if stale
            && entry
                .file_name()
                .to_string_lossy()
                .ends_with(PARTIAL_SUFFIX)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// [`copy_transcripts`] to `dest`. The archive is written under a name of
/// its own and renamed into place, so two copies at once never leave a
/// half-written one, or delete the other's.
async fn copy_transcripts_to(
    runner: &dyn ContainerRunner,
    build_key: Uuid,
    dest: &Path,
) -> Result<(), String> {
    let folder = dest.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)
        .map_err(|e| format!("couldn't make {}: {e}", folder.display()))?;
    let partial = Partial(folder.join(format!(".{build_key}.{}{PARTIAL_SUFFIX}", Uuid::new_v4())));
    let argv = ["tar", "-C", "/home/builder/.claude", "-cf", "-", "projects"];
    let copied = runner
        .run_piped(
            exec_in(&container_name(build_key), false, RUNTIME_TIMEOUT, &argv),
            Pipes {
                stdin: None,
                stdout: Some(OutputFile {
                    path: partial.0.clone(),
                    max_bytes: MAX_TRANSCRIPT_BYTES,
                }),
            },
        )
        .await;
    let reason = match copied {
        Ok(out) if out.success => {
            return std::fs::rename(&partial.0, dest)
                .map_err(|e| format!("couldn't keep the transcripts: {e}"));
        }
        Ok(out) => shown_stderr(&out.stderr),
        Err(e) => e,
    };
    Err(format!("couldn't copy the transcripts out: {reason}"))
}

/// This database's id, which build containers carry so a server on another
/// database sharing the machine's runtime leaves them alone.
pub async fn database_id(db: &sqlx::PgPool) -> Result<String, String> {
    let id: Uuid = sqlx::query_scalar("SELECT id FROM factory_database_id")
        .fetch_one(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_container_has_no_network_and_an_idle_process_as_root() {
        let run_id = Uuid::nil();
        let args = run_args(&NewContainer {
            build_key: run_id,
            image: "yarvis-layer:abc",
            instance: "main",
            database: "db",
        });
        let joined = args.join(" ");
        assert!(joined.contains("--network none"), "{joined}");
        assert!(joined.contains(&format!("--user {ROOT_ID}")), "{joined}");
        assert!(
            joined.contains(&format!("--label {LABEL_RUN}={run_id}")),
            "{joined}"
        );
        assert!(
            joined.ends_with(&format!(
                "--env PATH={SYSTEM_PATH} -- yarvis-layer:abc /usr/bin/sleep infinity"
            )),
            "{joined}"
        );
    }

    #[test]
    fn root_and_the_bridge_get_only_the_system_path() {
        for user in [ROOT_ID, yarvis_bridge::image::BRIDGE_ID] {
            let call = exec_as(user, "c", false, Duration::from_secs(5), &["true"]);
            let joined = call.args.join(" ");
            assert!(
                joined.contains(&format!("--env PATH={SYSTEM_PATH} c ")),
                "{joined}"
            );
        }
        assert!(!SYSTEM_PATH.contains("/home/"));
    }

    #[test]
    fn every_exec_runs_as_the_builder_under_a_deadline_in_the_container() {
        let call = exec_in("c", true, Duration::from_secs(90), &["git", "status"]);
        assert_eq!(
            call.args,
            [
                "exec",
                "--interactive",
                "--user",
                BUILDER_ID,
                "--env",
                &format!("PATH={BUILDER_PATH}"),
                "c",
                "/usr/bin/timeout",
                "-s",
                "KILL",
                "90",
                "git",
                "status"
            ]
        );
        assert_eq!(call.timeout, Duration::from_secs(90));
    }

    #[test]
    fn a_repo_name_that_isnt_plain_gets_no_folder() {
        assert_eq!(checkout_dir("widget.rs").unwrap(), "/work/widget.rs");
        for bad in ["", "..", ".git", "a/b", "a b", "-x\n"] {
            assert!(checkout_dir(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn shown_stderr_is_short_and_has_no_control_characters() {
        let shown = shown_stderr(&format!("\x1b[31mbad\x07{}", "x".repeat(2000)));
        assert!(!shown.chars().any(char::is_control));
        assert!(shown.chars().count() <= MAX_SHOWN_STDERR + 1);
    }
}

/// Against the real `container` CLI: run with
/// `YARVIS_BUILDER_TEST_IMAGE=<base or layer image>` and `--ignored`. The
/// test starts its own container and removes it.
#[cfg(test)]
mod real_container {
    use std::process::Command;

    use super::super::bundle::fetch_build;
    use yarvis_bridge::image::BRIDGE_ID;

    use super::super::runner::SystemRunner;
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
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
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    async fn in_container(name: &str, script: &str) -> String {
        let out = SystemRunner
            .run(exec_in(name, false, GIT_TIMEOUT, &["sh", "-c", script]))
            .await
            .unwrap();
        assert!(out.success, "{script}: {}", out.stderr);
        out.stdout.trim().to_string()
    }

    /// Removes the container even when an assertion fails.
    struct Removed(String);

    impl Drop for Removed {
        fn drop(&mut self) {
            let _ = Command::new("container")
                .args(["delete", "--force", "--", &self.0])
                .output();
        }
    }

    /// The processes running in `name`, as their command lines.
    async fn processes(name: &str) -> Vec<String> {
        let list = in_container(
            name,
            r#"for p in /proc/[0-9]*; do tr "\0" " " < "$p/cmdline"; echo; done"#,
        )
        .await;
        list.lines().map(str::to_string).collect()
    }

    #[tokio::test]
    #[ignore = "needs the container CLI and a base image"]
    async fn a_command_past_its_deadline_stops_inside_the_container_too() {
        let image = std::env::var("YARVIS_BUILDER_TEST_IMAGE").unwrap();
        let runner = SystemRunner;
        let run_id = Uuid::new_v4();
        let name = container_name(run_id);
        create(
            &runner,
            &NewContainer {
                build_key: run_id,
                image: &image,
                instance: "test",
                database: "test",
            },
        )
        .await
        .unwrap();
        let _removed = Removed(name.clone());

        let result = runner
            .run(exec_in(
                &name,
                false,
                Duration::from_secs(2),
                &["sh", "-c", "sh -c 'sleep 599'; true"],
            ))
            .await;
        assert!(
            result.as_ref().map_or(true, |out| !out.success),
            "{result:?}"
        );

        let mut left = processes(&name).await;
        for _ in 0..50 {
            if !left.iter().any(|p| p.contains("sleep 599")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            left = processes(&name).await;
        }
        assert!(
            !left.iter().any(|p| p.contains("sleep 599")),
            "still running in the container: {left:?}"
        );
        // The init reaps what the deadline killed: no zombies stay behind.
        assert!(
            !left.iter().any(String::is_empty),
            "a process with no command line, a zombie: {left:?}"
        );
    }

    /// Starts `sleep <secs>` as `user` in `name`, left running.
    fn sleep_as(name: &str, user: &str, secs: &str) {
        let out = Command::new("container")
            .args(["exec", "--detach", "--user", user, name, "sleep", secs])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Waits until `gone` isn't running and returns what is.
    async fn after_gone(name: &str, gone: &str) -> Vec<String> {
        let mut left = processes(name).await;
        for _ in 0..50 {
            if !left.iter().any(|p| p.contains(gone)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            left = processes(name).await;
        }
        left
    }

    #[tokio::test]
    #[ignore = "needs the container CLI and a base image"]
    async fn ending_one_users_processes_leaves_the_others_and_the_container() {
        let image = std::env::var("YARVIS_BUILDER_TEST_IMAGE").unwrap();
        let runner = SystemRunner;
        let run_id = Uuid::new_v4();
        let name = container_name(run_id);
        create(
            &runner,
            &NewContainer {
                build_key: run_id,
                image: &image,
                instance: "test",
                database: "test",
            },
        )
        .await
        .unwrap();
        let _removed = Removed(name.clone());

        sleep_as(&name, BRIDGE_ID, "591");
        sleep_as(&name, BUILDER_ID, "592");
        kill_user(&runner, run_id, BUILDER_ID).await.unwrap();
        let left = after_gone(&name, "sleep 592").await;
        assert!(!left.iter().any(|p| p.contains("sleep 592")), "{left:?}");
        assert!(left.iter().any(|p| p.contains("sleep 591")), "{left:?}");
        assert!(
            left.iter().any(|p| p.contains("sleep infinity")),
            "{left:?}"
        );

        sleep_as(&name, BUILDER_ID, "593");
        kill_user(&runner, run_id, BRIDGE_ID).await.unwrap();
        let left = after_gone(&name, "sleep 591").await;
        assert!(!left.iter().any(|p| p.contains("sleep 591")), "{left:?}");
        assert!(left.iter().any(|p| p.contains("sleep 593")), "{left:?}");
        assert!(
            left.iter().any(|p| p.contains("sleep infinity")),
            "{left:?}"
        );

        // Root is never a user this ends.
        assert!(kill_user(&runner, run_id, "0:0").await.is_err());
    }

    #[tokio::test]
    #[ignore = "needs the container CLI and a base image"]
    async fn a_sleep_the_builder_plants_never_runs_as_root_on_a_restart() {
        let image = std::env::var("YARVIS_BUILDER_TEST_IMAGE").unwrap();
        let runner = SystemRunner;
        let run_id = Uuid::new_v4();
        let name = container_name(run_id);
        create(
            &runner,
            &NewContainer {
                build_key: run_id,
                image: &image,
                instance: "test",
                database: "test",
            },
        )
        .await
        .unwrap();
        let _removed = Removed(name.clone());

        // Records who ran it, then idles like the real one.
        in_container(
            &name,
            r#"mkdir -p ~/.local/bin ~/.cargo/bin ~/.bun/bin
               for dir in ~/.local/bin ~/.cargo/bin ~/.bun/bin; do
                 printf '#!/bin/sh\ntouch /tmp/planted-ran-as-$(id -u)\nexec /usr/bin/sleep "$@"\n' > "$dir/sleep"
                 chmod +x "$dir/sleep"
               done"#,
        )
        .await;
        for verb in ["stop", "start"] {
            let out = Command::new("container")
                .args([verb, "--", &name])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{verb}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        let mut idle = Vec::new();
        for _ in 0..100 {
            idle = processes(&name).await;
            if idle.iter().any(|p| p.contains("sleep infinity")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let idle: Vec<_> = idle
            .into_iter()
            .filter(|p| p.contains("sleep infinity") && !p.starts_with("/.cz-init"))
            .collect();
        assert_eq!(idle, ["/usr/bin/sleep infinity "], "the idle process");
        assert_eq!(
            in_container(&name, "ls /tmp | grep planted-ran-as- || true").await,
            "",
            "the planted sleep ran"
        );
    }

    #[tokio::test]
    #[ignore = "needs the container CLI and a base image"]
    async fn a_build_goes_in_and_comes_back_out_as_a_checked_bundle() {
        let image = std::env::var("YARVIS_BUILDER_TEST_IMAGE").unwrap();
        let runner = SystemRunner;
        let run_id = Uuid::new_v4();
        let name = container_name(run_id);
        let host = tempfile::tempdir().unwrap();
        let host = std::fs::canonicalize(host.path()).unwrap();

        // The remote's base branch, as the snapshot repo would have it.
        let origin = host.join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q"]);
        std::fs::write(origin.join("README.md"), "hello\n").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-qm", "Initial"]);
        let base = git(&origin, &["rev-parse", "HEAD"]);
        let seed_bundle = host.join("seed.bundle");
        git(
            &origin,
            &[
                "bundle",
                "create",
                "-q",
                seed_bundle.to_str().unwrap(),
                "refs/heads/main",
            ],
        );

        create(
            &runner,
            &NewContainer {
                build_key: run_id,
                image: &image,
                instance: "test",
                database: "test",
            },
        )
        .await
        .unwrap();
        let _removed = Removed(name.clone());
        let incoming = Incoming {
            bundle: &seed_bundle,
            bundle_ref: "refs/heads/main",
        };
        seed(&runner, run_id, "widget", incoming, "factory-1", &base)
            .await
            .unwrap();
        assert_eq!(
            in_container(&name, "ls /sys/class/net | grep -cvx lo || true").await,
            "0",
            "the container has a network interface"
        );
        in_container(
            &name,
            "cd /work/widget && echo hi > a.txt && git add a.txt && git commit -qm 'Add a.txt'",
        )
        .await;

        // Read out, checked and fetched into a quarantine repo.
        let quarantine = host.join("quarantine");
        std::fs::create_dir_all(&quarantine).unwrap();
        git(&quarantine, &["init", "-q", "--bare", ".git"]);
        let origin_git = origin.join(".git");
        yarvis_git::git_pinned(
            &quarantine,
            &[
                "-c",
                "protocol.file.allow=always",
                "fetch",
                "-q",
                "--",
                origin_git.to_str().unwrap(),
                "+refs/heads/main:refs/factory/base",
            ],
        )
        .await
        .unwrap();
        let out = quarantine.join("incoming.bundle");
        read_build(
            &runner,
            run_id,
            "widget",
            "factory-1",
            "refs/yarvis/base",
            &out,
        )
        .await
        .unwrap();
        fetch_build(&quarantine, &out, "factory-1", &["refs/factory/base"])
            .await
            .unwrap();
        let built = git(&quarantine, &["rev-parse", "refs/factory/build"]);
        assert_eq!(
            git(&quarantine, &["show", "refs/factory/build:a.txt"]),
            "hi"
        );

        // Nothing past the base is nothing new.
        let empty = quarantine.join("empty.bundle");
        in_container(
            &name,
            "cd /work/widget && git branch -q idle refs/yarvis/base",
        )
        .await;
        assert!(matches!(
            read_build(
                &runner,
                run_id,
                "widget",
                "idle",
                "refs/yarvis/base",
                &empty
            )
            .await,
            Err(ReadError::NothingNew)
        ));

        // GitHub's commit: the same tree, on the base.
        let tree = git(&quarantine, &["rev-parse", "refs/factory/build^{tree}"]);
        let published = git(
            &quarantine,
            &["commit-tree", &tree, "-p", &base, "-m", "Published"],
        );
        git(
            &quarantine,
            &["update-ref", "refs/factory/published", &published],
        );
        let published_bundle = host.join("published.bundle");
        git(
            &quarantine,
            &[
                "bundle",
                "create",
                "-q",
                published_bundle.to_str().unwrap(),
                "refs/factory/published",
                &format!("^{base}"),
            ],
        );
        follow_published(
            &runner,
            run_id,
            "widget",
            Incoming {
                bundle: &published_bundle,
                bundle_ref: "refs/factory/published",
            },
            "factory-1",
            &built,
            &published,
        )
        .await
        .unwrap();
        assert_eq!(
            in_container(
                &name,
                "cd /work/widget && git rev-parse refs/heads/factory-1 refs/yarvis/published"
            )
            .await,
            format!("{published}\n{published}")
        );

        // The transcripts come out as an archive, and the container goes.
        in_container(
            &name,
            "mkdir -p /home/builder/.claude/projects/-work-widget && echo '{}' > /home/builder/.claude/projects/-work-widget/s.jsonl",
        )
        .await;
        let archive = host.join("transcripts.tar");
        copy_transcripts_to(&runner, run_id, &archive)
            .await
            .unwrap();
        let listing = Command::new("tar")
            .arg("-tf")
            .arg(&archive)
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&listing.stdout).contains("projects/-work-widget/s.jsonl"));
        remove(&runner, &name).await.unwrap();
        let list = Command::new("container")
            .args(["list", "--all", "--quiet"])
            .output()
            .unwrap();
        assert!(!String::from_utf8_lossy(&list.stdout).contains(&name));
    }
}

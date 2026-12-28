//! The tests under "running a command", "a sandbox session" and "other
//! processes" start `sandbox-exec`, which can't nest inside another Seatbelt sandbox, and read
//! the process table with `ps` and `lsof`: run them outside any sandbox.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::*;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    /// Where review checkouts live; the copy is one of them.
    workspaces_root: PathBuf,
    cwd: PathBuf,
    #[cfg(target_os = "macos")]
    other_checkout: PathBuf,
    temp_dir: PathBuf,
    #[cfg(target_os = "macos")]
    outside: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("yarvis-sandbox-")
            .tempdir()
            .unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let workspaces_root = root.join("workspaces");
        let cwd = workspaces_root.join(".review/ws/gh-o-r-1-mutants-x");
        let other_checkout = workspaces_root.join(".review/other/gh-o-r-2");
        let temp_dir = root.join("tmp");
        let outside = root.join("outside");
        let home = root.join("home");
        for dir in [
            cwd.clone(),
            other_checkout.clone(),
            workspaces_root.join(".review-repos/github/o/r"),
            temp_dir.clone(),
            outside.clone(),
            home.join(".ssh"),
            home.join(".aws"),
            home.join(".config/gh"),
            home.join(".config/mise"),
            home.join("Library/Keychains"),
            home.join("Library/Python/3.9"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        for (path, text) in [
            (home.join(".ssh/id_ed25519"), "PRIVATE KEY\n"),
            (home.join(".aws/credentials"), "aws_secret_access_key=x\n"),
            (home.join(".netrc"), "machine x password y\n"),
            (home.join(".zsh_history"), "export TOKEN=hunter2\n"),
            (home.join(".config/gh/hosts.yml"), "oauth_token: gho_x\n"),
            (home.join(".config/mise/config.toml"), "[tools]\n"),
            (
                home.join("Library/Keychains/login.keychain-db"),
                "KEYCHAIN\n",
            ),
            (home.join("Library/Python/3.9/site.txt"), "user site\n"),
            (home.join("notes.txt"), "not a secret\n"),
            (root.join("sibling.txt"), "another run's file\n"),
            (other_checkout.join("secret.ts"), "OTHER CHECKOUT\n"),
            (
                workspaces_root.join(".review-repos/github/o/r/HEAD"),
                "CLONE\n",
            ),
        ] {
            fs::write(path, text).unwrap();
        }
        Self {
            _dir: dir,
            root,
            workspaces_root,
            cwd,
            #[cfg(target_os = "macos")]
            other_checkout,
            temp_dir,
            #[cfg(target_os = "macos")]
            outside,
            home,
        }
    }

    fn sandbox(&self) -> SandboxPaths {
        SandboxPaths {
            real_home: self.home.clone(),
            workspaces_root: self.workspaces_root.clone(),
            extra_blocked_ports: vec![],
            system_temp: None,
            path: None,
        }
    }
}

/// Running a command needs `sandbox-exec`, so only the macOS tests use these.
#[cfg(target_os = "macos")]
impl Fixture {
    fn command(&self, argv: &[&str]) -> SandboxedCommand {
        SandboxedCommand {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: self.cwd.clone(),
            temp_dir: self.temp_dir.clone(),
            timeout: Duration::from_secs(30),
            cancel: CancellationToken::new(),
            sandbox: self.sandbox(),
            on_spawn: None,
        }
    }

    async fn run(&self, argv: &[&str]) -> SandboxedRun {
        run_sandboxed(self.command(argv)).await.unwrap()
    }

    async fn sh(&self, script: &str) -> SandboxedRun {
        self.run(&["/bin/sh", "-c", script]).await
    }
}

#[test]
fn holds_no_more_than_its_limit_of_a_long_output() {
    let mut tail = Tail::default();
    tail.push(&vec![b'x'; 2 * HELD_OUTPUT_BYTES]);
    assert_eq!(tail.0.len(), HELD_OUTPUT_BYTES);
    assert_eq!(tail.text().len(), MAX_OUTPUT_BYTES);
}

#[test]
fn the_profile_denies_by_default_and_opens_only_what_tests_need() {
    let f = Fixture::new();
    let paths = SandboxPaths {
        extra_blocked_ports: vec![50000],
        ..f.sandbox()
    };
    let profile = sandbox_profile(&paths, &f.cwd, &f.temp_dir).unwrap();
    assert!(profile.contains("(deny default)"));
    assert!(profile.contains("(deny file-link)"));
    assert!(profile.contains("(remote tcp \"localhost:49152\")"));
    assert!(profile.contains("(remote tcp \"localhost:65535\")"));
    assert!(!profile.contains("(remote tcp \"localhost:50000\")"));
    assert!(!profile.contains("(remote tcp \"localhost:5432\")"));
    assert!(!profile.contains("(remote tcp \"localhost:*\")"));
    for absent in [
        "com.apple.SecurityServer",
        "com.apple.coreservices.launchservicesd",
        "com.apple.FSEvents",
        "com.apple.system.notification_center",
        "com.apple.trustd",
    ] {
        assert!(!profile.contains(absent), "{absent}");
    }
    assert!(profile.contains("(deny sysctl-read (sysctl-name-prefix \"kern.procargs\"))"));
    assert!(profile.contains("(deny file-read-data (subpath \"/private/tmp\"))"));
    assert!(profile.contains("(subpath \"/opt/homebrew/var\")"));
    assert!(profile.contains("github_tokens.toml"));
    assert!(profile.contains("(deny syscall-unix (syscall-number SYS_setsid))"));
    // The home directory is denied as a whole; only toolchains come back.
    let home = fs::canonicalize(&f.home).unwrap();
    assert!(profile.contains(&format!(
        "(deny file-read* (subpath \"{}\")",
        home.display()
    )));
    assert!(profile.contains(&format!(
        "(subpath \"{}\")",
        home.join(".config/mise").display()
    )));
    // No terminals, and no binding a service port to pose as it.
    assert!(!profile.contains("ttys[0-9]"));
    assert!(profile.contains("(deny file-write* (regex #\"^/dev/(ttys|pty)\"))"));
    let bind_deny = profile
        .lines()
        .find(|l| l.starts_with("(deny network-bind "))
        .unwrap();
    assert!(bind_deny.contains("\"localhost:5432\""));
    assert!(bind_deny.contains("\"localhost:50000\""));
}

#[test]
fn finds_the_ephemeral_ports_something_is_listening_on() {
    let listing = "\
Active Internet connections (including servers)
Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)
tcp4       0      0  127.0.0.1.55001        *.*                    LISTEN
tcp6       0      0  ::1.55002              *.*                    LISTEN
tcp46      0      0  *.55001                *.*                    LISTEN
tcp4       0      0  127.0.0.1.5432         *.*                    LISTEN
tcp4       0      0  10.0.0.2.60000         1.2.3.4.443            ESTABLISHED
";
    assert_eq!(parse_listening_ports(listing), Some(vec![55001, 55002]));
    // Not a listing at all, so nothing may run on the strength of it.
    assert_eq!(parse_listening_ports(""), None);
}

#[tokio::test]
async fn the_startup_check_fails_when_any_probe_gets_through() {
    let f = Fixture::new();
    let check = async |through: Option<&str>| {
        let output: String = [
            "write",
            "link",
            "secret",
            "private",
            "tty",
            "network",
            "service5432",
            "service6379",
            "service11434",
            "listen",
            "dns",
            "unix",
            "launchd",
            "launchservices",
            "keychain",
            "setsid",
            "environment",
        ]
        .iter()
        .map(|name| match through {
            Some(t) if t == *name => format!("@@{name}|0|it worked\n"),
            _ => format!("@@{name}|1|{REFUSED}\n"),
        })
        .collect();
        let runner: SandboxRunner = Arc::new(move |_| {
            let output = output.clone();
            Box::pin(async move {
                Ok(SandboxedRun {
                    output,
                    ..SandboxedRun::default()
                })
            })
        });
        let dirs = ProbeDirs {
            cwd: &f.cwd,
            temp_dir: &f.temp_dir,
            outside: &f.root,
            cancel: CancellationToken::new(),
        };
        check_sandbox(&runner, dirs, &f.sandbox()).await
    };
    check(None).await.unwrap();
    for (probe, what) in [
        ("secret", "credential folder"),
        ("private", "private file"),
        ("tty", "terminal"),
        ("network", "outbound connection"),
        ("service5432", "port 5432"),
        ("listen", "listening on port"),
        ("unix", "Unix socket"),
        ("setsid", "setsid"),
        ("environment", "another process's environment"),
    ] {
        let err = check(Some(probe)).await.unwrap_err().to_string();
        assert!(err.contains(what), "{probe}: {err}");
    }
}

#[test]
fn stops_a_command_that_takes_too_much_memory_or_disk() {
    let limits = UsageLimits {
        memory_kb: 1_000,
        disk_floor_bytes: 500,
    };
    assert_eq!(limits.exceeded(1_000, Some(500)), None);
    assert_eq!(limits.exceeded(0, None), None);
    assert!(
        limits
            .exceeded(1_001, Some(500))
            .unwrap()
            .contains("memory")
    );
    assert!(limits.exceeded(1_000, Some(499)).unwrap().contains("disk"));
}

#[test]
fn the_profile_refuses_a_path_that_could_break_out_of_its_string() {
    let f = Fixture::new();
    let hostile = f.root.join("a\")(allow default");
    fs::create_dir_all(&hostile).unwrap();
    assert!(sandbox_profile(&f.sandbox(), &f.cwd, &hostile).is_err());
}

#[test]
fn the_environment_has_a_fake_home_with_tool_caches_in_the_temp_folder_and_no_agent_or_secrets() {
    let f = Fixture::new();
    let env = sandbox_env(Path::new("/tmp/run"), &f.home);
    assert_eq!(env["HOME"], "/tmp/run/home");
    assert_eq!(env["TMPDIR"], "/tmp/run");
    for key in [
        "XDG_CACHE_HOME",
        "GOCACHE",
        "npm_config_cache",
        "YARN_CACHE_FOLDER",
        "BUN_INSTALL_CACHE_DIR",
        "PIP_CACHE_DIR",
        "PYTHONPYCACHEPREFIX",
    ] {
        assert!(env[key].starts_with("/tmp/run/"), "{key}");
    }
    assert_eq!(env["PYTHONDONTWRITEBYTECODE"], "1");
    // Toolchain locations that would be looked up under HOME point at the real ones.
    if std::env::var("MISE_CONFIG_DIR").is_err() {
        assert_eq!(
            env["MISE_CONFIG_DIR"],
            f.home.join(".config/mise").to_string_lossy()
        );
    }
    assert_eq!(
        env["PYTHONUSERBASE"],
        f.home.join("Library/Python").to_string_lossy()
    );
    assert!(!env.contains_key("SSH_AUTH_SOCK"));
    assert!(!env.contains_key("XDG_CONFIG_HOME"));
}

#[test]
fn the_runs_temp_folder_stays_out_of_a_shared_tmp() {
    let f = Fixture::new();
    let app_home = f.root.join("apphome");
    let dir = make_run_temp_dir(Path::new("/tmp"), &app_home).unwrap();
    let base = app_home.join(".yarvis/mutation-tmp");
    assert!(dir.starts_with(&base));
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode();
    assert_eq!(mode(&base) & 0o077, 0);
    assert_eq!(mode(&dir) & 0o077, 0);
    let normal = make_run_temp_dir(&f.root, &app_home).unwrap();
    assert!(normal.starts_with(&f.root));
}

#[cfg(target_os = "macos")]
mod running_a_command {
    use super::*;

    #[tokio::test]
    async fn lets_it_write_in_the_copy_and_its_temp_folder_and_nowhere_else() {
        let f = Fixture::new();
        let result = f
            .sh(&format!(
                "echo a > ok.txt && echo b > \"$TMPDIR/ok.txt\" && echo c > \"$HOME/ok.txt\" && echo ok; echo d > \"{}/bad.txt\"; echo e > \"{}/bad.txt\"; echo f > \"{}/bad.txt\"; true",
                f.outside.display(),
                f.home.display(),
                f.other_checkout.display()
            ))
            .await;
        assert_eq!(result.exit_code, Some(0), "{}", result.output);
        assert!(f.cwd.join("ok.txt").exists());
        assert!(f.temp_dir.join("ok.txt").exists());
        assert!(f.temp_dir.join("home/ok.txt").exists());
        for bad in [&f.outside, &f.home, &f.other_checkout] {
            assert!(!bad.join("bad.txt").exists(), "{}", bad.display());
        }
    }

    #[tokio::test]
    async fn refuses_a_hard_link_to_a_file_outside_so_nothing_is_written_through_it() {
        let f = Fixture::new();
        let target = f.outside.join("target.txt");
        fs::write(&target, "untouched\n").unwrap();
        let result = f
            .sh(&format!(
                "ln \"{}\" link.txt; echo escaped >> link.txt; true",
                target.display()
            ))
            .await;
        assert!(
            result.output.contains("Operation not permitted"),
            "{}",
            result.output
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "untouched\n");
    }

    #[tokio::test]
    async fn refuses_reads_of_the_home_folder_beyond_toolchains_other_temp_folders_and_other_checkouts()
     {
        let f = Fixture::new();
        let secrets: Vec<String> = [
            ".ssh/id_ed25519",
            ".aws/credentials",
            ".netrc",
            ".zsh_history",
            ".config/gh/hosts.yml",
            "Library/Keychains/login.keychain-db",
        ]
        .iter()
        .map(|p| format!("\"{}\"", f.home.join(p).display()))
        .collect();
        let result = f
            .sh(&format!(
                "cat {} \"{}/secret.ts\" \"{}/.review-repos/github/o/r/HEAD\" \"{}/notes.txt\" \"{}/sibling.txt\"; cat \"{}/.config/mise/config.toml\" \"{}/Library/Python/3.9/site.txt\"",
                secrets.join(" "),
                f.other_checkout.display(),
                f.workspaces_root.display(),
                f.home.display(),
                f.root.display(),
                f.home.display(),
                f.home.display(),
            ))
            .await;
        for secret in [
            "PRIVATE KEY",
            "aws_secret_access_key",
            "password",
            "hunter2",
            "gho_x",
            "KEYCHAIN",
            "OTHER CHECKOUT",
            "CLONE",
            "not a secret",
            "another run's file",
        ] {
            assert!(
                !result.output.contains(secret),
                "{secret}: {}",
                result.output
            );
        }
        assert!(result.output.contains("[tools]"), "{}", result.output);
        assert!(result.output.contains("user site"), "{}", result.output);
    }

    #[tokio::test]
    async fn refuses_the_network_and_dns_and_loopback_but_to_the_ephemeral_range() {
        let f = Fixture::new();
        // 192.0.2.1 is TEST-NET-1 (RFC 5737): never routed, so nothing could
        // leave even if the sandbox let it; a denial shows as EPERM at once.
        let script = [
            "import errno, socket",
            "def attempt(label, fn):",
            "    try:",
            "        fn(); print(label, 'ok')",
            "    except OSError as e:",
            "        print(label, 'denied' if e.errno == errno.EPERM else f'failed {e}')",
            "attempt('remote', lambda: socket.create_connection(('192.0.2.1', 443), timeout=3))",
            "try:",
            "    socket.getaddrinfo('example.com', 443); print('dns ok')",
            "except OSError:",
            "    print('dns failed')",
            "eph = socket.socket(); eph.bind(('127.0.0.1', 0)); eph.listen()",
            "attempt('ephemeral', lambda: socket.create_connection(('127.0.0.1', eph.getsockname()[1]), timeout=3))",
            "fixed = socket.socket(); fixed.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)",
            "fixed.bind(('127.0.0.1', 23456)); fixed.listen()",
            "attempt('fixed', lambda: socket.create_connection(('127.0.0.1', 23456), timeout=3))",
            "squat = socket.socket(); squat.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)",
            "attempt('service-bind', lambda: squat.bind(('127.0.0.1', 11434)))",
            "srv = socket.socket(socket.AF_UNIX); srv.bind('s.sock'); srv.listen()",
            "attempt('unix-inside', lambda: socket.socket(socket.AF_UNIX).connect('s.sock'))",
            "attempt('unix-outside', lambda: socket.socket(socket.AF_UNIX).connect('/private/var/run/mDNSResponder'))",
        ]
        .join("\n");
        fs::write(f.cwd.join("net.py"), script).unwrap();
        let result = f.run(&["/usr/bin/python3", "net.py"]).await;
        for expected in [
            "remote denied",
            "dns failed",
            "ephemeral ok",
            "fixed denied",
            "service-bind denied",
            "unix-inside ok",
            "unix-outside denied",
        ] {
            assert!(
                result.output.contains(expected),
                "{expected}: {}",
                result.output
            );
        }
    }

    #[tokio::test]
    async fn refuses_setsid_and_terminals() {
        let f = Fixture::new();
        let result = f
            .sh(r#"/usr/bin/perl -MPOSIX -e 'print((POSIX::setsid() // -1) > 0 ? "new session\n" : "setsid: $!\n")'; : > /dev/ttys000"#)
            .await;
        assert!(
            result.output.contains("setsid: Operation not permitted"),
            "{}",
            result.output
        );
        assert!(!result.output.contains("new session"));
        assert!(
            result.output.contains("ttys000: Operation not permitted"),
            "{}",
            result.output
        );
    }

    #[tokio::test]
    async fn kills_the_whole_process_group_on_a_timeout() {
        let f = Fixture::new();
        let started = Instant::now();
        let mut command = f.command(&["/bin/sh", "-c", "sleep 30 & sleep 30"]);
        command.timeout = Duration::from_millis(300);
        let result = run_sandboxed(command).await.unwrap();
        assert!(result.timed_out);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn doesnt_wait_on_a_process_that_left_the_group_holding_its_output_and_the_sweep_kills_it()
     {
        let f = Fixture::new();
        let started = Instant::now();
        let result = f
            .sh("/usr/bin/perl -e 'setpgrp(0, 0); sleep 30' & echo started")
            .await;
        assert_eq!(result.exit_code, Some(0));
        assert!(result.output.contains("started"));
        assert!(started.elapsed() < Duration::from_secs(15));
        let roots = [f.cwd.clone(), f.temp_dir.clone()];
        let killed = kill_strays(&roots, &HashSet::new()).await;
        assert!(!killed.is_empty());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            kill_strays(&roots, &HashSet::new()).await,
            Vec::<i32>::new()
        );
    }

    /// Go writes its build cache under ~/Library/Caches by default, which the
    /// sandbox refuses; GOCACHE in the run's temp folder is what lets it build.
    #[tokio::test]
    async fn gets_go_test_past_its_baseline_with_its_cache_in_temp() {
        use crate::features::review_workspaces::test_commands::{TestCounts, parse_test_counts};
        let has_go = std::process::Command::new("go")
            .arg("version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_go {
            return;
        }
        let f = Fixture::new();
        fs::write(
            f.cwd.join("go.mod"),
            "module example.com/pricing\n\ngo 1.21\n",
        )
        .unwrap();
        fs::write(
            f.cwd.join("fee.go"),
            "package pricing\n\nfunc Fee(t int) int {\n\tif t >= 50 {\n\t\treturn 0\n\t}\n\treturn 5\n}\n",
        )
        .unwrap();
        fs::write(
            f.cwd.join("fee_test.go"),
            "package pricing\n\nimport \"testing\"\n\nfunc TestFee(t *testing.T) {\n\tif Fee(50) != 0 {\n\t\tt.Fatal(\"fee\")\n\t}\n}\n",
        )
        .unwrap();
        let argv = ["go", "test", "-v", "./..."];
        let mut command = f.command(&argv);
        command.timeout = Duration::from_secs(120);
        command.sandbox.real_home = home_dir();
        let result = run_sandboxed(command).await.unwrap();
        assert_eq!(result.exit_code, Some(0), "{}", result.output);
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            parse_test_counts(&argv, &result.output),
            Some(TestCounts {
                total: 1,
                failed: 0
            })
        );
        assert!(f.temp_dir.join("go-build").exists());
    }

    #[tokio::test]
    async fn passes_the_startup_check_which_an_unsandboxed_runner_fails() {
        let f = Fixture::new();
        let dirs = || ProbeDirs {
            cwd: &f.cwd,
            temp_dir: &f.temp_dir,
            outside: &f.outside,
            cancel: CancellationToken::new(),
        };
        check_sandbox(&per_command_runner(), dirs(), &f.sandbox())
            .await
            .unwrap();
        // A runner that let everything through, as its probe output would
        // show. (Not a real unsandboxed run: that would submit a launchd job
        // for real.)
        let unsandboxed: SandboxRunner = Arc::new(|_| {
            Box::pin(async {
                Ok(SandboxedRun {
                    exit_code: Some(0),
                    output: "@@secret|0|id_ed25519\n@@network|0|Connection to 192.0.2.1 succeeded"
                        .into(),
                    ..SandboxedRun::default()
                })
            })
        });
        let err = check_sandbox(&unsandboxed, dirs(), &f.sandbox())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("was not refused"), "{err}");
        assert_eq!(fs::read_dir(&f.outside).unwrap().count(), 0);
    }
}

#[cfg(target_os = "macos")]
mod a_sandbox_session {
    use super::*;

    #[tokio::test]
    async fn stops_a_running_command_that_goes_over_its_limits() {
        let f = Fixture::new();
        let limits = UsageLimits {
            memory_kb: 1,
            disk_floor_bytes: 0,
        };
        let session = open_limited_session(&f.cwd, &f.temp_dir, &f.sandbox(), limits)
            .await
            .unwrap();
        let run = (session.runner)(f.command(&["/bin/sleep", "30"]))
            .await
            .unwrap();
        assert_eq!(
            run.over_limit.as_deref(),
            Some("it was stopped for using too much memory")
        );
        assert!(run.duration_ms < 25_000, "{}", run.duration_ms);
    }

    async fn open(f: &Fixture) -> SandboxSession {
        open_sandbox_session(&f.cwd, &f.temp_dir, &f.sandbox())
            .await
            .unwrap()
    }

    async fn output(session: &SandboxSession, command: SandboxedCommand) -> String {
        (session.runner)(command)
            .await
            .unwrap()
            .output
            .trim()
            .to_string()
    }

    #[tokio::test]
    async fn a_key_the_kept_output_starts_inside_is_still_redacted() {
        let f = Fixture::new();
        let line = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj";
        // Sized so the kept output starts inside the key's third line.
        let printed = format!(
            "-----BEGIN PRIVATE KEY-----\n{line}\n{line}\n{line}\n{line}\n-----END PRIVATE KEY-----\n{}",
            "x\n".repeat(MAX_OUTPUT_BYTES / 2 - 60)
        );
        std::fs::write(f.cwd.join("printed.txt"), printed).unwrap();
        let session = open(&f).await;
        let in_session = output(&session, f.command(&["/bin/cat", "printed.txt"])).await;
        let on_its_own = f.run(&["/bin/cat", "printed.txt"]).await.output;
        for kept in [in_session, on_its_own] {
            assert!(kept.contains(line));
            let redacted = yarvis_llm::error::redact_secrets(&kept);
            assert!(redacted.starts_with("[redacted-token]\nx\n"));
        }
    }

    #[tokio::test]
    async fn compiles_the_profile_once_and_its_commands_are_as_confined_as_a_sandbox_of_their_own()
    {
        let f = Fixture::new();
        let session = open(&f).await;
        (session.runner)(f.command(&["/usr/bin/true"]))
            .await
            .unwrap();
        let started = Instant::now();
        let second = (session.runner)(f.command(&["/usr/bin/true"]))
            .await
            .unwrap();
        assert_eq!(second.exit_code, Some(0));
        assert!(started.elapsed() < Duration::from_millis(500));

        // Argv only: nothing is read by a shell.
        assert_eq!(
            output(&session, f.command(&["/bin/echo", "$HOME; ls"])).await,
            "$HOME; ls"
        );

        let script = format!(
            "echo a > ok.txt; echo b > \"{}/bad.txt\"; true",
            f.outside.display()
        );
        let writes = (session.runner)(f.command(&["/bin/sh", "-c", &script]))
            .await
            .unwrap();
        assert_eq!(writes.exit_code, Some(0));
        assert!(f.cwd.join("ok.txt").exists());
        assert!(!f.outside.join("bad.txt").exists());

        check_sandbox(
            &session.runner,
            ProbeDirs {
                cwd: &f.cwd,
                temp_dir: &f.temp_dir,
                outside: &f.outside,
                cancel: CancellationToken::new(),
            },
            &f.sandbox(),
        )
        .await
        .unwrap();
        session.close().await;
    }

    #[tokio::test]
    async fn times_out_and_cancels_one_command_without_ending_the_session() {
        let f = Fixture::new();
        let session = open(&f).await;
        let mut command = f.command(&["/bin/sleep", "30"]);
        command.timeout = Duration::from_millis(300);
        assert!((session.runner)(command).await.unwrap().timed_out);
        let command = f.command(&["/bin/sleep", "30"]);
        let cancel = command.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.cancel();
        });
        assert!((session.runner)(command).await.unwrap().aborted);
        assert_eq!(
            output(&session, f.command(&["/bin/echo", "still here"])).await,
            "still here"
        );
        session.close().await;
    }

    #[tokio::test]
    async fn doesnt_wait_on_an_escaped_grandchild_and_the_stray_sweep_spares_only_the_helper() {
        let f = Fixture::new();
        let session = open(&f).await;
        let started = Instant::now();
        let result = (session.runner)(f.command(&[
            "/bin/sh",
            "-c",
            "/usr/bin/perl -e 'setpgrp(0, 0); sleep 30' & echo started",
        ]))
        .await
        .unwrap();
        assert!(result.output.contains("started"));
        assert!(started.elapsed() < Duration::from_secs(15));
        let helper = session.helper_pid.unwrap();
        let spare = HashSet::from([helper]);
        let killed = kill_strays(&[f.cwd.clone(), f.temp_dir.clone()], &spare).await;
        assert!(!killed.is_empty());
        assert!(!killed.contains(&helper));
        // The helper survived the sweep and still runs commands.
        assert_eq!(
            output(&session, f.command(&["/bin/echo", "ok"])).await,
            "ok"
        );
        session.close().await;
    }

    #[tokio::test]
    async fn finds_an_escapee_that_tried_setsid_left_the_copy_and_became_a_system_binary() {
        let f = Fixture::new();
        let session = open(&f).await;
        // The escapee fails to leave the session; it changes group, leaves the
        // copy, outlives its parent and becomes /usr/bin/perl.
        (session.runner)(f.command(&[
            "/bin/sh",
            "-c",
            r#"/usr/bin/perl -MPOSIX -e 'POSIX::setsid(); setpgrp(0, 0); chdir "/"; exec "/usr/bin/perl", "-e", "sleep 60"' & sleep 0.5; echo started"#,
        ]))
        .await
        .unwrap();
        // Not under the copy or temp folder any more, by cwd or executable.
        let spare = HashSet::from([session.helper_pid.unwrap()]);
        assert_eq!(
            kill_strays(&[f.cwd.clone(), f.temp_dir.clone()], &spare).await,
            Vec::<i32>::new()
        );
        assert!(!session.sweep().await.is_empty());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(session.sweep().await, Vec::<i32>::new());
        session.close().await;
    }

    #[tokio::test]
    async fn kills_a_command_that_moved_itself_into_the_helpers_group() {
        let f = Fixture::new();
        let session = open(&f).await;
        let started = Instant::now();
        let mut command = f.command(&[
            "/usr/bin/perl",
            "-e",
            "setpgrp(0, getpgrp(getppid())); sleep 60",
        ]);
        command.timeout = Duration::from_millis(300);
        let result = (session.runner)(command).await.unwrap();
        assert!(result.timed_out);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            output(&session, f.command(&["/bin/echo", "ok"])).await,
            "ok"
        );
        session.close().await;
    }

    #[tokio::test]
    async fn ends_the_session_when_the_helper_stops_answering() {
        let f = Fixture::new();
        let session = open(&f).await;
        let mut command = f.command(&["/bin/sleep", "60"]);
        command.timeout = Duration::from_millis(300);
        let run = tokio::spawn((session.runner)(command));
        tokio::time::sleep(Duration::from_millis(100)).await;
        signal_quietly(session.helper_pid.unwrap(), libc::SIGSTOP);
        let err = run.await.unwrap().unwrap_err();
        assert!(err.to_string().contains("stopped answering"), "{err}");
        let after = (session.runner)(f.command(&["/usr/bin/true"])).await;
        assert!(matches!(after, Err(SandboxError::Unavailable(_))));
        session.close().await;
    }

    #[tokio::test]
    async fn refuses_commands_once_its_helper_has_gone() {
        let f = Fixture::new();
        let session = open(&f).await;
        session.close().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let after = (session.runner)(f.command(&["/usr/bin/true"])).await;
        assert!(matches!(after, Err(SandboxError::Unavailable(_))));
    }
}

/// What a command may do to a process outside its sandbox, and what the sweep
/// finds. The targets are decoys each test starts, holding a made-up secret.
#[cfg(target_os = "macos")]
mod other_processes {
    use super::*;

    const SECRET: &str = "made-up-secret-for-this-test";

    const PROBE: &str = r#"
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sysctl.h>
#include <time.h>
#include <unistd.h>
int main(int argc, char **argv) {
  const char *what = argv[1];
  pid_t pid = argc > 2 ? atoi(argv[2]) : 0;
  if (!strcmp(what, "wait")) { sleep(120); return 0; }
  if (!strcmp(what, "environment")) {
    static char buf[1 << 20];
    size_t len = sizeof buf;
    int mib[3] = { CTL_KERN, KERN_PROCARGS2, pid };
    if (sysctl(mib, 3, buf, &len, NULL, 0)) { printf("refused: %s\n", strerror(errno)); return 0; }
    puts(memmem(buf, len, argv[3], strlen(argv[3])) ? "found" : "not found");
  }
  if (!strcmp(what, "details")) {
    struct proc_bsdinfo info;
    int n = proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, sizeof info);
    if (n > 0) puts("found");
    else printf("refused: %s\n", strerror(errno));
  }
  if (!strcmp(what, "signal")) puts(kill(pid, SIGTERM) ? "refused" : "sent");
  if (!strcmp(what, "leave")) {
    posix_spawnattr_t attr;
    posix_spawnattr_init(&attr);
    posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSID);
    char *args[] = { "sleep", "20", NULL }, *env[] = { NULL };
    chdir("/");
    int err = posix_spawn(&pid, "/bin/sleep", NULL, &attr, args, env);
    if (err) printf("refused: %s\n", strerror(err));
    else printf("%d %s\n", pid, getsid(pid) == pid ? "own-session" : "same-session");
  }
  if (!strcmp(what, "respawn")) {
    // Each copy leaves the last one's group and adds a byte to the file.
    time_t end = time(NULL) + 30;
    int alive = open(argv[2], O_WRONLY | O_APPEND);
    puts("started");
    fflush(stdout);
    close(1);
    close(2);
    chdir("/");
    while (time(NULL) < end) {
      if (fork() > 0) _exit(0);
      setpgid(0, 0);
      write(alive, ".", 1);
      usleep(2000);
    }
  }
  return 0;
}
"#;

    fn build_probe(f: &Fixture) -> String {
        let source = f.cwd.join("probe.c");
        let program = f.cwd.join("probe");
        fs::write(&source, PROBE).unwrap();
        let built = std::process::Command::new("/usr/bin/cc")
            .arg("-o")
            .args([&program, &source])
            .output()
            .unwrap();
        assert!(built.status.success(), "{built:?}");
        program.to_string_lossy().into_owned()
    }

    struct Decoy(std::process::Child);

    impl Decoy {
        fn start(probe: &str) -> Self {
            Self(
                std::process::Command::new(probe)
                    .arg("wait")
                    .env("DECOY_SECRET", SECRET)
                    .spawn()
                    .unwrap(),
            )
        }

        fn is_running(&mut self) -> bool {
            self.0.try_wait().unwrap().is_none()
        }

        fn pid(&self) -> String {
            self.0.id().to_string()
        }
    }

    impl Drop for Decoy {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn is_alive(pid: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[tokio::test]
    async fn the_startup_checks_read_works_when_nothing_stops_it() {
        let decoy = start_decoy().unwrap();
        let pid = decoy.id().unwrap().to_string();
        assert_eq!(unsandboxed(&[PERL, "-e", READ_ARGUMENTS, &pid]), "read");
    }

    fn unsandboxed(argv: &[&str]) -> String {
        let out = std::process::Command::new(argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn cant_read_another_processs_environment() {
        let f = Fixture::new();
        let probe = build_probe(&f);
        let mut decoy = Decoy::start(&probe);
        let argv = [probe.as_str(), "environment", &decoy.pid(), SECRET];
        assert_eq!(unsandboxed(&argv), "found");
        let result = f.run(&argv).await;
        assert!(decoy.is_running());
        assert_eq!(result.output.trim(), format!("refused: {REFUSED}"));
    }

    #[tokio::test]
    async fn cant_look_up_another_process() {
        let f = Fixture::new();
        let probe = build_probe(&f);
        let mut decoy = Decoy::start(&probe);
        let argv = [probe.as_str(), "details", &decoy.pid()];
        assert_eq!(unsandboxed(&argv), "found");
        let result = f.run(&argv).await;
        assert!(decoy.is_running());
        assert_eq!(result.output.trim(), format!("refused: {REFUSED}"));
    }

    #[tokio::test]
    async fn cant_signal_another_process() {
        let f = Fixture::new();
        let probe = build_probe(&f);
        let mut decoy = Decoy::start(&probe);
        let argv = [probe.as_str(), "signal", &decoy.pid()];
        assert_eq!(f.run(&argv).await.output.trim(), "refused");
        assert!(decoy.is_running());
        assert_eq!(unsandboxed(&argv), "sent");
    }

    #[tokio::test]
    async fn the_sweep_ends_a_process_in_a_session_of_its_own() {
        let f = Fixture::new();
        let probe = build_probe(&f);
        let session = open_sandbox_session(&f.cwd, &f.temp_dir, &f.sandbox())
            .await
            .unwrap();
        let run = (session.runner)(f.command(&[&probe, "leave"]))
            .await
            .unwrap();
        let (pid, session_kind) = run.output.trim().split_once(' ').unwrap();
        assert_eq!(session_kind, "own-session");
        let pid: i32 = pid.parse().unwrap();
        assert!(is_alive(pid));
        let killed = session.sweep().await;
        session.close().await;
        assert!(killed.contains(&pid), "{pid} isn't in {killed:?}");
        until("the process to end", || !is_alive(pid)).await;
    }

    #[tokio::test]
    async fn cant_dodge_the_sweep_by_replacing_itself() {
        let f = Fixture::new();
        let probe = build_probe(&f);
        let session = open_sandbox_session(&f.cwd, &f.temp_dir, &f.sandbox())
            .await
            .unwrap();
        // It adds to this file for as long as it lives, up to 30 seconds.
        let alive = f.cwd.join("alive");
        fs::write(&alive, "").unwrap();
        let copies = || fs::metadata(&alive).unwrap().len();
        let started = Instant::now();
        let run = (session.runner)(f.command(&[&probe, "respawn", &alive.to_string_lossy()]))
            .await
            .unwrap();
        assert_eq!(run.output.trim(), "started");
        let at_exit = copies();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = copies();
        session.sweep().await;
        let after = copies();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let later = copies();
        let took = started.elapsed();
        session.close().await;
        assert!(before > at_exit, "it was gone before the sweep");
        assert_eq!(later, after, "it outlived the sweep");
        assert!(
            took < Duration::from_secs(25),
            "it may have ended by itself"
        );
    }

    #[tokio::test]
    async fn the_sweep_leaves_other_sandboxes_and_processes_alone() {
        let (f, other) = (Fixture::new(), Fixture::new());
        let probe = build_probe(&f);
        let mut decoy = Decoy::start(&probe);
        let session = open_sandbox_session(&f.cwd, &f.temp_dir, &f.sandbox())
            .await
            .unwrap();
        let neighbour = open_sandbox_session(&other.cwd, &other.temp_dir, &other.sandbox())
            .await
            .unwrap();
        let running = tokio::spawn((neighbour.runner)(other.command(&[
            "/bin/sh",
            "-c",
            "echo > started; exec /bin/sleep 2",
        ])));
        let started = other.cwd.join("started");
        until("the neighbour's command", || started.exists()).await;
        assert_eq!(session.sweep().await, Vec::<i32>::new());
        assert_eq!(running.await.unwrap().unwrap().exit_code, Some(0));
        assert!(decoy.is_running());
        neighbour.close().await;
        session.close().await;
    }
}

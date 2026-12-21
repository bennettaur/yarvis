//! What a locked factory builder starts with. A file of its own because the
//! test sets decoy variables in this process, which is only sound while no other
//! test runs beside it, so add no other test here. It opens PTYs, which
//! Claude Code's sandbox refuses.

#![cfg(unix)]

mod common;

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use yarvis_server::pty::session::{Session, Size};
use yarvis_server::pty::{
    FACTORY_GH_SHIM_DIR, FactoryBuilder, GH_SOCKET_DIR, LOCKED_BUILDER_DIR,
    LOCKED_BUILDER_PASSED_ENV, LockedWorkspace,
};

use common::pty::{Setup, output_of, serve_with};
use common::until;

const WORKSPACE: &str = "6d1f0c2a-3b4e-4f5a-9c8d-7e6f5a4b3c21";

/// Prints its arguments, then `GH_TOKEN` (or `unset`), the auto-memory switch,
/// where `gh` resolves, the gh socket, whether Yarvis's session token is set
/// and the names of every variable it was given, on one line. Then it
/// waits, since the session ends when Claude Code does.
const REPORT: &str = "#!/bin/sh\nprintf 'seen=[%s|%s|%s|%s|%s|%s|%s]\\n' \"$*\" \"${GH_TOKEN-unset}\" \"$CLAUDE_CODE_DISABLE_AUTO_MEMORY\" \"$(command -v gh)\" \"$YARVIS_GH_SOCKET\" \"${YARVIS_SESSION_TOKEN:+set}\" \"$(/usr/bin/env | /usr/bin/sed 's/=.*//' | /usr/bin/tr '\\n' ' ')\"\nsleep 60\n";

fn reported(session: &Session) -> Option<String> {
    let out = output_of(session);
    let rest = out
        .split("seen=[")
        .skip(1)
        .find(|rest| !rest.starts_with('%'))?;
    Some(rest[..rest.find(']')?].to_string())
}

/// The agent command's own flags are dropped, the locked flags and files
/// take their place, auto memory is off, `gh` is still the read-only
/// wrapper, and the builder gets only the variables on the pass list and its
/// harness's plain ones: nothing the server or the shell's startup file
/// exported.
#[tokio::test(flavor = "current_thread")]
async fn a_locked_builder_starts_with_the_locked_flags_and_only_the_passed_variables() {
    let rc_dir = tempfile::tempdir().unwrap();
    let rc = rc_dir.path().join("rc.sh");
    let rc_ran = rc_dir.path().join("rc-ran");
    std::fs::write(
        &rc,
        format!(
            "export RC_API_KEY=decoy-from-rc\n: > '{}'\n",
            rc_ran.display()
        ),
    )
    .unwrap();
    // SAFETY: the only test in this binary, and nothing else has started yet.
    unsafe {
        std::env::set_var("GH_TOKEN", "inherited-token-value");
        std::env::set_var("FOO_API_KEY", "decoy-from-the-server");
        // An interactive `sh` runs the file `ENV` names as it starts, as a
        // login shell runs its rc.
        std::env::set_var("ENV", &rc);
    }
    let server = serve_with(Setup::default()).await;
    let settings_dir = server.state.settings.path().parent().unwrap().to_path_buf();
    let bin = server.dir.path().join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = bin.join("claude");
    std::fs::write(&script, REPORT).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    server.write_settings(serde_json::json!({
        "agentHarnesses": [{
            "id": "locked-cc",
            "name": "Locked CC",
            "kind": "claude-code",
            "command": format!("{} --dangerously-skip-permissions", script.display()),
            "env": { "HARNESS_PLAIN": "plain" },
        }],
        "defaultAgentHarness": "locked-cc",
    }));

    let pty = server.state.pty.clone();
    // Apart from the fake `claude`, which a locked launch refuses to run from
    // inside the workspace.
    let workspace = server.dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let cwd = workspace.to_string_lossy().into_owned();
    let session: Arc<Session> = tokio::task::spawn_blocking(move || {
        pty.spawn_claude_session(
            WORKSPACE,
            cwd,
            "n",
            false,
            None,
            Some("Build the thing"),
            None,
            FactoryBuilder::Locked(LockedWorkspace::default()),
        )?;
        pty.attach_or_spawn(
            &format!("ws-claude:{WORKSPACE}"),
            Size {
                cols: 600,
                rows: 24,
            },
            None,
        )
    })
    .await
    .unwrap()
    .unwrap();
    let seen = until("the builder's report", || {
        let session = session.clone();
        async move { reported(&session) }
    })
    .await;

    let files = settings_dir.join(LOCKED_BUILDER_DIR).join(WORKSPACE);
    let fields: Vec<&str> = seen.split('|').collect();
    let [args, token, memory, gh, socket, session_token, names] = fields[..] else {
        panic!("{seen}");
    };
    // No login shell runs for a locked builder: the script is started
    // directly, so a startup file has nothing to run in.
    assert!(!rc_ran.exists(), "a shell startup file ran");
    let names: BTreeSet<&str> = names.split_whitespace().collect();
    // What `/bin/sh` adds to the report script's own environment.
    let shell_added = ["PWD", "SHLVL", "_", "OLDPWD"];
    let set_by_the_launch = [
        "HARNESS_PLAIN",
        "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
        "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD",
        "PATH",
        "SHELL",
        "ZDOTDIR",
        "CLAUDE_CODE_TMPDIR",
        "GH_CONFIG_DIR",
        "GIT_TERMINAL_PROMPT",
        "GIT_SSH_COMMAND",
        "GIT_CONFIG_GLOBAL",
        "GIT_CEILING_DIRECTORIES",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "GIT_CONFIG_KEY_1",
        "GIT_CONFIG_VALUE_1",
        "GIT_CONFIG_KEY_2",
        "GIT_CONFIG_VALUE_2",
        "YARVIS_GH_SOCKET",
        "NODE_EXTRA_CA_CERTS",
        "CARGO_HOME",
        "BUN_INSTALL_CACHE_DIR",
        "npm_config_cache",
        "UV_CACHE_DIR",
    ];
    for name in &names {
        assert!(
            LOCKED_BUILDER_PASSED_ENV.contains(name)
                || set_by_the_launch.contains(name)
                || shell_added.contains(name),
            "{name} reached the builder: {names:?}"
        );
    }
    for name in
        set_by_the_launch
            .iter()
            .chain(&["HOME", "YARVIS_SESSION_TOKEN", "YARVIS_AGENT_HARNESS"])
    {
        assert!(names.contains(name), "{name} is missing: {names:?}");
    }
    assert_eq!(
        args,
        format!(
            "--setting-sources  --settings {} --plugin-dir {} --strict-mcp-config \
             --mcp-config {} --no-chrome --permission-mode auto Build the thing",
            files.join("settings.json").display(),
            files.join("plugin").display(),
            files.join("mcp.json").display(),
        )
    );
    assert_eq!(token, "unset");
    assert_eq!(memory, "1");
    // Its hooks and the Yarvis MCP server need it.
    assert_eq!(session_token, "set");
    assert_eq!(
        gh,
        settings_dir
            .join("bin")
            .join(FACTORY_GH_SHIM_DIR)
            .join("gh")
            .display()
            .to_string()
    );
    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(files.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["sandbox"]["allowUnsandboxedCommands"], false);
    // Its file tools go through the edit guard, and its commands can read
    // the gh shim, which sits in the folder they can't otherwise read.
    let guard = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(guard.contains(" locked-edit-guard "), "{guard}");
    assert!(guard.ends_with(" || exit 2"), "{guard}");
    let shim_dir = settings_dir.join("bin").join(FACTORY_GH_SHIM_DIR);
    assert!(
        settings["sandbox"]["filesystem"]["allowRead"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(shim_dir.display().to_string())),
        "{}",
        settings["sandbox"]["filesystem"]
    );

    // Its own gh socket, the only one its sandbox may reach, which goes
    // away with the session.
    let socket = std::path::PathBuf::from(socket);
    assert_eq!(
        socket.parent(),
        Some(settings_dir.join(GH_SOCKET_DIR).as_path())
    );
    assert_eq!(
        settings["sandbox"]["network"]["allowUnixSockets"],
        serde_json::json!([socket.display().to_string()])
    );
    assert!(socket.exists());

    // Its commands reach the network only through its own Yarvis proxy,
    // which holds them to the registries and also goes away with it.
    let proxy = settings["sandbox"]["network"]["httpProxyPort"]
        .as_u64()
        .unwrap() as u16;
    let mut tunnel = tokio::net::TcpStream::connect(("127.0.0.1", proxy))
        .await
        .unwrap();
    tunnel
        .write_all(b"CONNECT github.com:443 HTTP/1.1\r\nHost: github.com:443\r\n\r\n")
        .await
        .unwrap();
    let mut answer = String::new();
    tunnel.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    assert!(answer.contains("registry.npmjs.org"), "{answer}");

    session.kill();
    until("the gh socket to be removed", || {
        let gone = !socket.exists();
        async move { gone.then_some(()) }
    })
    .await;
    until("the proxy to close", || async move {
        tokio::net::TcpStream::connect(("127.0.0.1", proxy))
            .await
            .is_err()
            .then_some(())
    })
    .await;
}

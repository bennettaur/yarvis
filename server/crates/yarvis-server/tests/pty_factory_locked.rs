//! What a locked factory builder starts with. A file of its own because the
//! test sets `GH_TOKEN` in this process, which is only sound while no other
//! test runs beside it, so add no other test here. It opens PTYs, which
//! Claude Code's sandbox refuses.

#![cfg(unix)]

mod common;

use std::sync::Arc;

use yarvis_server::pty::session::{Session, Size};
use yarvis_server::pty::{FACTORY_GH_SHIM_DIR, FactoryBuilder, GH_SOCKET_DIR, LOCKED_BUILDER_DIR};

use common::pty::{Setup, output_of, serve_with};
use common::until;

const WORKSPACE: &str = "6d1f0c2a-3b4e-4f5a-9c8d-7e6f5a4b3c21";

/// Prints its arguments, then `GH_TOKEN` (or `unset`), the auto-memory switch,
/// where `gh` resolves, the gh socket and whether Yarvis's session token
/// is set, on one line.
const REPORT: &str = "#!/bin/sh\nprintf 'seen=[%s|%s|%s|%s|%s|%s]\\n' \"$*\" \"${GH_TOKEN-unset}\" \"$CLAUDE_CODE_DISABLE_AUTO_MEMORY\" \"$(command -v gh)\" \"$YARVIS_GH_SOCKET\" \"${YARVIS_SESSION_TOKEN:+set}\"\n";

fn reported(session: &Session) -> Option<String> {
    let out = output_of(session);
    let rest = out
        .split("seen=[")
        .skip(1)
        .find(|rest| !rest.starts_with('%'))?;
    Some(rest[..rest.find(']')?].to_string())
}

/// The agent command's own flags are dropped, the locked flags and files
/// take their place, the login shell's GitHub token is gone, auto memory is
/// off, and `gh` is still the read-only wrapper.
#[tokio::test(flavor = "current_thread")]
async fn a_locked_builder_starts_with_the_locked_flags_and_no_inherited_token() {
    // SAFETY: the only test in this binary, and nothing else has started yet.
    unsafe {
        std::env::set_var("GH_TOKEN", "inherited-token-value");
    }
    let server = serve_with(Setup::default()).await;
    let settings_dir = server.state.settings.path().parent().unwrap().to_path_buf();
    let bin = server.dir.path().join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = bin.join("claude");
    std::fs::write(&script, REPORT).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    server.write_settings(serde_json::json!({
        "agentCommand": format!("{} --dangerously-skip-permissions", script.display()),
    }));

    let pty = server.state.pty.clone();
    let cwd = server.dir.path().to_string_lossy().into_owned();
    let session: Arc<Session> = tokio::task::spawn_blocking(move || {
        pty.spawn_claude_session(
            WORKSPACE,
            cwd,
            "n",
            false,
            None,
            Some("Build the thing"),
            None,
            FactoryBuilder::Locked,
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
    let [args, token, memory, gh, socket, session_token] = fields[..] else {
        panic!("{seen}");
    };
    assert_eq!(
        args,
        format!(
            "--setting-sources project,local --settings {} --strict-mcp-config --mcp-config {} \
             --no-chrome --permission-mode auto Build the thing",
            files.join("settings.json").display(),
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
    session.kill();
    until("the gh socket to be removed", || {
        let gone = !socket.exists();
        async move { gone.then_some(()) }
    })
    .await;
}

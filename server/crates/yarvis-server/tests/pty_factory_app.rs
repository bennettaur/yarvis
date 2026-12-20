//! What a factory builder on an app-identity repo starts with. A file of its
//! own because the test sets `SSH_AUTH_SOCK` in this process, which is only
//! sound while no other test runs beside it, so add no other test here. It
//! opens PTYs, which Claude Code's sandbox refuses.

#![cfg(unix)]

mod common;

use std::path::Path;
use std::sync::Arc;

use yarvis_server::pty::session::{Session, Size};
use yarvis_server::pty::{FACTORY_GH_CONFIG_DIR, FACTORY_GH_SHIM_DIR, GITHUB_READ_ARG};

use common::pty::{Setup, output_of, serve_with};
use common::until;

const WORKSPACE: &str = "0b6a3f1e-9c1d-4e55-8a5b-2f3c4d5e6f71";
const RESUMED: &str = "0b6a3f1e-9c1d-4e55-8a5b-2f3c4d5e6f72";

/// Prints where `gh` resolves, git's signing setting, `SSH_AUTH_SOCK` (or
/// `unset`) and `GH_CONFIG_DIR`, on one line.
const REPORT: &str = "#!/bin/sh\nprintf 'seen=[%s|%s|%s|%s]\\n' \"$(command -v gh)\" \"$(git config commit.gpgsign)\" \"${SSH_AUTH_SOCK-unset}\" \"$GH_CONFIG_DIR\"\n";

fn reported(session: &Session) -> Option<String> {
    let out = output_of(session);
    let rest = out
        .split("seen=[")
        .skip(1)
        .find(|rest| !rest.starts_with('%'))?;
    Some(rest[..rest.find(']')?].to_string())
}

async fn launch(
    server: &common::pty::Server,
    workspace: &'static str,
    resume: Option<&'static str>,
) -> String {
    let pty = server.state.pty.clone();
    let cwd = server.dir.path().to_string_lossy().into_owned();
    let session: Arc<Session> = tokio::task::spawn_blocking(move || {
        pty.spawn_claude_session(
            workspace,
            cwd,
            "n",
            false,
            resume,
            None,
            None,
            yarvis_server::pty::FactoryBuilder::App,
        )?;
        pty.attach_or_spawn(
            &format!("ws-claude:{workspace}"),
            Size {
                cols: 400,
                rows: 24,
            },
            None,
        )
    })
    .await
    .unwrap()
    .unwrap();
    until("the builder's report", || {
        let session = session.clone();
        async move { reported(&session) }
    })
    .await
}

/// The builder's `gh` is the read-only wrapper, its commits go unsigned, it
/// has no SSH agent, and the real `gh` it could run by path finds an empty
/// config folder. The settings folder's path has a space in it, which the
/// launch line has to quote. A builder resumed after a restart starts the
/// same way.
#[tokio::test(flavor = "current_thread")]
async fn an_app_builder_starts_with_the_wrapper_and_none_of_the_users_github_access() {
    // SAFETY: the only test in this binary, and nothing else has started yet.
    unsafe {
        std::env::set_var("SSH_AUTH_SOCK", "/tmp/inherited-agent.sock");
    }
    let server = serve_with(Setup {
        data_dir_name: Some("Application Support"),
        ..Setup::default()
    })
    .await;
    let settings_dir = server.state.settings.path().parent().unwrap().to_path_buf();
    assert!(settings_dir.to_string_lossy().contains(' '));
    // Named claude, so the default harness counts as Claude Code and can resume.
    let bin = server.dir.path().join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = bin.join("claude");
    std::fs::write(&script, REPORT).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    server.write_settings(serde_json::json!({
        "agentCommand": script.display().to_string(),
    }));

    let shim_dir = settings_dir.join("bin").join(FACTORY_GH_SHIM_DIR);
    let config_dir = settings_dir.join(FACTORY_GH_CONFIG_DIR);
    let expected = format!(
        "{}|false|unset|{}",
        shim_dir.join("gh").display(),
        config_dir.display()
    );
    assert_eq!(launch(&server, WORKSPACE, None).await, expected);

    let shim = std::fs::read_to_string(shim_dir.join("gh")).unwrap();
    assert!(shim.starts_with("#!/bin/sh\nexec "), "{shim}");
    assert!(
        shim.contains(&format!(" {GITHUB_READ_ARG} \"$@\"")),
        "{shim}"
    );
    assert!(is_empty_dir(&config_dir));

    assert_eq!(
        launch(
            &server,
            RESUMED,
            Some("4f1c2b3a-5d6e-4f70-8a9b-0c1d2e3f4a5b")
        )
        .await,
        expected
    );
}

fn is_empty_dir(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
}

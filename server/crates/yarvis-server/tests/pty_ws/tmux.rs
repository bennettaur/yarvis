//! Teammates' terminals, against a real tmux server.
//!
//! Each test starts a server of its own under a private `TMUX_TMPDIR`, laid out
//! as Claude Code lays out its own, with this process as the team's lead. They
//! are ignored by default, since a machine or sandbox may not run tmux, and CI
//! runs them by name. One that can't run tmux fails rather than passes.

use std::path::PathBuf;
use std::process::{Command, Output};

use uuid::Uuid;
use yarvis_server::features::activity::classify::ClaudeHook;
use yarvis_server::features::workspaces::teammates::list_teammates;

use super::*;

const LEAD_SESSION: &str = "0b6a3f1e-9c1d-4e55-8a5b-2f3c4d5e6f70";

/// Prints numbered lines, each a little after the last.
const COUNTER: &str = "n=0; while :; do n=$((n+1)); echo \"line $n.\"; sleep 0.002; done";

/// Redraws a box in place on the alternate screen, as a full-screen program does.
const REDRAWS: &str = r#"printf '\033[?1049h\033[2J'; n=0
while :; do
  n=$((n+1))
  printf '\033[1;1H+--------------+\033[2;1H| frame %06d |\033[3;1H+--------------+' $n
  sleep 0.01
done"#;

/// A tmux server this test started. Dropping it ends the server.
struct Tmux {
    dir: PathBuf,
    socket: String,
}

impl Tmux {
    fn command(&self, args: &[&str]) -> Command {
        let mut tmux = Command::new("tmux");
        tmux.args(["-u", "-f", "/dev/null", "-L", &self.socket])
            .args(args)
            .env("TMUX_TMPDIR", &self.dir)
            .env("TERM", "xterm-256color")
            .env_remove("TMUX");
        tmux
    }

    fn output(&self, args: &[&str]) -> Output {
        self.command(args)
            .output()
            .expect("tmux has to be installed")
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert!(output.status.success(), "tmux {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim_end().into()
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = self.command(&["kill-server"]).output();
    }
}

struct Team {
    // Dropped in this order: tmux before the folder its socket is in.
    user: Option<Tmux>,
    tmux: Tmux,
    server: Server,
    token: String,
    workspace: Uuid,
    dir: tempfile::TempDir,
}

impl Team {
    /// A team with one teammate per script, tiled in one window.
    async fn start(scripts: &[&str]) -> Self {
        // Directly under /tmp, since a Unix socket's path has to be short.
        let dir = tempfile::Builder::new()
            .prefix("yv")
            .tempdir_in("/tmp")
            .unwrap();
        let lead = std::process::id();
        let tmux = Tmux {
            dir: dir.path().into(),
            socket: format!("claude-swarm-{lead}"),
        };
        for (n, script) in scripts.iter().enumerate() {
            let file = dir.path().join(format!("{n}.sh"));
            std::fs::write(&file, script).unwrap();
            let run = format!("exec sh {}", file.display());
            if n == 0 {
                tmux.run(&["new-session", "-d", "-s", "claude-swarm", &run]);
            } else {
                tmux.run(&["split-window", "-d", "-t", "claude-swarm:", &run]);
                tmux.run(&["select-layout", "-t", "claude-swarm:", "tiled"]);
            }
        }
        // Otherwise the status line follows whichever command is running.
        tmux.run(&["rename-window", "-t", "claude-swarm:", "team"]);
        let server = serve(PtyOptions {
            tmux_tmpdir: Some(dir.path().into()),
            ..PtyOptions::default()
        })
        .await;
        let workspace = insert_workspace(&server, false).await.parse().unwrap();
        let (_, token) = device(&server.state, &[Scope::Terminal]).await;
        let team = Self {
            user: None,
            tmux,
            server,
            token,
            workspace,
            dir,
        };
        team.register(LEAD_SESSION, lead, true).await;
        team
    }

    async fn register(&self, session: &str, pid: u32, in_foreground: bool) {
        sqlx::query(
            "INSERT INTO workspace_agent_sessions
                (workspace_id, session_key, claude_session_id, pid, in_foreground)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(self.workspace)
        .bind(self.lead_key())
        .bind(session)
        .bind(i32::try_from(pid).unwrap())
        .bind(in_foreground)
        .execute(self.server.state.db.pool().unwrap())
        .await
        .unwrap();
    }

    fn lead_key(&self) -> String {
        format!("ws-claude:{}", self.workspace)
    }

    fn id(&self, pane: u32) -> String {
        format!(
            "ws-teammate:{}/{}/{pane}",
            self.workspace,
            std::process::id()
        )
    }

    async fn view(&self, pane: u32) -> Client {
        let mut client = Client::connect(
            &self.server,
            &self.id(pane),
            hello(&self.token, &self.server),
        )
        .await;
        client.wait_for_text("attached").await;
        client
    }

    /// Attaches a 120x40 client of the user's own, in a tmux server that
    /// stands in for their terminal.
    async fn attach_user(&mut self) {
        let user = Tmux {
            dir: self.dir.path().into(),
            socket: "user".into(),
        };
        let attach = format!(
            "env -u TMUX TMUX_TMPDIR={} tmux -u -L {} attach -t claude-swarm",
            self.dir.path().display(),
            self.tmux.socket
        );
        user.run(&["new-session", "-d", "-x", "120", "-y", "40", &attach]);
        self.user = Some(user);
        until("the user's client", async || {
            (self.window_size().starts_with("120x")).then_some(())
        })
        .await;
    }

    fn window_size(&self) -> String {
        self.tmux.run(&[
            "display-message",
            "-p",
            "-t",
            "claude-swarm:",
            "#{window_width}x#{window_height}",
        ])
    }

    /// What the user's own terminal shows, with its changing digits masked.
    fn user_screen(&self) -> String {
        self.user
            .as_ref()
            .unwrap()
            .run(&["capture-pane", "-p"])
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect()
    }

    fn clients(&self) -> usize {
        self.tmux.run(&["list-clients"]).lines().count()
    }
}

fn text(client: &Client) -> String {
    String::from_utf8_lossy(&client.output).into_owned()
}

/// Every `<before><number><after>` in the output, in order.
fn numbers(text: &str, before: &str, after: char) -> Vec<u64> {
    text.split(before)
        .skip(1)
        .filter_map(|rest| rest.split_once(after)?.0.trim().parse().ok())
        .collect()
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_first_paint_joins_live_output_with_no_line_lost_or_repeated() {
    let team = Team::start(&[COUNTER]).await;
    // Attaching at different moments, since the join is a race.
    for _ in 0..10 {
        let mut client = team.view(0).await;
        client.read_one().await;
        let last = *numbers(&text(&client), "line ", '.').last().unwrap_or(&0);
        client
            .wait_for_output(&format!("line {}.", last + 200))
            .await;
        let seen = numbers(&text(&client), "line ", '.');
        assert!(seen.len() >= 200);
        for pair in seen.windows(2) {
            assert_eq!(pair[1], pair[0] + 1, "a gap or a repeat");
        }
    }
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_a_redrawing_teammate_shows_here_and_leaves_the_users_client_alone() {
    let mut team = Team::start(&[REDRAWS, "exec cat"]).await;
    team.attach_user().await;
    until("the first frame", async || {
        team.user_screen()
            .contains("| frame 000000 |")
            .then_some(())
    })
    .await;
    let (size, before) = (team.window_size(), team.user_screen());

    let mut client = team.view(0).await;
    client.read_one().await;
    // The first paint is a whole frame on the alternate screen.
    let paint = text(&client);
    assert!(paint.contains("\u{1b}[?1049h"), "{paint:?}");
    let first = *numbers(&paint, "| frame ", ' ').first().expect("a frame");
    client
        .wait_for_output(&format!("| frame {:06} |", first + 50))
        .await;
    let frames = numbers(&text(&client), "| frame ", ' ');
    for pair in frames.windows(2) {
        assert_eq!(pair[1], pair[0] + 1, "a gap or a repeat");
    }

    assert_eq!(team.window_size(), size);
    // Polled, since a capture can land in the middle of a redraw.
    until("the user's screen to look as it did", async || {
        (team.user_screen() == before).then_some(())
    })
    .await;
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_alone_every_pane_gets_a_readable_size_and_the_team_is_unchanged() {
    let team = Team::start(&["exec cat", "exec cat", "exec cat", "exec cat"]).await;
    let environment = team.tmux.run(&["show-environment", "-t", "claude-swarm"]);
    let layout = "#{pane_id} #{pane_index} #{pane_active}";
    let panes = |format| {
        team.tmux
            .run(&["list-panes", "-t", "claude-swarm:", "-F", format])
    };
    let arranged = panes(layout);
    let client = team.view(3).await;
    let attached = client.texts.iter().find(|t| t["type"] == "attached");
    let attached = attached.unwrap();
    assert!(attached["cols"].as_u64().unwrap() >= 99, "{attached}");
    assert!(attached["rows"].as_u64().unwrap() >= 29, "{attached}");
    assert_eq!(attached["owner"], Value::Null);
    assert_eq!(panes(layout), arranged);
    // What the next teammate would start with.
    assert_eq!(
        team.tmux.run(&["show-environment", "-t", "claude-swarm"]),
        environment
    );
    drop(client);
    until("Yarvis's tmux client to leave", async || {
        (team.clients() == 0).then_some(())
    })
    .await;
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_typing_reaches_only_that_teammate_and_terminal_replies_do_not() {
    let team = Team::start(&["exec cat", "exec cat"]).await;
    let mut client = team.view(1).await;
    client.input("\u{1b}[12;40R").await;
    client.input("h\u{e9}llo \u{2713} 'x'; %1\r").await;
    client
        .wait_for_output("h\u{e9}llo \u{2713} 'x'; %1\r\n")
        .await;
    assert!(!text(&client).contains("12;40R"));
    let other = team
        .tmux
        .run(&["capture-pane", "-p", "-t", "claude-swarm:.0"]);
    assert_eq!(other.trim(), "");
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_a_closed_pane_exits_and_a_detached_client_is_told_to_reconnect() {
    let team = Team::start(&["exec cat", "exec cat"]).await;
    let mut closing = team.view(1).await;
    let mut staying = team.view(0).await;
    // One tmux client, however many viewers.
    assert_eq!(team.clients(), 1);
    team.tmux.run(&["kill-pane", "-t", "%1"]);
    assert_eq!(closing.wait_for_text("exit").await["code"], 0);
    assert_eq!(closing.wait_for_close().await, 1000);

    // As the user's `tmux attach -d` does.
    team.tmux.run(&["detach-client", "-s", "claude-swarm"]);
    assert_eq!(staying.wait_for_close().await, 1011);
    assert!(!staying.texts.iter().any(|t| t["type"] == "exit"));
    let mut again = team.view(0).await;
    again.input("back\r").await;
    again.wait_for_output("back").await;

    let mut gone =
        Client::connect(&team.server, &team.id(1), hello(&team.token, &team.server)).await;
    let error = gone.wait_for_text("error").await;
    assert_eq!(error["error"], "that teammate's terminal has closed");
    assert_eq!(gone.wait_for_close().await, 4400);
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_lists_each_pane_with_its_name_and_what_it_is_doing() {
    let team = Team::start(&["exec cat", "exec cat"]).await;
    team.tmux
        .run(&["select-pane", "-t", "%1", "-T", "from the title"]);
    let pid = team
        .tmux
        .run(&["display-message", "-p", "-t", "%0", "#{pane_pid}"]);
    team.register("s-tests", pid.parse().unwrap(), false).await;
    let hook = json!({
        "hook_event_name": "PreToolUse", "session_id": "s-tests", "tool_name": "Bash",
        "tool_input": { "command": "cargo test" }, "model": "claude-sonnet-5",
    });
    let hook = ClaudeHook::parse(hook.to_string().as_bytes()).unwrap();
    let mut state = team.server.state.clone();
    state.activity.sessions.apply(&team.lead_key(), &hook);
    state.claude_home = team.dir.path().into();
    let config = team.dir.path().join("teams/session-0b6a3f1e");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.json"),
        r#"{"members": [{"name": "tests", "tmuxPaneId": "%0"}]}"#,
    )
    .unwrap();

    let db = state.db.pool().unwrap();
    let found = list_teammates(&state, db, team.workspace).await.unwrap();
    let found = serde_json::to_value(found).unwrap();
    assert_eq!(found["tmuxMissing"], false);
    let [tests, other] = &found["teammates"].as_array().unwrap()[..] else {
        panic!("{found}");
    };
    assert_eq!(tests["id"], team.id(0));
    assert_eq!(tests["name"], "tests");
    assert_eq!(tests["leadSessionKey"], team.lead_key());
    assert_eq!(tests["claudeSessionId"], "s-tests");
    assert_eq!(tests["work"], "testing");
    assert_eq!(tests["lastAction"], "Bash cargo");
    assert_eq!(tests["model"], "claude-sonnet-5");
    assert_eq!(other["id"], team.id(1));
    assert_eq!(other["name"], "from the title");
    assert_eq!(other["claudeSessionId"], Value::Null);
    assert_eq!(other["work"], Value::Null);
}

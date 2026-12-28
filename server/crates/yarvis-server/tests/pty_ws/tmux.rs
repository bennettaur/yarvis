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
const TEAM_SSH_AGENT: &str = "/the/teams/own/agent";

// The scripts below loop only while the test runs, so one that is killed leaves
// nothing busy behind.

/// Prints numbered lines, each a little after the last.
const COUNTER: &str = r#"n=0
while kill -0 $LEAD; do n=$((n+1)); echo "line $n."; sleep 0.002; done"#;

/// Prints in bursts, so tmux always has output of its own waiting to be sent.
const BURSTS: &str = r#"while kill -0 $LEAD; do
  yes "a busy teammate's output, long enough to fill buffers" | head -c 65536
  sleep 0.01
done"#;

/// Redraws a box in place on the alternate screen, as a full-screen program does.
const REDRAWS: &str = r#"printf '\033[?1049h\033[2J'; n=0
while kill -0 $LEAD; do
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
            // tmux copies this into a session from whoever starts or attaches
            // to it. The server under test has another value, or none.
            .env("SSH_AUTH_SOCK", TEAM_SSH_AGENT)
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

    fn ask(&self, target: &str, format: &str) -> String {
        self.run(&["display-message", "-p", "-t", target, format])
    }

    /// The first pane's cursor, then its rows with their colours from row
    /// `from` down (`-` for all its history).
    fn screen(&self, from: &str) -> Vec<String> {
        let mut screen = vec![self.ask("%0", "#{cursor_x},#{cursor_y}")];
        let rows = self.run(&["capture-pane", "-peN", "-S", from, "-t", "%0"]);
        // How far tmux pads a row depends on how the row was drawn.
        screen.extend(rows.lines().map(|row| row.trim_end().to_string()));
        screen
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
            let run = format!("LEAD={lead} exec sh {}", file.display());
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
        self.tmux
            .ask("claude-swarm:", "#{window_width}x#{window_height}")
    }

    /// Waits for Yarvis's tmux client to leave, which it does once it has
    /// passed on everything its viewers typed.
    async fn unattached(&self) {
        until("Yarvis's tmux client to leave", async || {
            (self.clients() == 0).then_some(())
        })
        .await;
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
    // With a busy neighbour, tmux can send a pane's output ahead of a reply.
    let team = Team::start(&[COUNTER, BURSTS]).await;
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
        // Otherwise the next one could join this one's stream.
        drop(client);
        team.unattached().await;
    }
}

/// Replays a first paint in a second tmux and compares the two screens.
#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_a_first_paint_looks_like_the_pane() {
    let lines = r#"n=0; while [ $n -lt 50 ]; do n=$((n+1)); echo "old $n"; done
printf '\033[1;31mred\033[0m plain\r\n\033[44mshaded    \033[0m\r\nend\033[3A\033[7G'
exec sleep 600"#;
    let full_screen = r"echo shell
printf '\033[?1049h\033[2J\033[5;10H\033[7mmenu\033[0m\033[20;1Hend\033[8;3H'
exec sleep 600";
    for (script, from) in [(lines, "-"), (full_screen, "0")] {
        let team = Team::start(&[script]).await;
        until("the script to finish drawing", async || {
            let screen = team.tmux.screen("0");
            screen.iter().any(|row| row == "end").then_some(())
        })
        .await;
        let mut client = team.view(0).await;
        client.read_one().await;
        let paint = team.dir.path().join("paint");
        std::fs::write(&paint, &client.output).unwrap();

        let copy = Tmux {
            dir: team.dir.path().into(),
            socket: "copy".into(),
        };
        let attached = client.texts.iter().find(|t| t["type"] == "attached");
        let side = |name: &str| attached.unwrap()[name].to_string();
        let show = format!("cat {}; exec sleep 600", paint.display());
        let (cols, rows) = (side("cols"), side("rows"));
        copy.run(&["new-session", "-d", "-x", &cols, "-y", &rows, &show]);
        let size = "#{pane_width}x#{pane_height}";
        assert_eq!(copy.ask("%0", size), team.tmux.ask("%0", size));
        crate::common::until_or_explain(
            "the replayed paint to match the pane",
            async || (copy.screen(from) == team.tmux.screen(from)).then_some(()),
            async || {
                let (want, got) = (team.tmux.screen(from), copy.screen(from));
                format!("\nwant {want:#?}\ngot {got:#?}")
            },
        )
        .await;
    }
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_a_redrawing_teammate_shows_here_and_leaves_the_users_client_alone() {
    let mut team = Team::start(&[REDRAWS, "exec cat"]).await;
    team.attach_user().await;
    // Complete and settled, since a capture can land in the middle of a redraw.
    let before = until("the user's screen to settle", async || {
        let screen = team.user_screen();
        let complete = ["| frame 000000 |", "+--------------+", ":team"]
            .iter()
            .all(|part| screen.contains(part));
        (complete && screen == team.user_screen()).then_some(screen)
    })
    .await;
    let size = team.window_size();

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
    assert!(environment.contains(TEAM_SSH_AGENT), "{environment}");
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
    team.unattached().await;
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_typing_reaches_only_that_teammate_and_terminal_replies_do_not() {
    let team = Team::start(&["exec cat", "exec cat"]).await;
    let mut client = team.view(1).await;
    client.input("\u{1b}[12;40R").await;
    client.input("\u{1b}[I").await;
    client.input("h\u{e9}llo \u{2713} 'x'; %1\r").await;
    client
        .wait_for_output("h\u{e9}llo \u{2713} 'x'; %1\r\n")
        .await;
    // The terminal echoes an escape character as `^[`.
    assert!(!text(&client).contains("^["), "{}", text(&client));
    let other = team.tmux.run(&["capture-pane", "-p", "-t", "%0"]);
    assert_eq!(other.trim(), "");
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_a_long_paste_arrives_whole_and_in_order() {
    let team = Team::start(&["stty -echo; exec cat"]).await;
    until("cat to start", async || {
        (team.tmux.ask("%0", "#{pane_current_command}") == "cat").then_some(())
    })
    .await;
    let mut client = team.view(0).await;
    let paste: String = (1..=300).map(|n| format!("\u{e9} {n:03}\r")).collect();
    client.input(&paste).await;
    client.wait_for_output("\u{e9} 300\r").await;
    let seen = numbers(&text(&client), "\u{e9} ", '\r');
    assert_eq!(seen, (1..=300).collect::<Vec<u64>>());
}

#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_typing_leaves_a_pane_the_user_has_scrolled_back_alone() {
    let team = Team::start(&["exec cat"]).await;
    team.tmux.run(&["copy-mode", "-t", "%0"]);
    let client = team.view(0).await;
    // `q` leaves copy mode when typed in the user's own tmux.
    client_types_and_leaves(&team, client, "q lost\r").await;
    assert_eq!(team.tmux.ask("%0", "#{pane_in_mode}"), "1");
    let state = &team.server.state;
    let found = list_teammates(state, state.db.pool().unwrap(), team.workspace)
        .await
        .unwrap();
    assert!(found.teammates[0].scrolled_in_tmux);

    team.tmux.run(&["send-keys", "-t", "%0", "-X", "cancel"]);
    let client = team.view(0).await;
    client_types_and_leaves(&team, client, "kept\r").await;
    until("cat's answer", async || {
        let screen = team.tmux.run(&["capture-pane", "-p", "-t", "%0"]);
        (screen == "kept\nkept").then_some(())
    })
    .await;
}

async fn client_types_and_leaves(team: &Team, mut client: Client, keys: &str) {
    client.input(keys).await;
    drop(client);
    team.unattached().await;
}

/// The end of every team that finishes normally. tmux ends its session, and
/// Yarvis's client with it, before the client can ask which panes are left.
#[tokio::test]
#[ignore = "runs a real tmux server"]
async fn tmux_the_last_teammate_to_finish_exits_rather_than_reconnects() {
    let team = Team::start(&["read line"]).await;
    let mut client = team.view(0).await;
    client.input("\r").await;
    assert_eq!(client.wait_for_text("exit").await["code"], 0);
    assert_eq!(client.wait_for_close().await, 1000);

    let mut again =
        Client::connect(&team.server, &team.id(0), hello(&team.token, &team.server)).await;
    let error = again.wait_for_text("error").await;
    assert_eq!(error["error"], "that teammate's terminal has closed");
    assert_eq!(again.wait_for_close().await, 4400);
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
    let pid = team.tmux.ask("%0", "#{pane_pid}");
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
    assert_eq!(tests["scrolledInTmux"], false);
    assert_eq!(other["id"], team.id(1));
    assert_eq!(other["name"], "from the title");
    assert_eq!(other["claudeSessionId"], Value::Null);
    assert_eq!(other["work"], Value::Null);
}

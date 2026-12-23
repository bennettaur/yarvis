//! A container run's builder session: the `container exec` its PTY runs,
//! and the files Yarvis writes into the builder's home folder before it
//! starts.
//!
//! The session sees only placeholders for Yarvis's tokens and the model
//! credential (`yarvis_bridge::container::session_env`); the bridge's host
//! end adds the real ones.

use std::path::Path;

use serde_json::{Map, Value, json};
use uuid::Uuid;
use yarvis_bridge::container::{PLACEHOLDER_TOKEN, session_env};
use yarvis_bridge::image::BUILDER_ID;

use super::builder::{BUILDER_PATH, container_name};
use crate::features::workspaces::claude_settings::build_claude_settings;
use crate::features::workspaces::mcp_config::build_mcp_config;

/// The builder's home folder in the image.
pub const BUILDER_HOME: &str = "/home/builder";
/// Where the session starts: the parent of the checkout, as a host
/// workspace's agent starts in the workspace root.
pub const WORK_DIR: &str = "/work";
/// The brief, beside the checkout rather than in it.
pub const BRIEF_PATH: &str = "/work/.yarvis/brief.md";

/// Claude Code in the image, installed under npm's global prefix, which only
/// root can write. The session starts it by this path so that a `claude`
/// the builder put earlier in its `PATH` never runs instead.
pub const CLAUDE_PROGRAM: &str = "/usr/local/bin/claude";

/// The `container exec` argv a run's session is started with: Claude Code
/// as the builder in `/work`, with the bridge's environment and nothing
/// from the host's. `program` is the `container` CLI's absolute path.
///
/// `resume` continues the last conversation in `/work`, for a session the
/// tick restarts in a container that still holds its transcript.
/// Otherwise `instruction` is the session's first prompt.
pub fn claude_argv(
    program: &Path,
    build_key: Uuid,
    workspace_id: Uuid,
    resume: bool,
    instruction: &str,
) -> Vec<String> {
    let session_key = format!("ws-claude:{workspace_id}");
    let mut argv: Vec<String> = vec![
        program.to_string_lossy().into_owned(),
        "exec".into(),
        "--interactive".into(),
        "--tty".into(),
        "--user".into(),
        BUILDER_ID.into(),
        "--workdir".into(),
        WORK_DIR.into(),
    ];
    let env = session_env(&session_key, &workspace_id.to_string())
        .into_iter()
        .chain([
            ("HOME".to_string(), BUILDER_HOME.to_string()),
            ("TERM".to_string(), "xterm-256color".to_string()),
            ("PATH".to_string(), BUILDER_PATH.to_string()),
        ]);
    for (key, value) in env {
        argv.push("--env".into());
        argv.push(format!("{key}={value}"));
    }
    argv.extend(
        [
            container_name(build_key).as_str(),
            CLAUDE_PROGRAM,
            "--permission-mode",
            "auto",
        ]
        .map(String::from),
    );
    if resume {
        argv.push("--continue".into());
    } else {
        argv.push("--".into());
        argv.push(instruction.into());
    }
    argv
}

/// `~/.claude/settings.json`: Yarvis's session hooks, which post to the
/// bridge's session port, and Claude Code's own sandbox off, since the
/// container is the sandbox. Nothing of the user's is copied in, since their
/// skills, agents and settings can carry credentials and hooks.
pub fn claude_settings(workspace_id: Uuid) -> Result<String, String> {
    let mut settings = build_claude_settings(&workspace_id.to_string(), &Map::new(), &[])
        .map_err(|e| e.to_string())?;
    settings.insert("sandbox".into(), json!({ "enabled": false }));
    serde_json::to_string_pretty(&Value::Object(settings)).map_err(|e| e.to_string())
}

/// `~/.claude.json`: onboarding done, `/work` trusted, the placeholder API
/// key accepted so Claude Code doesn't stop to ask about it, and Yarvis's
/// MCP server, reached through the bridge.
pub fn claude_json(workspace_id: Uuid) -> Result<String, String> {
    let mcp = build_mcp_config(&workspace_id.to_string(), &Map::new(), None);
    let config = json!({
        "hasCompletedOnboarding": true,
        "customApiKeyResponses": { "approved": [PLACEHOLDER_TOKEN], "rejected": [] },
        "projects": {
            WORK_DIR: {
                "hasTrustDialogAccepted": true,
                "hasCompletedProjectOnboarding": true,
            },
        },
        "mcpServers": mcp.get("mcpServers").cloned().unwrap_or_else(|| json!({})),
    });
    serde_json::to_string_pretty(&config).map_err(|e| e.to_string())
}

/// Every file a session's container gets before it starts, as
/// `(path in the container, contents)`.
pub fn home_files(workspace_id: Uuid, brief: &str) -> Result<Vec<(String, String)>, String> {
    Ok(vec![
        (
            format!("{BUILDER_HOME}/.claude/settings.json"),
            claude_settings(workspace_id)?,
        ),
        (
            format!("{BUILDER_HOME}/.claude.json"),
            claude_json(workspace_id)?,
        ),
        (BRIEF_PATH.to_string(), brief.to_string()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_gets_placeholders_and_nothing_from_the_host() {
        let run = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let argv = claude_argv(
            Path::new("/usr/local/bin/container"),
            run,
            workspace,
            false,
            "Read the brief",
        );
        assert_eq!(argv[0], "/usr/local/bin/container");
        assert_eq!(argv[1], "exec");
        let envs: Vec<&str> = argv
            .windows(2)
            .filter(|pair| pair[0] == "--env")
            .map(|pair| pair[1].as_str())
            .collect();
        assert!(envs.contains(&format!("YARVIS_SESSION_KEY=ws-claude:{workspace}").as_str()));
        assert!(envs.contains(&"YARVIS_SESSION_TOKEN=held-by-yarvis"));
        assert!(envs.contains(&"ANTHROPIC_API_KEY=held-by-yarvis"));
        assert!(envs.contains(&"HOME=/home/builder"));
        assert!(envs.contains(&format!("PATH={BUILDER_PATH}").as_str()));
        let name = container_name(run);
        let at = argv.iter().position(|a| *a == name).unwrap();
        assert_eq!(
            &argv[at + 1..],
            [
                CLAUDE_PROGRAM,
                "--permission-mode",
                "auto",
                "--",
                "Read the brief"
            ]
        );
    }

    #[test]
    fn a_restarted_session_continues_rather_than_starting_over() {
        let argv = claude_argv(
            Path::new("/c"),
            Uuid::new_v4(),
            Uuid::new_v4(),
            true,
            "unused",
        );
        assert_eq!(argv.last().map(String::as_str), Some("--continue"));
        assert!(!argv.iter().any(|a| a == "unused"));
    }

    #[test]
    fn the_home_files_turn_the_sandbox_off_and_trust_the_work_folder() {
        let workspace = Uuid::new_v4();
        let settings: Value = serde_json::from_str(&claude_settings(workspace).unwrap()).unwrap();
        assert_eq!(settings["sandbox"]["enabled"], json!(false));
        assert!(settings["hooks"]["SessionStart"].is_array());
        let config: Value = serde_json::from_str(&claude_json(workspace).unwrap()).unwrap();
        assert_eq!(
            config["projects"]["/work"]["hasTrustDialogAccepted"],
            json!(true)
        );
        assert!(config["mcpServers"]["yarvis"]["url"].is_string());
    }
}

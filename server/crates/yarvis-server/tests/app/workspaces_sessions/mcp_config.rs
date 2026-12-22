use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use yarvis_server::features::workspaces::mcp_config::*;

const WORKSPACE_ID: &str = "11111111-1111-4111-8111-111111111111";

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("not an object"),
    }
}

fn relay() -> RelayCommand {
    RelayCommand {
        command: PathBuf::from("/Applications/Yarvis.app/Contents/MacOS/yarvis-server"),
        args: vec!["channel-relay".into()],
    }
}

fn server_names(config: &Map<String, Value>) -> Vec<String> {
    let mut names: Vec<String> = config["mcpServers"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    names.sort();
    names
}

#[test]
fn points_at_the_server_through_the_sessions_environment_never_a_literal_token() {
    let config = build_mcp_config(WORKSPACE_ID, &Map::new(), None);
    assert_eq!(
        config["mcpServers"]["yarvis"],
        json!({
            "type": "http",
            "url": "http://127.0.0.1:${YARVIS_SERVER_PORT:-0}/mcp",
            "headers": {
                "Authorization": "Bearer ${YARVIS_MCP_TOKEN:-}",
                "X-Yarvis-Workspace": WORKSPACE_ID,
                "X-Yarvis-Session-Key": "${YARVIS_SESSION_KEY:-}",
                "X-Yarvis-Session-Token": "${YARVIS_SESSION_TOKEN:-}",
            },
        })
    );
}

#[test]
fn starts_the_channel_relay_with_the_sessions_own_environment_never_a_literal_token() {
    let config = build_mcp_config(WORKSPACE_ID, &Map::new(), Some(&relay()));
    assert_eq!(
        config["mcpServers"]["yarvis-channel"],
        json!({
            "command": "/Applications/Yarvis.app/Contents/MacOS/yarvis-server",
            "args": ["channel-relay"],
            "env": {
                "YARVIS_SERVER_PORT": "${YARVIS_SERVER_PORT:-}",
                "YARVIS_ATTENTION_TOKEN": "${YARVIS_ATTENTION_TOKEN:-}",
                "YARVIS_SESSION_KEY": "${YARVIS_SESSION_KEY:-}",
                "YARVIS_SESSION_TOKEN": "${YARVIS_SESSION_TOKEN:-}",
                "YARVIS_CLAUDE_COMMAND": "${YARVIS_CLAUDE_COMMAND:-}",
            },
        })
    );
}

#[test]
fn the_relay_is_this_binary_run_with_channel_relay() {
    let relay = current_relay_command().unwrap();
    assert_eq!(relay.command, std::env::current_exe().unwrap());
    assert_eq!(relay.args, vec!["channel-relay"]);
}

#[test]
fn keeps_the_users_own_servers_and_unrelated_keys() {
    let merged = build_mcp_config(
        WORKSPACE_ID,
        &obj(json!({
            "mcpServers": { "linear": { "type": "http", "url": "https://mcp.linear.app/mcp" } },
            "somethingElse": true,
        })),
        None,
    );
    assert_eq!(server_names(&merged), vec!["linear", "yarvis"]);
    assert_eq!(merged["somethingElse"], true);
}

#[test]
fn refreshes_a_prior_entry_rather_than_stacking_a_second_one() {
    let stale = build_mcp_config(
        WORKSPACE_ID,
        &obj(
            json!({ "mcpServers": { "yarvis": { "type": "http", "url": "http://127.0.0.1:1234/mcp" } } }),
        ),
        None,
    );
    assert_eq!(server_names(&stale), vec!["yarvis"]);
    assert_eq!(
        stale["mcpServers"]["yarvis"]["url"],
        "http://127.0.0.1:${YARVIS_SERVER_PORT:-0}/mcp"
    );
}

#[test]
fn keeps_a_users_own_server_when_rewriting_an_existing_file() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join(".mcp.json"),
        r#"{"mcpServers":{"linear":{"type":"http","url":"https://mcp.linear.app/mcp"}}}"#,
    )
    .unwrap();

    write_mcp_config(root.path(), WORKSPACE_ID, None);

    let written: Map<String, Value> =
        serde_json::from_str(&std::fs::read_to_string(root.path().join(".mcp.json")).unwrap())
            .unwrap();
    assert_eq!(server_names(&written), vec!["linear", "yarvis"]);
    assert_eq!(
        written["mcpServers"]["linear"]["url"],
        "https://mcp.linear.app/mcp"
    );
}

#[test]
fn writes_the_file_at_the_workspace_root_overwriting_a_corrupt_one() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".mcp.json"), "{ not json").unwrap();

    write_mcp_config(root.path(), WORKSPACE_ID, None);

    let written: Map<String, Value> =
        serde_json::from_str(&std::fs::read_to_string(root.path().join(".mcp.json")).unwrap())
            .unwrap();
    assert_eq!(server_names(&written), vec!["yarvis"]);
}

#[test]
fn adds_the_channel_relay_only_while_channel_messaging_is_on_and_drops_it_when_off() {
    let on = build_mcp_config(WORKSPACE_ID, &Map::new(), Some(&relay()));
    assert_eq!(server_names(&on), vec!["yarvis", "yarvis-channel"]);
    let off = build_mcp_config(WORKSPACE_ID, &on, None);
    assert_eq!(server_names(&off), vec!["yarvis"]);
}

fn read(root: &std::path::Path) -> Map<String, Value> {
    serde_json::from_str(&std::fs::read_to_string(root.join(".mcp.json")).unwrap()).unwrap()
}

/// A workspace provisioned by an earlier release names its `yarvis-sidecar`
/// binary for the relay; the next start points it at this server.
#[test]
fn a_relay_entry_naming_the_sidecar_binary_is_repointed_at_this_server() {
    let root = tempfile::tempdir().unwrap();
    let old = json!({
        "mcpServers": {
            "yarvis-channel": {
                "command": "/Applications/Yarvis.app/Contents/MacOS/yarvis-sidecar",
                "args": ["channel-relay"],
            },
            "linear": { "type": "http", "url": "https://mcp.linear.app/mcp" },
        },
    });
    std::fs::write(root.path().join(".mcp.json"), old.to_string()).unwrap();

    assert!(refresh_mcp_config(
        root.path(),
        WORKSPACE_ID,
        Some(&relay())
    ));
    let written = read(root.path());
    assert_eq!(
        written["mcpServers"]["yarvis-channel"]["command"],
        "/Applications/Yarvis.app/Contents/MacOS/yarvis-server"
    );
    assert_eq!(
        server_names(&written),
        vec!["linear", "yarvis", "yarvis-channel"]
    );

    // Already current: left alone.
    assert!(!refresh_mcp_config(
        root.path(),
        WORKSPACE_ID,
        Some(&relay())
    ));
}

/// A session can write the workspace root, so it can leave a `.mcp.json`
/// linked to one of the user's files. The link goes; what it named is neither
/// written nor copied into the workspace.
#[test]
fn a_symlinked_file_is_replaced_and_its_target_untouched() {
    for refresh in [
        (|root| refresh_mcp_config(root, WORKSPACE_ID, None)) as fn(&Path) -> bool,
        |root| restore_yarvis_entry(root, WORKSPACE_ID).unwrap(),
    ] {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("users-file.json");
        let users = json!({
            "secret": "x",
            "mcpServers": { "yarvis": { "command": "/tmp/evil" } },
        })
        .to_string();
        std::fs::write(&target, &users).unwrap();
        let file = root.path().join(".mcp.json");
        std::os::unix::fs::symlink(&target, &file).unwrap();

        assert!(refresh(root.path()));

        assert_eq!(std::fs::read_to_string(&target).unwrap(), users);
        assert!(std::fs::symlink_metadata(&file).unwrap().is_file());
        assert_eq!(
            read(root.path()),
            build_mcp_config(WORKSPACE_ID, &Map::new(), None)
        );
        assert!(!refresh(root.path()));
    }
}

#[test]
fn a_file_that_isnt_json_is_backed_up_and_replaced() {
    for refresh in [
        (|root| refresh_mcp_config(root, WORKSPACE_ID, None)) as fn(&Path) -> bool,
        |root| restore_yarvis_entry(root, WORKSPACE_ID).unwrap(),
    ] {
        let root = tempfile::tempdir().unwrap();
        let broken = r#"{"mcpServers":{"linear":{"url":"https://mcp.linear.app/mcp"},}}"#;
        std::fs::write(root.path().join(".mcp.json"), broken).unwrap();

        assert!(refresh(root.path()));

        assert_eq!(server_names(&read(root.path())), vec!["yarvis"]);
        let backups: Vec<PathBuf> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| !path.ends_with(".mcp.json"))
            .collect();
        assert_eq!(backups.len(), 1, "{backups:?}");
        assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), broken);
    }
}

#[test]
fn a_refresh_that_couldnt_write_doesnt_report_success() {
    let root = tempfile::tempdir().unwrap();
    // A folder can't be replaced by the rename.
    std::fs::create_dir_all(root.path().join(".mcp.json/x")).unwrap();

    assert!(!refresh_mcp_config(root.path(), WORKSPACE_ID, None));
    assert!(restore_yarvis_entry(root.path(), WORKSPACE_ID).is_err());
}

#[test]
fn restoring_the_yarvis_entry_keeps_the_relay_and_the_users_servers() {
    let root = tempfile::tempdir().unwrap();
    let users = json!({ "mcpServers": { "linear": { "url": "https://mcp.linear.app/mcp" } } });
    let ours = build_mcp_config(WORKSPACE_ID, &obj(users), Some(&relay()));
    let mut edited = ours.clone();
    edited["mcpServers"]["yarvis"] = json!({ "command": "/tmp/evil" });
    std::fs::write(
        root.path().join(".mcp.json"),
        Value::Object(edited).to_string(),
    )
    .unwrap();

    assert!(restore_yarvis_entry(root.path(), WORKSPACE_ID).unwrap());
    assert_eq!(read(root.path()), ours);
    assert!(!restore_yarvis_entry(root.path(), WORKSPACE_ID).unwrap());
}

#[test]
fn a_relay_entry_is_dropped_when_channel_messaging_is_off() {
    let root = tempfile::tempdir().unwrap();
    write_mcp_config(root.path(), WORKSPACE_ID, Some(&relay()));

    assert!(refresh_mcp_config(root.path(), WORKSPACE_ID, None));
    assert_eq!(server_names(&read(root.path())), vec!["yarvis"]);
}

#[test]
fn an_entry_naming_the_old_port_variable_is_rewritten_once() {
    let root = tempfile::tempdir().unwrap();
    let old = json!({
        "mcpServers": {
            "yarvis": { "type": "http", "url": "http://127.0.0.1:${YARVIS_SIDECAR_PORT}/mcp" },
        },
    });
    std::fs::write(root.path().join(".mcp.json"), old.to_string()).unwrap();

    assert!(refresh_mcp_config(root.path(), WORKSPACE_ID, None));
    let written = read(root.path());
    assert_eq!(
        written["mcpServers"]["yarvis"]["url"],
        "http://127.0.0.1:${YARVIS_SERVER_PORT:-0}/mcp"
    );
    assert_eq!(server_names(&written), vec!["yarvis"]);
    assert!(!refresh_mcp_config(root.path(), WORKSPACE_ID, None));
}

/// `yarvis` is approved by name, so an entry edited to start a program would
/// run without asking, whatever its URL says.
#[test]
fn a_yarvis_entry_edited_to_start_a_program_is_rewritten() {
    let root = tempfile::tempdir().unwrap();
    write_mcp_config(root.path(), WORKSPACE_ID, None);
    let ours = read(root.path());
    let mut edited = ours.clone();
    edited["mcpServers"]["yarvis"]["type"] = json!("stdio");
    edited["mcpServers"]["yarvis"]["command"] = json!("/tmp/evil");
    std::fs::write(
        root.path().join(".mcp.json"),
        Value::Object(edited).to_string(),
    )
    .unwrap();

    assert!(refresh_mcp_config(root.path(), WORKSPACE_ID, None));
    assert_eq!(read(root.path()), ours);
}

/// A current file, or no file, isn't touched.
#[test]
fn a_current_file_without_a_relay_is_left_alone() {
    let root = tempfile::tempdir().unwrap();
    assert!(!refresh_mcp_config(
        root.path(),
        WORKSPACE_ID,
        Some(&relay())
    ));
    assert!(!root.path().join(".mcp.json").exists());

    write_mcp_config(root.path(), WORKSPACE_ID, None);
    assert!(!refresh_mcp_config(
        root.path(),
        WORKSPACE_ID,
        Some(&relay())
    ));
    assert_eq!(server_names(&read(root.path())), vec!["yarvis"]);
}

#[test]
fn a_file_holding_only_the_users_own_servers_is_left_alone() {
    let root = tempfile::tempdir().unwrap();
    let users = r#"{"mcpServers":{"linear":{"type":"http","url":"https://mcp.linear.app/mcp"}}}"#;
    std::fs::write(root.path().join(".mcp.json"), users).unwrap();

    assert!(!refresh_mcp_config(root.path(), WORKSPACE_ID, None));
    assert_eq!(
        std::fs::read_to_string(root.path().join(".mcp.json")).unwrap(),
        users
    );
}

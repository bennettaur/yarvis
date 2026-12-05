//! The chat agent's workspace tools. Ported from
//! `sidecar/src/workspaces/tools.test.ts`.

use yarvis_server::features::chat::tool_family::ToolDeps;
use yarvis_server::features::workspaces::tools::tools;

use crate::common::features::Api;
use crate::issues::assert_family_matches;

mod schemas {
    use super::*;

    #[tokio::test]
    async fn match_the_sidecars_schemas() {
        let api = Api::without_db().await;
        assert_family_matches(&tools(&ToolDeps::for_metadata(&api.state)), "workspaces");
    }

    #[tokio::test]
    async fn match_the_sidecars_schemas_with_remote_control() {
        let api = Api::without_db().await;
        let deps = ToolDeps {
            remote_control: true,
            ..ToolDeps::for_metadata(&api.state)
        };
        assert_family_matches(&tools(&deps), "workspaces.remoteControl");
    }
}

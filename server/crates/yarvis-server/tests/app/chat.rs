//! Tests for chat turns and `/api/chat`.

mod destructive_tools {
    use std::collections::BTreeSet;

    use yarvis_server::features::chat::builtin_tools::builtin_tool_families;
    use yarvis_server::features::chat::destructive_tools::{
        always_confirm, destructive, scheduled_task_tools,
    };
    use yarvis_server::features::chat::tool_family::{Confirm, ToolDeps, ToolFamily};

    use self::sidecar_lists::*;
    use crate::common::features::Api;

    /// The sidecar's three lists, which the families' `Confirm` flags must
    /// reproduce. Kept here, not in the families, so a change to them is a change
    /// to this file.
    mod sidecar_lists {
        pub const ALWAYS_CONFIRM: &[&str] = &[
            "create_calendar_event",
            "register_repo",
            "start_heads_down",
            "resume_heads_down",
            "set_heads_down_stop_time",
            "save_heads_down_routine",
            "set_heads_down_routine_enabled",
            "post_merge_review",
            "file_yarvis_issue",
            "start_pr_verification_queue",
        ];

        pub const DESTRUCTIVE: &[&str] = &[
            "delete_task",
            "archive_workspace",
            "start_work_on_issue",
            "jira_start_work_on_issue",
            "jira_create_issue",
            "jira_update_issue",
            "jira_transition_issue",
            "jira_assign_issue",
            "jira_comment_on_issue",
            "create_repo_issue",
            "update_repo_issue",
            "comment_on_repo_issue",
            "azure_boards_create_work_item",
            "azure_boards_update_work_item",
            "azure_boards_assign_work_item",
            "azure_boards_comment_on_work_item",
            "create_workspace_session",
            "create_scratch_workspace_session",
            "start_workspace_session",
            "start_revert_investigation",
            "add_repo_to_workspace",
            "sync_workspaces_with_base",
            "send_workspace_instruction",
            "send_workspace_slash_command",
            "click_browser_element",
            "navigate_browser_tab",
            "forget_memory",
            "delete_artifact",
            "record_decision",
            "delegate",
            "start_claude_code_task",
            "start_pr_guided_review",
            "start_pr_verification_report",
            "prep_pr_review",
        ];

        /// `conditionalConfirmations`: the tools whose asking depends on their
        /// arguments, beyond the destructive set.
        pub const CONDITIONAL: &[&str] = &[
            "send_workspace_slash_command",
            "start_pr_verification_report",
            "start_pr_guided_review",
            "update_artifact",
            "update_diagram",
            "read_web_page",
        ];

        pub const SCHEDULED_TASK: &[&str] = &[
            "schedule_task",
            "list_scheduled_tasks",
            "cancel_scheduled_task",
            "request_attention",
            "list_tasks",
            "recall",
            "list_memories",
            "list_projects",
            "get_project",
            "list_project_items",
            "list_todos",
            "get_todo",
            "list_artifacts",
            "get_artifact",
            "list_work_streams",
            "get_work_stream",
            "find_work_streams_for",
            "heads_down_status",
            "search_events",
            "activity_summary",
            "find_dangling_work",
            "work_summary",
            "list_repos",
            "list_repo_issues",
            "list_workspaces",
            "list_workspace_issues",
            "get_workspace_activity",
            "get_workspace_status",
            "read_workspace_replies",
            "jira_search_issues",
            "jira_get_issue",
            "get_repo_issue",
            "list_pr_reviews",
            "search_pr_insights",
            "list_calendar_events",
        ];
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    async fn families() -> Vec<ToolFamily> {
        let api = Api::without_db().await;
        builtin_tool_families(&ToolDeps::for_metadata(&api.state))
    }

    fn all_names(families: &[ToolFamily]) -> BTreeSet<String> {
        families
            .iter()
            .flat_map(|f| &f.tools)
            .map(|t| t.tool.spec().name.clone())
            .collect()
    }

    /// Every tool ported so far carries the flags the sidecar's lists gave
    /// it. A family not yet ported is empty, so its names are absent from
    /// both sides; `match_the_sidecars_lists_in_full` closes the gap.
    #[tokio::test]
    async fn the_ported_tools_confirm_as_the_sidecars_lists_say() {
        let families = families().await;
        let present = all_names(&families);
        let only_present = |names: &[&str]| -> BTreeSet<String> {
            set(names).intersection(&present).cloned().collect()
        };
        assert_eq!(always_confirm(&families), only_present(ALWAYS_CONFIRM));
        assert_eq!(destructive(&families), only_present(DESTRUCTIVE));
        assert_eq!(
            scheduled_task_tools(&families),
            only_present(SCHEDULED_TASK)
        );
        for tool in families.iter().flat_map(|f| &f.tools) {
            let name = &tool.tool.spec().name;
            let conditional = matches!(tool.confirm, Confirm::When(_) | Confirm::DestructiveOr(_));
            assert_eq!(
                conditional,
                CONDITIONAL.contains(&name.as_str()),
                "{name}: conditional confirmation"
            );
        }
    }

    /// Holds once every family is ported.
    #[tokio::test]
    #[ignore = "runs at cutover, once every tool family is ported"]
    async fn match_the_sidecars_lists_in_full() {
        let families = families().await;
        assert_eq!(always_confirm(&families), set(ALWAYS_CONFIRM));
        assert_eq!(destructive(&families), set(DESTRUCTIVE));
        assert_eq!(scheduled_task_tools(&families), set(SCHEDULED_TASK));
        let present = all_names(&families);
        for name in CONDITIONAL {
            assert!(present.contains(*name), "{name} missing");
        }
    }
}

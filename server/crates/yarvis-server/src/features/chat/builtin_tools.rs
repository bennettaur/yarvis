//! The one list of built-in tool families. A turn and the registry sync both
//! read it, so a built-in can't be assembled and then never offered to the
//! model.

use crate::features::chat::tool_family::{ToolDeps, ToolFamily, ToolPolicy};

/// Every built-in family.
pub fn builtin_tool_families(deps: &ToolDeps) -> Vec<ToolFamily> {
    use crate::features::*;
    vec![
        tasks::tools::tools(deps),
        memory::tools::tools(deps),
        attention::tools::tools(deps),
        scheduled_tasks::tools::tools(deps),
        // Empty unless the user can answer from the app.
        questions::tools::tools(deps),
        projects::tools::tools(deps),
        todos::tools::tools(deps),
        artifacts::tools::tools(deps),
        work_streams::tools::tools(deps),
        heads_down::tools::tools(deps),
        factory::tools::tools(deps),
        events::tools::tools(deps),
        digest::tools::tools(deps),
        agents::tools::tools(deps),
        improvements::tools::tools(deps),
        claude_tasks::tools::tools(deps),
        workspaces::tools::tools(deps),
        jira::tools::tools(deps),
        issues::tools::tools(deps),
        azure_boards::tools::tools(deps),
        merge_families(
            "prReview",
            ToolPolicy::Search,
            [
                pr::review_tools::tools(deps),
                pr::start_review_tools::tools(deps),
                review_prep::tools::tools(deps),
            ],
        ),
        verify::tools::tools(deps),
        reflections::tools::tools(deps),
        google::tools::tools(deps),
        alarms::tools::tools(deps),
        browser::tools::tools(deps),
        // Empty unless the user is at the app.
        browser::history_tools::tools(deps),
        web::tools::tools(deps),
        help::tools::tools(deps),
    ]
}

/// One family from several modules' tools, under one registry key.
fn merge_families<const N: usize>(
    name: &'static str,
    policy: ToolPolicy,
    parts: [ToolFamily; N],
) -> ToolFamily {
    ToolFamily {
        name,
        policy,
        tools: parts.into_iter().flat_map(|f| f.tools).collect(),
    }
}

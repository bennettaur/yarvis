use crate::features::chat::tool_family::{ToolDeps, ToolFamily, ToolPolicy};

pub fn tools(_deps: &ToolDeps) -> ToolFamily {
    ToolFamily::empty("scheduledTasks", ToolPolicy::Always)
}

//! The category `search_tools` and `mount_tools` group tools by: a built-in's
//! family (`browser`, `jira`, `prReview`, ...) or `mcp:<server name>` for an
//! MCP tool. The prefix keeps a server named like a family from sharing its
//! category, which would list a third party's tools beside the built-ins.
//! Derived when read rather than stored, so a new family or a renamed server
//! needs no migration or resync.

use std::collections::HashMap;

use super::registry::builtin_categories;
use super::store::RegistryTool;
use crate::AppState;
use crate::features::mcp::service::list_mcp_servers;

/// For a built-in row whose family this build no longer has.
const UNKNOWN_BUILTIN_CATEGORY: &str = "other";
/// For an MCP row whose server is no longer in settings.
const UNKNOWN_SERVER_CATEGORY: &str = "mcp";

#[derive(Debug, Clone, Default)]
pub struct ToolCategories {
    /// Family name by built-in registry id.
    builtin: HashMap<String, String>,
    /// Server name by MCP server id.
    servers: HashMap<String, String>,
}

impl ToolCategories {
    pub fn new(builtin: HashMap<String, String>, servers: HashMap<String, String>) -> Self {
        Self { builtin, servers }
    }

    /// The built-in families and the configured MCP servers' names. A failed
    /// read of the servers leaves their tools under `mcp` rather than failing
    /// the search.
    pub async fn load(state: &AppState) -> Self {
        let servers = match list_mcp_servers(state).await {
            Ok(rows) => rows.into_iter().map(|s| (s.id, s.name)).collect(),
            Err(e) => {
                tracing::warn!("[mcp] couldn't read MCP server names for tool categories: {e}");
                HashMap::new()
            }
        };
        Self::new(builtin_categories(state).clone(), servers)
    }

    pub fn of(&self, id: &str, server_id: Option<&str>) -> String {
        if id.starts_with("builtin:") {
            return self
                .builtin
                .get(id)
                .map_or(UNKNOWN_BUILTIN_CATEGORY, String::as_str)
                .to_string();
        }
        match server_id.and_then(|s| self.servers.get(s)) {
            Some(name) => format!("mcp:{name}"),
            None => UNKNOWN_SERVER_CATEGORY.to_string(),
        }
    }

    pub fn of_row(&self, row: &RegistryTool) -> String {
        self.of(&row.id, row.server_id.as_deref())
    }
}

/// Whether `category` is the one the model asked for. Case-insensitive, since
/// a model is as likely to write `Browser` or `prreview` as the stored form.
pub fn same_category(category: &str, wanted: &str) -> bool {
    category.trim().eq_ignore_ascii_case(wanted.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn categories() -> ToolCategories {
        ToolCategories::new(
            HashMap::from([("builtin:list_browser_tabs".into(), "browser".into())]),
            HashMap::from([("srv-1".into(), "Notion".into())]),
        )
    }

    #[test]
    fn puts_a_builtin_under_its_family() {
        assert_eq!(
            categories().of("builtin:list_browser_tabs", None),
            "browser"
        );
    }

    #[test]
    fn puts_an_mcp_tool_under_its_servers_name() {
        assert_eq!(
            categories().of("mcp:srv-1:search_pages", Some("srv-1")),
            "mcp:Notion"
        );
    }

    #[test]
    fn falls_back_when_the_family_or_server_is_gone() {
        assert_eq!(categories().of("builtin:retired_tool", None), "other");
        assert_eq!(categories().of("mcp:gone:x", Some("gone")), "mcp");
    }

    #[test]
    fn matches_a_category_whatever_its_case() {
        assert!(same_category("prReview", "prreview"));
        assert!(same_category("mcp:Notion", " mcp:notion "));
        assert!(!same_category("browser", "web"));
    }
}

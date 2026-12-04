//! Connections to the MCP servers Yarvis is a client of, and their OAuth
//! state. AppState holds one as `mcp`.

use super::chat_tools::{McpLiveTool, McpToolSource};

#[derive(Clone, Default)]
pub struct McpManager {}

impl McpToolSource for McpManager {
    fn live_tools(&self) -> Vec<McpLiveTool> {
        // F0-STUB: mcp live_tools. Every chat turn calls this, so it answers
        // "no servers connected" rather than panicking until the client lands.
        Vec::new()
    }
}

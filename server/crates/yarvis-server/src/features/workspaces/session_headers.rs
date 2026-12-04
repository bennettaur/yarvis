//! The headers a workspace session's hooks and MCP calls identify themselves
//! with. Ported from `sidecar/src/workspaces/sessionHeaders.ts`; the session
//! key and token headers are the attention ingest's.

pub use crate::features::attention::ingest::{SESSION_KEY_HEADER, SESSION_TOKEN_HEADER};
pub use crate::features::workspaces::claude_settings::HARNESS_TOKEN_HEADER;

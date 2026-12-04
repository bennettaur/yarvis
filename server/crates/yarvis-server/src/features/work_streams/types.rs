//! The thing a work-stream link points at (`work_stream_links.ref`), read by
//! heads-down, workspaces and issues.

use serde::{Deserialize, Serialize};

/// A message is identified by `message_ref`: its id or permalink when the
/// tool that read it gave one, or the author and time as shown when it
/// didn't (the Chrome extension gives neither).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WorkStreamLinkRef {
    #[serde(rename_all = "camelCase")]
    Ticket {
        provider: TicketProvider,
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Workspace { workspace_id: String },
    #[serde(rename_all = "camelCase")]
    Pr { provider: PrProvider, url: String },
    #[serde(rename_all = "camelCase")]
    Message {
        channel: String,
        conversation: String,
        message_ref: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    ReviewRequest {
        channel: String,
        conversation: String,
        message_ref: String,
        /// When the request was posted, so the loop can tell when it is due
        /// a bump.
        sent_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pr_url: Option<String>,
        /// Who it tagged, by the handle the channel uses.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tagged: Option<Vec<String>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TicketProvider {
    Github,
    Jira,
    AzureBoards,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrProvider {
    Github,
    Azure,
}

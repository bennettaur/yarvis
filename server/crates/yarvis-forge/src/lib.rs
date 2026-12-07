//! Clients for the code hosts and trackers Yarvis reads (GitHub, Azure
//! DevOps, JIRA, Azure Boards), and the provider-neutral pull-request and
//! issue types they map their answers onto.

pub mod azure;
pub mod azure_boards;
pub mod github;
pub mod jira;
pub mod rest;
pub mod types;

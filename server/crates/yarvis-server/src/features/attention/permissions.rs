//! Permission prompts agent sessions sent to the attention bell, waiting for
//! the user. Ported from `sidecar/src/attention/permissions.ts`.

/// Held in memory on purpose: a prompt outlives neither its session nor the
/// server. AppState holds one as `attention_permissions`.
#[derive(Clone, Default)]
pub struct PendingPermissions {}

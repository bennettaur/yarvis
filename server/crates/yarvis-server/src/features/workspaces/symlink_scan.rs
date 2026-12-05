//! Ported from `sidecar/src/workspaces/symlinkScan.ts`. The scan itself is
//! `yarvis_git::symlink_scan`; this registers what tells the user about a refusal.

use crate::AppState;

/// Raises an attention item when a symlink is found in a repo's git data.
pub fn register_alerts(state: &AppState) {
    super::service::register_symlink_alerts(state);
}

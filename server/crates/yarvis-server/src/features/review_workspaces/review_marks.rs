//! Ported from `sidecar/src/reviewWorkspaces/reviewMarks.ts`.

use crate::AppState;
use crate::features::pr::review_marks::ReviewMarkInput;

/// Records a review mark and keeps the reviewed commit in the PR's clone.
/// Never fails, since the review it follows is already posted.
pub async fn mark_reviewed(_state: &AppState, _input: ReviewMarkInput) {
    // F0-STUB: review_workspaces::review_marks::mark_reviewed
}

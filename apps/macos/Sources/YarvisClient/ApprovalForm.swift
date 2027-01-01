import Foundation

/// An open approval form. It keeps the commits that were on screen when it was
/// opened, so the approval can't go to ones its reader hasn't seen.
public struct ApprovalForm: Equatable, Sendable {
    public let ref: PrRef
    public let opened: SeenCommits

    public init(ref: PrRef, opened: SeenCommits) {
        self.ref = ref
        self.opened = opened
    }

    /// What the form says once the PR has commits its reader may not have
    /// seen. `shown` is the head on screen now, and `newCommits` whether the
    /// provider has commits past it.
    public func notice(shown: String?, newCommits: Bool) -> String? {
        guard let head = opened.headSha, newCommits || (shown != nil && shown != head) else { return nil }
        let sha = head.prefix(7)
        let steps = "To approve the latest commits, close this form, bring them in and read them, then open it again."
        // Azure's own head can trail a push, so a different one may be the older.
        return ref.prProvider == .azure
            ? "Azure DevOps shows the PR at a different commit from \(sha), which you opened this form at. A vote "
                + "covers the whole PR, so Yarvis refuses this one unless \(sha) is still the latest. \(steps)"
            : "The PR has moved on from \(sha), the commit you opened this form at. Your approval goes on "
                + "\(sha) only. \(steps)"
    }

    /// Approves the commit the form was opened at.
    public func send(_ client: YarvisClient, body: String?) async throws {
        guard opened.headSha != nil else {
            throw ReviewRefused(errorDescription: "No commit was loaded when you opened this form. Close it and open "
                + "it again to approve the one on screen.")
        }
        try await client.applyReviewAction(ref, .approve, body: body, seen: opened)
    }
}

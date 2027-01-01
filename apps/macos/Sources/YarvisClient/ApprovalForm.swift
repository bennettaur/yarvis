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
        let effect = ref.prProvider == .azure
            ? "An Azure DevOps vote covers the whole PR, so Yarvis refuses this one unless \(sha) is still the latest commit."
            : "Your approval goes on \(sha) only."
        return "The PR has moved on from \(sha), the commit you opened this form at. \(effect) To approve the latest "
            + "commits, bring them in and read them, then close this form and open it again."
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

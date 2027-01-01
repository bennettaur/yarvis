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
        let moved = "The PR has commits other than \(sha), which you opened this form at."
        let reopen = "load and read them, then close this form and open it again."
        return ref.prProvider == .azure
            ? "\(moved) An Azure DevOps vote covers the whole PR, so Yarvis won't send one from here. To approve, \(reopen)"
            : "\(moved) Your approval goes on \(sha) only. To approve the others, \(reopen)"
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

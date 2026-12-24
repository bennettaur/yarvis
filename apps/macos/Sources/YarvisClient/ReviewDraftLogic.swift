import Foundation

// A review PR's draft comments: comments Yarvis proposes on lines of the
// diff, from the verification report or another reviewer, that the user
// accepts, edits or drops. Nothing posts until the user posts them.

/// One of the server's `review_drafts` rows.
public struct ReviewDraft: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    /// What wrote it: `verification`, or another reviewer.
    public var source: String
    /// Where in the source it came from: a check's name, "Risk", "Looks off".
    public var label: String
    public var path: String
    public var line: Int
    /// The commit `line` refers to.
    public var headSha: String
    public var title: String
    /// The proposed text, model-written from the PR's code.
    public var body: String
    /// The user's text, when they changed the proposal.
    public var editedBody: String?
    /// "open", "accepted", "dropped" or "posted".
    public var status: String
    /// "accepted", "edited" or "dropped".
    public var outcome: String?
    /// The source no longer reports it at the PR's head.
    public var stale: Bool

    /// The text it posts with.
    public var text: String { editedBody ?? body }
    public var isAccepted: Bool { status == "accepted" }
    /// Neither dropped nor posted.
    var isLive: Bool { status == "open" || status == "accepted" }
}

public struct ReviewDrafts: Codable, Sendable, Equatable {
    public var headSha: String?
    public var drafts: [ReviewDraft]
}

public enum DraftAnswer: Sendable, Equatable {
    /// With a body, accepts the user's text instead of the proposal.
    case accept(body: String? = nil)
    case drop
    case reopen
}

/// How many drafts went up and, when some didn't, why: Azure posts one
/// thread at a time, so it can stop part way.
public struct PostedDrafts: Codable, Sendable, Equatable {
    public var posted: Int
    public var error: String?
}

/// Drafts shown on their line in a file's diff: undecided or accepted, and
/// made at the head on screen, since a line from another commit may point at
/// different code.
public func inlineDrafts(_ drafts: [ReviewDraft], path: String, headSha: String?) -> [ReviewDraft] {
    drafts.filter { $0.path == path && !$0.stale && $0.headSha == headSha && $0.isLive }
}

/// Drafts grouped by the line they hang under, in line order, each group in the order given.
public func draftsByLine(_ drafts: [ReviewDraft]) -> [(line: Int, drafts: [ReviewDraft])] {
    Dictionary(grouping: drafts, by: \.line).sorted { $0.key < $1.key }.map { ($0.key, $0.value) }
}

/// What the drafts bar counts, over every file of the PR.
public struct ReviewDraftSummary: Sendable, Equatable {
    public var open = 0
    public var accepted = 0
    /// Answered or not, those whose finding the latest verification no longer reports.
    public var stale: [ReviewDraft] = []

    public init(_ drafts: [ReviewDraft], headSha: String?) {
        let current = drafts.filter { !$0.stale && $0.headSha == headSha }
        open = current.filter { $0.status == "open" }.count
        accepted = current.filter(\.isAccepted).count
        stale = drafts.filter { $0.stale && $0.isLive }
    }

    public var isEmpty: Bool { open + accepted + stale.count == 0 }
}

/// Changes with the head and the report's newest results, so a push or a
/// finished check reads the drafts again: the server brings them in line with
/// the report on every read.
public func draftsKey(headSha: String?, checklist: VerificationChecklist?) -> String {
    let results = checklist?.items.map { $0.result?.id ?? "" }.joined(separator: ",") ?? ""
    return "\(headSha ?? ""):\(results)"
}

// MARK: Labels

/// "Draft", "3 drafts".
public func draftCountLabel(_ count: Int) -> String {
    count == 1 ? "Draft" : "\(count) drafts"
}

/// Where a line's drafts came from, each source once.
public func draftSourceLabels(_ drafts: [ReviewDraft]) -> String {
    var labels: [String] = []
    for d in drafts where !labels.contains(d.label) { labels.append(d.label) }
    return labels.joined(separator: ", ")
}

public func acceptedDraftNote(_ draft: ReviewDraft) -> String {
    "Accepted\(draft.outcome == "edited" ? ", edited" : ""). Posts with the review."
}

/// The post button: GitHub takes the drafts as one review, Azure one thread each.
public func postDraftsLabel(_ count: Int, github: Bool) -> String {
    github ? "Post \(count) as one review" : "Post \(reportPlural(count, "comment", "comments"))"
}

public func postedDraftsNotice(_ count: Int) -> String {
    "Posted \(reportPlural(count, "comment", "comments"))."
}

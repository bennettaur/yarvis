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
    /// The head the server read them at, which is the one it posts for.
    public var headSha: String?
    public var drafts: [ReviewDraft]
}

public enum DraftAnswer: Sendable, Equatable {
    /// With a body, accepts the user's text instead of the proposal.
    case accept(body: String? = nil)
    case drop
    case reopen
}

/// How many drafts went up and, when some didn't, why. GitHub takes them as
/// one review; Azure takes one thread each, so it can stop part way.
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

/// The lines with drafts under them, top to bottom.
public func draftLines(_ drafts: [ReviewDraft]) -> [Int] {
    Set(drafts.map(\.line)).sorted()
}

/// What the drafts bar counts, over every file of the PR.
public struct ReviewDraftSummary: Sendable, Equatable {
    public var open = 0
    /// What posting sends.
    public var accepted: [ReviewDraft] = []
    /// Open or accepted drafts whose finding is no longer reported.
    public var stale: [ReviewDraft] = []

    public init(_ drafts: [ReviewDraft], headSha: String?) {
        let current = drafts.filter { !$0.stale && $0.headSha == headSha }
        open = current.filter { $0.status == "open" }.count
        accepted = current.filter(\.isAccepted)
        stale = drafts.filter { $0.stale && $0.isLive }
    }

    public var isEmpty: Bool { open + accepted.count + stale.count == 0 }
}

/// Changes with the head and the report's newest results, so a push or a
/// finished check reads the drafts again: the server brings them in line with
/// the report on every read.
public func draftsKey(headSha: String?, checklist: VerificationChecklist?) -> String {
    let results = checklist?.items.map { $0.result?.id ?? "" }.joined(separator: ",") ?? ""
    return "\(headSha ?? ""):\(results)"
}

/// Whether to read the drafts again: `key` moved on from the one they were
/// last read for, or that read failed.
public func draftsNeedReading(key: String, lastKey: String?, failed: Bool) -> Bool {
    key != lastKey || failed
}

// MARK: Posting only what was shown

/// Whether an answer was saved on the draft as it was shown. A verification
/// that finished meanwhile can move a draft or reword it, and an accept names
/// only its id. A user's own text replaces the draft's, so only its place counts.
public func answeredAsShown(_ shown: ReviewDraft, _ saved: ReviewDraft, _ answer: DraftAnswer) -> Bool {
    guard case .accept(let ownText) = answer else { return true }
    return saved.path == shown.path && saved.line == shown.line && saved.headSha == shown.headSha
        && (ownText != nil || saved.text == shown.text)
}

/// Whether the drafts about to post are the ones shown, in any order.
public func postsAsShown(_ shown: [ReviewDraft], _ current: [ReviewDraft]) -> Bool {
    func contents(_ drafts: [ReviewDraft]) -> Set<[String]> {
        Set(drafts.map { [$0.id, $0.path, String($0.line), $0.headSha, $0.text] })
    }
    return contents(shown) == contents(current)
}

/// The first accepted draft open in an editor. Posting would send its old
/// text and lose the edit.
public func acceptedDraftBeingEdited(_ accepted: [ReviewDraft], edits: [String: String]) -> ReviewDraft? {
    accepted.first { edits[$0.id] != nil }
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

public func partlyPostedMessage(_ count: Int, error: String) -> String {
    "\(count) posted, then: \(error)"
}

public func postedDraftsNotice(_ count: Int) -> String {
    "Posted \(reportPlural(count, "comment", "comments"))."
}

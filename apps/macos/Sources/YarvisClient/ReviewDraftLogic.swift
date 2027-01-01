import Foundation

// A review PR's draft comments: comments Yarvis proposes on lines of the
// diff, from the verification report or another reviewer, that the user
// accepts, edits or drops. Nothing posts until the user posts them.

/// One of the server's `review_drafts` rows.
public struct ReviewDraft: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    /// What wrote it: `verification`, or another reviewer.
    public var source: String
    /// The problem's key within the source, the same on every run.
    public var sourceKey: String?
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
    /// "src/a.ts:12".
    public var place: String { "\(path):\(line)" }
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

/// Parts of the verification report as one comment on the PR. The server
/// writes the text, so what is shown is exactly what posts.
public struct ReportCommentPreview: Codable, Sendable, Equatable {
    public struct Part: Codable, Sendable, Equatable {
        public var part: String
        public var label: String
    }

    /// The parts this report has.
    public var available: [Part]
    /// The comment as it would post; empty until a part is picked.
    public var body: String
    /// What to know about the PR's newer commits.
    public var notice: String?
    /// Why it can't be posted as it is.
    public var problem: String?

    public var postable: Bool { !body.isEmpty && problem == nil }
}

/// Whether a comment may be on the PR although posting it failed, so a retry
/// would double it. Only the server's own refusal says nothing was posted.
public func failedPostMayBeUp(_ error: any Error) -> Bool {
    switch error {
    case YarvisError.http(let status, _, _): status >= 500
    case YarvisError.unauthorized, YarvisError.reauthRequired, YarvisError.invalidURL: false
    default: true
    }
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

// MARK: Answering and posting only what was shown

extension ReviewDraft {
    /// What the server compares with the draft it has. A push or a verification
    /// that finished meanwhile can move a draft or reword it under the same id.
    var asShown: JSONValue {
        .object(["id": .string(id), "path": .string(path), "line": .number(Double(line)),
                 "headSha": .string(headSha), "text": .string(text)])
    }

    /// Whether it still has the commit, place and text it had when it was `shown`.
    public func isAsShown(_ shown: ReviewDraft) -> Bool { asShown == shown.asShown }
}

/// Text being written over a draft.
public struct DraftEdit: Sendable, Equatable {
    /// The PR the draft is on, whichever review workspace it is open in.
    public var refKey: String
    public var text: String
    /// The draft as it was when the edit began, or when the reviewer last chose
    /// Keep my edit. Saving waits while the draft differs from it.
    public var shown: ReviewDraft

    public init(refKey: String, draft: ReviewDraft) {
        self.refKey = refKey
        text = draft.text
        shown = draft
    }
}

extension DraftEdit {
    /// What is left of the edit once `sent` was saved over the draft: nothing,
    /// or the text typed since, which now belongs over the `saved` draft.
    public func afterSaving(_ sent: String, saved: ReviewDraft) -> DraftEdit? {
        guard text != sent else { return nil }
        var rest = self
        rest.shown = saved
        return rest
    }
}

/// A PR's edits whose draft has no row to edit it in: its finding is gone, it
/// was answered somewhere else, or it is on another commit than the page.
public func homelessEdits(_ edits: [String: DraftEdit], drafts: [ReviewDraft], refKey: String,
                          headSha: String?) -> [DraftEdit] {
    let answerable = Set(drafts.filter { !$0.stale && $0.headSha == headSha && $0.isLive }.map(\.id))
    return edits.values.filter { $0.refKey == refKey && !answerable.contains($0.shown.id) }
        .sorted { ($0.shown.path, $0.shown.line, $0.shown.id) < ($1.shown.path, $1.shown.line, $1.shown.id) }
}

/// Why the accepted drafts can't post yet, if they can't: one is open in an
/// editor, whose text posting would lose.
public func draftPostBlock(_ accepted: [ReviewDraft], edits: [String: DraftEdit]) -> String? {
    accepted.first { edits[$0.id] != nil }.map { "Save or cancel the edit on \($0.place) first." }
}

/// Whether a request that ended in `error` may still have been carried out:
/// the connection failed, the answer couldn't be read, or the server or a
/// proxy in front of it failed, perhaps after the work was done.
func mayHaveLanded(_ error: any Error) -> Bool {
    switch error as? YarvisError {
    case nil, .badResponse: true
    case .http(let status, _, _): status >= 500
    case .unauthorized, .reauthRequired, .invalidURL: false
    }
}

/// What to say when posting the drafts failed.
public func draftPostFailure(_ error: any Error) -> String {
    mayHaveLanded(error)
        ? "The comments may have been posted. Check the pull request before posting again: \(error.localizedDescription)"
        : error.localizedDescription
}

// MARK: Drafts already posted

/// The comments whose finding is already on the PR as a posted draft.
public func postedAsDraft(_ comments: [DraftComment], drafts: [ReviewDraft]) -> Set<String> {
    let posted = Set(drafts.filter { $0.source == "verification" && $0.status == "posted" }.compactMap(\.sourceKey))
    return Set(comments.filter { $0.draftKey.map(posted.contains) ?? false }.map(\.id))
}

// MARK: Labels

/// "Draft", "3 drafts".
public func draftCountLabel(_ count: Int) -> String {
    count == 1 ? "Draft" : "\(count) drafts"
}

/// The labels of a line's drafts, each once.
public func draftLabels(_ drafts: [ReviewDraft]) -> String {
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

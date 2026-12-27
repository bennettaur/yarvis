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

/// Why the accepted drafts can't post yet, if they can't: one is open in an
/// editor, whose text posting would lose, or one in `unseen` may have been
/// accepted with text the reviewer hasn't seen.
public func draftPostBlock(_ accepted: [ReviewDraft], edits: [String: String], unseen: Set<String>) -> String? {
    if let draft = accepted.first(where: { edits[$0.id] != nil }) {
        return "Save or cancel the edit on \(draft.place) first."
    }
    if let draft = accepted.first(where: { unseen.contains($0.id) }) {
        return "The draft on \(draft.place) may have changed before it was accepted. Undo it and read it again first."
    }
    return nil
}

public enum DraftAnswerOutcome: Sendable, Equatable {
    case saved(ReviewDraft)
    /// The accept landed on a draft other than the one shown and was undone.
    case reopened(ReviewDraft)
    /// As `reopened`, but the undo failed, so the draft is still accepted.
    case undoFailed(ReviewDraft, error: String)
    /// The answer to an accept was lost, so it may have landed on any version.
    case unconfirmed(error: String)
}

/// The drafts that may be accepted with text the reviewer hasn't seen, after
/// an answer to draft `id`. They can't post until answered again.
public func unseenAccepts(_ unseen: Set<String>, id: String, after outcome: DraftAnswerOutcome) -> Set<String> {
    switch outcome {
    case .saved, .reopened: unseen.subtracting([id])
    case .undoFailed, .unconfirmed: unseen.union([id])
    }
}

public enum DraftPostOutcome: Sendable, Equatable {
    /// The drafts couldn't be read again, so nothing was posted.
    case readFailed(error: String)
    /// The accepted drafts aren't the ones shown, so nothing was posted.
    case changed(ReviewDrafts)
    /// The post ran, though it may have stopped part way.
    case posted(PostedDrafts)
    /// The answer to the post was lost, so the comments may be up.
    case unconfirmed(error: String)
}

/// Whether a request that ended in `error` may still have been carried out:
/// the connection failed, the answer couldn't be read, or the server or a
/// proxy in front of it failed, perhaps after the work was done.
private func mayHaveLanded(_ error: any Error) -> Bool {
    switch error as? YarvisError {
    case nil, .badResponse: true
    case .http(let status, _, _): status >= 500
    case .unauthorized, .reauthRequired, .invalidURL: false
    }
}

extension YarvisClient {
    /// Answers a draft as it was `shown`. An accept that landed on a changed
    /// draft is undone, since it would post text or a line the reviewer never saw.
    public func answerShownDraft(workspaceId: String, prId: String, shown: ReviewDraft,
                                 _ answer: DraftAnswer) async throws -> DraftAnswerOutcome {
        let saved: ReviewDraft
        do {
            saved = try await answerReviewDraft(workspaceId: workspaceId, prId: prId, draftId: shown.id, answer)
        } catch {
            if case .accept = answer, mayHaveLanded(error) { return .unconfirmed(error: error.localizedDescription) }
            throw error
        }
        if answeredAsShown(shown, saved, answer) { return .saved(saved) }
        do {
            return .reopened(try await answerReviewDraft(workspaceId: workspaceId, prId: prId, draftId: shown.id, .reopen))
        } catch {
            return .undoFailed(saved, error: error.localizedDescription)
        }
    }

    /// Reads the drafts again, then posts the accepted ones if they are still
    /// the ones `shown`.
    public func postShownDrafts(workspaceId: String, prId: String, shown: [ReviewDraft], summary: String,
                                seen: SeenCommits) async throws -> DraftPostOutcome {
        let latest: ReviewDrafts
        do {
            latest = try await reviewDrafts(workspaceId: workspaceId, prId: prId)
        } catch {
            return .readFailed(error: error.localizedDescription)
        }
        guard postsAsShown(shown, ReviewDraftSummary(latest.drafts, headSha: latest.headSha).accepted) else {
            return .changed(latest)
        }
        do {
            return .posted(try await postReviewDrafts(workspaceId: workspaceId, prId: prId, summary: summary, seen: seen))
        } catch {
            if mayHaveLanded(error) { return .unconfirmed(error: error.localizedDescription) }
            throw error
        }
    }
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

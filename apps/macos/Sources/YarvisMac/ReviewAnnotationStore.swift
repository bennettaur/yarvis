import Foundation
import Observation
import YarvisClient

/// A question being written about lines of a file.
struct ReviewAsk: Equatable {
    var path: String
    var startLine: Int
    var endLine: Int
    /// The lines as shown, sent with the question.
    var selection: String
    /// The commit the lines were read at, taken when they were picked: a refresh
    /// can move the PR on while the question is written.
    var headSha: String?
}

/// One PR's writes from its code tabs that the provider hasn't echoed yet,
/// and what each file has open: the comment composer, the question being
/// asked, the last notice. Kept per PR rather than per tab, so a thread
/// looks the same in every tab and switching tabs keeps a half-written
/// comment.
@MainActor @Observable
final class ReviewAnnotationStore {
    private static var stores: [ObjectIdentifier: (pr: WeakPr, store: ReviewAnnotationStore)] = [:]

    struct WeakPr {
        weak var value: (any PrProviderSource)?
    }

    static func of(_ pr: any PrProviderSource) -> ReviewAnnotationStore {
        stores = stores.filter { $0.value.pr.value != nil }
        let key = ObjectIdentifier(pr)
        if let hit = stores[key] { return hit.store }
        let store = ReviewAnnotationStore()
        stores[key] = (WeakPr(value: pr), store)
        return store
    }

    private var nextId = 0

    // MARK: Threads

    private(set) var replies: [PostedReply] = []
    /// The resolved state this session last set, per thread id.
    private(set) var resolvedOverrides: [String: Bool] = [:]

    /// `thread` with this session's resolve applied, and its replies the
    /// provider hasn't returned yet.
    func shown(_ thread: PrThread) -> (thread: PrThread, pending: [PostedReply]) {
        var out = thread
        if let override = resolvedOverrides[thread.id], override != thread.isResolved { out.isResolved = override }
        let byId = [thread.id: thread]
        return (out, replies.filter { $0.threadId == thread.id && replyIsPending($0, threads: byId) })
    }

    /// The text of each open reply box, by thread. Kept here because a thread
    /// that turns outdated moves to another part of the page.
    var replyDrafts: [String: String] = [:]

    /// Whether a comment or reply box is open in the diff of `path`, or anywhere when it is nil.
    func isWriting(in path: String? = nil, threads: [PrThread]) -> Bool {
        hasOpenCommentBox(in: path, composing: Set(composers.keys), replying: Set(replyDrafts.keys), threads: threads)
    }

    /// Forgets writes the server now agrees with, so a later change made
    /// elsewhere (someone reopening the thread) isn't masked by them.
    func settle(_ threads: [PrThread]) {
        let byId = Dictionary(threads.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        // A thread missing from `threads` counts as not caught up, so a
        // partial list leaves the others' writes alone.
        let keptReplies = replies.filter { replyIsPending($0, threads: byId) }
        if keptReplies.count != replies.count { replies = keptReplies }
        let kept = pendingOverrides(resolvedOverrides, threads: byId)
        if kept != resolvedOverrides { resolvedOverrides = kept }
    }

    func reply(_ pr: any PrProviderSource, to thread: PrThread, body: String) async throws {
        try await pr.client.replyToPrThread(pr.ref, thread, body: body)
        replies.append(PostedReply(id: nextId, threadId: thread.id, body: body, afterCount: thread.comments.count))
        nextId += 1
        pr.loadDetail(force: true)
    }

    func setResolved(_ pr: any PrProviderSource, _ thread: PrThread, _ resolved: Bool) async throws {
        try await pr.client.setPrThreadResolved(pr.ref, threadId: thread.id, resolved: resolved)
        resolvedOverrides[thread.id] = resolved
        pr.loadDetail(force: true)
    }

    // MARK: Line comments

    private(set) var composers: [String: CommentTarget] = [:]
    private(set) var posted: [String: [PostedLineComment]] = [:]
    /// The lines of the last comment GitHub put on the whole file instead,
    /// because they aren't part of the diff.
    private(set) var movedToFile: [String: CommentTarget] = [:]

    /// Opens the composer on the action's lines, shown at `seen`, or grows an
    /// open one on the same side to reach them.
    func openComposer(path: String, for action: CodeLineAction, seen: SeenCommits) {
        movedToFile[path] = nil
        composers[path] = composerTarget(composers[path], side: action.side, lines: action.startLine...action.endLine,
                                         extend: action.extend, seen: seen)
    }

    func closeComposer(path: String) { composers[path] = nil }

    func dismissMoved(path: String) { movedToFile[path] = nil }

    /// This session's comments on `path` that no thread carries yet.
    func pendingComments(path: String, threads: [PrThread]) -> [PostedLineComment] {
        pendingLineComments(posted[path] ?? [], threads: threads)
    }

    func settleComments(path: String, threads: [PrThread]) {
        guard let list = posted[path] else { return }
        let pending = pendingLineComments(list, threads: threads)
        if pending.count != list.count { posted[path] = pending }
    }

    func submitComment(_ pr: any PrProviderSource, path: String, target: CommentTarget, body: String) async throws {
        if let refusal = pr.reviewRefusal { throw ReviewRefused(errorDescription: refusal) }
        // Without the commit, the line could mean something else on the newest one.
        guard let seen = target.seen, seen.headSha != nil else {
            throw ReviewRefused(errorDescription: "The commit of this diff isn't known, so the comment could land on "
                + "the wrong line. Copy it, reload the diff, then post it.")
        }
        let comment = NewPrComment(path: path, line: target.line, body: body, side: target.side,
                                   startLine: target.startLine)
        let result = try await pr.client.postPrComment(pr.ref, comment, seen: seen)
        pr.invalidateLastReview()
        if result.placement == .file {
            movedToFile[path] = target
        } else if seen.headSha == pr.seen.headSha {
            // A comment on an older commit has no line to wait under in the newer one.
            posted[path, default: []].append(PostedLineComment(id: nextId, target: target, body: body))
            nextId += 1
        }
        composers[path] = nil
        pr.loadDetail(force: true)
    }

    // MARK: Draft comments

    /// Shared by the PR's diff tabs, since each can post every draft of it.
    let draftActions = ReviewDraftActions()

    // MARK: Questions

    private(set) var asking: ReviewAsk?
    private(set) var askPending = false
    var insightError: String?

    func openAsk(_ ask: ReviewAsk) {
        insightError = nil
        asking = ask
    }

    func closeAsk() { asking = nil }

    func submitAsk(_ context: ReviewTabContext, question: String) async {
        let trimmed = question.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let target = asking, !trimmed.isEmpty else { return }
        guard let headSha = target.headSha else {
            insightError = "The commit these lines were read at isn't known. Close the question and ask it again."
            return
        }
        askPending = true
        insightError = nil
        defer { askPending = false }
        do {
            let created = try await context.client.askAboutLines(context.pr.ref, AskAboutLines(
                path: target.path, startLine: target.startLine, endLine: target.endLine,
                selection: target.selection, question: trimmed, headSha: headSha))
            context.pr.setInsights([created] + (context.pr.insights.value ?? []))
            if asking == target { asking = nil }
        } catch {
            insightError = error.localizedDescription
        }
    }

    func postInsight(_ context: ReviewTabContext, id: String) async {
        do {
            let posted = try await context.client.postInsight(id: id)
            context.pr.setInsights((context.pr.insights.value ?? []).map { $0.id == id ? posted : $0 })
            context.pr.loadDetail(force: true)
        } catch {
            insightError = error.localizedDescription
        }
    }

    func deleteInsight(_ context: ReviewTabContext, id: String) async {
        context.pr.setInsights((context.pr.insights.value ?? []).filter { $0.id != id })
        do {
            try await context.client.deleteInsight(id: id)
        } catch {
            insightError = error.localizedDescription
        }
    }

    // MARK: Notices

    /// Why the last line action in a file did nothing.
    private(set) var notices: [String: String] = [:]

    func setNotice(_ text: String?, path: String) { notices[path] = text }
}

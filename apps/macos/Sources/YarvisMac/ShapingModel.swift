import Foundation
import Observation
import YarvisClient

/// A shaping run's page: its session, and the requirements doc it is writing.
/// The factory's model keeps it while the user is elsewhere in the app.
@MainActor @Observable
final class ShapingRunModel {
    let runId: String
    let factory: FactoryModel
    var client: YarvisClient { factory.client }
    var app: AppModel { factory.app }

    /// The session writes the doc as it goes, so the page keeps up with it.
    private static let pollInterval = Duration.seconds(4)

    private(set) var detail: ShapingRunDetail?
    private(set) var loadError: String?
    /// The run's terminal, set only while its session exists. Attaching to an
    /// id with no session would start a plain shell under it.
    private(set) var terminal: TerminalController?

    var edit: ShapingDocEdit?
    private(set) var saving = false
    private(set) var saveError: String?

    /// The plan under review. Going back to the session keeps it only once the user has edited it.
    private(set) var review: PlanReviewModel?
    private(set) var reviewing = false
    private(set) var finishing = false
    private(set) var finishError: String?

    private var generation = 0
    /// Which `follow` is current, so one that ends late can't stop the next one's terminal.
    private var currentFollow = 0

    init(runId: String, factory: FactoryModel) {
        self.runId = runId
        self.factory = factory
    }

    /// Keeps the run and its session up to date until the page leaves the screen.
    func follow() async {
        currentFollow += 1
        let thisFollow = currentFollow
        // A finished run no longer changes, but its builds may have since it was last open.
        await refresh()
        while !Task.isCancelled {
            await checkSession()
            do { try await Task.sleep(for: Self.pollInterval) } catch { break }
            if detail?.run.isActive != false || loadError != nil { await refresh() }
        }
        guard thisFollow == currentFollow else { return }
        terminal?.stop()
        terminal = nil
        closeReview()
        // A plan kept for its edits is what the page opens on next time.
        reviewing = review != nil
        finishError = nil
        if edit == nil { saveError = nil }
    }

    func refresh() async {
        generation += 1
        let generation = generation
        do {
            let loaded = try await client.shapingRun(id: runId)
            guard generation == self.generation else { return }
            detail = loaded
            loadError = nil
            if !loaded.run.isActive {
                dropReview()
                finishError = nil
            }
        } catch {
            guard generation == self.generation else { return }
            if !Task.isCancelled { loadError = error.localizedDescription }
        }
    }

    private func checkSession() async {
        guard let run = detail?.run, run.isActive, let workspaceId = run.workspaceId else {
            showTerminal(nil)
            return
        }
        let sessionId = WorkspaceSummary.agentSessionId(workspaceId: workspaceId)
        let client = client
        let running = await asyncResult { try await client.ptyExists(sessionId) }
        guard !Task.isCancelled else { return }
        switch SessionAttach(sessionId: sessionId, running: running,
                             shown: terminal.map { ($0.sessionId, $0.ended) }) {
        case .keep: break
        case .detach: showTerminal(nil)
        case .attach: showTerminal(TerminalController(app: app, client: client, sessionId: sessionId))
        }
    }

    private func showTerminal(_ next: TerminalController?) {
        terminal?.stop()
        terminal = next
    }

    func saveEdit() async {
        guard let edit, !saving else { return }
        saving = true
        saveError = nil
        do {
            try await client.saveShapingDoc(id: runId, edit)
            self.edit = nil
            await refresh()
        } catch {
            saveError = error.localizedDescription
        }
        saving = false
    }

    func startEdit() {
        saveError = nil
        edit = detail.flatMap { ShapingDocEdit($0.doc) }
    }

    func cancelEdit() {
        saveError = nil
        edit = nil
    }

    func startReview() {
        if review == nil { review = PlanReviewModel(runId: runId, client: client) }
        reviewing = true
    }

    func closeReview() {
        reviewing = false
        // Kept only for the user's edits, or while an accept is on its way. Any other plan is read again.
        let keeps = review.map { $0.accepting || $0.draft?.isEdited == true } ?? false
        if !keeps { review = nil }
    }

    private func dropReview() {
        review = nil
        reviewing = false
    }

    func accept() async {
        guard let review, await review.accept() else { return }
        // Closed before the read, so it can't be accepted twice.
        dropReview()
        await refresh()
    }

    func finish() async {
        guard !finishing else { return }
        finishing = true
        finishError = nil
        do {
            try await client.finishShapingRun(id: runId)
            await refresh()
        } catch {
            finishError = error.localizedDescription
        }
        finishing = false
    }
}

/// The one review between a shaping session and builds that run on their own.
/// It holds the plan as it was when it was loaded, and accepting is refused
/// if the session has changed it since.
@MainActor @Observable
final class PlanReviewModel {
    private let runId: String
    private let client: YarvisClient

    var draft: PlanDraft?
    private(set) var busy = false
    private(set) var accepting = false
    private(set) var error: String?

    init(runId: String, client: YarvisClient) {
        self.runId = runId
        self.client = client
    }

    /// Reads the plan, unless an edited one was kept from before.
    func open() async {
        if draft == nil { await load() }
    }

    func load() async {
        guard !busy else { return }
        busy = true
        error = nil
        do {
            draft = PlanDraft(try await client.shapingPlan(id: runId))
        } catch {
            self.error = error.localizedDescription
        }
        busy = false
    }

    /// True once the builds have started.
    func accept() async -> Bool {
        guard let draft, draft.canAccept, !busy else { return false }
        busy = true
        accepting = true
        error = nil
        defer {
            busy = false
            accepting = false
        }
        do {
            try await client.acceptShapingPlan(id: runId, draft)
            return true
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }
}

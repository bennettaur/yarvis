import Foundation
import Observation
import YarvisClient

/// A shaping run's page: its session, and the requirements doc it is writing.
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

    /// The plan being reviewed, nil while the session shows.
    private(set) var review: PlanReviewModel?
    private(set) var finishing = false
    private(set) var finishError: String?

    private var generation = 0

    init(runId: String, factory: FactoryModel) {
        self.runId = runId
        self.factory = factory
    }

    /// Keeps the run and its session up to date until the page leaves the screen.
    func follow() async {
        while !Task.isCancelled {
            if detail?.run.isActive != false { await refresh() }
            await checkSession()
            do { try await Task.sleep(for: Self.pollInterval) } catch { break }
        }
        terminal?.stop()
        terminal = nil
    }

    func refresh() async {
        generation += 1
        let generation = generation
        do {
            let loaded = try await client.shapingRun(id: runId)
            guard generation == self.generation else { return }
            detail = loaded
            loadError = nil
            if !loaded.run.isActive { review = nil }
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
        // A failed check says nothing about the session, so keep what's shown.
        guard let exists = try? await client.ptyExists(sessionId), !Task.isCancelled else { return }
        showTerminal(exists ? sessionId : nil)
    }

    private func showTerminal(_ sessionId: String?) {
        // A controller whose session ended never attaches again, so a session
        // started since needs its own.
        if let sessionId, let terminal, terminal.sessionId == sessionId, !terminal.ended { return }
        terminal?.stop()
        terminal = sessionId.map { TerminalController(app: app, client: client, sessionId: $0) }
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

    func startReview() {
        review = PlanReviewModel(runId: runId, client: client)
    }

    func closeReview() {
        review = nil
    }

    func accept() async {
        guard let review, await review.accept() else { return }
        // Closed before the read, so it can't be accepted twice.
        self.review = nil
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
    private(set) var error: String?

    init(runId: String, client: YarvisClient) {
        self.runId = runId
        self.client = client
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
        error = nil
        defer { busy = false }
        do {
            try await client.acceptShapingPlan(id: runId, draft)
            return true
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }
}

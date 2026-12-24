import Foundation
import Observation
import YarvisClient

/// The Factory page: the board, the requests waiting on the user, the form
/// that queues a ticket, and which run's or shaping run's page is open. The
/// server runs everything; this page queues, reorders and shows.
@MainActor @Observable
final class FactoryModel {
    unowned let app: AppModel
    let client: YarvisClient

    /// Builds finish on the server's minute tick, so the page re-reads on its own.
    static let pollInterval = Duration.seconds(10)

    var openRunId: String?
    /// Stays set under an open run, so Back from a build it started returns here.
    var openShapingId: String?

    /// Nil until the first load answers, so the page says nothing is queued
    /// only once it knows.
    private(set) var runs: [FactoryRun]?
    private(set) var requests: [FactoryRequest] = []
    private(set) var config: FactoryConfig?
    private(set) var repos: [Repo] = []
    /// Nil until Settings answered.
    private(set) var lines: [FactoryLine]?
    private(set) var warningAt: Int?
    private(set) var skips: [FactoryFeedSkip] = []
    private(set) var shapingRuns: [ShapingRun] = []
    private(set) var shapingLoadError: String?
    private(set) var refreshing = false
    private(set) var loadError: String?
    private(set) var surroundingsError: String?

    private(set) var busy = false
    private(set) var actionError: String?
    var form = FactoryQueueForm()
    var timeLimit = ""

    var shapingKind = ShapingKind.pitch
    var shapingTitle = "" {
        didSet {
            if shapingTitle.count > ShapingRun.maxTitle { shapingTitle = String(shapingTitle.prefix(ShapingRun.maxTitle)) }
        }
    }
    var pitch = "" {
        didSet { if pitch.count > ShapingRun.maxPitch { pitch = String(pitch.prefix(ShapingRun.maxPitch)) } }
    }
    private(set) var startingShaping = false
    private(set) var shapingError: String?

    private var generation = 0
    private var started = false

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
    }

    func stop() {
        generation += 1
        refreshing = false
    }

    func resync() {
        guard started else { return }
        Task { await load() }
    }

    /// Reads everything, then the runs and requests again on each tick, until
    /// the board leaves the screen.
    func follow() async {
        started = true
        await load()
        while !Task.isCancelled {
            do { try await Task.sleep(for: Self.pollInterval) } catch { return }
            async let board: Void = refresh()
            async let shaping: Void = loadShaping()
            _ = await (board, shaping)
        }
    }

    private func load() async {
        async let board: Void = refresh()
        async let shaping: Void = loadShaping()
        async let around: Void = loadSurroundings()
        _ = await (board, shaping, around)
    }

    private func loadShaping() async {
        do {
            shapingRuns = try await client.shapingRuns()
            shapingLoadError = nil
        } catch {
            if !Task.isCancelled { shapingLoadError = error.localizedDescription }
        }
    }

    /// The runs and the open requests.
    func refresh() async {
        generation += 1
        let generation = generation
        refreshing = true
        do {
            async let runs = client.factoryRuns()
            async let requests = client.factoryRequests()
            let loaded = try await (runs, requests)
            guard generation == self.generation else { return }
            (self.runs, self.requests) = loaded
            loadError = nil
        } catch {
            guard generation == self.generation else { return }
            // Leaving the board cancels its load, which isn't a failure to show.
            if !Task.isCancelled { loadError = error.localizedDescription }
        }
        refreshing = false
    }

    /// The config, the lines and the repos, which change only when the user
    /// changes them.
    private func loadSurroundings() async {
        do {
            async let config = client.factoryConfig()
            async let settings = client.coreSettings()
            async let repos = client.repos()
            let loaded = try await (config, settings, repos)
            show(loaded.0)
            lines = loaded.1.factoryLines ?? []
            warningAt = loaded.1.factoryInFlightWarning
            self.repos = loaded.2
            skips = fedLines.isEmpty ? [] : try await client.factoryFeedSkips()
            surroundingsError = nil
        } catch {
            if !Task.isCancelled { surroundingsError = error.localizedDescription }
        }
    }

    private func show(_ config: FactoryConfig) {
        timeLimit = factoryTimeLimitText(timeLimit, previous: self.config?.buildTimeoutMinutes,
                                         saved: config.buildTimeoutMinutes)
        self.config = config
    }

    /// The lines whose feeder may have passed over issues.
    var fedLines: [FactoryLine] { (lines ?? []).filter { $0.feeder != nil } }

    // MARK: Shaping

    var canStartShaping: Bool {
        !startingShaping && !shapingTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !pitch.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    func startShaping() async {
        guard canStartShaping else { return }
        startingShaping = true
        shapingError = nil
        do {
            let run = try await client.startShapingRun(
                kind: shapingKind, title: shapingTitle.trimmingCharacters(in: .whitespacesAndNewlines),
                pitch: pitch.trimmingCharacters(in: .whitespacesAndNewlines))
            shapingTitle = ""
            pitch = ""
            openShapingId = run.id
        } catch {
            shapingError = error.localizedDescription
        }
        startingShaping = false
    }

    // MARK: Actions

    private func act(_ action: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        actionError = nil
        do {
            try await action()
            await refresh()
        } catch {
            actionError = error.localizedDescription
        }
        busy = false
    }

    var canQueue: Bool {
        !busy && form.source != nil && form.repo(lines ?? [], repos) != nil
    }

    func queue() async {
        guard let line = form.line(lines ?? []), let repo = form.repo(lines ?? [], repos), let source = form.source
        else { return }
        await act {
            try await client.enqueueFactoryRun(lineId: line.id, repoId: repo.id, source)
            form.clear()
        }
    }

    func move(_ run: FactoryRun, up: Bool) async {
        await act { try await client.moveFactoryRun(id: run.id, up: up) }
    }

    func togglePaused() async {
        guard var next = config else { return }
        next.paused.toggle()
        await act { show(try await client.saveFactoryConfig(next)) }
    }

    /// Saves the typed time limit, or puts the saved one back when it isn't valid.
    func saveTimeLimit() async {
        guard var next = config else { return }
        guard let minutes = factoryTimeLimit(timeLimit, saved: next.buildTimeoutMinutes) else {
            timeLimit = String(next.buildTimeoutMinutes)
            return
        }
        // Show the number as it is saved, so a typed "090" becomes "90".
        timeLimit = String(minutes)
        next.buildTimeoutMinutes = minutes
        await act { show(try await client.saveFactoryConfig(next)) }
    }
}

/// One run's page.
@MainActor @Observable
final class FactoryRunModel {
    let runId: String
    let factory: FactoryModel

    private(set) var detail: FactoryRunDetail?
    private(set) var loadError: String?
    private(set) var refreshing = false
    private(set) var busy = false
    private(set) var actionError: String?

    var note = "" {
        didSet { if note.count > FactoryNote.maxChars { note = String(note.prefix(FactoryNote.maxChars)) } }
    }
    private(set) var sendingNote = false
    private(set) var noteResult: String?
    private(set) var noteError: String?

    private var generation = 0
    private var client: YarvisClient { factory.client }

    init(runId: String, factory: FactoryModel) {
        self.runId = runId
        self.factory = factory
    }

    /// Reads the run now and on each tick, until its page leaves the screen.
    func follow() async {
        while !Task.isCancelled {
            await refresh()
            do { try await Task.sleep(for: FactoryModel.pollInterval) } catch { return }
        }
    }

    private func refresh() async {
        generation += 1
        let generation = generation
        refreshing = true
        do {
            let loaded = try await client.factoryRunDetail(id: runId)
            guard generation == self.generation else { return }
            detail = loaded
            loadError = nil
        } catch {
            guard generation == self.generation else { return }
            if !Task.isCancelled { loadError = error.localizedDescription }
        }
        refreshing = false
    }

    /// Reads the run and the board again, after something here changed them.
    func reload() async {
        async let run: Void = refresh()
        async let board: Void = factory.refresh()
        _ = await (run, board)
    }

    func act(_ action: @escaping (YarvisClient) async throws -> Void) {
        guard !busy else { return }
        busy = true
        actionError = nil
        Task {
            do {
                try await action(client)
                await reload()
            } catch {
                actionError = error.localizedDescription
            }
            busy = false
        }
    }

    func sendNote() async {
        guard !sendingNote else { return }
        sendingNote = true
        noteError = nil
        noteResult = nil
        do {
            noteResult = FactoryNote.outcome(delivered: try await client.tellFactoryRun(id: runId, text: note))
            note = ""
            await reload()
        } catch {
            noteError = error.localizedDescription
        }
        sendingNote = false
    }
}

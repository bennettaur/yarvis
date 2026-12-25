import Foundation
import Observation
import YarvisClient

/// The Factory page: the board, the requests waiting on the user, the form
/// that queues a ticket, and which run's page is open. The server runs
/// everything; this page queues, reorders and shows.
@MainActor @Observable
final class FactoryModel {
    unowned let app: AppModel
    let client: YarvisClient

    /// Builds finish on the server's minute tick, so the page re-reads on its own.
    static let pollInterval = Duration.seconds(10)

    var openRunId: String?

    /// Nil until the first load answers, so the page says nothing is queued
    /// only once it knows.
    private(set) var runs: [FactoryRun]?
    private(set) var requests: [FactoryRequest] = []
    private(set) var config: FactoryConfig?
    private(set) var repos: [Repo] = []
    /// Nil until Settings answered.
    private(set) var lines: [FactoryLine]?
    /// Lines a newer server wrote in a shape this app can't read.
    private(set) var unreadableLines = 0
    var hasNoLines: Bool { lines?.isEmpty == true && unreadableLines == 0 }
    private(set) var warningAt: Int?
    private(set) var skips: [FactoryFeedSkip] = []
    private(set) var refreshing = false
    private(set) var loadError: String?
    private(set) var surroundingsError: String?

    private(set) var busy = false
    private(set) var actionError: String?
    var form = FactoryQueueForm()
    var timeLimit = ""

    private var generation = 0
    private var configGeneration = 0
    private var timeLimitWaiting = false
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
            // Without these there's no pause button or queue form, so a failed read is tried again.
            if surroundingsError != nil { await load() } else { await refresh() }
        }
    }

    private func load() async {
        async let board: Void = refresh()
        async let around: Void = loadSurroundings()
        _ = await (board, around)
    }

    /// Reads one thing, so that its failure doesn't hide the others read beside it.
    private nonisolated static func read<Value: Sendable>(
        _ load: @Sendable () async throws -> Value
    ) async -> Result<Value, any Error> {
        do { return .success(try await load()) } catch { return .failure(error) }
    }

    /// The runs and the open requests.
    func refresh() async {
        generation += 1
        let (generation, client) = (generation, client)
        refreshing = true
        async let readRuns = Self.read { try await client.factoryRuns() }
        async let readRequests = Self.read { try await client.factoryRequests() }
        let (runs, requests) = await (readRuns, readRequests)
        guard generation == self.generation else { return }
        refreshing = false
        // Leaving the board cancels its load, which isn't a failure to show.
        guard !Task.isCancelled else { return }
        var failure: (any Error)?
        do { self.runs = try runs.get() } catch { failure = error }
        do { self.requests = try requests.get() } catch { failure = failure ?? error }
        loadError = failure?.localizedDescription
    }

    /// The config, the lines and the repos, which change only when the user
    /// changes them.
    private func loadSurroundings() async {
        let (configGeneration, client) = (configGeneration, client)
        async let readConfig = Self.read { try await client.factoryConfig() }
        async let readSettings = Self.read { try await client.coreSettings() }
        async let readRepos = Self.read { try await client.repos() }
        let (config, settings, repos) = await (readConfig, readSettings, readRepos)
        guard !Task.isCancelled else { return }
        var failure: (any Error)?
        do {
            let config = try config.get()
            if configGeneration == self.configGeneration { show(config) }
        } catch { failure = error }
        do {
            let settings = try settings.get()
            lines = settings.factoryLines?.lines ?? []
            unreadableLines = settings.factoryLines?.unreadable.count ?? 0
            warningAt = settings.factoryInFlightWarning
        } catch { failure = failure ?? error }
        do { self.repos = try repos.get() } catch { failure = failure ?? error }
        do { skips = fedLines.isEmpty ? [] : try await client.factoryFeedSkips() } catch { failure = failure ?? error }
        guard !Task.isCancelled else { return }
        surroundingsError = failure?.localizedDescription
    }

    private func show(_ config: FactoryConfig) {
        // A limit being typed stays unless the saved one changed.
        if config.buildTimeoutMinutes != self.config?.buildTimeoutMinutes {
            timeLimit = String(config.buildTimeoutMinutes)
        }
        self.config = config
    }

    /// The counts above the board, once there are lines to count on.
    var inFlight: FactoryInFlightSummary? {
        guard let lines, !lines.isEmpty else { return nil }
        return FactoryInFlightSummary(runs: runs ?? [], lines: lines, warningAt: warningAt)
    }

    func cardsShown(_ outcomes: [String: FactoryCardOutcome]) -> FactoryCardsShown {
        FactoryCardsShown(requests: requests, outcomes: outcomes, paused: config?.paused, inFlight: inFlight,
                          noLines: hasNoLines, unreadableLines: unreadableLines, form: form.kind)
    }

    /// The lines whose feeder may have passed over issues.
    var fedLines: [FactoryLine] { (lines ?? []).filter { $0.feeder != nil } }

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
        if timeLimitWaiting {
            timeLimitWaiting = false
            await saveTimeLimit()
        }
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

    private func saveConfig(_ change: @Sendable (inout FactoryConfig) -> Void) async {
        await act {
            // Drops a load that overlaps the save, since it may hold the config from before it.
            configGeneration += 1
            defer { configGeneration += 1 }
            do {
                show(try await client.updateFactoryConfig(change))
            } catch {
                // The server may still have saved it.
                if let saved = try? await client.factoryConfig() { show(saved) }
                throw error
            }
        }
    }

    func togglePaused() async {
        guard let config else { return }
        await saveConfig { $0.paused = !config.paused }
    }

    /// Saves the typed time limit, or puts the saved one back when it isn't
    /// valid. During another action it waits for that to finish.
    func saveTimeLimit() async {
        guard let config else { return }
        guard !busy else {
            timeLimitWaiting = true
            return
        }
        guard let minutes = factoryTimeLimit(timeLimit, saved: config.buildTimeoutMinutes) else {
            timeLimit = String(config.buildTimeoutMinutes)
            return
        }
        let typed = timeLimit
        await saveConfig { $0.buildTimeoutMinutes = minutes }
        // Go back to the saved limit when the save failed, unless another was typed meanwhile.
        if timeLimit == typed, let config = self.config { timeLimit = String(config.buildTimeoutMinutes) }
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
        didSet { if note.unicodeScalars.count > FactoryNote.maxChars { note = FactoryNote.clip(note) } }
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
        let sent = note
        do {
            noteResult = FactoryNote.outcome(delivered: try await client.tellFactoryRun(id: runId, text: sent))
            // Anything typed while it was sending stays.
            if note == sent { note = "" }
            await reload()
        } catch {
            noteError = error.localizedDescription
        }
        sendingNote = false
    }
}

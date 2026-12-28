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
    /// Set while the user goes through the requests one at a time.
    var walk: FactoryRequestWalk?
    private(set) var timing: FactoryTiming?
    private(set) var config: FactoryConfig?
    private(set) var repos: [Repo] = []
    /// Nil until Settings answered.
    private(set) var lines: [FactoryLine]?
    /// Lines a newer server wrote in a shape this app can't read.
    private(set) var unreadableLines = 0
    var hasNoLines: Bool { lines?.isEmpty == true && unreadableLines == 0 }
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
    var timeLimit = FactoryTimeLimitField()

    var shapingForm = ShapingForm()
    private(set) var startingShaping = false
    private(set) var shapingError: String?

    /// The shaping pages opened so far, by run id. They outlive their views, so
    /// an unsaved edit of a doc or a plan is still there on the way back.
    @ObservationIgnored private var shapingPages: [String: ShapingRunModel] = [:]

    private var generation = 0
    private var shapingGeneration = 0
    private var surroundingsGeneration = 0
    private var configGeneration = 0
    private var started = false

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
    }

    func stop() {
        generation += 1
        shapingGeneration += 1
        surroundingsGeneration += 1
        refreshing = false
        shapingPages = [:]
    }

    func shapingPage(_ runId: String) -> ShapingRunModel {
        if let page = shapingPages[runId] { return page }
        let page = ShapingRunModel(runId: runId, factory: self)
        shapingPages[runId] = page
        return page
    }

    func resync() {
        guard started else { return }
        Task { await load() }
    }

    /// Reads everything, then the runs and requests again on each tick, until
    /// the board leaves the screen.
    func follow() async {
        started = true
        // Side by side, so a slow config or repo read doesn't hold up the requests.
        async let board: Void = followBoard()
        async let times: Void = followTiming()
        async let shaping: Void = followShaping()
        async let around: Void = followSurroundings()
        _ = await (board, times, shaping, around)
        // Leaving the board ends the walk, so coming back shows every request.
        walk = nil
    }

    private func followBoard() async {
        while !Task.isCancelled {
            await refresh()
            do { try await Task.sleep(for: Self.pollInterval) } catch { return }
        }
    }

    /// The times are extra to the board, so a failed read shows no error and
    /// keeps the last ones, as on the web.
    private func followTiming() async {
        while !Task.isCancelled {
            if let read = try? await client.factoryTiming(), !Task.isCancelled { timing = read }
            do { try await Task.sleep(for: Self.pollInterval) } catch { return }
        }
    }

    private func followShaping() async {
        while !Task.isCancelled {
            await loadShaping()
            do { try await Task.sleep(for: Self.pollInterval) } catch { return }
        }
    }

    /// Reads the config, lines and repos again only after a failure, since
    /// without them there's no pause button or working queue form.
    private func followSurroundings() async {
        await loadSurroundings()
        while !Task.isCancelled {
            do { try await Task.sleep(for: Self.pollInterval) } catch { return }
            if surroundingsError != nil { await loadSurroundings() }
        }
    }

    private func load() async {
        async let board: Void = refresh()
        async let shaping: Void = loadShaping()
        async let around: Void = loadSurroundings()
        _ = await (board, shaping, around)
    }

    private func loadShaping() async {
        shapingGeneration += 1
        let (generation, client) = (shapingGeneration, client)
        let runs = await asyncResult { try await client.shapingRuns() }
        guard generation == shapingGeneration, !Task.isCancelled else { return }
        do {
            shapingRuns = try runs.get()
            shapingLoadError = nil
        } catch {
            shapingLoadError = error.localizedDescription
        }
    }

    /// The runs and the open requests.
    func refresh() async {
        generation += 1
        let (generation, client) = (generation, client)
        refreshing = true
        async let readRuns = asyncResult { try await client.factoryRuns() }
        async let readRequests = asyncResult { try await client.factoryRequests() }
        let (runs, requests) = await (readRuns, readRequests)
        guard generation == self.generation else { return }
        refreshing = false
        // Leaving the board cancels its load, which isn't a failure to show.
        guard !Task.isCancelled else { return }
        var failure: (any Error)?
        do { self.runs = try runs.get() } catch { failure = error }
        do {
            self.requests = try requests.get()
            walk = walk?.following(self.requests)
        } catch { failure = failure ?? error }
        loadError = failure?.localizedDescription
    }

    /// The config, the lines and the repos, which change only when the user
    /// changes them, and the issues feeders passed over, which the web
    /// doesn't poll either.
    private func loadSurroundings() async {
        surroundingsGeneration += 1
        let (generation, configGeneration, client) = (surroundingsGeneration, configGeneration, client)
        async let readConfig = asyncResult { try await client.factoryConfig() }
        async let readSettings = asyncResult { try await client.coreSettings() }
        async let readRepos = asyncResult { try await client.repos() }
        let (config, settings, repos) = await (readConfig, readSettings, readRepos)
        guard generation == surroundingsGeneration, !Task.isCancelled else { return }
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
        let skips = fedLines.isEmpty ? .success([]) : await asyncResult { try await client.factoryFeedSkips() }
        guard generation == surroundingsGeneration, !Task.isCancelled else { return }
        do { self.skips = try skips.get() } catch { failure = failure ?? error }
        surroundingsError = failure?.localizedDescription
    }

    private func show(_ config: FactoryConfig) {
        timeLimit.show(saved: config.buildTimeoutMinutes)
        self.config = config
    }

    /// The counts above the board, once there are lines to count on.
    var inFlight: FactoryInFlightSummary? {
        guard let lines, !lines.isEmpty else { return nil }
        return FactoryInFlightSummary(runs: runs ?? [], lines: lines, warningAt: warningAt)
    }

    /// The requests on screen: all of them, or the one the user has come to.
    var shownRequests: [FactoryRequest] {
        guard let walk else { return requests }
        return walk.current(in: requests).map { [$0] } ?? requests
    }

    func cardsShown(_ outcomes: [String: FactoryCardOutcome]) -> FactoryCardsShown {
        FactoryCardsShown(requests: shownRequests, outcomes: outcomes, paused: config?.paused, inFlight: inFlight,
                          noLines: hasNoLines, unreadableLines: unreadableLines, form: form,
                          shapingRuns: shapingRuns, shapingForm: shapingForm,
                          shapingErrors: [shapingError, shapingLoadError])
    }

    /// The lines whose feeder may have passed over issues.
    var fedLines: [FactoryLine] { (lines ?? []).filter { $0.feeder != nil } }

    // MARK: Shaping

    var canStartShaping: Bool { !startingShaping && shapingForm.isReady }

    func startShaping() async {
        guard canStartShaping else { return }
        startingShaping = true
        shapingError = nil
        do {
            let sent = shapingForm
            let run = try await client.startShapingRun(sent)
            // What was typed or opened while it started stays.
            if shapingForm == sent { shapingForm.clear() }
            if openRunId == nil, openShapingId == nil { openShapingId = run.id }
            await loadShaping()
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
        if let minutes = timeLimit.submitWaiting() {
            // Saving the limit clears the error, but this action's failure should still show.
            let failure = actionError
            await saveConfig { $0.buildTimeoutMinutes = minutes }
            actionError = failure ?? actionError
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
            defer {
                configGeneration += 1
                timeLimit.finish()
            }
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

    func saveTimeLimit() async {
        guard let minutes = timeLimit.submit(busy: busy) else { return }
        await saveConfig { $0.buildTimeoutMinutes = minutes }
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

    var problem = FactoryProblemForm()
    private(set) var reportingProblem = false
    private(set) var problemResult: String?
    private(set) var problemError: String?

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
            problem.settle(on: loaded.run.mergedTickets)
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

    func reportProblem() async {
        guard !reportingProblem, problem.isReady,
              let ticket = detail.flatMap({ problem.ticket($0.run.mergedTickets) }) else { return }
        reportingProblem = true
        problemError = nil
        problemResult = nil
        let sent = problem
        do {
            try await client.reportFactoryProblem(runId: runId, ticketId: ticket.id, sent)
            // Anything typed while it was sending stays.
            if problem == sent { problem.clear() }
            problemResult = FactoryProblemForm.queued
            await reload()
        } catch {
            problemError = error.localizedDescription
        }
        reportingProblem = false
    }
}

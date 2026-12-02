import Foundation
import Observation
import YarvisClient

/// The Jobs page: the user's scheduled agent jobs, the editor for one, and
/// its run history.
@MainActor @Observable
final class JobsModel {
    private let client: YarvisClient

    private(set) var jobs: [ScheduledJobStatus] = []
    /// False until the first list read answers, so the empty state waits for it.
    private(set) var loaded = false
    private(set) var loading = false
    private(set) var listError: String?
    private(set) var specialists: [Specialist] = []
    private(set) var specialistsError: String?

    /// The saved job open in the editor; nil while a new one is drafted.
    private(set) var selectedId: String?
    /// The editor's fields, or nil when no editor is open.
    var draft: ScheduledJobInput?
    private(set) var saving = false
    private(set) var editorError: String?
    /// A second click on Delete is the confirmation. Reset on every switch,
    /// so it doesn't follow the user to a job they didn't arm.
    var confirmingDelete = false

    private(set) var runs: [ScheduledJobRun] = []
    private(set) var runsLoading = false
    private(set) var runsError: String?
    private(set) var runNotice: String?
    /// Bumped per runs read, so an answer for a job no longer open is dropped.
    private var runsGeneration = 0
    /// Bumped whenever the editor opens or closes, so a save that answers
    /// after the user moved on doesn't overwrite the editor they moved to.
    private var editorGeneration = 0

    init(client: YarvisClient) {
        self.client = client
    }

    func stop() {
        dropRuns()
    }

    /// Clears the run history and drops any runs read still in flight.
    private func dropRuns() {
        runsGeneration += 1
        runs = []
        runsLoading = false
        runsError = nil
    }

    func handle(_ event: ServerEvent) {
        if event.kind == "sidecar.started" { resync() }
    }

    func resync() {
        guard loaded else { return }
        Task { await reload() }
    }

    /// The page came on screen.
    func appeared() async {
        async let specialists: Void = loadSpecialists()
        await reload()
        if let selectedId { await loadRuns(selectedId) }
        await specialists
    }

    func reload() async {
        loading = true
        defer { loading = false }
        do {
            jobs = try await client.scheduledJobs()
            listError = nil
        } catch {
            listError = error.localizedDescription
        }
        loaded = true
    }

    private func loadSpecialists() async {
        do {
            specialists = try await client.jobSpecialists()
            specialistsError = nil
        } catch {
            specialistsError = error.localizedDescription
        }
    }

    func select(_ status: ScheduledJobStatus) {
        selectedId = status.job.id
        draft = ScheduledJobInput(status.job)
        resetEditor()
        dropRuns()
        Task { await loadRuns(status.job.id) }
    }

    func startNew() {
        selectedId = nil
        draft = ScheduledJobInput()
        resetEditor()
        dropRuns()
    }

    func cancel() {
        draft = nil
        selectedId = nil
        resetEditor()
        dropRuns()
    }

    private func resetEditor() {
        editorGeneration += 1
        editorError = nil
        runNotice = nil
        confirmingDelete = false
    }

    func save() async {
        guard let draft else { return }
        let generation = editorGeneration
        saving = true
        editorError = nil
        defer { saving = false }
        do {
            let saved = if let selectedId {
                try await client.updateScheduledJob(id: selectedId, draft)
            } else {
                try await client.createScheduledJob(draft)
            }
            guard generation == editorGeneration else {
                await reload()
                return
            }
            if selectedId != saved.id {
                runs = []
                selectedId = saved.id
                Task { await loadRuns(saved.id) }
            }
            self.draft = ScheduledJobInput(saved)
            await reload()
        } catch {
            guard generation == editorGeneration else { return }
            editorError = error.localizedDescription
        }
    }

    func delete() async {
        guard let id = selectedId else { return }
        let generation = editorGeneration
        do {
            try await client.deleteScheduledJob(id: id)
            if generation == editorGeneration { cancel() }
            await reload()
        } catch {
            guard generation == editorGeneration else { return }
            editorError = error.localizedDescription
        }
    }

    func loadRuns(_ id: String) async {
        runsGeneration += 1
        let generation = runsGeneration
        runsLoading = true
        do {
            let list = try await client.scheduledJobRuns(id: id)
            guard generation == runsGeneration else { return }
            runs = list
            runsError = nil
        } catch {
            guard generation == runsGeneration else { return }
            runsError = error.localizedDescription
        }
        runsLoading = false
    }

    /// Answers only when the run ends, so the history is current by the time
    /// the notice changes.
    func runNow() async {
        guard let id = selectedId else { return }
        runNotice = "Running…"
        do {
            let outcome = try await client.runScheduledJob(id: id)
            guard id == selectedId else { return }
            runNotice = outcome.notice
            async let list: Void = reload()
            await loadRuns(id)
            await list
        } catch {
            guard id == selectedId else { return }
            runNotice = error.localizedDescription
        }
    }
}

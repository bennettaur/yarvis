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
    /// What the editor opened with, to tell whether the draft holds edits.
    private var baseline: ScheduledJobInput?
    var draftIsDirty: Bool { jobDraftIsDirty(draft, baseline: baseline) }
    /// A switch held while the user decides whether to drop their edits.
    var pendingSwitch: EditorSwitch?
    /// A job whose Delete, from the list's menu, waits for the confirmation.
    var pendingDelete: ScheduledJobStatus?

    enum EditorSwitch: Equatable {
        case select(String)
        case new
    }

    var searchText = ""
    var visibleJobs: [ScheduledJobStatus] { filterJobs(jobs, query: searchText) }
    /// Jobs whose Run now is waiting on its run here. The list's `running`
    /// only changes when it is read again, after the run.
    private(set) var runsStartedHere: Set<String> = []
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

    /// Opens a job, first asking whether to drop edits to the open one.
    func requestSelect(_ status: ScheduledJobStatus) {
        guard status.id != selectedId else { return }
        if draftIsDirty { pendingSwitch = .select(status.id) } else { select(status) }
    }

    func requestNew() {
        if draftIsDirty { pendingSwitch = .new } else { startNew() }
    }

    /// The user chose to drop their edits.
    func confirmSwitch() {
        guard let pending = pendingSwitch else { return }
        pendingSwitch = nil
        switch pending {
        case .select(let id):
            if let status = jobs.first(where: { $0.id == id }) { select(status) }
        case .new:
            startNew()
        }
    }

    func isRunning(_ status: ScheduledJobStatus) -> Bool {
        jobIsRunning(status, startedHere: runsStartedHere)
    }

    func canRunNow(_ id: String) -> Bool {
        canRunJobNow(jobs.first { $0.id == id }, startedHere: runsStartedHere)
    }

    private func select(_ status: ScheduledJobStatus) {
        selectedId = status.job.id
        draft = ScheduledJobInput(status.job)
        baseline = draft
        resetEditor()
        dropRuns()
        Task { await loadRuns(status.job.id) }
    }

    func startNew() {
        selectedId = nil
        draft = ScheduledJobInput()
        baseline = draft
        resetEditor()
        dropRuns()
    }

    func cancel() {
        draft = nil
        baseline = nil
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
        guard let sent = draft else { return }
        let generation = editorGeneration
        saving = true
        editorError = nil
        defer { saving = false }
        do {
            let saved = if let selectedId {
                try await client.updateScheduledJob(id: selectedId, sent)
            } else {
                try await client.createScheduledJob(sent)
            }
            let stillOpen = generation == editorGeneration
            if stillOpen || saved.id == selectedId {
                if selectedId != saved.id {
                    runs = []
                    selectedId = saved.id
                    Task { await loadRuns(saved.id) }
                }
                let input = ScheduledJobInput(saved)
                // What the editor holds if nothing was typed since Save: the
                // draft sent, or, for a job left and opened again meanwhile,
                // its values before it.
                let untouched = stillOpen ? sent : (baseline ?? sent)
                draft = draft.map { keepJobEdits($0, before: untouched, saved: input) }
                baseline = input
            }
            await reload()
        } catch {
            guard generation == editorGeneration else { return }
            editorError = error.localizedDescription
        }
    }

    func deleteOpenJob() async {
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

    /// Delete from the list's menu, once confirmed. It may not be the open job.
    func deleteJob(_ status: ScheduledJobStatus) async {
        do {
            try await client.deleteScheduledJob(id: status.id)
            if status.id == selectedId { cancel() }
            await reload()
        } catch {
            listError = error.localizedDescription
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
    /// the notice changes. The notice is for the open job only; the list's
    /// menu can run another.
    func runNow(_ id: String) async {
        guard canRunNow(id) else { return }
        runsStartedHere.insert(id)
        defer { runsStartedHere.remove(id) }
        if id == selectedId { runNotice = "Running…" }
        do {
            let outcome = try await client.runScheduledJob(id: id)
            async let list: Void = reload()
            if id == selectedId {
                runNotice = outcome.notice
                await loadRuns(id)
            }
            await list
        } catch {
            // A run started from the list's menu for another job has no
            // notice to show in, so it reports with the list.
            if id == selectedId {
                runNotice = error.localizedDescription
            } else {
                listError = error.localizedDescription
            }
        }
    }
}

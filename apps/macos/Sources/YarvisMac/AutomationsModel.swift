import Foundation
import Observation
import YarvisClient

/// The Automations page: everything that runs without the user, the editor or
/// details of the open one, and a job's run history.
@MainActor @Observable
final class AutomationsModel {
    private unowned let app: AppModel
    let client: YarvisClient

    /// Each source is read on its own, so one that fails says so beside the rest.
    let jobs: LoadedList<[ScheduledJobStatus]>
    let routines: LoadedList<HeadsDownRoutines>
    let streams: LoadedList<[WorkStream]>
    let tasks: LoadedList<[ScheduledTask]>
    let headsDown: LoadedList<HeadsDownState>
    @ObservationIgnored private let dueRefresh = DueRefresh()

    /// Why the last change made from the list failed, or one whose editor has since closed.
    private(set) var listError: String?
    private(set) var specialists: [Specialist] = []
    private(set) var specialistsError: String?

    /// What a blank form makes.
    enum NewKind: String, CaseIterable, Identifiable {
        case job, routine, watch

        var id: Self { self }
        var label: String { rawValue.capitalized }

        var hint: String {
            switch self {
            case .job: return "A prompt on a cron schedule. Every run's answer is kept."
            case .routine: return "Something heads-down passes keep doing for you."
            case .watch: return "One thing heads down looks for and tells you about once."
            }
        }
    }

    /// What the pane beside the list can switch to: a saved job, another row, or a blank form.
    enum EditorSwitch: Equatable {
        case job(String)
        case row(String)
        case new(NewKind)
    }

    /// The saved job open in the editor; nil while a new one is drafted.
    private(set) var selectedId: String?
    /// The row open in the pane when it isn't a job.
    private(set) var openRowId: String?
    /// The kind of a blank form.
    private(set) var newKind: NewKind?
    /// The job editor's fields, or nil when it isn't open.
    var draft: ScheduledJobInput?
    /// What the editor opened with, to tell whether the draft holds edits.
    private var baseline: ScheduledJobInput?
    /// The open routine or watch form, or a watch's comment box, holds something unsaved.
    @ObservationIgnored var formTouched = false
    /// A switch held while the user decides whether to drop what they typed.
    var pendingSwitch: EditorSwitch?
    /// A row whose ✕ waits for the confirmation.
    var pendingRemoval: Automation?

    var searchText = ""
    /// Jobs whose Run now is waiting on its run here. The list's `running`
    /// only changes when it is read again, after the run.
    private(set) var runsStartedHere: Set<String> = []
    /// Rows with a change being saved.
    private(set) var savingRows: Set<String> = []
    private(set) var reloadingFiles = false
    private(set) var saving = false
    /// Jobs whose delete is on its way.
    private var deleting: Set<String> = []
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
    /// Bumped whenever the pane opens something else or closes, so a save that
    /// answers after the user moved on doesn't overwrite what they moved to.
    private(set) var editorGeneration = 0
    /// True while the page is on screen.
    @ObservationIgnored private var following = false

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
        jobs = LoadedList { try await client.scheduledJobs() }
        routines = LoadedList { try await client.headsDownRoutines() }
        streams = LoadedList { try await client.workStreams() }
        tasks = LoadedList { try await client.scheduledTasks() }
        headsDown = LoadedList { try await client.headsDownState() }
    }

    // MARK: The list

    var workspaceNames: [String: String] { app.headsDown?.workspaceNames ?? [:] }

    var rows: [Automation] {
        buildAutomations(AutomationLists(
            jobs: jobs.value ?? [], startedHere: runsStartedHere, routines: routines.value?.routines ?? [],
            maxRoutinesPerPass: routines.value?.maxRoutinesPerPass ?? 0, streams: streams.value ?? [],
            tasks: tasks.value ?? [], workspaceNames: workspaceNames, headsDown: headsDown.value
        )) { $0.formatted(.relative(presentation: .named)) }
    }

    /// Something hasn't answered yet, so an empty list isn't the whole story.
    var firstLoad: Bool {
        (jobs.loading && jobs.value == nil) || (routines.loading && routines.value == nil)
            || (streams.loading && streams.value == nil) || (tasks.loading && tasks.value == nil)
    }

    var refreshing: Bool { jobs.loading || routines.loading || streams.loading || tasks.loading }
    var anyLoadError: Bool { [jobs.error, routines.error, streams.error, tasks.error].contains { $0 != nil } }

    /// A job runs on its schedule, so the list is read again until it says the run ended.
    var anyRunning: Bool { jobs.value?.contains(where: \.running) ?? false }

    var openStatus: ScheduledJobStatus? { status(selectedId) }

    private func status(_ id: String?) -> ScheduledJobStatus? {
        id.flatMap { id in jobs.value?.first { $0.id == id } }
    }

    func stop() {
        dropRuns()
    }

    func resync() {
        if following { reloadAll() }
    }

    func reloadAll() {
        Task { await readJobs() }
        reloadPassLists()
    }

    /// Reads the job list, and fills an editor with no unsaved edits from it,
    /// so a later Save can't undo a change made elsewhere.
    private func readJobs() async {
        guard await jobs.refresh(), !saving, draft == baseline, let status = status(selectedId) else { return }
        let input = ScheduledJobInput(status.job)
        draft = input
        baseline = input
    }

    /// Reads again what a heads-down pass can change.
    private func reloadPassLists() {
        Task { await routines.refresh() }
        Task { await streams.refresh() }
        Task { await tasks.refresh() }
        Task { await headsDown.refresh() }
    }

    /// The page is on screen: reads the lists, and again whenever a heads-down pass does something.
    func follow() async {
        following = true
        defer { following = false }
        Task { await loadSpecialists() }
        if let selectedId { Task { await loadRuns(selectedId) } }
        var backoff = Backoff(min: .seconds(1), max: .seconds(30))
        while !Task.isCancelled {
            // The stream doesn't replay what it missed.
            reloadAll()
            let connectedAt = ContinuousClock.now
            var live = HeadsDownLive()
            do {
                for try await event in try client.headsDownStream() where live.apply(event) { reloadPassLists() }
            } catch YarvisError.unauthorized {
                return
            } catch {
                // Dropped: reconnect below.
            }
            if ContinuousClock.now - connectedAt >= .seconds(30) { backoff.reset() }
            do { try await Task.sleep(for: backoff.take()) } catch { return }
        }
    }

    /// Reads the job list again every few seconds while a job in it runs, one read at a time.
    func pollWhileRunning() async {
        while !Task.isCancelled, anyRunning {
            do { try await Task.sleep(for: .seconds(5)) } catch { return }
            await readJobs()
        }
    }

    func refreshWhenDue() async {
        await dueRefresh.run(times: { [weak self] in self?.rows.compactMap(\.nextAt) ?? [] },
                             refresh: { [weak self] in self?.reloadAll() })
    }

    private func loadSpecialists() async {
        do {
            specialists = try await client.jobSpecialists()
            specialistsError = nil
        } catch {
            specialistsError = error.localizedDescription
        }
    }

    // MARK: The pane

    func isOpen(_ row: Automation) -> Bool {
        if case .job(let status) = row.source { return status.id == selectedId }
        return row.id == openRowId
    }

    /// Opens a row, first asking whether to drop what was typed in the open one.
    func requestOpen(_ row: Automation) {
        guard !isOpen(row) else { return }
        if case .job(let status) = row.source { request(.job(status.id)) } else { request(.row(row.id)) }
    }

    func requestNew(_ kind: NewKind) {
        if newKind != kind { request(.new(kind)) }
    }

    private func request(_ to: EditorSwitch) {
        if formTouched || jobDraftIsDirty(draft, baseline: baseline) { pendingSwitch = to } else { switchTo(to) }
    }

    /// The user chose to drop their edits.
    func confirmSwitch() {
        guard let pending = pendingSwitch else { return }
        pendingSwitch = nil
        switchTo(pending)
    }

    private func switchTo(_ to: EditorSwitch) {
        switch to {
        case .job(let id):
            guard let status = status(id) else { return }
            open(id, ScheduledJobInput(status.job))
            Task { await loadRuns(id) }
        case .row(let id):
            open(nil, nil)
            openRowId = id
        case .new(let kind):
            open(nil, kind == .job ? ScheduledJobInput() : nil)
            newKind = kind
        }
    }

    func close() { open(nil, nil) }

    private func open(_ id: String?, _ input: ScheduledJobInput?) {
        editorGeneration += 1
        selectedId = id
        draft = input
        baseline = input
        openRowId = nil
        newKind = nil
        formTouched = false
        editorError = nil
        runNotice = nil
        confirmingDelete = false
        dropRuns()
    }

    /// Closes what a write was sent from, unless the user has moved on since.
    private func closeIfStill(_ generation: Int) {
        if generation == editorGeneration { close() }
    }

    /// Clears the run history and drops any runs read still in flight.
    private func dropRuns() {
        runsGeneration += 1
        runs = []
        runsLoading = false
        runsError = nil
    }

    // MARK: Jobs

    private func reloadJobs() async {
        listError = nil
        await readJobs()
    }

    func canRunNow(_ id: String) -> Bool {
        canRunJobNow(status(id), startedHere: runsStartedHere)
    }

    /// Says a failure in the editor it came from, or with the list once the user has moved on.
    private func report(_ error: Error, inEditor: Bool) {
        if inEditor { editorError = error.localizedDescription } else { listError = error.localizedDescription }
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
            if let listed = jobs.value { jobs.show(withSavedJob(listed, saved)) }
            let stillOpen = generation == editorGeneration
            if stillOpen || saved.id == selectedId {
                if selectedId != saved.id {
                    runs = []
                    selectedId = saved.id
                    newKind = nil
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
            await reloadJobs()
        } catch {
            report(error, inEditor: generation == editorGeneration)
        }
    }

    func deleteOpenJob() async {
        // A second click while it runs would report a job that is already gone.
        guard let id = selectedId, deleting.insert(id).inserted else { return }
        defer { deleting.remove(id) }
        do {
            try await client.deleteScheduledJob(id: id)
            if id == selectedId { close() }
            await reloadJobs()
        } catch {
            report(error, inEditor: id == selectedId)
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
            async let list: Void = reloadJobs()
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

    // MARK: Changes from the list

    /// Holds a row's controls while something is saved for it, and says when that fails.
    private func saveRow(_ id: String, _ write: () async throws -> Void) async {
        guard savingRows.insert(id).inserted else { return }
        defer { savingRows.remove(id) }
        listError = nil
        do { try await write() } catch { listError = error.localizedDescription }
    }

    func toggle(_ row: Automation) async {
        await saveRow(row.id) {
            switch row.source {
            case .job(let status):
                let enabled = !status.job.enabled
                try await client.setScheduledJobEnabled(id: status.id, enabled)
                // The open editor keeps its other edits, and its own save must not undo this.
                if status.id == selectedId {
                    baseline?.enabled = enabled
                    draft?.enabled = enabled
                }
                await reloadJobs()
            case .routine(let r):
                routines.show(try await client.setHeadsDownRoutineEnabled(name: r.name, enabled: !r.enabled))
            case .watch(let stream):
                try await client.updateWorkStream(id: stream.id, paused: stream.pausedAt == nil)
                await streams.refresh()
            case .task:
                break
            }
        }
    }

    /// The ✕ on a row, once confirmed. The row may or may not be the open one.
    func remove(_ row: Automation) async {
        let generation = editorGeneration
        await saveRow(row.id) {
            let wasOpen = isOpen(row)
            switch row.source {
            case .job(let status):
                guard deleting.insert(status.id).inserted else { return }
                defer { deleting.remove(status.id) }
                try await client.deleteScheduledJob(id: status.id)
                if status.id == selectedId { close() }
                await reloadJobs()
            case .routine(let r):
                routines.show(try await client.deleteHeadsDownRoutine(name: r.name))
                if wasOpen { closeIfStill(generation) }
            case .watch(let stream):
                try await client.updateWorkStream(id: stream.id, status: "dropped")
                if wasOpen { closeIfStill(generation) }
                await streams.refresh()
            case .task(let task):
                do {
                    try await client.cancelScheduledTask(id: task.id)
                } catch {
                    // It may have run since the list was read.
                    await tasks.refresh()
                    throw error
                }
                if wasOpen { closeIfStill(generation) }
                await tasks.refresh()
            }
        }
    }

    func finishWatch(_ row: Automation, _ stream: WorkStream) async {
        let generation = editorGeneration
        await saveRow(row.id) {
            try await client.updateWorkStream(id: stream.id, status: "done")
            closeIfStill(generation)
            await streams.refresh()
        }
    }

    func reloadRoutineFiles() async {
        reloadingFiles = true
        listError = nil
        defer { reloadingFiles = false }
        do { routines.show(try await client.reloadHeadsDownRoutines()) } catch { listError = error.localizedDescription }
    }

    // MARK: Blank forms

    func createRoutine(_ routine: NewHeadsDownRoutine) async throws {
        try await saveForm { routines.show(try await client.createHeadsDownRoutine(routine)) }
    }

    func createWatch(title: String, condition: String) async throws {
        try await saveForm {
            try await client.createWatch(title: title, condition: condition)
            Task { await streams.refresh() }
        }
    }

    /// Saves a blank form and closes it. Once the user has moved on, a failure shows with the list.
    private func saveForm(_ write: () async throws -> Void) async throws {
        let generation = editorGeneration
        do {
            try await write()
            closeIfStill(generation)
        } catch {
            if generation == editorGeneration { throw error }
            listError = error.localizedDescription
        }
    }

    // MARK: Elsewhere

    func openHeadsDown() { app.section = .headsDown }
    func openLink(_ url: URL) { app.headsDown?.openLink(url) }
    func openWorkspace(_ id: String) { app.openWorkspace(id: id) }
}

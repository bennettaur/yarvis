import Foundation
import Observation
import YarvisClient

/// The Memory page: what the assistant knows and is doing, as the web's
/// `MemoryPanel` shows it. Raw events are consolidated into memories,
/// projects say what the work is for, the todos are what the assistant took
/// on off the back of both, and the artifacts are what it wrote.
@MainActor @Observable
final class MemoryModel {
    enum Tab: String, CaseIterable, Identifiable {
        case memories, events, todos, artifacts, projects
        var id: String { rawValue }
        var title: String {
            switch self {
            case .memories: return "Memories"
            case .events: return "Activity"
            case .todos: return "Agent todos"
            case .artifacts: return "Artifacts"
            case .projects: return "Projects"
            }
        }
    }

    var tab: Tab = .memories {
        didSet { if tab != oldValue { appeared() } }
    }

    let library: MemoryLibraryModel
    let events: MemoryEventsModel
    let todos: AgentTodosModel
    let artifacts: MemoryArtifactsModel
    let projects: MemoryProjectsModel

    init(app: AppModel, client: YarvisClient) {
        library = MemoryLibraryModel(app: app, client: client)
        events = MemoryEventsModel(client: client)
        todos = AgentTodosModel(client: client)
        artifacts = MemoryArtifactsModel(app: app, client: client)
        projects = MemoryProjectsModel(client: client)
    }

    /// The page or a tab came on screen: its list is read again behind
    /// whatever is already showing.
    func appeared() {
        switch tab {
        case .memories: library.load()
        case .events: events.load()
        case .todos: todos.load()
        case .artifacts: artifacts.load()
        case .projects: projects.load()
        }
    }

    func resync() {
        library.resync()
        events.resync()
        todos.resync()
        artifacts.resync()
        projects.resync()
    }

    func stop() {
        library.generation += 1
        events.generation += 1
        todos.generation += 1
        artifacts.generation += 1
        projects.generation += 1
    }
}

// MARK: - Memories

@MainActor @Observable
final class MemoryLibraryModel {
    /// Page size for the browse; a summary a day adds up over a few months.
    static let pageSize = 50

    private unowned let app: AppModel
    private let client: YarvisClient

    /// The kind filter, or "" for every kind.
    var kind = "" {
        didSet {
            guard kind != oldValue else { return }
            // The old kind's rows would sit under the new filter until the answer lands.
            page = nil
            // Resetting the offset loads on its own.
            if offset == 0 { load() } else { offset = 0 }
        }
    }
    var offset = 0 {
        didSet { if offset != oldValue { load() } }
    }
    private(set) var page: ListPage<MemoryRecord>?
    /// A load behind a page already on screen.
    private(set) var refreshing = false
    var query = ""
    /// Set while a search is on screen in place of the browse. A search is a
    /// one-off answer, so Clear drops it rather than keeping it.
    private(set) var searchResults: [MemoryRecord]?
    var note = ""
    var ingestURL = ""
    var ingestText = ""
    private(set) var recap: RecapResult?
    private(set) var recapBusy = false
    private(set) var searchBusy = false
    private(set) var addingNote = false
    private(set) var ingesting = false
    private(set) var status: String?
    var error: String?
    var generation = 0
    private var searchGeneration = 0

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
    }

    var searching: Bool { searchResults != nil }
    var items: [MemoryRecord] { searchResults ?? page?.items ?? [] }
    var loading: Bool { page == nil && !searching && error == nil }

    func resync() {
        if page != nil { load() }
    }

    func load() {
        generation += 1
        let generation = generation
        let (kind, offset) = (kind, offset)
        refreshing = true
        Task {
            do {
                let page = try await client.memories(kinds: kind.isEmpty ? [] : [kind],
                                                     limit: Self.pageSize, offset: offset)
                guard generation == self.generation else { return }
                self.page = page
                error = nil
            } catch {
                guard generation == self.generation else { return }
                self.error = error.localizedDescription
            }
            refreshing = false
        }
    }

    func runSearch() async {
        searchGeneration += 1
        let generation = searchGeneration
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else {
            searchResults = nil
            searchBusy = false
            return
        }
        searchBusy = true
        defer { if generation == searchGeneration { searchBusy = false } }
        do {
            let results = try await client.searchMemories(q)
            guard generation == searchGeneration else { return }
            searchResults = results
        } catch {
            guard generation == searchGeneration else { return }
            self.error = error.localizedDescription
        }
    }

    func clearSearch() {
        searchGeneration += 1
        searchBusy = false
        query = ""
        searchResults = nil
    }

    func delete(_ id: String) async {
        do {
            try await client.deleteMemory(id: id)
        } catch {
            self.error = error.localizedDescription
            return
        }
        searchResults?.removeAll { $0.id == id }
        // The total goes with the row, or the pager's range drifts from what is shown.
        if var page {
            let before = page.items.count
            page.items.removeAll { $0.id == id }
            if page.items.count < before { page.total = max(0, page.total - 1) }
            self.page = page
        }
    }

    func addNote() async {
        let content = note.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !content.isEmpty else { return }
        addingNote = true
        defer { addingNote = false }
        do {
            try await client.addMemoryNote(content)
        } catch {
            self.error = error.localizedDescription
            return
        }
        note = ""
        searchResults = nil
        load()
    }

    func ingest() async {
        let url = ingestURL.trimmingCharacters(in: .whitespacesAndNewlines)
        let text = ingestText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !url.isEmpty || !text.isEmpty else { return }
        status = nil
        ingesting = true
        defer { ingesting = false }
        error = nil
        do {
            let result = url.isEmpty ? try await client.ingestMemory(text: text)
                : try await client.ingestMemory(url: url)
            status = "Ingested \(result.chunks) chunk(s) from \(result.source)."
            ingestURL = ""
            ingestText = ""
            load()
        } catch {
            status = nil
            self.error = error.localizedDescription
        }
    }

    /// Summarizes with the chat's last-used model, so the recap matches the
    /// provider the user already set up.
    func runRecap(_ range: RecapRange) async {
        recapBusy = true
        error = nil
        defer { recapBusy = false }
        let pick = app.chat?.savedPick
        do {
            recap = try await client.memoryRecap(range, provider: pick?.provider, model: pick?.model)
        } catch {
            self.error = error.localizedDescription
        }
    }
}

// MARK: - Activity

/// The raw activity log, a page at a time: it grows with everything the user
/// does, and the tab is for checking what was recorded, not scrolling it all.
@MainActor @Observable
final class MemoryEventsModel {
    static let pageSize = 50

    private let client: YarvisClient
    private(set) var types: [String] = []
    private var typesLoaded = false
    /// The domain filter, or "" for all activity.
    var domain = "" {
        didSet {
            guard domain != oldValue else { return }
            // The old domain's rows would sit under the new filter until the answer lands.
            page = nil
            // Resetting the offset loads on its own.
            if offset == 0 { load() } else { offset = 0 }
        }
    }
    var query = ""
    private(set) var applied = ""
    var range = EventRange() {
        didSet {
            guard range != oldValue else { return }
            page = nil
            if offset == 0 { load() } else { offset = 0 }
        }
    }
    var offset = 0 {
        didSet { if offset != oldValue { load() } }
    }
    private(set) var page: ListPage<EventRecord>?
    private(set) var refreshing = false
    private(set) var typesError: String?
    private(set) var error: String?
    var generation = 0

    init(client: YarvisClient) {
        self.client = client
    }

    var domains: [String] { eventDomains(types) }
    var total: Int { page?.total ?? 0 }
    var shownTo: Int { min(offset + Self.pageSize, total) }
    var loading: Bool { page == nil && error == nil }

    func resync() {
        if page != nil { load() }
    }

    func apply() {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let changed = q != applied
        applied = q
        // Resetting the offset loads on its own, now with the new search.
        if offset != 0 { offset = 0 } else if changed { load() }
    }

    func load() {
        if !typesLoaded { loadTypes() }
        // The API filters by exact type, so a domain expands to its types. One
        // picked before they arrive waits, or it would show everything under
        // a filtered heading.
        let selected = domain.isEmpty ? nil : types.filter { eventDomain($0) == domain }
        if let selected, selected.isEmpty { return }
        generation += 1
        let generation = generation
        // The generation has moved, so an answer in flight for the old range is dropped.
        if range.isReversed {
            refreshing = false
            error = nil
            return
        }
        let (search, range, offset) = (applied, range, offset)
        refreshing = true
        Task {
            do {
                let page = try await client.events(types: selected, search: search, range: range,
                                                   limit: Self.pageSize, offset: offset)
                guard generation == self.generation else { return }
                self.page = page
                error = nil
            } catch {
                guard generation == self.generation else { return }
                self.error = error.localizedDescription
            }
            refreshing = false
        }
    }

    private func loadTypes() {
        typesLoaded = true
        Task {
            do {
                types = try await client.eventTypes()
                typesError = nil
                if !domain.isEmpty { load() }
            } catch {
                // Asked again next time, so a passing failure doesn't disable the filter.
                typesLoaded = false
                typesError = error.localizedDescription
            }
        }
    }
}

// MARK: - Agent todos

/// The assistant's own todo list, read-mostly: the user can close or drop
/// what it got wrong, and the agent drives the rest through its tools.
@MainActor @Observable
final class AgentTodosModel {
    private let client: YarvisClient
    var showClosed = false {
        didSet { if showClosed != oldValue { todos = nil; load() } }
    }
    private(set) var todos: [AgentTodo]?
    private(set) var refreshing = false
    private(set) var error: String?
    var generation = 0

    init(client: YarvisClient) {
        self.client = client
    }

    var loading: Bool { todos == nil && error == nil }

    func resync() {
        if todos != nil { load() }
    }

    func load() {
        generation += 1
        let generation = generation
        let statuses = showClosed ? TodoStatus.open + TodoStatus.closed : TodoStatus.open
        refreshing = true
        Task {
            do {
                let todos = try await client.agentTodos(statuses: statuses)
                guard generation == self.generation else { return }
                self.todos = todos
                error = nil
            } catch {
                guard generation == self.generation else { return }
                self.error = error.localizedDescription
            }
            refreshing = false
        }
    }

    func markDone(_ id: String) async {
        await act { try await self.client.setAgentTodoStatus(id: id, .done) }
    }

    func delete(_ id: String) async {
        await act { try await self.client.deleteAgentTodo(id: id) }
    }

    private func act(_ action: () async throws -> Void) async {
        do {
            try await action()
            load()
        } catch {
            self.error = error.localizedDescription
        }
    }
}

// MARK: - Artifacts

/// Documents the assistant wrote. Read-only apart from delete; the agent
/// edits them through its tools.
@MainActor @Observable
final class MemoryArtifactsModel {
    private unowned let app: AppModel
    private let client: YarvisClient
    private(set) var artifacts: [ArtifactSummary]?
    private(set) var refreshing = false
    private(set) var listError: String?
    private(set) var selectedId: String?
    private(set) var selectedArtifact: Artifact?
    private(set) var selectedLoading = false
    private(set) var selectedError: String?
    private(set) var checked: Set<String> = []
    /// A bulk delete can't be undone, so it takes a second click. The ids are
    /// fixed when it asks, so a list refresh can't change what was agreed to.
    var confirmIds: [String]?
    private(set) var deleting = false
    private(set) var deleteError: String?
    var generation = 0
    private var selectionGeneration = 0

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
    }

    var list: [ArtifactSummary] { artifacts ?? [] }
    var loading: Bool { artifacts == nil && listError == nil }
    var selected: ArtifactSummary? { list.first { $0.id == selectedId } }
    /// Only ticks on artifacts still listed count, so the number matches what's shown.
    var checkedIds: [String] { list.filter { checked.contains($0.id) }.map(\.id) }
    var allChecked: Bool { !list.isEmpty && checkedIds.count == list.count }

    func resync() {
        if artifacts != nil { load() }
    }

    func load() {
        generation += 1
        let generation = generation
        refreshing = true
        Task {
            do {
                let list = try await client.artifacts()
                guard generation == self.generation else { return }
                artifacts = list
                listError = nil
                reloadSelectedIfChanged()
            } catch {
                guard generation == self.generation else { return }
                listError = error.localizedDescription
            }
            refreshing = false
        }
    }

    /// Picking the open artifact again only does something when it failed to
    /// load, as a retry.
    func select(_ id: String) {
        guard id != selectedId || selectedError != nil else { return }
        selectedId = id
        selectedArtifact = nil
        loadSelected()
    }

    /// An artifact the agent changed since it was opened is read again.
    private func reloadSelectedIfChanged() {
        guard let selected, let open = selectedArtifact, open.updatedAt != selected.updatedAt else { return }
        loadSelected()
    }

    private func loadSelected() {
        guard let id = selectedId else { return }
        selectionGeneration += 1
        let generation = selectionGeneration
        selectedLoading = selectedArtifact == nil
        selectedError = nil
        Task {
            do {
                let artifact = try await client.artifact(id: id)
                guard generation == selectionGeneration else { return }
                selectedArtifact = artifact
            } catch {
                guard generation == selectionGeneration else { return }
                selectedError = error.localizedDescription
            }
            selectedLoading = false
        }
    }

    func toggle(_ id: String) {
        confirmIds = nil
        if checked.contains(id) { checked.remove(id) } else { checked.insert(id) }
    }

    func toggleAll() {
        confirmIds = nil
        checked = allChecked ? [] : Set(list.map(\.id))
    }

    func askToDeleteChecked() {
        confirmIds = checkedIds
    }

    func removeOne(_ id: String) async {
        await remove([id]) { try await self.client.deleteArtifact(id: id) }
    }

    func removeConfirmed(_ ids: [String]) async {
        await remove(ids) { try await self.client.deleteArtifacts(ids: ids) }
    }

    private func remove(_ ids: [String], _ action: () async throws -> Void) async {
        deleteError = nil
        deleting = true
        defer {
            deleting = false
            confirmIds = nil
        }
        do {
            try await action()
        } catch {
            deleteError = error.localizedDescription
            return
        }
        if let selectedId, ids.contains(selectedId) {
            self.selectedId = nil
            selectedArtifact = nil
        }
        checked.subtract(ids)
        load()
    }

    func openBesideChat(_ id: String) {
        app.section = .chat
        app.chat?.openArtifact(id)
    }
}

// MARK: - Projects

/// The projects the assistant tracks work against. Filled in through chat;
/// this is for seeing the state and fixing what the agent got wrong.
@MainActor @Observable
final class MemoryProjectsModel {
    private let client: YarvisClient
    private(set) var projects: [Project]?
    private(set) var selected: String?
    private(set) var overview: ProjectOverview?
    private(set) var refreshing = false
    private(set) var error: String?
    var generation = 0
    private var overviewGeneration = 0

    init(client: YarvisClient) {
        self.client = client
    }

    var list: [Project] { projects ?? [] }
    var loading: Bool { projects == nil && error == nil }

    func resync() {
        if projects != nil { load() }
    }

    func load() {
        generation += 1
        let generation = generation
        refreshing = true
        Task {
            do {
                let list = try await client.projects()
                guard generation == self.generation else { return }
                projects = list
                error = nil
                // Keep the selection if it survived, otherwise fall to the first.
                let keep = selected.flatMap { id in list.contains { $0.id == id } ? id : nil }
                select(keep ?? list.first?.id, force: true)
            } catch {
                guard generation == self.generation else { return }
                self.error = error.localizedDescription
            }
            refreshing = false
        }
    }

    func select(_ id: String?, force: Bool = false) {
        guard force || id != selected else { return }
        if id != selected { overview = nil }
        selected = id
        loadOverview()
    }

    private func loadOverview() {
        overviewGeneration += 1
        let generation = overviewGeneration
        guard let id = selected else {
            overview = nil
            return
        }
        Task {
            do {
                let overview = try await client.project(id: id)
                guard generation == overviewGeneration else { return }
                self.overview = overview
                error = nil
            } catch {
                guard generation == overviewGeneration else { return }
                self.error = error.localizedDescription
            }
        }
    }

    func setStatus(_ status: ProjectStatus) async {
        guard let id = overview?.project.id else { return }
        do {
            try await client.setProjectStatus(id: id, status)
            load()
        } catch {
            self.error = error.localizedDescription
        }
    }

    func finishItem(_ itemId: String) async {
        do {
            try await client.finishProjectItem(id: itemId)
            loadOverview()
        } catch {
            self.error = error.localizedDescription
        }
    }
}

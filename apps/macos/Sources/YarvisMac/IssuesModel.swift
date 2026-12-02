import Foundation
import Observation
import YarvisClient

/// A provider list read from GitHub, JIRA or Azure, all of which rate-limit,
/// is served without a reload for this long, as the web's `PROVIDER_FRESHNESS`.
private let providerFreshness: TimeInterval = 60

/// The Issues page: a toggle between GitHub, JIRA and Azure Boards, each
/// with its own lists, detail view and Start work flow.
@MainActor @Observable
final class IssuesModel {
    var provider: IssueProvider = .github {
        didSet { if provider != oldValue { appeared() } }
    }
    let github: GithubIssuesModel
    let jira: TrackerIssuesModel
    let azure: TrackerIssuesModel

    init(app: AppModel, client: YarvisClient) {
        github = GithubIssuesModel(app: app, client: client)
        jira = TrackerIssuesModel(kind: .jira, app: app, client: client)
        azure = TrackerIssuesModel(kind: .azure, app: app, client: client)
    }

    func appeared() {
        switch provider {
        case .github: github.appeared()
        case .jira: jira.appeared()
        case .azure: azure.appeared()
        }
    }

    func handle(_ event: ServerEvent) {
        if event.kind == "sidecar.started" { resync() }
    }

    /// Drops what's loaded so the next visit reads it again.
    func resync() {
        github.stale()
        jira.stale()
        azure.stale()
    }

    func stop() {
        github.stop()
        jira.stop()
        azure.stop()
    }
}

/// Starting work on a GitHub issue: create the workspace, link the issue,
/// then open the workspace. The sidecar starts Claude on the issue once
/// it's provisioned, so nothing here waits on that.
@MainActor @Observable
final class GithubStartWork {
    private unowned let app: AppModel
    private let client: YarvisClient
    private let onStarted: @MainActor () -> Void

    /// The issue starting, so a list marks only that row busy.
    private(set) var startingKey: String?
    private(set) var error: String?
    private(set) var warnings: [String] = []

    init(app: AppModel, client: YarvisClient, onStarted: @escaping @MainActor () -> Void) {
        self.app = app
        self.client = client
        self.onStarted = onStarted
    }

    /// `body` is the detail view's copy; a list row has none, so it's fetched.
    func start(_ issue: IssueSummary, title: String? = nil, body: String? = nil) async {
        let key = issue.key
        startingKey = key
        error = nil
        warnings = []
        defer { if startingKey == key { startingKey = nil } }
        do {
            let text: String
            if let body {
                text = body
            } else {
                text = try await client.issueDetail(sourceKey: issue.sourceKey, externalId: issue.externalId).body
            }
            let result = try await client.startWork(issue, title: title ?? issue.title, body: text)
            warnings = result.warnings
            onStarted()
            app.workspaces?.resync()
            app.openWorkspace(id: result.workspaceId)
        } catch {
            self.error = error.localizedDescription
        }
    }
}

/// The GitHub view: issues assigned to the user, every open issue in the
/// repos set to pull issues, and saved search filters.
@MainActor @Observable
final class GithubIssuesModel {
    enum Tab: String, CaseIterable, Identifiable {
        case assigned, all, filters
        var id: String { rawValue }
        var title: String {
            switch self {
            case .assigned: return "Assigned to me"
            case .all: return "All open"
            case .filters: return "Filters"
            }
        }
    }

    private unowned let app: AppModel
    let client: YarvisClient

    var tab: Tab = .assigned
    /// Nil until the first read answers.
    private(set) var repos: [IssueRepo]?
    private(set) var assigned: [IssueSummary] = []
    private(set) var all: [IssueSummary] = []
    private(set) var filters: [IssueFilter] = []
    private(set) var starred: Set<String> = []
    private(set) var links: [String: IssueLink] = [:]
    private(set) var filterResults: [IssueSummary]?
    var newFilterName = ""
    var newFilterQuery = ""
    private(set) var loading = false
    private(set) var error: String?
    var selected: GithubIssueDetailModel?
    var creating = false
    private(set) var startFlow: GithubStartWork!
    private var loadedAt: Date?
    private var generation = 0
    private var filterGeneration = 0
    /// Stars being added or removed, so a double click doesn't send both.
    private var starring: Set<String> = []

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
        startFlow = GithubStartWork(app: app, client: client) { [weak self] in self?.loadLinks() }
    }

    func stop() { generation += 1 }
    func stale() { loadedAt = nil }

    func appeared() {
        if let loadedAt, Date().timeIntervalSince(loadedAt) < providerFreshness { return }
        refresh()
    }

    /// Reads every list again, the web's ↻ Refresh.
    func refresh() {
        generation += 1
        let generation = generation
        loading = true
        Task {
            do {
                let repos = try await client.issueRepos()
                guard generation == self.generation else { return }
                self.repos = repos
                // The lists mean nothing until some repo pulls issues, so they
                // aren't asked for until then.
                if !repos.isEmpty {
                    async let assigned = client.issuesAssigned()
                    async let all = client.issuesAll()
                    async let filters = client.issueFilters(.github)
                    async let stars = client.issueStars(.github)
                    async let links = client.issueLinks(.github)
                    let loaded = try await (assigned, all, filters, stars, links)
                    guard generation == self.generation else { return }
                    self.assigned = loaded.0
                    self.all = loaded.1
                    self.filters = loaded.2
                    starred = Set(loaded.3.map(\.key))
                    self.links = Dictionary(loaded.4.map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })
                }
                error = nil
                loadedAt = Date()
            } catch {
                guard generation == self.generation else { return }
                self.error = error.localizedDescription
            }
            loading = false
        }
    }

    func loadLinks() {
        Task {
            guard let rows = try? await client.issueLinks(.github) else { return }
            links = Dictionary(rows.map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })
        }
    }

    func count(_ tab: Tab) -> Int? {
        switch tab {
        case .assigned: return assigned.count
        case .all: return all.count
        case .filters: return nil
        }
    }

    func isStarred(_ issue: IssueSummary) -> Bool { starred.contains(issue.key) }
    func link(_ issue: IssueSummary) -> IssueLink? { links[issue.key] }
    func isStarting(_ issue: IssueSummary) -> Bool { startFlow.startingKey == issue.key }

    func toggleStar(_ issue: IssueSummary) {
        guard !starring.contains(issue.key) else { return }
        starring.insert(issue.key)
        let wasStarred = isStarred(issue)
        Task {
            defer { starring.remove(issue.key) }
            do {
                if wasStarred { try await client.removeIssueStar(issue) } else { try await client.addIssueStar(issue) }
                starred = Set(try await client.issueStars(.github).map(\.key))
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    func startWork(_ issue: IssueSummary) {
        Task { await startFlow.start(issue) }
    }

    func open(_ issue: IssueSummary) {
        selected = GithubIssueDetailModel(summary: issue, app: app, client: client,
                                          onStarted: { [weak self] in self?.loadLinks() },
                                          onChanged: { [weak self] in self?.refresh() })
    }

    func runFilter(_ query: String) {
        filterGeneration += 1
        let generation = filterGeneration
        Task {
            do {
                let results = try await client.issuesSearch(query)
                guard generation == filterGeneration else { return }
                filterResults = results
            } catch {
                guard generation == filterGeneration else { return }
                self.error = error.localizedDescription
            }
        }
    }

    func addFilter() {
        let name = newFilterName.trimmingCharacters(in: .whitespaces)
        let query = newFilterQuery.trimmingCharacters(in: .whitespaces)
        guard !name.isEmpty, !query.isEmpty else { return }
        Task {
            do {
                try await client.createIssueFilter(.github, name: name, query: query)
                newFilterName = ""
                newFilterQuery = ""
                filters = try await client.issueFilters(.github)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    func deleteFilter(_ filter: IssueFilter) {
        Task {
            do {
                try await client.deleteIssueFilter(.github, id: filter.id)
                filters = try await client.issueFilters(.github)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    /// A created issue opens straight away, and the lists read again.
    /// Opening it replaces the view that hosts the sheet, so the sheet is
    /// closed here or Back would show it again.
    func created(_ issue: IssueSummary) {
        creating = false
        open(issue)
        refresh()
    }
}

/// Starting work on a JIRA ticket or Azure Boards work item. Neither is tied
/// to a repo, so the flow first loads what the dialog needs (the statuses it
/// can move to, the body for the prompt), then starts with the user's pick.
@MainActor @Observable
final class TrackerStartWork {
    let kind: IssueProvider
    private unowned let app: AppModel
    let client: YarvisClient
    private let onStarted: @MainActor () -> Void

    /// The row whose detail is loading before the dialog can open.
    private(set) var preparingId: String?
    /// The ticket in the dialog; nil when it's closed.
    var pending: StartWorkTicket?
    private(set) var starting = false
    private(set) var error: String?
    private(set) var warnings: [String] = []
    /// The detail fetch the user is still waiting on. One they moved on from
    /// must not open the dialog when it lands.
    private var awaitedId: String?

    init(kind: IssueProvider, app: AppModel, client: YarvisClient, onStarted: @escaping @MainActor () -> Void) {
        self.kind = kind
        self.app = app
        self.client = client
        self.onStarted = onStarted
    }

    /// Starts from a list row, which carries only a summary.
    func start(_ id: String) async {
        error = nil
        warnings = []
        preparingId = id
        awaitedId = id
        defer { if preparingId == id { preparingId = nil } }
        do {
            let ticket: StartWorkTicket = kind == .jira
                ? StartWorkTicket(jira: try await client.jiraIssueDetail(id))
                : StartWorkTicket(boards: try await client.boardsItemDetail(id))
            if awaitedId == id { pending = ticket }
        } catch {
            if awaitedId == id { self.error = error.localizedDescription }
        }
    }

    /// Starts from the detail view, which already holds the ticket.
    func start(with ticket: StartWorkTicket) {
        error = nil
        warnings = []
        pending = ticket
    }

    func confirm(_ choice: StartWorkChoice) async {
        guard let pending else { return }
        starting = true
        error = nil
        warnings = []
        defer { starting = false }
        do {
            let result = kind == .jira
                ? try await client.jiraStartWork(pending, choice)
                : try await client.boardsStartWork(pending, choice)
            warnings = result.warnings
            self.pending = nil
            onStarted()
            app.workspaces?.resync()
            app.openWorkspace(id: result.workspaceId)
        } catch {
            // The dialog stays open so the choice survives a retry.
            self.error = error.localizedDescription
        }
    }

    func cancel() {
        awaitedId = nil
        pending = nil
        preparingId = nil
    }

    func isStarting(_ issue: IssueSummary) -> Bool {
        preparingId == issue.externalId || pending?.externalId == issue.externalId
    }
}

/// The JIRA and Azure Boards views, which work the same way: assigned to
/// and created by the user, a search, and starred items, grouped by project
/// and status.
@MainActor @Observable
final class TrackerIssuesModel {
    enum Tab: String, CaseIterable, Identifiable {
        case assigned, created, search, starred
        var id: String { rawValue }
        var title: String {
            switch self {
            case .assigned: return "Assigned to me"
            case .created: return "Created by me"
            case .search: return "Search"
            case .starred: return "Starred"
            }
        }
    }

    let kind: IssueProvider
    private unowned let app: AppModel
    let client: YarvisClient

    var tab: Tab = .assigned {
        didSet { if tab == .starred, oldValue != .starred { loadStarred() } }
    }
    /// Nil until the probe answers.
    private(set) var configured: Bool?
    private(set) var assigned: [IssueSummary] = []
    private(set) var created: [IssueSummary] = []
    private(set) var filters: [IssueFilter] = []
    private(set) var stars: [IssueStar] = []
    private(set) var links: [String: IssueLink] = [:]
    private(set) var starredIssues: [IssueSummary] = []
    var searchText = ""
    private(set) var searchResults: [IssueSummary]?
    var newFilterName = ""
    /// True with nothing to show yet; `refreshing` covers a reload behind
    /// lists already on screen.
    private(set) var loading = false
    private(set) var refreshing = false
    private var listError: String?
    private var searchError: String?
    var selected: TrackerDetailSelection?
    var creating = false
    private(set) var startFlow: TrackerStartWork!
    private var loadedAt: Date?
    private var generation = 0
    private var searchGeneration = 0
    private var starredGeneration = 0
    /// Stars being added or removed, so a double click doesn't send both.
    private var starring: Set<String> = []

    init(kind: IssueProvider, app: AppModel, client: YarvisClient) {
        self.kind = kind
        self.app = app
        self.client = client
        startFlow = TrackerStartWork(kind: kind, app: app, client: client) { [weak self] in self?.loadLinks() }
    }

    /// A failed search or starred lookup is shown over a list error.
    var error: String? { searchError ?? listError }

    func stop() { generation += 1 }
    func stale() { loadedAt = nil }

    func appeared() {
        if let loadedAt, Date().timeIntervalSince(loadedAt) < providerFreshness { return }
        refresh()
    }

    func refresh() {
        generation += 1
        let generation = generation
        loading = assigned.isEmpty && created.isEmpty
        refreshing = true
        Task {
            defer {
                if generation == self.generation {
                    loading = false
                    refreshing = false
                }
            }
            // Probed first, so "not configured" reads apart from the tracker
            // being down, and the lists aren't asked for until it answers.
            do {
                try await (kind == .jira ? client.jiraViewer() : client.boardsViewer())
                guard generation == self.generation else { return }
                configured = true
            } catch {
                guard generation == self.generation else { return }
                if isNotConfigured(error) {
                    configured = false
                } else {
                    listError = error.localizedDescription
                }
                return
            }
            do {
                async let assigned = kind == .jira ? client.jiraAssigned() : client.boardsAssigned()
                async let created = kind == .jira ? client.jiraCreated() : client.boardsCreated()
                async let filters = client.issueFilters(kind)
                async let stars = client.issueStars(kind)
                async let links = client.issueLinks(kind)
                let loaded = try await (assigned, created, filters, stars, links)
                guard generation == self.generation else { return }
                self.assigned = loaded.0
                self.created = loaded.1
                self.filters = loaded.2
                self.stars = loaded.3
                self.links = Dictionary(loaded.4.map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })
                listError = nil
                loadedAt = Date()
                if tab == .starred { loadStarred() }
            } catch {
                guard generation == self.generation else { return }
                listError = error.localizedDescription
            }
        }
    }

    func loadLinks() {
        Task {
            guard let rows = try? await client.issueLinks(kind) else { return }
            links = Dictionary(rows.map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })
        }
    }

    /// Reads starred items as full rows (status, labels, assignee) in one call.
    func loadStarred() {
        let jql = kind == .jira ? starredJiraJQL(stars) : nil
        let ids = kind == .azure ? starredWorkItemIds(stars) : []
        starredGeneration += 1
        let generation = starredGeneration
        guard jql != nil || !ids.isEmpty else {
            starredIssues = []
            return
        }
        searchError = nil
        Task {
            do {
                let issues = if let jql { try await client.jiraSearch(jql: jql) } else { try await client.boardsItems(ids) }
                guard generation == starredGeneration else { return }
                starredIssues = issues
            } catch {
                guard generation == starredGeneration else { return }
                searchError = error.localizedDescription
            }
        }
    }

    func count(_ tab: Tab) -> Int? {
        switch tab {
        case .assigned: return assigned.count
        case .created: return created.count
        case .starred: return stars.count
        case .search: return nil
        }
    }

    func isStarred(_ issue: IssueSummary) -> Bool { stars.contains { $0.key == issue.key } }
    func link(_ issue: IssueSummary) -> IssueLink? { links[issue.key] }

    func toggleStar(_ issue: IssueSummary) {
        guard !starring.contains(issue.key) else { return }
        starring.insert(issue.key)
        let wasStarred = isStarred(issue)
        Task {
            defer { starring.remove(issue.key) }
            do {
                if wasStarred { try await client.removeIssueStar(issue) } else { try await client.addIssueStar(issue) }
                stars = try await client.issueStars(kind)
                if tab == .starred { loadStarred() }
            } catch {
                listError = error.localizedDescription
            }
        }
    }

    func startWork(_ issue: IssueSummary) {
        Task { await startFlow.start(issue.externalId) }
    }

    /// Opening an item abandons a start begun on another row, so its dialog
    /// doesn't spring open on the way back.
    func open(_ issue: IssueSummary) {
        startFlow.cancel()
        let onStarted: @MainActor () -> Void = { [weak self] in self?.loadLinks() }
        selected = kind == .jira
            ? .jira(JiraIssueDetailModel(summary: issue, app: app, client: client, onStarted: onStarted))
            : .azure(BoardsItemDetailModel(summary: issue, app: app, client: client, onStarted: onStarted))
    }

    func submitSearch() {
        let text = searchText.trimmingCharacters(in: .whitespaces)
        guard !text.isEmpty else { return }
        searchError = nil
        // A bare key or id opens that item; anything else is a query.
        if kind == .jira, isJiraIssueKey(text) {
            open(jiraSummaryForKey(text))
            return
        }
        if kind == .azure, let id = workItemId(text) {
            open(boardsSummaryForId(id))
            return
        }
        runSearch(text)
    }

    func runSearch(_ query: String) {
        searchError = nil
        searchGeneration += 1
        let generation = searchGeneration
        Task {
            do {
                let results = kind == .jira ? try await client.jiraSearch(jql: query) : try await client.boardsSearch(query)
                guard generation == searchGeneration else { return }
                searchResults = results
            } catch {
                guard generation == searchGeneration else { return }
                searchError = error.localizedDescription
            }
        }
    }

    func runFilter(_ filter: IssueFilter) {
        searchText = filter.query
        runSearch(filter.query)
    }

    func saveFilter() {
        let name = newFilterName.trimmingCharacters(in: .whitespaces)
        let query = searchText.trimmingCharacters(in: .whitespaces)
        guard !name.isEmpty, !query.isEmpty else { return }
        Task {
            do {
                try await client.createIssueFilter(kind, name: name, query: query)
                newFilterName = ""
                filters = try await client.issueFilters(kind)
            } catch {
                searchError = error.localizedDescription
            }
        }
    }

    func deleteFilter(_ filter: IssueFilter) {
        Task {
            do {
                try await client.deleteIssueFilter(kind, id: filter.id)
                filters = try await client.issueFilters(kind)
            } catch {
                searchError = error.localizedDescription
            }
        }
    }

    var emptyText: (assigned: String, created: String, starred: String) {
        kind == .jira
            ? ("No open issues assigned to you.", "No open issues reported by you.", "No starred issues.")
            : ("No open work items assigned to you.", "No open work items created by you.", "No starred work items.")
    }

    var searchPlaceholder: String {
        kind == .jira
            ? "JQL, e.g. project = PROJ AND status = 'In Progress' — or an issue key like PROJ-45"
            : "Title text, a work item id like 1234, or WIQL starting with SELECT"
    }

    var saveFilterPlaceholder: String { kind == .jira ? "Save this JQL as…" : "Save this search as…" }

    var notConfiguredText: String {
        kind == .jira
            ? "JIRA isn’t configured. Add your JIRA base URL, email, and API token in Settings → Credentials "
                + "to see your issues here."
            : "Azure Boards isn’t configured. It uses the same Azure DevOps organization URL and personal access "
                + "token as the PR dashboard: add them in Settings → Credentials. The token needs the Work Items "
                + "(Read & write) scope."
    }
}

/// Which tracker's detail view is open.
enum TrackerDetailSelection {
    case jira(JiraIssueDetailModel)
    case azure(BoardsItemDetailModel)
}

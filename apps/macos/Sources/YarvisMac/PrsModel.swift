import Foundation
import Observation
import YarvisClient

/// The PRs page: which providers work, the lists for the one showing, stars,
/// saved filters, and the PR open in the detail.
@MainActor @Observable
final class PrsModel {
    private unowned let app: AppModel
    private let client: YarvisClient
    private let serverDefaults: ServerDefaults
    /// Off for an Omni widget, which mustn't move the PRs page's remembered place.
    private let persistsPlace: Bool
    /// Set once the page has been on screen; until then a resync has nothing to refresh.
    private var started = false
    /// Counts resyncs, so the merge queue's section can load again while it is on screen.
    private(set) var resyncs = 0

    /// Nil until the probe answers. A probe that threw sets the error and keeps the last answer.
    private(set) var githubProbe: GithubProbe?
    private(set) var azureProbe: AzureProbe?
    private(set) var githubProbeError: String?
    private(set) var azureProbeError: String?
    private var githubProbing = false
    private var azureProbing = false

    private(set) var provider: PrProvider
    private(set) var tab: PrsTab {
        didSet {
            if tab != oldValue { savePlace() }
            if tab == .reviewing { loadReviewing() }
        }
    }

    struct Lists: Equatable {
        var mine: [PrSummary] = []
        var review: [PrSummary] = []
        var githubFilters: [GithubFilter] = []
        var azureFilters: [AzureFilter] = []
    }

    /// Per provider, so switching back shows the last lists while they reload.
    private(set) var lists: [PrProvider: Lists] = [:]
    private(set) var stars: [PrProvider: Set<String>] = [:]
    private(set) var reviewing: ReviewingList?
    private(set) var reviewingLoading = false
    private(set) var filterSearch = PrFilterSearch()
    let mergeQueue: MergeQueueModel
    /// PRs opened lately on any device, newest first.
    private(set) var recent: [RecentPr] = []
    private(set) var recentError: String?
    private(set) var openingRecent = false
    /// Kept across launches. A view preference, so one value for every server.
    var recentCollapsed = UserDefaults.standard.bool(forKey: "prs.recentCollapsed") {
        didSet { UserDefaults.standard.set(recentCollapsed, forKey: "prs.recentCollapsed") }
    }
    /// A load running behind lists already on screen, or the first one.
    private(set) var refreshing = 0
    /// Why the lists didn't load.
    private(set) var listsError: String?
    private(set) var reviewingError: String?
    /// A star or review workspace action that failed.
    private(set) var actionError: String?

    /// The cheap per-row status, GitHub only, keyed by `PrRef.key`.
    private(set) var rowStatus: [String: PrStatus] = [:]
    struct RowStatusFailure {
        var ref: PrRef
        var message: String
    }
    /// Rows whose status couldn't be read, by the same key. Asked again on the next reload.
    private(set) var rowStatusFailures: [String: RowStatusFailure] = [:]
    private var rowStatusAsked: Set<String> = []

    /// Narrows every list on the page; see `filterPrs`.
    var listFilter = ""
    /// The row the arrow keys move and Return opens, by `PrRef.key`. Set to
    /// the PR last opened, so Back lands on it.
    private(set) var selectedKey: String?
    /// Reviewing's halves, here rather than in the view so the arrow keys
    /// skip a folded one.
    var reviewingInProgressOpen = true
    var reviewingCompleteOpen = false

    /// Repo groups the user folded, shared by every list and kept across launches.
    private(set) var collapsedRepos: Set<String>
    private static let collapsedKey = "prs.collapsedRepos"

    private(set) var detail: PrsDetailModel?
    /// The PR restored at launch. Opening it again from a list counts as a view.
    private var restoredSelection: PrSummary?

    private var generation = 0

    init(app: AppModel, client: YarvisClient, mergeQueue: MergeQueueModel, persistsPlace: Bool = true) {
        self.app = app
        self.client = client
        self.persistsPlace = persistsPlace
        self.mergeQueue = mergeQueue
        serverDefaults = ServerDefaults(server: client.baseURL)
        let place = persistsPlace ? PrsPlace.restored(from: serverDefaults.data("prs.place")) : PrsPlace()
        provider = place.provider
        tab = place.tab
        let collapsed = serverDefaults.data(Self.collapsedKey).flatMap { try? JSONDecoder().decode([String].self, from: $0) }
        collapsedRepos = Set(collapsed ?? [])
        if let selected = place.selected {
            restoredSelection = selected
            detail = PrsDetailModel(client: client, server: client.baseURL, app: app, summary: selected)
        }
    }

    func stop() {
        generation += 1
        detail?.stop()
    }

    /// The server may have restarted or events were missed: ask everything again.
    /// The last probe answers stay until new ones arrive, so a re-probe that
    /// fails doesn't turn a working provider into "none configured".
    func resync() {
        guard started else { return }
        rowStatusAsked = []
        rowStatusFailures = [:]
        if !githubProbing { probeGithub() }
        if !azureProbing { probeAzure() }
        reloadLists()
        loadRecent()
        resyncs += 1
        if tab == .reviewing { loadReviewing() }
    }

    // MARK: Providers

    var available: Set<PrProvider> {
        var out = Set<PrProvider>()
        if githubProbe == .working { out.insert(.github) }
        if azureProbe == .working { out.insert(.azure) }
        return out
    }

    var probeComplete: Bool { !githubProbing && !azureProbing && (githubProbe != nil || githubProbeError != nil)
        && (azureProbe != nil || azureProbeError != nil) }

    /// The toggle shows only when more than one provider works.
    var visibleProviders: [PrProvider] { PrProvider.allCases.filter(available.contains) }

    var tabs: [PrsTab] { prsTabs(for: provider) }

    /// The page came on screen: probe what hasn't answered, then reload the lists behind what is shown.
    func appeared() {
        started = true
        if githubProbe == nil && !githubProbing { probeGithub() }
        if azureProbe == nil && !azureProbing { probeAzure() }
        reloadLists()
        if tab == .reviewing { loadReviewing() }
    }

    private func probeGithub() {
        githubProbing = true
        Task {
            do {
                githubProbe = try await client.githubProbe()
                githubProbeError = nil
            } catch {
                githubProbeError = error.localizedDescription
            }
            githubProbing = false
            probeSettled(.github)
        }
    }

    private func probeAzure() {
        azureProbing = true
        Task {
            do {
                azureProbe = try await client.azureProbe()
                azureProbeError = nil
            } catch {
                azureProbeError = error.localizedDescription
            }
            azureProbing = false
            probeSettled(.azure)
        }
    }

    /// Loads the lists once the showing provider's probe passes, and once
    /// both are in, moves off a provider that turned out not to work.
    private func probeSettled(_ probed: PrProvider) {
        if probed == provider && available.contains(provider) {
            reloadLists()
            if tab == .reviewing { loadReviewing() }
        }
        guard probeComplete, let next = fallbackProvider(current: provider, available: available) else { return }
        provider = next
        filterSearch.clear()
        // A restored PR the new provider can't read would sit on a detail that only errors.
        if let detail, detail.ref.prProvider != next { closeDetail() }
        if !tabs.contains(tab) { tab = .mine }
        savePlace()
        reloadLists()
    }

    /// The user's provider switch. The open PR and filter results belong to the old one.
    func selectProvider(_ next: PrProvider) {
        guard next != provider else { return }
        provider = next
        filterSearch.clear()
        listsError = nil
        closeDetail()
        if !tabs.contains(tab) { tab = .mine }
        savePlace()
        reloadLists()
    }

    func selectTab(_ next: PrsTab) { tab = next }

    /// The queue is GitHub-only, and sits at the top of My PRs.
    var showsMergeQueue: Bool { tab == .mine && provider == .github && available.contains(.github) }

    // MARK: Lists

    var currentLists: Lists { lists[provider] ?? Lists() }

    func reloadLists() {
        guard available.contains(provider) else { return }
        // A row whose status failed asks again with the lists.
        for failure in rowStatusFailures.values { fetchRowStatus(failure.ref) }
        let (provider, generation) = (provider, generation)
        refreshing += 1
        Task { [client] in
            defer { refreshing -= 1 }
            do {
                let loaded: Lists
                switch provider {
                case .github:
                    // Needs review runs the user's own query (Settings → PR review).
                    let config = try await client.githubPrConfig()
                    async let mine = client.githubSearch(githubMyPrsQuery)
                    async let review = client.githubSearch(config.reviewQuery)
                    async let filters = client.githubFilters()
                    loaded = Lists(mine: try await mine, review: try await review, githubFilters: try await filters)
                case .azure:
                    loaded = Lists(mine: try await client.azureSearch(scope: .mine),
                                   review: try await client.azureSearch(scope: .review),
                                   azureFilters: try await client.azureFilters())
                }
                guard generation == self.generation else { return }
                if lists[provider] != loaded { lists[provider] = loaded }
                if provider == self.provider { listsError = nil }
            } catch {
                guard generation == self.generation, provider == self.provider else { return }
                listsError = error.localizedDescription
            }
        }
        loadStars(provider)
    }

    private func loadStars(_ provider: PrProvider) {
        Task { [client] in
            do {
                let keys = Set(try await client.prStars(provider).map(\.ref.key))
                if stars[provider] != keys { stars[provider] = keys }
            } catch {
                if provider == self.provider { actionError = error.localizedDescription }
            }
        }
    }

    /// The Reviewing list costs several GitHub round trips, so it loads only on its tab.
    func loadReviewing() {
        guard provider == .github, available.contains(.github), !reviewingLoading else { return }
        reviewingLoading = true
        let generation = generation
        Task { [client] in
            defer { reviewingLoading = false }
            do {
                let list = try await client.githubReviewing()
                guard generation == self.generation else { return }
                if reviewing != list { reviewing = list }
                reviewingError = nil
            } catch {
                guard generation == self.generation else { return }
                reviewingError = error.localizedDescription
            }
        }
    }

    /// Asks once per PR for the row's CI badge. Azure's would cost a full
    /// detail read per row, so its rows go without.
    func loadRowStatus(_ pr: PrSummary) {
        guard case .github = pr.ref, rowStatusAsked.insert(pr.ref.key).inserted else { return }
        fetchRowStatus(pr.ref)
    }

    private func fetchRowStatus(_ ref: PrRef) {
        Task { [client] in
            do {
                rowStatus[ref.key] = try await client.prStatus(ref)
                rowStatusFailures[ref.key] = nil
            } catch {
                rowStatusFailures[ref.key] = RowStatusFailure(ref: ref, message: error.localizedDescription)
            }
        }
    }

    // MARK: Keyboard and filter

    /// A list as the page shows it, after the filter.
    func filtered(_ prs: [PrSummary]) -> [PrSummary] { filterPrs(prs, query: listFilter) }

    /// The rows on the showing tab, top to bottom, as the arrow keys walk them.
    var visibleRows: [PrSummary] {
        let lists: [[PrSummary]]
        switch tab {
        case .mine: lists = [currentLists.mine]
        case .review: lists = [currentLists.review]
        case .reviewing: lists = openReviewingLists
        case .filters: lists = [filterSearch.results ?? []]
        }
        return lists.flatMap { visiblePrOrder(filtered($0), collapsed: collapsedRepos) }
    }

    /// Reviewing's halves that aren't folded.
    private var openReviewingLists: [[PrSummary]] {
        guard let reviewing else { return [] }
        var out: [[PrSummary]] = []
        if reviewingInProgressOpen { out.append(reviewing.inProgress.map(\.summary)) }
        if reviewingCompleteOpen { out.append(reviewing.complete.map(\.summary)) }
        return out
    }

    /// Picks the first row when the pick isn't showing, such as after the filter hid it.
    func ensureSelection() {
        if !visibleRows.contains(where: { $0.ref.key == selectedKey }) { moveSelection(by: 1) }
    }

    func moveSelection(by delta: Int) {
        selectedKey = stepSelection(visibleRows.map(\.ref.key), from: selectedKey, by: delta)
    }

    /// Opens the selected row; false when none is showing.
    @discardableResult
    func openSelected() -> Bool {
        guard let key = selectedKey, let pr = visibleRows.first(where: { $0.ref.key == key }) else { return false }
        open(pr)
        return true
    }

    func loadRecent() {
        Task { [client] in
            do {
                let page = try await client.events(types: ["pr.viewed"], search: nil, limit: recentPrEventsRead, offset: 0)
                let prs = recentPrs(from: page.items)
                if recent != prs { recent = prs }
                recentError = nil
            } catch {
                recentError = "Couldn't load recently viewed PRs: \(error.localizedDescription)"
            }
        }
    }

    /// The log holds no state or draft flag, and the detail would show a
    /// merged PR as awaiting review without them, so the summary is read first.
    func openRecent(_ pr: RecentPr) {
        guard !openingRecent else { return }
        openingRecent = true
        recentError = nil
        Task { [client] in
            defer { openingRecent = false }
            do {
                open(try await client.prSummary(pr.ref))
            } catch {
                recentError = "Couldn't open \(prLabel(pr.ref)): \(error.localizedDescription)"
            }
        }
    }

    func isCollapsed(_ repo: String) -> Bool { collapsedRepos.contains(repo) }

    func toggleCollapsed(_ repo: String) {
        if collapsedRepos.remove(repo) == nil { collapsedRepos.insert(repo) }
        serverDefaults.set(try? JSONEncoder().encode(collapsedRepos.sorted()), Self.collapsedKey)
    }

    // MARK: Stars

    func isStarred(_ pr: PrSummary) -> Bool { stars[pr.ref.prProvider]?.contains(pr.ref.key) ?? false }

    func toggleStar(_ pr: PrSummary) async throws {
        if isStarred(pr) {
            try await client.removePrStar(pr.ref)
        } else {
            try await client.addPrStar(pr.ref, title: pr.title, url: pr.url)
        }
        let keys = Set(try await client.prStars(pr.ref.prProvider).map(\.ref.key))
        stars[pr.ref.prProvider] = keys
    }

    /// A star from a list row, whose failure shows under the lists.
    func toggleStarFromList(_ pr: PrSummary) {
        Task {
            do {
                try await toggleStar(pr)
                actionError = nil
            } catch {
                actionError = error.localizedDescription
            }
        }
    }

    // MARK: Filters

    var newGithubFilterName = ""
    var newGithubFilterQuery = ""
    var newAzureFilterName = ""
    var newAzureFilterScope = AzureScope.mine
    var newAzureFilterProject = ""

    private func finishSearch(_ run: Int, _ read: @escaping @Sendable (YarvisClient) async throws -> [PrSummary]) {
        Task { [client] in
            do {
                filterSearch.finish(run, try await read(client))
            } catch {
                filterSearch.fail(run, error.localizedDescription)
            }
        }
    }

    func runGithubFilter(_ filter: GithubFilter) { search(filter, run: filterSearch.start(filter.id)) }

    private func search(_ filter: GithubFilter, run: Int) {
        let query = filter.query
        finishSearch(run) { try await $0.githubSearch(query) }
    }

    func runAzureFilter(_ filter: AzureFilter) { search(filter, run: filterSearch.start(filter.id)) }

    private func search(_ filter: AzureFilter, run: Int) {
        let (scope, project) = (filter.scope, filter.project)
        finishSearch(run) { try await $0.azureSearch(scope: scope, project: project) }
    }

    func addGithubFilter() {
        let name = newGithubFilterName.trimmingCharacters(in: .whitespacesAndNewlines)
        let query = newGithubFilterQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, !query.isEmpty else { return }
        let adding = filterSearch.startAdd()
        Task { [client] in
            do {
                let created = try await client.createGithubFilter(name: name, query: query)
                newGithubFilterName = ""
                newGithubFilterQuery = ""
                if let run = filterSearch.added(created.id, since: adding) { search(created, run: run) }
                reloadLists()
            } catch {
                filterSearch.failToAdd(error.localizedDescription, since: adding)
            }
        }
    }

    func addAzureFilter() {
        let name = newAzureFilterName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        let project = newAzureFilterProject.trimmingCharacters(in: .whitespacesAndNewlines)
        let scope = newAzureFilterScope
        let adding = filterSearch.startAdd()
        Task { [client] in
            do {
                let created = try await client.createAzureFilter(name: name, scope: scope, project: project.isEmpty ? nil : project)
                newAzureFilterName = ""
                newAzureFilterScope = .mine
                newAzureFilterProject = ""
                if let run = filterSearch.added(created.id, since: adding) { search(created, run: run) }
                reloadLists()
            } catch {
                filterSearch.failToAdd(error.localizedDescription, since: adding)
            }
        }
    }

    func deleteGithubFilter(_ filter: GithubFilter) async throws {
        try await client.deleteGithubFilter(id: filter.id)
        filterSearch.deleted(filter.id)
        reloadLists()
    }

    func deleteAzureFilter(_ filter: AzureFilter) async throws {
        try await client.deleteAzureFilter(id: filter.id)
        filterSearch.deleted(filter.id)
        reloadLists()
    }

    // MARK: The detail

    /// Opens a PR from a list, the locator, the recently viewed list, or a stack layer.
    func open(_ pr: PrSummary, heldStack: PrStack? = nil) {
        // A PR from the locator or the recently viewed list can be either provider's; the toggle follows
        // it only to a provider that works.
        if pr.ref.prProvider != provider, available.contains(pr.ref.prProvider) {
            provider = pr.ref.prProvider
            filterSearch.clear()
            listsError = nil
            if !tabs.contains(tab) { tab = .mine }
            reloadLists()
        }
        restoredSelection = nil
        selectedKey = pr.ref.key
        detail?.stop()
        detail = PrsDetailModel(client: client, server: client.baseURL, app: app, summary: pr, heldStack: heldStack)
        savePlace()
    }

    /// Restoring a remembered place isn't a fresh view, so only a PR opened
    /// since launch is logged.
    var detailRecordsView: Bool { detail != nil && restoredSelection == nil }

    func closeDetail() {
        detail?.stop()
        detail = nil
        restoredSelection = nil
        savePlace()
    }

    /// Holds the locator's known repos, which the PRs page shares.
    var review: ReviewModel? { app.review }

    /// Opens the PR in a review workspace, on the tab given.
    func openInReviewWorkspace(_ pr: PrSummary, title: String, tab: ReviewTabSpec.Kind? = nil) async throws {
        guard let review = app.review else { return }
        try await review.openPr(pr.ref, title: title, tab: tab)
    }

    /// Open in review workspace from a row's menu, whose failure shows under the lists.
    func openInReviewWorkspaceFromList(_ pr: PrSummary) {
        Task {
            do {
                try await openInReviewWorkspace(pr, title: pr.title)
                actionError = nil
            } catch {
                actionError = error.localizedDescription
            }
        }
    }

    private func savePlace() {
        guard persistsPlace else { return }
        let place = PrsPlace(provider: provider, tab: tab, selected: detail?.summary)
        serverDefaults.set(try? JSONEncoder().encode(place), "prs.place")
    }
}

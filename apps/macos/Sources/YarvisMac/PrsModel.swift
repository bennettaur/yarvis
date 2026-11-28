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

    /// Nil until the probe answers. A probe that threw leaves it nil and sets the error.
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
    private(set) var filterResults: [PrSummary]?
    /// A load running behind lists already on screen, or the first one.
    private(set) var refreshing = 0
    private(set) var error: String?

    /// The cheap per-row status, GitHub only, keyed by `PrRef.key`.
    private(set) var rowStatus: [String: PrStatus] = [:]
    private var rowStatusAsked: Set<String> = []

    /// Repo groups the user folded, shared by every list and kept across launches.
    private(set) var collapsedRepos: Set<String>
    private static let collapsedKey = "prs.collapsedRepos"

    private(set) var detail: PrsDetailModel?
    /// The PR restored at launch. Opening it again from a list counts as a view.
    private var restoredSelection: PrSummary?

    private var generation = 0

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
        serverDefaults = ServerDefaults(server: client.baseURL)
        let place = PrsPlace.restored(from: serverDefaults.data("prs.place"))
        provider = place.provider
        tab = place.tab
        collapsedRepos = Set(UserDefaults.standard.stringArray(forKey: Self.collapsedKey) ?? [])
        if let selected = place.selected {
            restoredSelection = selected
            detail = PrsDetailModel(client: client, server: client.baseURL, app: app, summary: selected)
        }
    }

    func stop() {
        generation += 1
        detail?.stop()
    }

    func handle(_ event: ServerEvent) {
        if event.kind == "sidecar.started" { resync() }
    }

    /// The sidecar restarted or events were missed: ask everything again.
    func resync() {
        githubProbe = nil
        azureProbe = nil
        rowStatusAsked = []
        appeared()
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
        if probed == provider && available.contains(provider) { reloadLists() }
        guard probeComplete, let next = fallbackProvider(current: provider, available: available) else { return }
        provider = next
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
        filterResults = nil
        closeDetail()
        if !tabs.contains(tab) { tab = .mine }
        savePlace()
        reloadLists()
    }

    func selectTab(_ next: PrsTab) { tab = next }

    // MARK: Lists

    var currentLists: Lists { lists[provider] ?? Lists() }

    func reloadLists() {
        guard available.contains(provider) else { return }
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
                if provider == self.provider { error = nil }
            } catch {
                guard generation == self.generation, provider == self.provider else { return }
                self.error = error.localizedDescription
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
                if provider == self.provider { self.error = error.localizedDescription }
            }
        }
    }

    /// The Reviewing list costs several GitHub round trips, so it loads only on its tab.
    func loadReviewing() {
        guard provider == .github, available.contains(.github), !reviewingLoading else { return }
        reviewingLoading = true
        Task { [client] in
            defer { reviewingLoading = false }
            do {
                let list = try await client.githubReviewing()
                if reviewing != list { reviewing = list }
                error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    /// Asks once per PR for the row's CI badge. Azure's would cost a full
    /// detail read per row, so its rows go without.
    func loadRowStatus(_ pr: PrSummary) {
        guard case .github = pr.ref, rowStatusAsked.insert(pr.ref.key).inserted else { return }
        let ref = pr.ref
        Task { [client] in
            if let status = try? await client.prStatus(ref) { rowStatus[ref.key] = status }
        }
    }

    func isCollapsed(_ repo: String) -> Bool { collapsedRepos.contains(repo) }

    func toggleCollapsed(_ repo: String) {
        if collapsedRepos.remove(repo) == nil { collapsedRepos.insert(repo) }
        UserDefaults.standard.set(collapsedRepos.sorted(), forKey: Self.collapsedKey)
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
            do { try await toggleStar(pr) } catch { self.error = error.localizedDescription }
        }
    }

    // MARK: Filters

    var newGithubFilterName = ""
    var newGithubFilterQuery = ""
    var newAzureFilterName = ""
    var newAzureFilterScope = AzureScope.mine
    var newAzureFilterProject = ""

    private func runFilter(_ read: @escaping @Sendable (YarvisClient) async throws -> [PrSummary]) {
        Task { [client] in
            do {
                filterResults = try await read(client)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    func runGithubFilter(_ filter: GithubFilter) {
        let query = filter.query
        runFilter { try await $0.githubSearch(query) }
    }

    func runAzureFilter(_ filter: AzureFilter) {
        let (scope, project) = (filter.scope, filter.project)
        runFilter { try await $0.azureSearch(scope: scope, project: project) }
    }

    func addGithubFilter() {
        let name = newGithubFilterName.trimmingCharacters(in: .whitespacesAndNewlines)
        let query = newGithubFilterQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, !query.isEmpty else { return }
        Task { [client] in
            do {
                try await client.createGithubFilter(name: name, query: query)
                newGithubFilterName = ""
                newGithubFilterQuery = ""
                reloadLists()
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    func addAzureFilter() {
        let name = newAzureFilterName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        let project = newAzureFilterProject.trimmingCharacters(in: .whitespacesAndNewlines)
        let scope = newAzureFilterScope
        Task { [client] in
            do {
                try await client.createAzureFilter(name: name, scope: scope, project: project.isEmpty ? nil : project)
                newAzureFilterName = ""
                newAzureFilterScope = .mine
                newAzureFilterProject = ""
                reloadLists()
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    func deleteGithubFilter(_ filter: GithubFilter) async throws {
        try await client.deleteGithubFilter(id: filter.id)
        reloadLists()
    }

    func deleteAzureFilter(_ filter: AzureFilter) async throws {
        try await client.deleteAzureFilter(id: filter.id)
        reloadLists()
    }

    // MARK: The detail

    /// Opens a PR from a list, the locator, or a stack layer.
    func open(_ pr: PrSummary, heldStack: PrStack? = nil) {
        // A PR from the locator can be either provider's; the toggle follows
        // it only to a provider that works.
        if pr.ref.prProvider != provider, available.contains(pr.ref.prProvider) {
            provider = pr.ref.prProvider
            reloadLists()
        }
        restoredSelection = nil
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

    private func savePlace() {
        let place = PrsPlace(provider: provider, tab: tab, selected: detail?.summary)
        serverDefaults.set(try? JSONEncoder().encode(place), "prs.place")
    }
}

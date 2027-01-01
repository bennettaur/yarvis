import Foundation

// The PRs page's rules, from the web's `PrsPanel`, `PrGroupedList`,
// `PrReviewingList`, `PrDetailView` and `src/lib/pr/listStacks.ts`.

/// The GitHub search behind My PRs.
public let githubMyPrsQuery = "is:open is:pr author:@me"

/// Reviewing needs GitHub's review history, which Azure DevOps doesn't expose.
public func prsTabs(for provider: PrProvider) -> [PrsTab] {
    provider == .github ? [.mine, .review, .reviewing, .filters] : [.mine, .review, .filters]
}

/// The Ready to merge queue is GitHub-only, and sits at the top of My PRs.
public func mergeQueueShows(on tab: PrsTab, provider: PrProvider, available: Set<PrProvider>) -> Bool {
    tab == .mine && provider == .github && available.contains(.github)
}

/// What to tell the user when Azure DevOps is set up but doesn't work. A
/// missing token says nothing: that is how a GitHub-only setup looks.
public func azureSetupMessage(_ probe: AzureProbe?) -> String? {
    guard case .unavailable(let reason) = probe else { return nil }
    switch reason {
    case "missing_org_url":
        return "An Azure DevOps token is saved, but no organization URL is set. Add it in Settings → Credentials."
    case "invalid_org_url":
        return "The Azure DevOps organization URL must be an https dev.azure.com or visualstudio.com address. "
            + "Fix it in Settings → Credentials."
    case "unauthorized":
        return "Azure DevOps rejected the saved token. It may have expired, or it was made for a different "
            + "organization. Update it in Settings → Credentials."
    default:
        return nil
    }
}

public func githubProblemMessage(_ probe: GithubProbe?) -> String? {
    guard case .refused(let error) = probe else { return nil }
    return "GitHub: \(error)"
}

public let noPrProviderMessage = "No PR provider configured. Add a GitHub token or Azure DevOps PAT in Settings → "
    + "Credentials to see your PRs here."

/// The provider to move to once the probes are in, when the one showing
/// doesn't work: GitHub first. Nil to stay.
public func fallbackProvider(current: PrProvider, available: Set<PrProvider>) -> PrProvider? {
    if available.contains(current) { return nil }
    if available.contains(.github) { return .github }
    if available.contains(.azure) { return .azure }
    return nil
}

// MARK: Lists

private func createdTime(_ pr: PrSummary) -> Double {
    parseISODate(pr.createdAt)?.timeIntervalSince1970 ?? 0
}

/// PRs grouped by display repo, newest first within each group and across groups.
public func groupPrsByRepo(_ prs: [PrSummary]) -> [(repo: String, prs: [PrSummary])] {
    var order: [String] = []
    var byRepo: [String: [PrSummary]] = [:]
    for pr in prs {
        let key = pr.ref.displayRepo
        if byRepo[key] == nil { order.append(key) }
        byRepo[key, default: []].append(pr)
    }
    let groups = order.map { repo in
        (repo: repo, prs: byRepo[repo]!.enumerated().sorted {
            let (a, b) = (createdTime($0.element), createdTime($1.element))
            return a != b ? a > b : $0.offset < $1.offset
        }.map(\.element))
    }
    return groups.enumerated().sorted {
        let (a, b) = (createdTime($0.element.prs[0]), createdTime($1.element.prs[0]))
        return a != b ? a > b : $0.offset < $1.offset
    }.map(\.element)
}

/// A list row: a PR, and the PRs stacked on it when it is a stack's bottom.
public struct PrListItem: Sendable, Equatable {
    public var pr: PrSummary
    /// The layers above `pr`, bottom first.
    public var layers: [PrSummary]
}

/// Nests each stack in one repo's PRs under its bottom PR. A PR is stacked
/// on another when it targets that PR's head branch; only PRs in the list
/// are linked, so a stack missing a middle layer shows as two. A stack
/// takes the place of its first PR in `prs`.
public func nestStacks(_ prs: [PrSummary]) -> [PrListItem] {
    // Indices rather than values: two rows can be equal.
    var byHead: [String: Int] = [:]
    for (i, pr) in prs.enumerated() {
        if let head = pr.headRef, byHead[head] == nil { byHead[head] = i }
    }
    var parentOf: [Int: Int] = [:]
    for (i, pr) in prs.enumerated() {
        if let base = pr.baseRef, let parent = byHead[base] { parentOf[i] = parent }
    }
    // A loop is cut at its first-listed PR, which becomes the bottom.
    for i in prs.indices {
        var seen: Set<Int> = [i]
        var ancestor = parentOf[i]
        while let a = ancestor {
            if seen.contains(a) {
                if a == i { parentOf[i] = nil }
                break
            }
            seen.insert(a)
            ancestor = parentOf[a]
        }
    }
    var childrenOf: [Int: [Int]] = [:]
    for i in prs.indices {
        if let parent = parentOf[i] { childrenOf[parent, default: []].append(i) }
    }
    // Depth first, oldest child first: the order the layers were stacked in.
    func layersAbove(_ i: Int) -> [Int] {
        (childrenOf[i] ?? []).sorted { createdTime(prs[$0]) < createdTime(prs[$1]) }
            .flatMap { [$0] + layersAbove($0) }
    }
    func bottomOf(_ i: Int) -> Int {
        var bottom = i
        while let parent = parentOf[bottom] { bottom = parent }
        return bottom
    }
    var placed = Set<Int>()
    var items: [PrListItem] = []
    for i in prs.indices {
        let bottom = bottomOf(i)
        guard placed.insert(bottom).inserted else { continue }
        items.append(PrListItem(pr: prs[bottom], layers: layersAbove(bottom).map { prs[$0] }))
    }
    return items
}

/// A row's CI or merge badge.
public struct PrRowBadge: Sendable, Equatable {
    public enum Tone: Sendable { case failing, running, passing }
    public var text: String
    public var help: String
    public var tone: Tone
}

/// Nil while the status loads or when there is nothing to say.
public func prRowBadge(_ status: PrStatus?) -> PrRowBadge? {
    guard let status else { return nil }
    if status.checks.failure > 0 {
        return PrRowBadge(text: "CI failing", help: "At least one check has failed", tone: .failing)
    }
    if status.checks.pending > 0 {
        return PrRowBadge(text: "CI running", help: "Some checks are still running", tone: .running)
    }
    if status.mergeable == false {
        return PrRowBadge(text: "conflicts", help: "This PR has merge conflicts with its base branch", tone: .failing)
    }
    if status.checks.total > 0 {
        return PrRowBadge(text: "CI passing", help: "All checks have passed", tone: .passing)
    }
    return nil
}

/// Why a Reviewing row counts as done, or what the user last said on it.
public func involvementNote(_ item: PrInvolvement) -> String? {
    if item.merged { return "merged" }
    if item.summary.state == "closed" { return "closed" }
    switch item.myReviewStates.last {
    case .approved: return "you approved"
    case .changesRequested: return "you requested changes"
    case .commented: return "you commented"
    default: return nil
    }
}

/// The notes for a Reviewing half, by PR url.
public func involvementNotes(_ items: [PrInvolvement]) -> [String: String] {
    var out: [String: String] = [:]
    for item in items {
        if let note = involvementNote(item) { out[item.summary.url] = note }
    }
    return out
}

// MARK: Saved filters

/// The Filters tab's search: which saved filter it is for and what it found.
/// Each start and clear begins a new run, and an answer for an older run is
/// dropped, so a slow search can't land under a filter the user has moved off.
public struct PrFilterSearch: Sendable, Equatable {
    private var run = 0
    /// Counts provider switches, which also switch the add form.
    private var switches = 0
    /// The saved filter whose PRs are on show, or being searched for.
    public private(set) var activeId: String?
    public private(set) var isSearching = false
    public private(set) var error: String?
    /// Why the last add failed. It shows by the form, so results stay up.
    public private(set) var addError: String?
    private var found: [PrSummary]?

    public init() {}

    /// The PRs to list; nil while `message` or `error` shows instead.
    public var results: [PrSummary]? {
        guard !isSearching, error == nil, let found, !found.isEmpty else { return nil }
        return found
    }

    /// What to say when there is no list and no error.
    public var message: String? {
        if error != nil { return nil }
        if isSearching { return "Searching…" }
        guard let found else { return "Pick a filter to list its PRs." }
        return found.isEmpty ? "No PRs match this filter." : nil
    }

    /// Returns the run to finish or fail with.
    public mutating func start(_ id: String) -> Int {
        run += 1
        activeId = id
        isSearching = true
        error = nil
        addError = nil
        return run
    }

    public mutating func finish(_ run: Int, _ prs: [PrSummary]) {
        guard run == self.run else { return }
        found = prs
        isSearching = false
    }

    public mutating func fail(_ run: Int, _ message: String) {
        guard run == self.run else { return }
        found = nil
        isSearching = false
        error = message
    }

    /// What was on show when an add began, to tell what the user has left since.
    public struct Add: Sendable {
        fileprivate var run: Int
        fileprivate var switches: Int
    }

    /// Doesn't begin a run, so a search in flight still lands.
    public mutating func startAdd() -> Add {
        addError = nil
        return Add(run: run, switches: switches)
    }

    /// Starts searching for a filter just added. Nil when the user moved to
    /// another filter or provider while it saved, which leaves theirs on show.
    public mutating func added(_ id: String, since add: Add) -> Int? {
        add.run == run ? start(id) : nil
    }

    /// Shows even when the user picked another filter while it saved, since the
    /// form is still up. Another provider has a form of its own.
    public mutating func failToAdd(_ message: String, since add: Add) {
        if add.switches == switches { addError = message }
    }

    /// For a provider switch.
    public mutating func clear() {
        switches += 1
        addError = nil
        clearSearch()
    }

    private mutating func clearSearch() {
        run += 1
        activeId = nil
        found = nil
        isSearching = false
        error = nil
    }

    /// A deleted filter takes its results with it.
    public mutating func deleted(_ id: String) {
        if activeId == id { clearSearch() }
    }
}

// MARK: The detail's section summaries

/// "2 passing · 1 failing", for the folded Checks header.
public func checksSummary(_ checks: [PrCheck]) -> String {
    var passing = 0, failing = 0, pending = 0
    for c in checks {
        let conclusion = (c.conclusion ?? "").uppercased()
        // A legacy status reports "still running" as a PENDING conclusion on
        // a context that is otherwise complete.
        if c.status != "COMPLETED" || ["PENDING", "EXPECTED"].contains(conclusion) {
            pending += 1
        } else if ["SUCCESS", "NEUTRAL", "SKIPPED"].contains(conclusion) {
            passing += 1
        } else {
            failing += 1
        }
    }
    var parts: [String] = []
    if passing > 0 { parts.append("\(passing) passing") }
    if failing > 0 { parts.append("\(failing) failing") }
    if pending > 0 { parts.append("\(pending) pending") }
    return parts.joined(separator: " · ")
}

/// "2 approved · 1 pending", for the Reviewers header.
public func reviewersSummary(_ reviewers: [PrReviewer]) -> String {
    var approved = 0, changes = 0, pending = 0, commented = 0
    for r in reviewers {
        switch r.state {
        case .pending: pending += 1
        case .approved: approved += 1
        case .changesRequested: changes += 1
        case .commented: commented += 1
        case .dismissed: break
        }
    }
    var parts: [String] = []
    if approved > 0 { parts.append("\(approved) approved") }
    if changes > 0 { parts.append("\(changes) requested changes") }
    if pending > 0 { parts.append("\(pending) pending") }
    if commented > 0 { parts.append("\(commented) commented") }
    return parts.joined(separator: " · ")
}

/// A one-entry stack is a PR that isn't stacked.
public func isStacked(_ stack: PrStack?) -> Bool { (stack?.entries.count ?? 0) > 1 }

/// The layer that is `ref`, matched by identity rather than the stack's
/// `isCurrent`, which says which layer's read produced the list.
public func layerIndex(_ stack: PrStack, of ref: PrRef) -> Int? {
    stack.entries.firstIndex { $0.hasPullRequest && $0.ref.key == ref.key }
}

/// "3 PRs · you are 2 of 3 from the trunk · 1 needs restack".
public func stackSummary(_ stack: PrStack, current ref: PrRef) -> String {
    let count = stack.entries.count
    var parts = ["\(count)\(stack.truncated ? "+" : "") PRs"]
    if let i = layerIndex(stack, of: ref) { parts.append("you are \(i + 1) of \(count) from the trunk") }
    let stale = stack.entries.filter { $0.needsUpdate == true }.count
    if stale > 0 { parts.append("\(stale) need\(stale == 1 ? "s" : "") restack") }
    return parts.joined(separator: " · ")
}

/// A stack layer's state at a glance.
public func stackEntryGlance(_ entry: StackEntry) -> PrGlance {
    if entry.merged { return .merged }
    if entry.queued { return .queued }
    if !entry.hasPullRequest { return .noPr }
    if entry.state == "closed" { return .closed }
    if entry.draft { return .draft }
    // Every verdict below is read off checks and reviews, which a layer
    // nobody could fetch doesn't have.
    if entry.statusKnown != true { return .unknown }
    if entry.checks.failure > 0 { return .checksFailing }
    if entry.reviewDecision == "changes_requested" { return .changesRequested }
    if entry.checks.pending > 0 { return .checksRunning }
    if entry.reviewDecision == "approved" { return .approved }
    return .open
}

/// The line under the header when the PR moved on from the last review;
/// nil when there is none, or nothing moved.
public func sinceReviewNoteText(_ answer: ProviderReviewMark?) -> String? {
    guard answer?.mark != nil, let since = answer?.since else { return nil }
    if !since.rewritten && since.commits == 0 { return nil }
    if !since.exists { return "Rewritten since your last review — the commit you reviewed is gone." }
    if since.rewritten { return "Force-pushed since your last review." }
    guard let commits = since.commits else { return "New commits since your last review." }
    return "\(commits) new \(commits == 1 ? "commit" : "commits") since your review."
}

// MARK: Files

/// The file list's status letter: A, D, M, R, or • for anything else.
public func prFileStatusLetter(_ status: String) -> String {
    switch status {
    case "added": return "A"
    case "removed": return "D"
    case "modified": return "M"
    case "renamed": return "R"
    default: return "•"
    }
}

/// Paths in the file tree's order, so the diffs walk the list top to bottom.
public func prFileOrder(_ files: [PrFile]) -> [String] {
    func flatten(_ nodes: [FileTreeNode]) -> [String] {
        nodes.flatMap { $0.children.map(flatten) ?? [$0.path] }
    }
    return flatten(buildFileTree(files.map(\.filename)))
}

/// Comments per file, replies and resolved threads included. A thread with
/// no line is left out: the diff has nowhere to put it, so it shows under
/// the description instead.
public func prFileCommentCounts(_ threads: [PrThread]) -> [String: Int] {
    var counts: [String: Int] = [:]
    for t in threads {
        guard let path = t.path, t.line != nil else { continue }
        counts[path, default: 0] += t.comments.count
    }
    return counts
}

/// How many diffs start open: the first few files not yet viewed.
public let prFilesOpenAtStart = 4

/// Why a merge is refused when GitHub stopped listing files short of the last.
public let tooManyFilesToMerge = "GitHub lists only the first 3,000 changed files, so not all of this PR is shown "
    + "here. Merge it on GitHub."

/// The commit a merge from the PRs page is pinned to: the diff's, and only
/// when the diff holds every file. Otherwise why there is none. Azure has
/// none, since merging there isn't supported.
public func prsMergePin(_ files: PrFileSet?, provider: PrProvider) -> (head: String?, refusal: String?) {
    guard provider == .github else { return (nil, nil) }
    if files?.incomplete == true { return (nil, tooManyFilesToMerge) }
    return (files?.headSha, nil)
}

/// Why Azure reviews are refused on a server that can't name the diff's commit.
public let outdatedServerRefusal = "This Yarvis server is too old to say which commit an Azure DevOps diff is of. "
    + "Update the server to approve or comment."

/// The commit the PRs page's diff was read at, which a review, comment or
/// merge acts on. A push never moves it: only loading the files again does,
/// when the user asks for the new commits.
public struct PrDiffCommit: Sendable, Equatable {
    /// Nil until a diff is in, or when its list came without a commit.
    public private(set) var head: String?
    private var hasDiff = false
    private var outdatedServer = false
    /// A newer head a poll saw, whose detail was kept off the screen.
    private var pushed: String?

    public init() {}

    /// The files on screen are now `files`.
    public mutating func loaded(_ files: PrFileSet?) {
        head = files?.headSha
        hasDiff = files != nil
        outdatedServer = files?.outdatedServer == true
        pushed = nil
    }

    /// Whether a polled detail may replace the one on screen, whose head is
    /// `shown`. Not when it is for a newer commit, since its checks and
    /// threads would then sit beside a diff they don't belong to.
    public mutating func admits(polled: String?, shown: String?) -> Bool {
        if let head, polled != head, polled != shown {
            pushed = polled
            return false
        }
        pushed = nil
        return true
    }

    /// Whether the detail on screen is for another commit than the diff, as
    /// after a review, which reads the detail again.
    public func differs(from shown: String?) -> Bool {
        guard let head, let shown else { return false }
        return shown != head
    }

    /// Whether the PR has commits newer than the diff, whose commit is known.
    public func hasNewCommits(shown: String?) -> Bool {
        guard let head else { return false }
        return differs(from: shown) || (pushed != nil && pushed != head)
    }

    /// Why a review or comment can't be sent: there is no commit to put it on.
    public var reviewRefusal: String? {
        if head != nil { return nil }
        if outdatedServer { return outdatedServerRefusal }
        return "The commit of the diff on this page isn't known, so there's nothing to review yet. "
            + "Wait for the diff, or reload it, then try again."
    }

    /// The button beside `newCommitsText`. Nil when loading the diff again can't help.
    public var loadLabel: String? {
        if head != nil { return "Load new commits" }
        return outdatedServer ? nil : "Reload the diff"
    }

    /// The line that says the PR was pushed to, or that the diff's commit
    /// isn't known. Nil when the diff is current.
    public func newCommitsText(shown: String?, provider: PrProvider) -> String? {
        guard let head else {
            if outdatedServer { return outdatedServerRefusal }
            return hasDiff ? "The diff's commit isn't known, most likely because of a push while it was loading. "
                + "Reload it to approve or comment." : nil
        }
        guard hasNewCommits(shown: shown) else { return nil }
        let sha = head.prefix(7)
        // An Azure vote names no commit.
        let text = provider == .azure
            ? "New commits were pushed. The diff stays at \(sha) until you load them. An Azure DevOps "
                + "vote covers the whole PR, so load them before you approve."
            : "New commits were pushed. The diff, and anything you approve or merge, stays at \(sha) until you "
                + "load them."
        return differs(from: shown)
            ? text + " The status, checks and reviews shown are for the new commits." : text
    }
}

// MARK: Keyboard and filtering

/// The PRs whose title, repo, author or number hold every word of `query`,
/// ignoring case. A blank query keeps them all.
public func filterPrs(_ prs: [PrSummary], query: String) -> [PrSummary] {
    let words = query.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
    guard !words.isEmpty else { return prs }
    return prs.filter { pr in
        let haystack = "\(pr.title) \(pr.ref.displayRepo) \(pr.author) #\(pr.ref.number)".lowercased()
        return words.allSatisfy { haystack.contains($0) }
    }
}

/// The rows a grouped list draws, top to bottom: repos in their order with
/// folded ones left out, and each stack's bottom PR before its layers.
public func visiblePrOrder(_ prs: [PrSummary], collapsed: Set<String>) -> [PrSummary] {
    groupPrsByRepo(prs)
        .filter { !collapsed.contains($0.repo) }
        .flatMap { group in nestStacks(group.prs).flatMap { [$0.pr] + $0.layers } }
}

/// The item `delta` places from `current`, held at either end. With nothing
/// picked, or a pick no longer listed, a step forward lands on the first
/// item and a step back on the last.
public func stepSelection(_ items: [String], from current: String?, by delta: Int) -> String? {
    guard !items.isEmpty else { return nil }
    guard let current, let i = items.firstIndex(of: current) else {
        return delta < 0 ? items.last : items.first
    }
    return items[min(max(i + delta, 0), items.count - 1)]
}

/// The first file after `current` not yet viewed, wrapping round to the top;
/// nil when every file is viewed. With no file picked the search starts at the top.
public func nextUnviewedFile(_ order: [String], viewed: Set<String>, after current: String?) -> String? {
    let start = current.flatMap { order.firstIndex(of: $0) }.map { $0 + 1 } ?? 0
    let rotated = order[min(start, order.count)...] + order[..<min(start, order.count)]
    return rotated.first { !viewed.contains($0) }
}

// MARK: Where the user was

/// The PRs page's provider, list and open PR, kept between launches.
public struct PrsPlace: Codable, Sendable, Equatable {
    public var provider: PrProvider
    public var tab: PrsTab
    public var selected: PrSummary?

    public init(provider: PrProvider = .github, tab: PrsTab = .mine, selected: PrSummary? = nil) {
        self.provider = provider
        self.tab = tab
        self.selected = selected
    }

    /// The saved place, or the default when there is none or it doesn't read.
    /// A PR whose provider isn't the saved one, or whose link isn't http(s),
    /// is dropped: the detail could never load it.
    public static func restored(from data: Data?) -> PrsPlace {
        guard let data, var place = try? JSONDecoder().decode(PrsPlace.self, from: data) else { return PrsPlace() }
        if let pr = place.selected {
            let scheme = URL(string: pr.url)?.scheme?.lowercased()
            if pr.ref.prProvider != place.provider || (scheme != "http" && scheme != "https") {
                place.selected = nil
            }
        }
        return place
    }
}

extension PrSummary {
    /// The summary to open a stack layer with. The detail reads the rest.
    public init(stackEntry entry: StackEntry) {
        self.init(ref: entry.ref, title: entry.title, url: entry.url, author: "", draft: entry.draft,
                  state: entry.state, createdAt: "", updatedAt: "")
    }
}

public let recentPrsLimit = 10
/// More events than PRs listed, since going back and forth logs the same PR repeatedly.
public let recentPrEventsRead = 200

public struct RecentPr: Sendable, Equatable {
    public var ref: PrRef
    public var title: String
}

/// The distinct PRs in `pr.viewed` events, which arrive newest first.
public func recentPrs(from events: [EventRecord]) -> [RecentPr] {
    var positions: [String: Int] = [:]
    var out: [RecentPr] = []
    for event in events {
        guard let payload = event.payload, let ref = payload["ref"].flatMap(prRef) else { continue }
        let title = payload["title"]?.stringValue ?? ""
        if let i = positions[ref.key] {
            // A view logged before the PR had loaded has an empty title, so an older one may fill it.
            if out[i].title.isEmpty { out[i].title = title }
        } else {
            positions[ref.key] = out.count
            out.append(RecentPr(ref: ref, title: title))
        }
    }
    return out.prefix(recentPrsLimit).map {
        RecentPr(ref: $0.ref, title: $0.title.isEmpty ? "PR #\($0.ref.number)" : $0.title)
    }
}

private func prRef(_ value: JSONValue) -> PrRef? {
    guard let data = try? JSONEncoder().encode(value) else { return nil }
    return try? JSONDecoder().decode(PrRef.self, from: data)
}

/// The file's page on the provider at `headSha`, from the PR's own link, or
/// nil when the link isn't a PR page or the path has `.`/`..` segments.
public func prFileURL(prUrl: String, provider: PrProvider, headSha: String, path: String) -> String? {
    guard !headSha.isEmpty else { return nil }
    let tail = provider == .github ? #"/pull/\d+(?:/[^?#]*)?(?:[?#].*)?$"# : #"/pullrequest/\d+(?:/[^?#]*)?(?:[?#].*)?$"#
    guard let match = prUrl.range(of: tail, options: .regularExpression) else { return nil }
    let base = String(prUrl[..<match.lowerBound])
    let segments = path.split(separator: "/", omittingEmptySubsequences: false).map(String.init)
    guard !segments.contains(where: { $0 == "." || $0 == ".." }) else { return nil }
    switch provider {
    case .github:
        return "\(base)/blob/\(encodeURIComponent(headSha))/\(segments.map(encodeURIComponent).joined(separator: "/"))"
    case .azure:
        return "\(base)?path=\(encodeURIComponent("/\(path)"))&version=GC\(encodeURIComponent(headSha))"
    }
}

/// JavaScript's `encodeURIComponent`, so a link reads the same as the web's.
private func encodeURIComponent(_ s: String) -> String {
    var allowed = CharacterSet.alphanumerics.intersection(CharacterSet(charactersIn: Unicode.Scalar(0)...Unicode.Scalar(127)))
    allowed.insert(charactersIn: "-_.!~*'()")
    return s.addingPercentEncoding(withAllowedCharacters: allowed) ?? s
}

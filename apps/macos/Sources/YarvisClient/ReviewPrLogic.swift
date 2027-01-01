import Foundation

// MARK: Finding a PR from what the user pasted

/// A registered repo, enough to resolve a shorthand. On Azure DevOps `owner`
/// is the project and `azureOrg` is set; on GitHub it is nil.
public struct KnownRepo: Sendable, Equatable {
    public var owner: String
    public var repo: String
    public var azureOrg: String?

    public init(owner: String, repo: String, azureOrg: String? = nil) {
        self.owner = owner
        self.repo = repo
        self.azureOrg = azureOrg
    }

    /// The clone URL decides the provider, as `repoPrRef` in src/lib/repos.ts
    /// does: the stored owner of an Azure repo is read off the URL's path as if it were
    /// GitHub's (`_git` for an HTTPS remote), so it can't address an Azure PR.
    public init(_ repo: Repo) {
        if let azure = azureRemote(repo.cloneUrl) {
            self.init(owner: azure.project, repo: azure.repo, azureOrg: azure.org)
        } else {
            self.init(owner: repo.owner, repo: repo.repo)
        }
    }

    func ref(number: Int) -> PrRef {
        if let azureOrg { return .azure(org: azureOrg, project: owner, repo: repo, prId: number) }
        return .github(owner: owner, repo: repo, number: number)
    }
}

/// An Azure DevOps clone URL's org, project and repo; nil for any other host.
/// Reads the forms `parseRepoRemote` in src/lib/repos.ts and the server's
/// `parse_repo_remote` read: `dev.azure.com/{org}/{project}/_git/{repo}`, SSH
/// `v3/{org}/{project}/{repo}` and legacy `{org}.visualstudio.com`.
public func azureRemote(_ cloneUrl: String) -> (org: String, project: String, repo: String)? {
    var trimmed = cloneUrl.trimmingCharacters(in: .whitespacesAndNewlines)
    if trimmed.hasSuffix(".git") { trimmed.removeLast(4) }
    let host: String
    let path: String
    if let scp = firstMatch("^[^/]+@([^/:]+):(.+)$", trimmed) {
        host = scp[1].lowercased()
        path = scp[2]
    } else if let url = URLComponents(string: trimmed), let h = url.host {
        host = h.lowercased()
        path = url.percentEncodedPath
    } else {
        return nil
    }
    let azureHost = host == "dev.azure.com" || host == "ssh.dev.azure.com"
        || host == "vs-ssh.visualstudio.com" || host.hasSuffix(".visualstudio.com")
    guard azureHost else { return nil }
    var segments: [String] = []
    for raw in path.split(separator: "/") {
        let decoded = String(raw).removingPercentEncoding ?? String(raw)
        // These would escape their place in the API paths built from them.
        if isDotSegment(decoded) || decoded.contains("/") || decoded.contains("\\") { return nil }
        segments.append(decoded)
    }
    if segments.first == "v3" && segments.count >= 4 {
        return (segments[1], segments[2], segments[3])
    }
    guard let gitIdx = segments.firstIndex(of: "_git"), gitIdx >= 1, segments.count > gitIdx + 1 else { return nil }
    let org = host.hasSuffix(".visualstudio.com") ? String(host.split(separator: ".").first ?? "") : segments[0]
    return (org, segments[gitIdx - 1], segments[gitIdx + 1])
}

// The server's route validation uses the same character classes, so a
// locator can't produce a ref the API would reject.
private let ownerPattern = "[A-Za-z0-9][A-Za-z0-9-]{0,38}"
private let repoPattern = "[A-Za-z0-9._-]{1,100}"

private func firstMatch(_ pattern: String, _ text: String, caseInsensitive: Bool = false) -> [String]? {
    guard let re = try? NSRegularExpression(pattern: pattern, options: caseInsensitive ? [.caseInsensitive] : []),
          let m = re.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) else { return nil }
    return (0..<m.numberOfRanges).map { i in
        Range(m.range(at: i), in: text).map { String(text[$0]) } ?? ""
    }
}

/// Reads a GitHub or Azure DevOps PR link. Nil for anything else, a
/// non-https link included.
public func parsePrLink(_ href: String) -> PrRef? {
    guard let url = URLComponents(string: href), url.scheme == "https", let host = url.host?.lowercased() else {
        return nil
    }
    // `percentEncodedPath` split before decoding, so an encoded `/` stays in its segment.
    var parts: [String] = []
    for segment in url.percentEncodedPath.split(separator: "/") {
        // A name of `.` or `..` would walk the server route it lands in.
        guard let decoded = String(segment).removingPercentEncoding, !isDotSegment(decoded) else { return nil }
        parts.append(decoded)
    }
    func positive(_ s: String?) -> Int? {
        guard let s, !s.isEmpty, s.allSatisfy(\.isASCII), s.allSatisfy(\.isNumber), let n = Int(s), n > 0 else {
            return nil
        }
        return n
    }
    func at(_ i: Int) -> String? { parts.indices.contains(i) ? parts[i] : nil }
    if host == "github.com" {
        guard let owner = at(0), let repo = at(1), at(2) == "pull", let n = positive(at(3)) else { return nil }
        return .github(owner: owner, repo: repo, number: n)
    }
    // dev.azure.com carries the org as a path segment; a legacy account
    // carries it in the `{org}.visualstudio.com` subdomain.
    if host == "dev.azure.com" {
        guard let org = at(0), let project = at(1), at(2) == "_git", let repo = at(3), at(4) == "pullrequest",
              let id = positive(at(5)) else { return nil }
        return .azure(org: org, project: project, repo: repo, prId: id)
    }
    if host.hasSuffix(".visualstudio.com") {
        let org = String(host.split(separator: ".").first ?? "")
        guard !org.isEmpty, let project = at(0), at(1) == "_git", let repo = at(2), at(3) == "pullrequest",
              let id = positive(at(4)) else { return nil }
        return .azure(org: org, project: project, repo: repo, prId: id)
    }
    return nil
}

private func isDotSegment(_ s: String) -> Bool { s == "." || s == ".." }

private func sameName(_ a: String, _ b: String) -> Bool { a.lowercased() == b.lowercased() }

/// The PRs a locator input could mean: a GitHub or Azure link,
/// `owner/repo#123` (or ` 123`, `/123`), or `repo#123` resolved against the
/// registered repos. Empty when nothing was recognized; several when a bare
/// repo name matches several owners, and the user should pick. A bare number
/// is refused: there is no repo to attach it to. A shorthand names an Azure
/// DevOps PR only through a registered Azure repo (`project/repo#123` or
/// `repo#123`), since no shorthand carries the Azure org.
public func resolvePrLocator(_ input: String, knownRepos: [KnownRepo] = []) -> [PrRef] {
    let trimmed = input.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return [] }
    if let m = firstMatch("^(?:https?://)?(?:www\\.)?github\\.com/(\(ownerPattern))/(\(repoPattern))/pull/(\\d+)",
                          trimmed, caseInsensitive: true), let n = Int(m[3]), !isDotSegment(m[2]) {
        return [.github(owner: m[1], repo: m[2], number: n)]
    }
    // A link typed by hand may have no scheme. GitHub links matched above,
    // so this only picks up Azure ones.
    let hasScheme = trimmed.range(of: "^https?://", options: [.regularExpression, .caseInsensitive]) != nil
    if let ref = parsePrLink(hasScheme ? trimmed : "https://\(trimmed)"), case .azure = ref { return [ref] }
    if let m = firstMatch("^(\(ownerPattern))/(\(repoPattern))(?:/|#|\\s+)#?(\\d+)$", trimmed), let n = Int(m[3]),
       !isDotSegment(m[2]) {
        // owner/repo means GitHub, registered or not, unless it matches a
        // registered Azure repo's project/repo. If a GitHub repo is registered
        // under the same name too, both are offered and the user picks.
        let registered = knownRepos.filter { sameName($0.owner, m[1]) && sameName($0.repo, m[2]) }
        if registered.contains(where: { $0.azureOrg != nil }) { return registered.map { $0.ref(number: n) } }
        return [.github(owner: m[1], repo: m[2], number: n)]
    }
    if let m = firstMatch("^(\(repoPattern))(?:#|\\s+)#?(\\d+)$", trimmed), let n = Int(m[2]), !isDotSegment(m[1]) {
        return knownRepos.filter { sameName($0.repo, m[1]) }.map { $0.ref(number: n) }
    }
    return []
}

// MARK: The PR's status

/// The badge on the PR bar.
public enum PrUiStatus: String, Sendable {
    case draft, ciFailing, awaitingReview, readyToMerge, merged, closed

    public var label: String {
        switch self {
        case .draft: return "Draft"
        case .ciFailing: return "CI failing"
        case .awaitingReview: return "Awaiting review"
        case .readyToMerge: return "Ready to merge"
        case .merged: return "Merged"
        case .closed: return "Closed"
        }
    }
}

private let passingConclusions: Set<String> = ["SUCCESS", "NEUTRAL", "SKIPPED"]

/// Merged and closed first, then failing CI, draft, ready to merge (no check
/// running and mergeable), else awaiting review. `fallbackState` and
/// `fallbackDraft` stand in until the detail loads.
public func derivePrUiStatus(_ detail: PrDetail?, fallbackState: String = "open",
                             fallbackDraft: Bool = false) -> PrUiStatus {
    let state = (detail?.state ?? fallbackState).lowercased()
    if state == "merged" || state == "completed" { return .merged }
    if state == "closed" || state == "abandoned" { return .closed }
    let checks = detail?.checks ?? []
    // A completed check with no conclusion counts as failing.
    if checks.contains(where: { checkTone($0) == .failed }) { return .ciFailing }
    if detail?.draft ?? fallbackDraft { return .draft }
    if !checks.contains(where: { $0.status != "COMPLETED" }) && detail?.mergeable == "MERGEABLE" { return .readyToMerge }
    return .awaitingReview
}

/// Which merge controls the bar shows.
public struct MergeControls: Sendable, Equatable {
    public var merge = false
    public var enableAuto = false
    public var disableAuto = false
    /// Merge past the branch rules blocking the PR, which GitHub says the viewer may do.
    public var pastRules = false

    public init(merge: Bool = false, enableAuto: Bool = false, disableAuto: Bool = false, pastRules: Bool = false) {
        self.merge = merge
        self.enableAuto = enableAuto
        self.disableAuto = disableAuto
        self.pastRules = pastRules
    }
}

/// Azure lists no merge methods, so it gets none of these. GitHub merges past
/// branch rules without a word when the viewer may, so a PR those rules block
/// never gets the plain "Merge", only the one that says so.
public func mergeControlsFor(_ detail: PrDetail?, status: PrUiStatus) -> MergeControls {
    guard let detail, status != .merged, status != .closed else { return MergeControls() }
    let pastRules = detail.canBypassRules == true
    if detail.autoMergeEnabled {
        return MergeControls(disableAuto: detail.canDisableAutoMerge, pastRules: pastRules)
    }
    if detail.mergeMethods.isEmpty { return MergeControls() }
    let merge = status == .readyToMerge && !pastRules
    return MergeControls(merge: merge, enableAuto: !merge && detail.canEnableAutoMerge, pastRules: pastRules)
}

/// "Close" is GitHub only, like merge, and only while the PR is still open.
public func canClosePr(_ ref: PrRef, status: PrUiStatus) -> Bool {
    guard case .github = ref else { return false }
    return status != .merged && status != .closed
}

extension MergeMethod {
    public var menuLabel: String {
        switch self {
        case .merge: return "Create a merge commit"
        case .squash: return "Squash and merge"
        case .rebase: return "Rebase and merge"
        }
    }
}

public enum PrConflictState: Sendable, Equatable {
    case conflicts, computing, none
}

/// The server decides what counts as conflicts, per provider; `mergeable`
/// alone would read an Azure policy rejection as conflicts.
public func prConflictState(_ detail: PrDetail?) -> PrConflictState {
    guard let detail else { return .none }
    if ["merged", "closed", "completed", "abandoned"].contains(detail.state.lowercased()) { return .none }
    if detail.hasConflicts { return .conflicts }
    if detail.mergeable == "UNKNOWN" { return .computing }
    return .none
}

/// How long to wait before reading the PR again while the provider is still
/// working out whether it can merge, after `attempt` reads already made:
/// soon at first, then less often, and nil once it is time to stop asking.
/// GitHub usually answers within seconds, but a busy repo can take minutes.
public func mergeabilityRecheckDelay(attempt: Int) -> Int? {
    let delays = [3, 6, 12, 24, 48, 60]
    return delays.indices.contains(attempt) ? delays[attempt] : nil
}

public enum MergePin: Sendable, Equatable {
    case pinned(String)
    case refused(String)
}

/// The commit a merge is pinned to, so a push since can't merge unseen. With
/// no full commit on screen (a checkout still cloning, a diff still loading)
/// it refuses rather than merge unpinned.
public func resolveMergePin(head: String?, refusal: String?) -> MergePin {
    if let head, isFullSha(head) { return .pinned(head) }
    return .refused(refusal ?? "There's no reviewed commit to merge yet.")
}

public enum MergeOperation: Sendable, Equatable {
    case merge, enableAutoMerge
    /// Skips the branch rules the server's offer lists.
    case mergePastRules(MergeBypassOffer)
}

/// What the merge confirmation asks, naming the commit it is pinned to.
public struct MergeConfirmation: Sendable, Equatable {
    public var title: String
    public var message: String
    public var action: String
    public var busyLabel: String
}

public func mergeConfirmation(_ op: MergeOperation, method: MergeMethod, pr: String, baseRef: String,
                              head: String) -> MergeConfirmation {
    let base = baseRef.isEmpty ? "the base branch" : baseRef
    let pin = "It is pinned to \(head.prefix(7)), the commit on screen, and is refused if the pull request has "
        + "moved past it."
    switch op {
    case .merge:
        return MergeConfirmation(
            title: "Merge \(pr) into \(base)?",
            message: "\(method.menuLabel). \(pin)",
            action: "Merge", busyLabel: "Merging…")
    case .enableAutoMerge:
        return MergeConfirmation(
            title: "Enable auto-merge for \(pr)?",
            message: "It merges into \(base) on its own (\(method.menuLabel.lowercased())) once its required "
                + "checks and reviews pass. \(pin)",
            action: "Enable auto-merge", busyLabel: "Enabling…")
    case .mergePastRules(let offer):
        return MergeConfirmation(
            title: "Merge \(pr) into \(offer.baseRef) past its branch rules?",
            message: "This skips:\n" + offer.rules.map { "• \($0)" }.joined(separator: "\n")
                + "\n\n\(method.menuLabel). \(pin)",
            action: "Skip these rules and merge", busyLabel: "Merging…")
    }
}

/// Why what the server offered can't be merged this way at the commit on screen, or nil when it can.
public func bypassRefusal(_ offer: MergeBypassOffer, method: MergeMethod, head: String) -> String? {
    if offer.headSha != head {
        return "This pull request was pushed to since you opened it. Reload it and look again."
    }
    if !offer.mergeMethods.contains(method) {
        return "\(offer.baseRef) doesn't allow that way of merging. Pick another."
    }
    return nil
}

/// What the conflict banner says once the agent has the conflicts.
public func handOffMessage(_ handOff: AgentHandOff) -> String {
    switch handOff.outcome {
    case "sent": return "Sent to the agent in “\(handOff.name)”."
    case "started": return "Started an agent in “\(handOff.name)” on it."
    case "created": return "Created “\(handOff.name)”; its agent starts on the conflicts once it is set up."
    default: return handOff.reason ?? ""
    }
}

/// The provider has moved past the checkout: someone pushed since it was fetched.
public func hasNewCommits(_ pr: ReviewWorkspacePr, providerHead: String?) -> Bool {
    guard pr.status == "ready", let head = pr.headSha, !head.isEmpty, let providerHead, !providerHead.isEmpty else {
        return false
    }
    return providerHead != head
}

// MARK: Checks

public enum CheckTone: Sendable { case running, passed, failed }

public func checkTone(_ check: PrCheck) -> CheckTone {
    if check.status != "COMPLETED" { return .running }
    return passingConclusions.contains((check.conclusion ?? "").uppercased()) ? .passed : .failed
}

/// The check run whose log "View log" reads: a failed GitHub check run. The
/// server reads logs from GitHub Actions only, and a commit status has no run.
public func checkLogRunId(_ ref: PrRef?, _ check: PrCheck) -> Int? {
    guard case .github = ref, isFailingCheck(check) else { return nil }
    return check.checkRunId
}

public func checkGlyph(_ check: PrCheck) -> String {
    switch checkTone(check) {
    case .running: return "○"
    case .passed: return "✓"
    case .failed: return "✕"
    }
}

/// The conclusion, or the status while the check still runs.
public func checkOutcome(_ check: PrCheck) -> String {
    (check.conclusion ?? check.status).lowercased()
}

/// An http(s) link with control characters stripped, or nil for anything
/// else, so a copied link can't be a `javascript:` or `file:` one.
public func clipboardSafeURL(_ url: String?) -> String? {
    guard let url, !url.isEmpty else { return nil }
    let clean = clipboardSafeText(url)
    guard let scheme = URLComponents(string: clean)?.scheme?.lowercased(), scheme == "http" || scheme == "https" else {
        return nil
    }
    return clean
}

/// One check as a pasteable line. The name is provider-supplied, so it is
/// stripped before it can forge a line of its own in the block.
public func checkLine(_ check: PrCheck) -> String {
    let line = "\(checkGlyph(check)) \(clipboardSafeText(check.name)) (\(checkOutcome(check)))"
    return clipboardSafeURL(check.url).map { "\(line) \($0)" } ?? line
}

public func checksClipboardText(_ checks: [PrCheck]) -> String {
    checks.map(checkLine).joined(separator: "\n")
}

// MARK: Reviewers

extension ReviewerState {
    public var label: String {
        switch self {
        case .approved: return "Approved"
        case .changesRequested: return "Changes requested"
        case .commented: return "Commented"
        case .pending: return "Awaiting review"
        case .dismissed: return "Dismissed"
        }
    }
}

/// Requested reviewers first, then changes requested, approved, commented,
/// dismissed, and the rest; by login within each.
public func sortReviewers(_ reviewers: [PrReviewer]) -> [PrReviewer] {
    func rank(_ r: PrReviewer) -> Int {
        if r.isRequested { return 0 }
        switch r.state {
        case .changesRequested: return 1
        case .approved: return 2
        case .commented: return 3
        case .dismissed: return 4
        case .pending: return 5
        }
    }
    return reviewers.sorted { a, b in
        let (ra, rb) = (rank(a), rank(b))
        return ra != rb ? ra < rb : a.login.localizedCompare(b.login) == .orderedAscending
    }
}

// MARK: Threads

/// General threads (no path) first, then one group per path in the order
/// the paths first appear.
public func groupThreadsByPath(_ threads: [PrThread]) -> (general: [PrThread], files: [(path: String, threads: [PrThread])]) {
    var general: [PrThread] = []
    var order: [String] = []
    var byPath: [String: [PrThread]] = [:]
    for t in threads {
        guard let path = t.path, !path.isEmpty else {
            general.append(t)
            continue
        }
        if byPath[path] == nil { order.append(path) }
        byPath[path, default: []].append(t)
    }
    return (general, order.map { ($0, byPath[$0] ?? []) })
}

/// Comments per path, replies and outdated threads included, for the nav's counts.
public func navCommentCounts(_ threads: [PrThread]) -> [String: Int] {
    var counts: [String: Int] = [:]
    for t in threads {
        guard let path = t.path else { continue }
        counts[path, default: 0] += t.comments.count
    }
    return counts
}

/// Paths with at least one unresolved thread.
public func navOpenThreadPaths(_ threads: [PrThread]) -> Set<String> {
    Set(threads.filter { !$0.isResolved }.compactMap(\.path))
}

// MARK: The workspace and its nav

/// "repo#12".
public func prLabel(_ ref: PrRef) -> String { "\(ref.repoName)#\(ref.number)" }

/// What a tab's owner label says: "#12" when every PR is from one repo,
/// since the number is then enough; "repo#12" otherwise.
public func tabOwnerLabel(_ pr: ReviewWorkspacePr, among prs: [ReviewWorkspacePr]) -> String {
    prs.allSatisfy({ $0.ref.displayRepo == pr.ref.displayRepo }) ? "#\(pr.ref.number)" : prLabel(pr.ref)
}

/// Anything about the workspace still moving, so it is worth reading again soon.
public func isSettling(_ ws: ReviewWorkspace) -> Bool {
    ws.status == "archiving" || ws.prs.contains {
        $0.status == "pending" || $0.status == "cloning" || $0.worktreeStatus == "pending"
            || $0.worktreeStatus == "checking-out" || $0.setupStatus == "running"
    }
}

/// What the nav says about a PR's checkout: nothing once it is ready,
/// otherwise the clone's progress or why it failed.
public func cloneStatusText(_ pr: ReviewWorkspacePr, lastLog: String?) -> String? {
    if pr.status == "error" { return pr.error ?? "Clone failed" }
    if pr.status == "pending" { return "Waiting to clone…" }
    if pr.status == "cloning" { return lastLog.map { "Cloning · \($0)" } ?? "Cloning…" }
    if pr.worktreeStatus == "checking-out" { return "Checking out…" }
    if pr.worktreeStatus == "error" { return pr.error ?? "Checkout failed" }
    return nil
}

/// The checkout is on disk but nobody has said whether its setup may run.
public func needsSetupAnswer(_ pr: ReviewWorkspacePr) -> Bool {
    pr.worktreeStatus == "ready" && pr.setupConsent == nil && pr.setupStatus == nil
}

/// What the nav says about a PR's setup run; nil when there was no run to show.
public func setupStatusText(_ pr: ReviewWorkspacePr) -> String? {
    switch pr.setupStatus {
    case "running": return "Setup is running"
    case "succeeded": return "Setup finished"
    case "failed": return "Setup failed"
    default: return nil
    }
}

/// The output of the setup run in flight, put together from the PR's progress
/// streams. A stream that ends without the run's outcome is followed again:
/// the connection may have dropped, this viewer may have fallen too far
/// behind, or a run started over keeps the PR "running".
public struct LiveSetupOutput: Sendable, Equatable {
    /// The PR's own code prints this, and could print until the app runs out of memory.
    static let maxBytes = 64 * 1024

    public private(set) var text = ""
    /// Nothing on the server is running the setup the PR says is running.
    public private(set) var lost = false
    public private(set) var done = false
    private var phase: String?
    private var found = false

    public init() {}

    /// A stream replays what came before, so its first event replaces the text.
    public mutating func streamStarted() {
        phase = nil
        found = false
    }

    public mutating func apply(_ event: ReviewProgressEvent) {
        var line = ""
        switch event {
        case .start(let phase): self.phase = phase
        case .done(let phase, _, _): self.phase = phase
        case .log(let text): line = text
        }
        // The stream is the PR's latest run, which can be a refresh. A long
        // run's start is no longer replayed, so no phase counts as setup.
        if let phase, phase != "setup" {
            text = ""
            lost = true
            return
        }
        if case .done = event {
            done = true
            return
        }
        if !found { text = "" }
        found = true
        lost = false
        text += line
        // Twice the cap, so that a long output isn't cut again on every event.
        if text.utf8.count > 2 * Self.maxBytes {
            text = String(decoding: text.utf8.suffix(Self.maxBytes), as: UTF8.self)
        }
    }

    public mutating func streamEnded() {
        if !done, !found { lost = true }
    }
}

/// "3h ago": the short form, for the workspace list.
public func shortAgo(_ iso: String?, now: Date = Date()) -> String {
    guard let iso, let date = parseISODate(iso) else { return "never opened" }
    let minutes = Int((now.timeIntervalSince(date) / 60).rounded())
    if minutes < 1 { return "just now" }
    if minutes < 60 { return "\(minutes)m ago" }
    let hours = Int((Double(minutes) / 60).rounded())
    if hours < 24 { return "\(hours)h ago" }
    return "\(Int((Double(hours) / 24).rounded()))d ago"
}

/// The list's order: newest workspace first. Opening one doesn't move it,
/// so a workspace stays where the user last saw it.
public func sortedReviewWorkspaces(_ list: [ReviewWorkspace]) -> [ReviewWorkspace] {
    list.sorted { $0.createdAt > $1.createdAt }
}

/// Paths matching every space-separated word of `query`, in any case, so
/// "tabs diff" finds `src/review/tabs/DiffTab.tsx`. At most `max`.
public func filterPaths(_ paths: [String], query: String, max: Int = 200) -> [String] {
    let words = query.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
    guard !words.isEmpty else { return [] }
    var out: [String] = []
    for p in paths {
        let lower = p.lowercased()
        if words.allSatisfy({ lower.contains($0) }) {
            out.append(p)
            if out.count >= max { break }
        }
    }
    return out
}

// MARK: Stack layers

/// The stack's layers the workspace could add: open PRs it doesn't hold
/// yet, bottom first. A merged layer is already in the trunk, and a branch
/// with no PR has nothing to check out.
public func addableLayers(_ stack: PrStack, held: Set<String>) -> [StackEntry] {
    stack.entries.filter { $0.hasPullRequest && $0.state == "open" && !held.contains($0.ref.key) }
}

/// Ticked to start with unless someone has already approved it.
public func pickedByDefault(_ entry: StackEntry) -> Bool { entry.reviewDecision != "approved" }

/// "Couldn't add a; b", from the layers that failed.
public func stackAddError(_ failures: [String]) -> String? {
    failures.isEmpty ? nil : "Couldn't add \(failures.joined(separator: "; "))"
}

// MARK: File trees

/// One row of a folder tree as drawn: a folder or file, and how deep it sits.
public struct FileTreeRow: Sendable, Equatable, Identifiable {
    public var node: FileTreeNode
    public var depth: Int
    public var id: String { node.path }
}

/// The rows a tree shows, flattened so a long tree can be drawn lazily.
/// A folder is open when `startsOpen`, unless its path is in `toggled`.
public func visibleTreeRows(_ nodes: [FileTreeNode], startsOpen: Bool, toggled: Set<String>) -> [FileTreeRow] {
    var rows: [FileTreeRow] = []
    func walk(_ nodes: [FileTreeNode], _ depth: Int) {
        for node in nodes {
            rows.append(FileTreeRow(node: node, depth: depth))
            if let children = node.children, startsOpen != toggled.contains(node.path) { walk(children, depth + 1) }
        }
    }
    walk(nodes, 0)
    return rows
}

// MARK: Setup consent

/// The branch as the setup prompt names it: with its owner when it lives in a fork.
public func setupBranchLabel(_ info: ReviewSetupInfo, fromFork: Bool) -> String {
    let branch = info.branch ?? "unknown"
    if fromFork, let author = info.author { return "\(author):\(branch)" }
    return branch
}

/// Nothing is offered to run unless both what and where are known: the
/// answer pins both, and a nil would pin nothing.
public func setupRunnable(_ info: ReviewSetupInfo?) -> Bool {
    guard let info, let script = info.script, !script.isEmpty, let head = info.headSha, !head.isEmpty else {
        return false
    }
    return true
}

/// The sandbox notes split into paragraphs on blank lines.
public func paragraphs(_ text: String?) -> [String] {
    guard let text else { return [] }
    return text.components(separatedBy: "\n")
        .split { $0.trimmingCharacters(in: .whitespaces).isEmpty }
        .map { $0.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines) }
        .filter { !$0.isEmpty }
}

/// The ref for a workspace's linked PR: from its link when there is one,
/// which also covers Azure, else the repo's GitHub owner and name.
public func linkedPrRef(url: String?, owner: String, repo: String, number: Int) -> PrRef {
    url.flatMap(parsePrLink) ?? .github(owner: owner, repo: repo, number: number)
}

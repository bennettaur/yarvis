import Foundation

// What the quick switcher (Cmd-K) can jump to, and how a typed query ranks
// it. As the web's `src/lib/quickSwitch.ts`, so both give the same order.

public enum SwitchTarget: Sendable, Equatable {
    case workspace(id: String)
    case review(id: String, prId: String?)
    /// A page by the web's nav id, such as `settings`.
    case tab(String)
}

public struct SwitchItem: Sendable, Equatable, Identifiable {
    public var id: String
    /// What the row is, shown as a small label: "Workspace", "Review", "PR", "View".
    public var label: String
    public var title: String
    public var subtitle: String
    /// Matched after the title, so a repo name or PR number finds the row too.
    public var keywords: [String]
    public var target: SwitchTarget
}

/// Past this many rows the list stops being scannable; a few more letters narrow it.
public let maxSwitchRows = 50

public func workspaceSwitchItems(_ workspaces: [WorkspaceSummary]) -> [SwitchItem] {
    workspaces.filter { $0.status != "archived" && $0.status != "archiving" }.map { ws in
        let repos = ws.repoNames ?? []
        let prs = (ws.prs ?? []).map { "\($0.repoName)#\($0.prNumber)" }
        return SwitchItem(id: switchKey(RecentPlace(.workspace, id: ws.id)), label: "Workspace", title: ws.name,
                          subtitle: (repos + prs.map { "PR \($0)" }).joined(separator: " · "),
                          keywords: [ws.slug ?? ""] + repos + prs, target: .workspace(id: ws.id))
    }
}

/// A review workspace, and each PR in it on a row of its own, so typing a PR's
/// title lands on that PR rather than only on the workspace holding it.
public func reviewSwitchItems(_ workspaces: [ReviewWorkspace]) -> [SwitchItem] {
    workspaces.filter { $0.status == "active" }.flatMap { ws -> [SwitchItem] in
        let prs = ws.prs.map { (pr: $0, ref: "\($0.ref.displayRepo)#\($0.ref.number)") }
        let workspace = SwitchItem(id: switchKey(RecentPlace(.review, id: ws.id)), label: "Review", title: ws.name,
                                   subtitle: prs.map(\.pr.title).joined(separator: " · "),
                                   keywords: prs.flatMap { [$0.pr.title, $0.ref] },
                                   target: .review(id: ws.id, prId: nil))
        return [workspace] + prs.map { pr, ref in
            SwitchItem(id: "review-pr:\(pr.id)", label: "PR", title: pr.title, subtitle: "\(ref) · in \(ws.name)",
                       keywords: [ref, ws.name, pr.author ?? "", pr.headRef ?? ""],
                       target: .review(id: ws.id, prId: pr.id))
        }
    }
}

/// A row per page, given the sidebar's pages in nav order.
public func tabSwitchItems(_ pages: [(id: String, title: String)]) -> [SwitchItem] {
    pages.map { page in
        SwitchItem(id: "tab:\(page.id)", label: "View", title: page.title, subtitle: "Go to view",
                   keywords: [page.id], target: .tab(page.id))
    }
}

/// How well `item` answers `tokens`, or nil when a token matches nowhere.
/// Every word typed has to appear somewhere, the way a search for "auth fix"
/// means both words. A word at the start of the title counts most, then at the
/// start of any word in it, then anywhere in it, then in the keywords.
public func switchMatchScore(_ item: SwitchItem, tokens: [String]) -> Int? {
    let title = item.title.lowercased()
    let words = title.split { $0.isWhitespace || "-_/#:.".contains($0) }
    let otherText = ([item.subtitle] + item.keywords).joined(separator: " ").lowercased()
    var score = 0
    for token in tokens {
        if title.hasPrefix(token) {
            score += 4
        } else if words.contains(where: { $0.hasPrefix(token) }) {
            score += 3
        } else if title.contains(token) {
            score += 2
        } else if otherText.contains(token) {
            score += 1
        } else {
            return nil
        }
    }
    return score
}

/// The id `workspaceSwitchItems` and `reviewSwitchItems` give a place's row.
private func switchKey(_ place: RecentPlace) -> String { "\(place.kind.rawValue):\(place.id)" }

/// The rows for `query`, best first. Places visited recently win ties, and with
/// no query they lead the list. The place on screen goes last among them, so
/// the first row is always somewhere else, which makes Cmd-K then Return a
/// flip back to the previous workspace.
///
/// A review PR gets its own row only once something is typed: with an empty
/// query its workspace stands in for it.
public func rankSwitchItems(_ items: [SwitchItem], query: String, recent: [RecentPlace],
                            onScreen: RecentPlace?) -> [SwitchItem] {
    var recency: [String: Int] = [:]
    for place in recent where place != onScreen && recency[switchKey(place)] == nil {
        recency[switchKey(place)] = recency.count
    }
    if let onScreen { recency[switchKey(onScreen)] = recency.count }

    let tokens = query.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
    let scored = items.enumerated().compactMap { index, item -> (item: SwitchItem, order: (Int, Int, Int))? in
        if tokens.isEmpty, case .review(_, .some) = item.target { return nil }
        guard let score = switchMatchScore(item, tokens: tokens) else { return nil }
        return (item, (-score, recency[item.id] ?? .max, index))
    }
    return scored.sorted { $0.order < $1.order }.prefix(maxSwitchRows).map(\.item)
}

/// The open quick switcher: what's typed, what's loaded and which row is
/// selected. As the web's `QuickSwitcher.tsx`.
public struct QuickSwitchState: Sendable {
    public private(set) var workspaces: [WorkspaceSummary]
    public private(set) var reviews: [ReviewWorkspace]
    /// True until every list has rows from its page or its first read is over.
    public private(set) var loading: Bool
    /// Why a list couldn't be read. The other list's rows still show.
    public private(set) var error: String?
    public var query = "" {
        didSet { if query != oldValue { selected = 0 } }
    }
    private var selected = 0
    private let tabs: [SwitchItem]
    private let recent: [RecentPlace]
    private let onScreen: RecentPlace?

    /// Starts from the lists the Workspaces and Review pages hold, which show
    /// at once while they are read again. An empty one counts as still
    /// loading, since its page may not have read it yet.
    public init(pages: [(id: String, title: String)], recent: [RecentPlace], onScreen: RecentPlace?,
                workspaces: [WorkspaceSummary] = [], reviews: [ReviewWorkspace] = []) {
        self.workspaces = workspaces
        self.reviews = reviews
        loading = workspaces.isEmpty || reviews.isEmpty
        tabs = tabSwitchItems(pages)
        self.recent = recent
        self.onScreen = onScreen
    }

    /// Both reads are over. A list whose read failed keeps the rows it had.
    public mutating func finishLoading(workspaces: Result<[WorkspaceSummary], Error>,
                                       reviews: Result<[ReviewWorkspace], Error>) {
        var failures: [Error] = []
        switch workspaces {
        case .success(let list): self.workspaces = list
        case .failure(let failure): failures.append(failure)
        }
        switch reviews {
        case .success(let list): self.reviews = list
        case .failure(let failure): failures.append(failure)
        }
        error = failures.first?.localizedDescription
        loading = false
    }

    /// With nothing typed, Return means "back to the previous place", which can
    /// be in a list still loading. Showing the rest early would send Return elsewhere.
    public var rows: [SwitchItem] {
        if loading && query.allSatisfy(\.isWhitespace) { return [] }
        let items = workspaceSwitchItems(workspaces) + reviewSwitchItems(reviews) + tabs
        return rankSwitchItems(items, query: query, recent: recent, onScreen: onScreen)
    }

    /// The selected row's index in a list of `count` rows, which can have
    /// shrunk since it was picked.
    public func activeIndex(count: Int) -> Int { max(0, min(selected, count - 1)) }

    public var activeRow: SwitchItem? {
        let rows = rows
        return rows.isEmpty ? nil : rows[activeIndex(count: rows.count)]
    }

    public mutating func select(_ index: Int) { selected = index }

    /// Moves the selection, wrapping around at either end.
    public mutating func move(by step: Int) {
        let count = rows.count
        selected = count == 0 ? 0 : (activeIndex(count: count) + step + count) % count
    }
}

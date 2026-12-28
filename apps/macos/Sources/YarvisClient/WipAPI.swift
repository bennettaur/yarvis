import Foundation

/// One row of the In progress list: something the user has
/// open (a PR, issue, task or workspace), rolled up read-only by the server.
/// Mirrors the web's `WipItem`.
public struct WipItem: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    /// `pr`, `starred-pr`, `review`, `issue`, `task` or `workspace`.
    public var source: String
    public var title: String
    public var subtitle: String?
    /// Where opening the row goes, in the attention items' nav target shape.
    public var navTarget: JSONValue?
    /// The same work's ticket, task or workspace, which have no row of their
    /// own. The server leaves it out when there is none.
    public var related: [WipItem]?

    public init(id: String, source: String, title: String, subtitle: String? = nil, navTarget: JSONValue? = nil,
                related: [WipItem]? = nil) {
        self.id = id
        self.source = source
        self.title = title
        self.subtitle = subtitle
        self.navTarget = navTarget
        self.related = related
    }

    /// The row's badge, as the web's `WIP_LABEL`. A source this client
    /// doesn't know shows its own name.
    public var sourceLabel: String {
        switch source {
        case "pr": return "PR"
        case "starred-pr": return "★ PR"
        case "review": return "Review"
        case "issue": return "Issue"
        case "task": return "Task"
        case "workspace": return "Workspace"
        default: return source.capitalized
        }
    }

    /// The badge's tooltip, as the web's `WIP_HINT`.
    public var sourceHint: String? {
        switch source {
        case "pr": return "One of your open pull requests"
        case "starred-pr": return "A pull request you starred"
        case "review": return "A guided review you haven't read to the end"
        case "issue": return "An issue or ticket you are working on, labelled for you, or starred"
        case "task": return "An open task that is due, overdue or marked in progress"
        case "workspace": return "A workspace currently in use"
        default: return nil
        }
    }
}

public struct WipOverview: Codable, Sendable, Equatable {
    public var items: [WipItem] = []
    /// Sources that couldn't be read, so the list isn't complete.
    public var unavailable: [String] = []

    public init(items: [WipItem] = [], unavailable: [String] = []) {
        self.items = items
        self.unavailable = unavailable
    }

    public var isEmpty: Bool { items.isEmpty && unavailable.isEmpty }
}

/// The list for the Tasks page, where tasks have groups of their own. A task's
/// row gives way to the ticket or workspace linked to it.
public func wipWithoutTasks(_ items: [WipItem]) -> [WipItem] {
    items.flatMap { $0.source == "task" ? ($0.related ?? []) : [$0] }.map { item in
        var item = item
        item.related = item.related?.filter { $0.source != "task" }
        return item
    }
}

/// What the list says is missing from it.
public func wipGaps(unavailable: [String], error: String?) -> [String] {
    var gaps: [String] = []
    if !unavailable.isEmpty { gaps.append("Couldn't read \(unavailable.joined(separator: ", ")).") }
    if let error { gaps.append("Couldn't load the list: \(error)") }
    return gaps
}

extension YarvisClient {
    /// The prioritized In progress list; empty when no source is configured.
    /// The server holds some providers' answers for a few minutes; `refresh`
    /// is the user asking for it again.
    public func wipOverview(refresh: Bool = false) async throws -> WipOverview {
        try await get(WipOverview.self, Self.sidecar("/api/wip/overview") + (refresh ? "?refresh=true" : ""))
    }
}

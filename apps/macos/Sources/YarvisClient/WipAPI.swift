import Foundation

/// One row of the attention panel's In progress list: something the user has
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

    public init(id: String, source: String, title: String, subtitle: String? = nil, navTarget: JSONValue? = nil) {
        self.id = id
        self.source = source
        self.title = title
        self.subtitle = subtitle
        self.navTarget = navTarget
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
        case "issue": return "An issue you are working on, labelled for you, or starred"
        case "task": return "One of today's open tasks"
        case "workspace": return "A workspace currently in use"
        default: return nil
        }
    }
}

extension YarvisClient {
    /// The prioritized In progress list; empty when no source is configured.
    public func wip() async throws -> [WipItem] {
        try await get([WipItem].self, Self.sidecar("/api/wip"))
    }
}

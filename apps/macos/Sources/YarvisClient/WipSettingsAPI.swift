import Foundation

/// Which streams feed the "In progress" list, and the
/// GitHub issue labels behind its labeled-issues source.
public struct WipConfig: Codable, Sendable, Equatable {
    public struct Sources: Codable, Sendable, Equatable {
        public var myPrs: Bool
        public var starredPrs: Bool
        public var reviews: Bool
        public var issues: Bool
        public var tasks: Bool
        public var workspaces: Bool
    }

    public var sources: Sources
    public var issueLabels: [String]

    /// Adds a typed label. Blank and repeated labels change nothing.
    public func adding(label raw: String) -> WipConfig {
        let label = raw.trimmingCharacters(in: .whitespaces)
        guard !label.isEmpty, !issueLabels.contains(label) else { return self }
        var next = self
        next.issueLabels.append(label)
        return next
    }

    public func removing(label: String) -> WipConfig {
        var next = self
        next.issueLabels.removeAll { $0 == label }
        return next
    }

    /// The toggleable sources, in the web's order, with its labels.
    public static var sourceFields: [(key: WritableKeyPath<Sources, Bool>, label: String, hint: String)] { [
        (\.myPrs, "My open PRs", "Every open PR you authored on GitHub and Azure DevOps (can be noisy)"),
        (\.starredPrs, "Starred PRs", "PRs you've starred"),
        (\.reviews, "Guided reviews", "Guided reviews you haven't read to the end"),
        (\.issues, "Issues", 
         "Issues you've started work on, JIRA and Azure Boards tickets assigned to you and in progress, and starred issues"),
        (\.tasks, "Today's tasks", "Open tasks due today, overdue or marked in progress"),
        (\.workspaces, "Active workspaces", "Workspaces currently in use"),
    ] }
}

extension YarvisClient {
    public func wipConfig() async throws -> WipConfig {
        try await get(WipConfig.self, Self.sidecar("/api/wip/config"))
    }

    public func saveWipConfig(_ config: WipConfig) async throws -> WipConfig {
        let data = try JSONEncoder().encode(config)
        let body = try JSONDecoder().decode(JSONValue.self, from: data)
        return try Self.decode(WipConfig.self, await send("PUT", Self.sidecar("/api/wip/config"), body: body))
    }
}

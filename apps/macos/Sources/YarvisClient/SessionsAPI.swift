import Foundation

// MARK: - Claude Code sessions and plans (server `cc/mod.rs`)

/// A folder under `~/.claude/projects` on the server's machine.
public struct CcProject: Codable, Sendable, Identifiable, Equatable, Hashable {
    public var dir: String
    /// The project's real path, when its sessions record one.
    public var path: String?
    public var sessionCount: Int
    public var updatedAt: String?

    public var id: String { dir }

    /// The project picker's label, as the web writes it.
    public var label: String { "\(path ?? dir) (\(sessionCount))" }

    public init(dir: String, path: String? = nil, sessionCount: Int, updatedAt: String? = nil) {
        self.dir = dir
        self.path = path
        self.sessionCount = sessionCount
        self.updatedAt = updatedAt
    }
}

public struct CcSession: Codable, Sendable, Equatable, Hashable {
    /// Nil for a session file that never recorded one; such a row can't open.
    public var id: String?
    public var title: String?
    public var firstPrompt: String?
    public var lastPrompt: String?
    public var messageCount: Int
    public var cwd: String?
    public var gitBranch: String?
    public var startedAt: String?
    public var updatedAt: String?

    public init(id: String?, title: String? = nil, firstPrompt: String? = nil, lastPrompt: String? = nil,
                messageCount: Int = 0, cwd: String? = nil, gitBranch: String? = nil, startedAt: String? = nil,
                updatedAt: String? = nil) {
        self.id = id
        self.title = title
        self.firstPrompt = firstPrompt
        self.lastPrompt = lastPrompt
        self.messageCount = messageCount
        self.cwd = cwd
        self.gitBranch = gitBranch
        self.startedAt = startedAt
        self.updatedAt = updatedAt
    }

    /// The title, else the first 70 characters of the first prompt, else the id.
    public var displayTitle: String {
        title ?? firstPrompt.map { String($0.prefix(70)) } ?? id ?? ""
    }

    /// `main · 12 msgs · 2026-11-24`, leaving out what's missing.
    public var metaLine: String {
        (gitBranch.map { "\($0) · " } ?? "") + "\(messageCount) msgs"
            + (updatedAt.map { " · \($0.prefix(10))" } ?? "")
    }
}

/// A session list row, keyed by the session's id rather than its position, so
/// a reload that puts a new session on top doesn't hand the rows below it
/// another session's identity.
public struct CcSessionRow: Identifiable, Sendable, Equatable {
    public let id: String
    public let session: CcSession
}

/// The rows the list shows, keeping the sessions whose title, prompts, branch
/// or directory hold every word of `query`. A session with no id, which can't
/// open, is keyed by its place in the list, as nothing else names it.
public func ccSessionRows(_ sessions: [CcSession], query: String = "") -> [CcSessionRow] {
    sessions.enumerated().compactMap { index, session in
        guard searchMatches(query, [session.displayTitle, session.firstPrompt, session.lastPrompt,
                                    session.gitBranch, session.cwd]) else { return nil }
        return CcSessionRow(id: session.id ?? "no-id:\(index)", session: session)
    }
}

/// True when every whitespace-separated word of `query` appears, ignoring case,
/// in one of `fields`. An empty query matches everything.
func searchMatches(_ query: String, _ fields: [String?]) -> Bool {
    let words = query.split(whereSeparator: \.isWhitespace)
    guard !words.isEmpty else { return true }
    let haystack = fields.compactMap { $0 }
    return words.allSatisfy { word in haystack.contains { $0.localizedCaseInsensitiveContains(word) } }
}

public struct CcTranscriptEntry: Codable, Sendable, Equatable, Hashable {
    public var role: String
    public var text: String
    public var timestamp: String?

    public init(role: String, text: String, timestamp: String? = nil) {
        self.role = role
        self.text = text
        self.timestamp = timestamp
    }
}

/// A plan file under `~/.claude/plans`.
public struct CcPlan: Codable, Sendable, Identifiable, Equatable, Hashable {
    public var name: String
    public var title: String?
    public var updatedAt: String
    public var size: Int

    public var id: String { name }

    public init(name: String, title: String? = nil, updatedAt: String, size: Int = 0) {
        self.name = name
        self.title = title
        self.updatedAt = updatedAt
        self.size = size
    }
}

extension YarvisClient {
    public func ccProjects() async throws -> [CcProject] {
        try await get([CcProject].self, Self.sidecar("/api/cc/projects"))
    }

    public func ccSessions(projectDir: String) async throws -> [CcSession] {
        try await get([CcSession].self, Self.sidecar("/api/cc/projects/\(encodePathSegment(projectDir))/sessions"))
    }

    public func ccTranscript(projectDir: String, sessionId: String) async throws -> [CcTranscriptEntry] {
        try await get([CcTranscriptEntry].self, Self.sidecar(
            "/api/cc/projects/\(encodePathSegment(projectDir))/sessions/\(encodePathSegment(sessionId))"))
    }

    public func ccPlans() async throws -> [CcPlan] {
        try await get([CcPlan].self, Self.sidecar("/api/cc/plans"))
    }

    /// The plan's markdown.
    public func ccPlan(name: String) async throws -> String {
        struct Answer: Decodable { var content: String }
        return try await get(Answer.self, Self.sidecar("/api/cc/plans/\(encodePathSegment(name))")).content
    }
}

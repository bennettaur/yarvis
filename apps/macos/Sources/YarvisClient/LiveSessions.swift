import Foundation

// MARK: - Live Claude Code sessions (server `workspaces/live_sessions.rs`)

/// The kind of work an agent's recent tool calls add up to.
public enum WorkKind: String, Codable, Sendable, Equatable {
    case research, coding, testing, shell, planning, reviewing, delegating, thinking, idle

    /// The web's icon and wording.
    public var label: String {
        let icon = switch self {
        case .research: "🔎"
        case .coding: "📝"
        case .testing: "🧪"
        case .shell: "💻"
        case .planning: "📋"
        case .reviewing: "👀"
        case .delegating: "🤝"
        case .thinking: "💭"
        case .idle: "💤"
        }
        return "\(icon) \(rawValue)"
    }
}

public struct LiveSubagent: Decodable, Sendable, Equatable, Identifiable {
    public var id: String
    public var agentType: String?
    /// Nil for a kind this build doesn't know.
    public var work: WorkKind?
    public var lastAction: String?
    public var model: String?

    private enum CodingKeys: String, CodingKey { case id, agentType, work, lastAction, model }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(String.self, forKey: .id)
        agentType = try values.decodeIfPresent(String.self, forKey: .agentType)
        work = try values.decodeIfPresent(String.self, forKey: .work).flatMap(WorkKind.init(rawValue:))
        lastAction = try values.decodeIfPresent(String.self, forKey: .lastAction)
        model = try values.decodeIfPresent(String.self, forKey: .model)
    }
}

/// A running Claude Code session. A nil field is one Claude Code hasn't
/// reported. The wording matches the web's `src/lib/liveSessions.ts`.
public struct LiveSession: Decodable, Sendable, Equatable, Identifiable {
    public var workspaceId: String
    public var workspaceName: String
    public var sessionKey: String
    public var claudeSessionId: String
    /// Waiting on a permission prompt.
    public var blocked: Bool
    public var work: WorkKind?
    public var lastAction: String?
    public var model: String?
    public var contextTokens: Int?
    public var contextWindow: Int?
    public var subagents: [LiveSubagent]

    public var id: String { "\(sessionKey):\(claudeSessionId)" }

    private enum CodingKeys: String, CodingKey {
        case workspaceId, workspaceName, sessionKey, claudeSessionId, blocked, work, lastAction, model
        case contextTokens, contextWindow, subagents
    }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        workspaceId = try values.decode(String.self, forKey: .workspaceId)
        workspaceName = try values.decode(String.self, forKey: .workspaceName)
        sessionKey = try values.decode(String.self, forKey: .sessionKey)
        claudeSessionId = try values.decode(String.self, forKey: .claudeSessionId)
        blocked = try values.decode(Bool.self, forKey: .blocked)
        work = try values.decodeIfPresent(String.self, forKey: .work).flatMap(WorkKind.init(rawValue:))
        lastAction = try values.decodeIfPresent(String.self, forKey: .lastAction)
        model = try values.decodeIfPresent(String.self, forKey: .model)
        contextTokens = try values.decodeIfPresent(Int.self, forKey: .contextTokens)
        contextWindow = try values.decodeIfPresent(Int.self, forKey: .contextWindow)
        subagents = try values.decode([LiveSubagent].self, forKey: .subagents)
    }

    public var status: String {
        blocked ? "✋ waiting for permission" : work?.label ?? "No activity reported yet"
    }

    public var terminalLabel: String {
        sessionKey == WorkspaceSummary.agentSessionId(workspaceId: workspaceId) ? "Agent tab" : "Terminal tab"
    }

    /// How full the context is, 0 to 100, or nil when either number is missing.
    public var contextPercent: Int? {
        guard let contextTokens, let contextWindow, contextWindow > 0 else { return nil }
        return min(100, Int((Double(contextTokens) / Double(contextWindow) * 100).rounded()))
    }

    /// `84k of 200k tokens (42%)`, or only the tokens when the window isn't known.
    public var contextLabel: String? {
        guard let contextTokens else { return nil }
        guard let contextPercent, let contextWindow else { return "\(thousands(contextTokens)) tokens" }
        return "\(thousands(contextTokens)) of \(thousands(contextWindow)) tokens (\(contextPercent)%)"
    }

    /// The session in one line, for the folded workspace header.
    public var summary: String {
        let agents = subagents.isEmpty ? nil : "\(subagents.count) subagent\(subagents.count == 1 ? "" : "s")"
        return [status, agents, model, contextPercent.map { "\($0)% context" }]
            .compactMap(\.self).joined(separator: " · ")
    }
}

private func thousands(_ tokens: Int) -> String {
    tokens < 1000 ? "\(tokens)" : "\(Int((Double(tokens) / 1000).rounded()))k"
}

extension YarvisClient {
    /// The live sessions of one workspace, or of every active one.
    public func liveSessions(workspaceId: String? = nil) async throws -> [LiveSession] {
        let query = workspaceId.map { "?workspaceId=\(encodeQueryValue($0))" } ?? ""
        return try await get([LiveSession].self, Self.sidecar("/api/workspaces/live-sessions\(query)"))
    }
}

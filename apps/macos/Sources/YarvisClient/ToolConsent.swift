import Foundation

// What an MCP tool may do without asking: the user's consent in chat and in
// heads-down mode, the tool's risk rating, and trust in its server. Every
// change names the definition the user was shown by its hash, and the server
// refuses it once that no longer matches. As the web's `lib/mcp.ts`.

public enum ToolRisk: String, Codable, Sendable, CaseIterable, Comparable {
    case read, write, high

    public var label: String {
        switch self {
        case .read: return "Read"
        case .write: return "Write"
        case .high: return "High risk"
        }
    }

    public var hint: String {
        switch self {
        case .read:
            return "It only looks things up in its own service. Once you confirm this and trust its server, it runs without asking."
        case .write:
            return "It changes something, fetches any web address, searches the web, or nothing says what it does. It asks unless you allow it."
        case .high:
            return "It deletes, deploys, merges, runs commands or messages people. Heads-down mode always asks, even if you allowed it there."
        }
    }

    private var rank: Int { Self.allCases.firstIndex(of: self) ?? 0 }

    public static func < (a: ToolRisk, b: ToolRisk) -> Bool { a.rank < b.rank }
}

/// What a tool's registry row says about it (`GET /api/mcp/tools`).
public struct RegistryTool: Decodable, Sendable, Equatable, Identifiable {
    public var id: String
    /// `builtin` or `mcp`.
    public var source: String
    public var serverId: String?
    public var name: String
    public var description: String
    /// The arguments the tool declares.
    public var inputSchema: JSONValue?
    /// `always`, `search` or `disabled`.
    public var policy: String
    /// `ask` or `auto`: whether chat asks before a call.
    public var approval: String
    /// Heads-down mode may call it without asking.
    public var headsDown: Bool
    /// Its server changed the tool, which took back what the user had allowed there.
    public var resetChat: Bool
    public var resetHeadsDown: Bool
    /// The app's own rating. Nil for a built-in.
    public var suggestedRisk: ToolRisk?
    /// The user's rating. Nil until they confirm one.
    public var confirmedRisk: ToolRisk?
    /// Names the definition shown here. Sent with every change to it.
    public var contentHash: String

    public init(id: String, source: String = "mcp", serverId: String? = nil, name: String, description: String = "",
                inputSchema: JSONValue? = nil, policy: String = "always", approval: String = "ask",
                headsDown: Bool = false, resetChat: Bool = false, resetHeadsDown: Bool = false,
                suggestedRisk: ToolRisk? = nil, confirmedRisk: ToolRisk? = nil, contentHash: String = "") {
        self.id = id
        self.source = source
        self.serverId = serverId
        self.name = name
        self.description = description
        self.inputSchema = inputSchema
        self.policy = policy
        self.approval = approval
        self.headsDown = headsDown
        self.resetChat = resetChat
        self.resetHeadsDown = resetHeadsDown
        self.suggestedRisk = suggestedRisk
        self.confirmedRisk = confirmedRisk
        self.contentHash = contentHash
    }

    private enum CodingKeys: String, CodingKey {
        case id, source, serverId, name, description, inputSchema, policy, approval, headsDown, resetChat
        case resetHeadsDown, suggestedRisk, confirmedRisk, contentHash
    }

    // The consent fields default, so a server from before them still lists its
    // tools. It refuses a change that names an empty hash.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        source = try c.decode(String.self, forKey: .source)
        serverId = try c.decodeIfPresent(String.self, forKey: .serverId)
        name = try c.decode(String.self, forKey: .name)
        description = try c.decode(String.self, forKey: .description)
        inputSchema = try c.decodeIfPresent(JSONValue.self, forKey: .inputSchema)
        policy = try c.decode(String.self, forKey: .policy)
        approval = try c.decode(String.self, forKey: .approval)
        headsDown = try c.decodeIfPresent(Bool.self, forKey: .headsDown) ?? false
        resetChat = try c.decodeIfPresent(Bool.self, forKey: .resetChat) ?? false
        resetHeadsDown = try c.decodeIfPresent(Bool.self, forKey: .resetHeadsDown) ?? false
        suggestedRisk = try c.decodeIfPresent(ToolRisk.self, forKey: .suggestedRisk)
        confirmedRisk = try c.decodeIfPresent(ToolRisk.self, forKey: .confirmedRisk)
        contentHash = try c.decodeIfPresent(String.self, forKey: .contentHash) ?? ""
    }

    public var isMcp: Bool { source == "mcp" }

    /// The rating the tool is held to: the user's, or until there is one, the suggested one.
    public var effectiveRisk: ToolRisk? { confirmedRisk ?? suggestedRisk }

    /// The suggested risk, when it is worse than the one the user confirmed.
    public var riskierSuggestion: ToolRisk? {
        guard let suggestedRisk, let confirmedRisk, suggestedRisk > confirmedRisk else { return nil }
        return suggestedRisk
    }

    /// Runs without asking because of its rating, whatever is allowed for it.
    public func runsByRating(on server: McpServer?) -> Bool {
        confirmedRisk == .read && server?.trusted == true
    }
}

/// A tool with the server it belongs to, nil for a built-in.
public struct ToolWithServer: Decodable, Sendable, Equatable {
    public var tool: RegistryTool
    public var server: McpServer?

    public init(tool: RegistryTool, server: McpServer?) {
        self.tool = tool
        self.server = server
    }

    private enum CodingKeys: String, CodingKey { case server }

    public init(from decoder: Decoder) throws {
        tool = try RegistryTool(from: decoder)
        server = try decoder.container(keyedBy: CodingKeys.self).decodeIfPresent(McpServer.self, forKey: .server)
    }
}

/// What to set for some tools. Nil leaves that kind of consent as it is.
public struct ToolConsent: Sendable, Equatable {
    /// `ask` or `auto`.
    public var chat: String?
    public var headsDown: Bool?

    public init(chat: String? = nil, headsDown: Bool? = nil) {
        self.chat = chat
        self.headsDown = headsDown
    }
}

/// The ids a change was saved for, and those it was refused for.
public struct ToolConsentOutcome: Decodable, Sendable, Equatable {
    public var updated: [String]
    /// The tool is no longer the one the user was shown.
    public var changed: [String]
    public var missing: [String]
}

/// A tool as the user was shown it.
public struct ShownTool: Sendable, Equatable {
    public var id: String
    public var contentHash: String

    public init(id: String, contentHash: String) {
        self.id = id
        self.contentHash = contentHash
    }

    public init(_ tool: RegistryTool) {
        self.init(id: tool.id, contentHash: tool.contentHash)
    }
}

/// A rating to save, with the tool as the user was shown it.
public struct ToolRating: Sendable, Equatable {
    public var tool: ShownTool
    public var suggestedRisk: ToolRisk?
    public var risk: ToolRisk

    public init(tool: ShownTool, suggestedRisk: ToolRisk?, risk: ToolRisk) {
        self.tool = tool
        self.suggestedRisk = suggestedRisk
        self.risk = risk
    }
}

/// Why something set from a prompt was refused.
public func toolChangedMessage(_ name: String) -> String {
    "Nothing was saved: \(showInvisible(name)) or its suggested risk changed after this prompt was shown. "
        + "Check it and try again. The call still waits for your answer."
}

/// The tool an approval prompt is about, as the server lists it now, and what
/// the prompt may offer for it.
public struct PromptToolState: Sendable, Equatable {
    public enum Listed: Sendable, Equatable {
        case loading
        case gone
        case found(ToolWithServer)
    }

    /// The definition the prompt was raised for.
    public var promptHash: String?
    public var listed: Listed
    public var error: String?

    public init(promptHash: String?, listed: Listed = .loading, error: String? = nil) {
        self.promptHash = promptHash
        self.listed = listed
        self.error = error
    }

    public var found: ToolWithServer? {
        if case .found(let tool) = listed { return tool }
        return nil
    }

    /// The listed tool is the one the prompt was raised for.
    public var isCurrent: Bool {
        guard let promptHash, !promptHash.isEmpty else { return false }
        return found?.tool.contentHash == promptHash
    }

    private var isHighRisk: Bool { found?.tool.effectiveRisk == .high }

    /// Not offered once the tool is known to differ from the one asked about.
    public var canAllowInChat: Bool { listed == .loading || isCurrent }

    /// A high-risk tool asks in heads-down mode whatever is allowed.
    public var canAllowInHeadsDown: Bool { canAllowInChat && !isHighRisk }

    /// What the current ratings mean for this call and later ones.
    public var effectLine: String? {
        guard isCurrent, let found else { return nil }
        if isHighRisk { return "High risk: heads-down mode always asks, even if you allowed it there." }
        if found.tool.runsByRating(on: found.server) {
            return "Later calls run without asking. This one still needs your answer."
        }
        return "Asks each time, unless you allow it, or confirm it as read on a server you trust. This call still needs your answer."
    }

    public var warning: String? {
        switch listed {
        case .loading: return nil
        case .gone: return "Its server no longer lists this tool."
        case .found:
            return isCurrent ? nil
                : "This tool may have changed since the call was made. Set its risk in the Tool manager."
        }
    }

    /// Everything the prompt's tags show and which buttons it offers, to tell
    /// when a change moved what is under the pointer.
    public var shownDetail: String {
        var parts = [error ?? "", warning ?? "", effectLine ?? "", String(canAllowInChat), String(canAllowInHeadsDown)]
        if let found {
            parts += [found.tool.name, found.tool.description, found.tool.contentHash,
                      found.tool.suggestedRisk?.rawValue ?? "", found.tool.confirmedRisk?.rawValue ?? "",
                      found.server?.name ?? "", found.server?.endpointHash ?? "", String(found.server?.trusted ?? false)]
        }
        return parts.joined(separator: "\n")
    }

    /// The rating to send for `risk`. It names the prompt's definition, so a
    /// tool that changed since is refused.
    public func rating(_ risk: ToolRisk) -> ToolRating? {
        guard isCurrent, let promptHash, let tool = found?.tool else { return nil }
        return ToolRating(tool: ShownTool(id: tool.id, contentHash: promptHash), suggestedRisk: tool.suggestedRisk, risk: risk)
    }
}

/// One change to several tools, saved in one request.
public enum ToolChange: Sendable, Equatable {
    case consent([RegistryTool], ToolConsent)
    /// Rates each tool as the risk, or as suggested when nil.
    case rate([RegistryTool], ToolRisk?)

    public var tools: [RegistryTool] {
        switch self {
        case .consent(let tools, _), .rate(let tools, _): return tools
        }
    }
}

extension YarvisClient {
    /// Saves each change in turn and stops at the first that fails. Returns the
    /// names of the tools the server refused because they are no longer as shown.
    public func saveToolChanges(_ changes: [ToolChange]) async -> (skipped: [String], error: Error?) {
        var skipped: [String] = []
        do {
            for change in changes {
                let outcome: ToolConsentOutcome
                switch change {
                case .consent(let tools, let consent):
                    outcome = try await setToolsConsent(tools.map(ShownTool.init), consent)
                case .rate(let tools, let risk):
                    let ratings = tools.compactMap { tool in
                        (risk ?? tool.suggestedRisk).map {
                            ToolRating(tool: ShownTool(tool), suggestedRisk: tool.suggestedRisk, risk: $0)
                        }
                    }
                    outcome = try await setToolsRisk(ratings)
                }
                let refused = Set(outcome.changed + outcome.missing)
                for tool in change.tools where refused.contains(tool.id) && !skipped.contains(tool.name) {
                    skipped.append(tool.name)
                }
            }
        } catch {
            return (skipped, error)
        }
        return (skipped, nil)
    }

    public func agentTools() async throws -> [RegistryTool] {
        try await get([RegistryTool].self, Self.sidecar("/api/mcp/tools"))
    }

    /// Nil when the tool is no longer listed.
    public func agentTool(id: String) async throws -> ToolWithServer? {
        do {
            return try await get(ToolWithServer.self, Self.sidecar("/api/mcp/tools/\(encodePathSegment(id))"))
        } catch YarvisError.http(404, _, _) {
            return nil
        }
    }

    /// Sets how a tool is offered to the model, and returns the policy as
    /// saved. The rest of the answer may describe a tool the user hasn't seen.
    public func setToolPolicy(id: String, _ policy: String) async throws -> String {
        struct Updated: Decodable { var policy: String }
        return try Self.decode(Updated.self, await send(
            "PATCH", Self.sidecar("/api/mcp/tools/\(encodePathSegment(id))"),
            body: .object(["policy": .string(policy)]))).policy
    }

    public func setToolsConsent(_ tools: [ShownTool], _ consent: ToolConsent) async throws -> ToolConsentOutcome {
        var body: [String: JSONValue] = ["tools": .array(tools.map {
            .object(["id": .string($0.id), "contentHash": .string($0.contentHash)])
        })]
        if let chat = consent.chat { body["chat"] = .string(chat) }
        if let headsDown = consent.headsDown { body["headsDown"] = .bool(headsDown) }
        return try Self.decode(ToolConsentOutcome.self,
                               await send("PUT", Self.sidecar("/api/mcp/tools/consent"), body: .object(body)))
    }

    /// Saves ratings as the user's own. It never answers a call waiting for approval.
    public func setToolsRisk(_ ratings: [ToolRating]) async throws -> ToolConsentOutcome {
        let tools = ratings.map { rating -> JSONValue in
            .object([
                "id": .string(rating.tool.id),
                "contentHash": .string(rating.tool.contentHash),
                "suggestedRisk": rating.suggestedRisk.map { .string($0.rawValue) } ?? .null,
                "risk": .string(rating.risk.rawValue),
            ])
        }
        return try Self.decode(ToolConsentOutcome.self, await send(
            "PUT", Self.sidecar("/api/mcp/tools/risk"), body: .object(["tools": .array(tools)])))
    }

    /// Trusts a server, or stops. Refused when its address isn't the one `server` shows.
    public func setServerTrust(_ server: McpServer, _ trusted: Bool) async throws {
        try await send("PUT", Self.sidecar("/api/mcp/servers/\(encodePathSegment(server.id))/trust"),
                       body: .object(["trusted": .bool(trusted), "endpointHash": .string(server.endpointHash)]))
    }

    /// Lets chat call the tool a prompt is about without asking, and
    /// heads-down mode too when `headsDownToo`. Never answers the call.
    /// Returns what to tell the user when the tool changed since, so nothing was saved.
    public func alwaysAllow(_ request: ToolApprovalRequest, headsDownToo: Bool) async throws -> String? {
        guard let toolId = request.mcpTool else { return nil }
        let outcome = try await setToolsConsent([ShownTool(id: toolId, contentHash: request.contentHash ?? "")],
                                                ToolConsent(chat: "auto", headsDown: headsDownToo ? true : nil))
        return outcome.updated.isEmpty ? toolChangedMessage(request.name) : nil
    }
}

import Foundation

/// An MCP server Yarvis connects out to (the server's `mcp/routes.rs`).
public struct McpServer: Codable, Sendable, Identifiable, Equatable {
    public var id: String
    public var name: String
    public var transport: String
    public var url: String?
    /// The program a `stdio` server runs, and its arguments.
    public var command: String?
    public var args: [String]?
    /// Headers whose values are kept in the secret store.
    public var headerNames: [String]?
    /// True when the server signs in with OAuth.
    public var oauth: Bool
    public var oauthScope: String?
    public var enabled: Bool
    /// The user trusts it, so tools they confirmed as read run without asking.
    public var trusted: Bool
    /// Names the address or command shown here. Sent when trusting it.
    public var endpointHash: String

    public init(id: String, name: String, transport: String = "http", url: String? = nil, command: String? = nil,
                args: [String]? = nil, headerNames: [String]? = nil, oauth: Bool = false, oauthScope: String? = nil,
                enabled: Bool = true, trusted: Bool = false, endpointHash: String = "") {
        self.id = id
        self.name = name
        self.transport = transport
        self.url = url
        self.command = command
        self.args = args
        self.headerNames = headerNames
        self.oauth = oauth
        self.oauthScope = oauthScope
        self.enabled = enabled
        self.trusted = trusted
        self.endpointHash = endpointHash
    }

    // Trust defaults to off, so a server from before it still lists its MCP servers.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        transport = try c.decode(String.self, forKey: .transport)
        url = try c.decodeIfPresent(String.self, forKey: .url)
        command = try c.decodeIfPresent(String.self, forKey: .command)
        args = try c.decodeIfPresent([String].self, forKey: .args)
        headerNames = try c.decodeIfPresent([String].self, forKey: .headerNames)
        oauth = try c.decode(Bool.self, forKey: .oauth)
        oauthScope = try c.decodeIfPresent(String.self, forKey: .oauthScope)
        enabled = try c.decode(Bool.self, forKey: .enabled)
        trusted = try c.decodeIfPresent(Bool.self, forKey: .trusted) ?? false
        endpointHash = try c.decodeIfPresent(String.self, forKey: .endpointHash) ?? ""
    }
}

public struct McpServerStatus: Codable, Sendable, Equatable {
    public struct OAuth: Codable, Sendable, Equatable {
        public var registered: Bool?
        public var authorized: Bool
        public var scope: String?

        public init(registered: Bool? = nil, authorized: Bool, scope: String? = nil) {
            self.registered = registered
            self.authorized = authorized
            self.scope = scope
        }
    }

    public var connected: Bool
    public var toolCount: Int?
    public var oauth: OAuth?

    public init(connected: Bool, toolCount: Int? = nil, oauth: OAuth? = nil) {
        self.connected = connected
        self.toolCount = toolCount
        self.oauth = oauth
    }
}

/// What a Reconnect reports.
public struct McpRefreshResult: Codable, Sendable, Equatable {
    public var connected: Bool
    public var toolCount: Int?
    public var error: String?
    public var needsAuthorization: Bool?
    public var authorizationUrl: String?

    public init(connected: Bool, toolCount: Int? = nil, error: String? = nil, needsAuthorization: Bool? = nil,
                authorizationUrl: String? = nil) {
        self.connected = connected
        self.toolCount = toolCount
        self.error = error
        self.needsAuthorization = needsAuthorization
        self.authorizationUrl = authorizationUrl
    }
}

/// An enabled MCP server the chat can't use right now, and what fixes it.
public struct McpConnectionIssue: Equatable, Sendable, Identifiable {
    public enum Fix: Equatable, Sendable {
        /// Sign in with OAuth.
        case authorize
        case reconnect
    }

    public var server: McpServer
    public var fix: Fix
    public var id: String { server.id }

    /// The issue for one server, or nil when it's usable or switched off.
    /// An OAuth server that isn't signed in needs that first, since a
    /// reconnect would only fail on it.
    public static func of(_ server: McpServer, status: McpServerStatus) -> McpConnectionIssue? {
        guard server.enabled else { return nil }
        if server.oauth, status.oauth?.authorized != true { return McpConnectionIssue(server: server, fix: .authorize) }
        if !status.connected { return McpConnectionIssue(server: server, fix: .reconnect) }
        return nil
    }
}

extension YarvisClient {
    public func mcpServers() async throws -> [McpServer] {
        try await get([McpServer].self, Self.sidecar("/api/mcp/servers"))
    }

    public func mcpServerStatus(id: String) async throws -> McpServerStatus {
        try await get(McpServerStatus.self, Self.sidecar("/api/mcp/servers/\(encodePathSegment(id))/status"))
    }

    /// Every enabled server that isn't usable. A server whose status can't be
    /// read is skipped rather than flagged, since there's nothing to fix yet.
    public func mcpConnectionIssues() async throws -> [McpConnectionIssue] {
        var issues: [McpConnectionIssue] = []
        for server in try await mcpServers() where server.enabled {
            guard let status = try? await mcpServerStatus(id: server.id) else { continue }
            if let issue = McpConnectionIssue.of(server, status: status) { issues.append(issue) }
        }
        return issues
    }

    /// Starts an OAuth sign-in and returns the page to open in the browser.
    public func authorizeMcpServer(id: String) async throws -> URL {
        struct Started: Decodable { var authorizationUrl: String }
        let started = try await post(Started.self, Self.sidecar("/api/mcp/servers/\(encodePathSegment(id))/authorize"))
        guard let url = URL(string: started.authorizationUrl) else { throw YarvisError.badResponse }
        return url
    }

    public func refreshMcpServer(id: String) async throws -> McpRefreshResult {
        try await post(McpRefreshResult.self, Self.sidecar("/api/mcp/servers/\(encodePathSegment(id))/refresh"))
    }
}

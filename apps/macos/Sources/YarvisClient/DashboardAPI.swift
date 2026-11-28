import Foundation

// MARK: - Dashboard (sidecar `/health`, `/api/status`, `/api/db/health`)

public struct SidecarStatus: Codable, Sendable, Equatable {
    public struct Providers: Codable, Sendable, Equatable {
        public var anthropic: Bool
        public var gemini: Bool
        public var cerebras: Bool
        public var huggingface: Bool

        public init(anthropic: Bool, gemini: Bool, cerebras: Bool, huggingface: Bool) {
            self.anthropic = anthropic
            self.gemini = gemini
            self.cerebras = cerebras
            self.huggingface = huggingface
        }
    }

    public var databaseConfigured: Bool
    public var providers: Providers
}

public struct DbHealth: Codable, Sendable, Equatable {
    public var configured: Bool
    public var reachable: Bool
}

/// One read of the Dashboard's System card.
public struct SystemStatus: Sendable, Equatable {
    /// Whether the sidecar answered `/health`.
    public enum Health: String, Sendable, Equatable {
        case checking, ok, down
    }

    public var health: Health = .checking
    /// Nil until read, or when the status or database read failed.
    public var status: SidecarStatus?
    public var db: DbHealth?

    public init(health: Health = .checking, status: SidecarStatus? = nil, db: DbHealth? = nil) {
        self.health = health
        self.status = status
        self.db = db
    }

    /// The Database row's words, or nil when it shows a reachable dot.
    public var databaseText: String {
        guard let db else { return "unknown" }
        guard db.configured else { return "not configured" }
        return db.reachable ? "reachable" : "unreachable"
    }
}

/// The hover text on a provider key's dot.
public func providerKeyLabel(_ present: Bool?) -> String {
    guard let present else { return "Checking key" }
    return present ? "Key set" : "Key missing"
}

extension YarvisClient {
    /// Reads the sidecar's health, then its status and database health. A
    /// failed status or database read blanks both, as the web Dashboard does.
    public func systemStatus() async -> SystemStatus {
        var out = SystemStatus()
        do {
            try await send("GET", Self.sidecar("/health"))
            out.health = .ok
        } catch {
            out.health = .down
        }
        do {
            out.status = try await get(SidecarStatus.self, Self.sidecar("/api/status"))
            out.db = try await get(DbHealth.self, Self.sidecar("/api/db/health"))
        } catch {
            out.status = nil
            out.db = nil
        }
        return out
    }
}

import Foundation

/// One line of the server's in-memory log tail.
public struct LogEntry: Codable, Sendable, Equatable, Identifiable {
    public var seq: Int
    /// An ISO timestamp.
    public var at: String
    /// `debug`, `info`, `warn` or `error`.
    public var level: String
    public var scope: String?
    public var message: String

    public var id: Int { seq }

    /// The line as it reads in a copied report.
    public var formatted: String {
        "\(at) \(level.uppercased())\(scope.map { " [\($0)]" } ?? "") \(message)"
    }

    /// The time of day with milliseconds, as the tail shows it.
    public var clock: String {
        let chars = Array(at)
        guard chars.count >= 23 else { return at }
        return String(chars[11..<23])
    }
}

public struct LogPage: Codable, Sendable, Equatable {
    public var entries: [LogEntry]
    /// Every scope seen so far, for the filter.
    public var scopes: [String]
}

public enum LogLevels {
    public static let all = ["debug", "info", "warn", "error"]
}

extension YarvisClient {
    /// The server's recent log lines, newest last. Blank filters are left out;
    /// `limit` keeps only the newest that many.
    public func logs(minLevel: String, scope: String = "", contains: String = "", limit: Int? = nil) async throws -> LogPage {
        let items = [("minLevel", minLevel), ("scope", scope), ("contains", contains),
                     ("limit", limit.map(String.init) ?? "")].filter { !$0.1.isEmpty }
        let query = items.map { "\($0.0)=\(encodeQueryValue($0.1))" }.joined(separator: "&")
        return try await get(LogPage.self, Self.sidecar("/api/logs?\(query)"))
    }
}

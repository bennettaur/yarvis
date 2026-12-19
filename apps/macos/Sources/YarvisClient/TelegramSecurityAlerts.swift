import Foundation

/// A Telegram unlock attempt the server recorded
/// (`GET /api/telegram/security-events`).
public struct TelegramSecurityEvent: Codable, Sendable, Equatable {
    /// Rises with each event the server process records; the poll's cursor.
    public var seq: Int64
    /// Epoch milliseconds.
    public var ts: Int64
    /// `unlock`, `lock`, `failed` or `lockout`.
    public var type: String
    public var chatId: Int64

    public init(seq: Int64, ts: Int64, type: String, chatId: Int64) {
        self.seq = seq
        self.ts = ts
        self.type = type
        self.chatId = chatId
    }
}

extension YarvisClient {
    /// The Telegram auth events after `since`.
    public func telegramSecurityEvents(since: Int64) async throws -> [TelegramSecurityEvent] {
        struct Page: Decodable { var events: [TelegramSecurityEvent] }
        return try await get(Page.self, Self.sidecar("/api/telegram/security-events?since=\(since)")).events
    }
}

/// The notification for an event, as the web's `describeSecurityEvent`, or
/// nil for one not worth one: a lock is something the user did on purpose.
public func describeSecurityEvent(_ event: TelegramSecurityEvent) -> (title: String, body: String)? {
    switch event.type {
    case "unlock": return ("Telegram unlocked", "A Telegram chat unlocked Yarvis.")
    case "lockout": return ("Telegram locked out", "Too many failed unlock attempts on Telegram.")
    case "failed": return ("Telegram unlock failed", "An invalid unlock code was submitted on Telegram.")
    default: return nil
    }
}

/// Where the Telegram security poll is up to, as the web's
/// `useTelegramSecurityAlerts`. The first poll only sets the cursor, so
/// opening the app doesn't replay history. The cursor is the event sequence,
/// not a time, so two events in the same millisecond both alert.
public struct TelegramAlertCursor: Sendable, Equatable {
    public private(set) var lastSeq: Int64 = 0
    private var primed = false

    public init() {}

    /// Moves past `events` and returns the ones to alert on.
    public mutating func take(_ events: [TelegramSecurityEvent]) -> [TelegramSecurityEvent] {
        lastSeq = events.reduce(lastSeq) { max($0, $1.seq) }
        guard primed else {
            primed = true
            return []
        }
        return events.filter { describeSecurityEvent($0) != nil }
    }
}

import Foundation

/// A Telegram unlock attempt the server recorded
/// (`GET /api/telegram/security-events`).
public struct TelegramSecurityEvent: Codable, Sendable, Equatable {
    /// Rises with each event the server process records; the poll's cursor.
    public var seq: Int64
    /// Epoch milliseconds.
    public var ts: Int64
    /// `unlock`, `lock`, `failed`, `lockout` or `tailscale`.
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
    case "tailscale":
        return ("Telegram asked for Tailscale", "A Telegram chat asked Yarvis to publish itself on your tailnet.")
    default: return nil
    }
}

/// Where the Telegram security poll is up to, as the web's
/// `useTelegramSecurityAlerts`. The first poll only sets the cursor, so
/// opening the app doesn't replay history. The cursor is the event sequence,
/// not a time, so two events in the same millisecond both alert.
///
/// The sequence is per server process and starts again when the server
/// restarts, so after a failed poll (the server may have restarted) the next
/// one reads from the start and alerts only on events newer than the newest
/// already seen. The web keeps its cursor, so it misses alerts after a
/// restart until the new sequence passes the old one.
public struct TelegramAlertCursor: Sendable, Equatable {
    public private(set) var lastSeq: Int64 = 0
    /// Epoch milliseconds of the newest event seen, or of the first poll.
    private var lastTs: Int64 = 0
    private var primed = false
    private var resyncing = false

    public init() {}

    /// What the next poll asks for.
    public var since: Int64 { resyncing ? 0 : lastSeq }

    /// A poll failed: the server may have restarted with a fresh sequence.
    public mutating func lostServer() {
        if primed { resyncing = true }
    }

    /// Moves past `events` and returns the ones to alert on.
    public mutating func take(_ events: [TelegramSecurityEvent], nowMs: Int64) -> [TelegramSecurityEvent] {
        let fresh: [TelegramSecurityEvent]
        if !primed {
            primed = true
            lastTs = nowMs
            fresh = []
        } else if resyncing {
            fresh = events.filter { $0.ts > lastTs }
        } else {
            fresh = events
        }
        let newestSeq = events.map(\.seq).max()
        lastSeq = resyncing ? (newestSeq ?? 0) : max(lastSeq, newestSeq ?? 0)
        lastTs = max(lastTs, events.map(\.ts).max() ?? lastTs)
        resyncing = false
        return fresh.filter { describeSecurityEvent($0) != nil }
    }
}

import Foundation

// MARK: - Memories (server `memory/routes.rs`)

/// One stored memory. Search hits also carry `score`, split into
/// `similarity` (how well the text matched) and `strength` (how fresh it is).
public struct MemoryRecord: Decodable, Sendable, Identifiable, Equatable {
    public var id: String
    public var content: String
    /// One of `memoryFilterKinds`, or a kind this app doesn't know yet.
    public var kind: String
    public var metadata: JSONValue?
    public var createdAt: String
    public var validFrom: String
    public var validUntil: String?
    /// `current`, `upcoming` or `expired`. Expired means past `validUntil`:
    /// due a re-check or, on a superseded memory, replaced.
    public var validity: String
    public var score: Double?
    public var similarity: Double?
    public var strength: Double?

    public init(id: String, content: String, kind: String, metadata: JSONValue? = nil, createdAt: String = "",
                validFrom: String = "", validUntil: String? = nil, validity: String = "current",
                score: Double? = nil, similarity: Double? = nil, strength: Double? = nil) {
        self.id = id
        self.content = content
        self.kind = kind
        self.metadata = metadata
        self.createdAt = createdAt
        self.validFrom = validFrom
        self.validUntil = validUntil
        self.validity = validity
        self.score = score
        self.similarity = similarity
        self.strength = strength
    }

    /// Where it came from, such as a chat or an ingested URL.
    public var source: String? { metadata?["source"]?.stringValue }

    /// Search hits' match score as a whole percentage, as the row shows it.
    public var matchPercent: String? { score.map { "\(percent($0))% match" } }

    /// The hover text on a hit's match score.
    public var scoreBreakdown: String? {
        guard let similarity, let strength else { return nil }
        return "\(percent(similarity))% similar · \(percent(strength))% strength"
    }
}

/// `(0.875 * 100).toFixed(0)`: rounds half away from zero, like JavaScript.
private func percent(_ fraction: Double) -> String {
    String(Int((fraction * 100).rounded()))
}

/// Says when a memory with a validity window holds, or nothing for one that
/// holds until corrected. `format` renders a timestamp for the reader.
public func memoryValidityNote(_ m: MemoryRecord, format: (String) -> String) -> String {
    if m.validity == "upcoming" { return " · from \(format(m.validFrom))" }
    guard let until = m.validUntil else { return "" }
    return m.validity == "expired" ? " · expired \(format(until))" : " · until \(format(until))"
}

/// The kinds worth offering as a filter, in the order they matter to a reader.
public let memoryFilterKinds = [
    "fact", "preference", "note", "project", "decision", "agent-feedback",
    "day-summary", "activity-summary", "session-summary", "doc",
]

/// A page of a paginated list, with the size of the full match.
public struct ListPage<Item: Decodable & Sendable>: Decodable, Sendable {
    public var items: [Item]
    public var total: Int
}

public struct RecapTask: Decodable, Sendable, Identifiable, Equatable {
    public var id: String
    public var title: String
}

public struct RecapResult: Decodable, Sendable, Equatable {
    public var label: String
    public var recap: String
    public var tasks: [RecapTask]
    public var notes: [MemoryRecord]

    /// `Today · 2 task(s) done · 1 note(s)`, the line over the recap.
    public var header: String { "\(label) · \(tasks.count) task(s) done · \(notes.count) note(s)" }
}

public struct IngestResult: Decodable, Sendable, Equatable {
    public var source: String
    public var chunks: Int
}

public enum RecapRange: String, Sendable {
    case day, week
}

// MARK: - Agent todos (the server's todos routes)

/// The statuses an agent todo can have, with the web's labels.
public enum TodoStatus: String, Decodable, Sendable, CaseIterable {
    case pending
    case inProgress = "in_progress"
    case blocked, done
    case wontDo = "wont_do"

    public var label: String {
        switch self {
        case .pending: return "Pending"
        case .inProgress: return "In progress"
        case .blocked: return "Blocked"
        case .done: return "Done"
        case .wontDo: return "Won't do"
        }
    }

    public static let open: [TodoStatus] = [.pending, .inProgress, .blocked]
    public static let closed: [TodoStatus] = [.done, .wontDo]

    public var isClosed: Bool { Self.closed.contains(self) }
}

public struct TodoNote: Decodable, Sendable, Equatable {
    public var at: String
    public var text: String
}

/// Something the assistant has taken on, as opposed to the user's own tasks.
public struct AgentTodo: Decodable, Sendable, Identifiable, Equatable {
    public var id: String
    public var title: String
    public var details: String?
    public var status: TodoStatus
    /// `urgent`, `high`, `medium` or `low`.
    public var priority: String
    public var dueAt: String?
    /// Its progress log, oldest first.
    public var notes: [TodoNote]

    /// The last three notes, which the row shows: they say what a blocked todo waits on.
    public var recentNotes: [TodoNote] { Array(notes.suffix(3)) }
}

// MARK: - Projects (the server's projects routes)

public enum ProjectStatus: String, Codable, Sendable, CaseIterable, Identifiable {
    case active, paused, shipped, abandoned

    public var id: String { rawValue }

    /// The hover text on a project's status.
    public var hint: String {
        switch self {
        case .active: return "Being worked on now"
        case .paused: return "On hold for now"
        case .shipped: return "Finished and released"
        case .abandoned: return "Dropped, no longer being pursued"
        }
    }
}

public struct Project: Decodable, Sendable, Identifiable, Equatable {
    public var id: String
    public var name: String
    public var status: ProjectStatus
    public var summary: String?
    public var focus: String?
}

/// A ticket, PR or note tracked against a project.
public struct ProjectItem: Decodable, Sendable, Identifiable, Equatable {
    public var id: String
    public var externalKey: String?
    public var title: String
    public var priority: String
    public var note: String?

    /// `ABC-12 · Title`, or the title alone.
    public var label: String { externalKey.map { "\($0) · \(title)" } ?? title }
}

public struct ProjectTask: Decodable, Sendable, Identifiable, Equatable {
    public var id: String
    public var title: String
    public var scope: String
    public var targetDate: String?

    public var detail: String { targetDate.map { "\(scope) · \($0)" } ?? scope }
}

public struct ProjectOverview: Decodable, Sendable, Equatable {
    public var project: Project
    public var items: [ProjectItem]
    public var openTasks: [ProjectTask]
}

// MARK: - Activity (the server's events routes)

/// One row of the append-only activity log.
public struct EventRecord: Decodable, Sendable, Identifiable, Equatable {
    public var id: String
    public var type: String
    public var source: String?
    public var payload: [String: JSONValue]?
    public var occurredAt: String
    /// Nil until the consolidation job has folded it into the memories.
    public var processedAt: String?

    /// One line of payload, short enough to sit on a row. `JSONDecoder`
    /// doesn't keep the server's key order, so keys are sorted to keep the
    /// line stable between reloads.
    public var payloadSummary: String {
        summarizeEventPayload((payload ?? [:]).sorted { $0.key < $1.key }.map { ($0.key, $0.value) })
    }
}

/// `key=value` pairs, stopping once past 160 characters and cut at 200.
func summarizeEventPayload(_ pairs: [(String, JSONValue)]) -> String {
    var parts: [String] = []
    for (key, value) in pairs {
        if value == .null { continue }
        parts.append("\(key)=\(compactJSON(value))")
        if parts.joined(separator: " ").count > 160 { break }
    }
    return String(parts.joined(separator: " ").prefix(200))
}

/// A value as JavaScript's `String()` or `JSON.stringify` shows it.
private func compactJSON(_ value: JSONValue) -> String {
    switch value {
    case .string(let s): return s
    case .bool(let b): return b ? "true" : "false"
    case .number(let n):
        return n == n.rounded() && abs(n) < 1e15 ? String(Int64(n)) : String(n)
    case .null: return "null"
    case .array, .object:
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(value)).map { String(decoding: $0, as: UTF8.self) } ?? ""
    }
}

/// An event type's leading domain (`chat` for `chat.started`), which the
/// filter groups by.
public func eventDomain(_ type: String) -> String {
    String(type.split(separator: ".", maxSplits: 1, omittingEmptySubsequences: false).first ?? Substring(type))
}

/// The domains in a type list, sorted, for the filter.
public func eventDomains(_ types: [String]) -> [String] {
    Array(Set(types.map(eventDomain))).sorted()
}

/// The activity log's date and time filter, as the web's `eventRange.ts`. A nil
/// end is no bound, and both ends include the whole of the minute they name.
public struct EventRange: Equatable, Sendable {
    public var from: Date?
    public var to: Date?

    public init(from: Date? = nil, to: Date? = nil) {
        self.from = from
        self.to = to
    }

    /// What an unset end starts as: today's edge, unless the other end is on a
    /// day that would make that a reversed range.
    public func starting(now: Date = Date(), calendar: Calendar = .current) -> Date {
        calendar.startOfDay(for: min(now, to ?? now))
    }

    public func ending(now: Date = Date(), calendar: Calendar = .current) -> Date {
        let day = calendar.startOfDay(for: max(now, from ?? now))
        let next = calendar.date(byAdding: .day, value: 1, to: day) ?? day
        return next.addingTimeInterval(-60)
    }

    public static let reversedMessage = "The end of the range is before its start."

    public var isReversed: Bool {
        guard let from, let to else { return false }
        return Self.minute(to) < Self.minute(from)
    }

    /// The server takes `since` inclusive.
    public var since: String? { from.map { Self.minute($0).ISO8601Format() } }

    /// The server leaves `before` itself out, so it is the minute after `to`.
    public var before: String? { to.map { Self.minute($0).addingTimeInterval(60).ISO8601Format() } }

    private static func minute(_ date: Date) -> Date {
        Date(timeIntervalSince1970: (date.timeIntervalSince1970 / 60).rounded(.down) * 60)
    }
}

public enum EventQuickRange: String, CaseIterable, Sendable {
    case today = "Today"
    case yesterday = "Yesterday"
    case week = "Last 7 days"

    /// Whole days, ending today or yesterday. "Last 7 days" counts today as one.
    public func range(now: Date = Date(), calendar: Calendar = .current) -> EventRange {
        let today = calendar.startOfDay(for: now)
        // Calendar days, not 24-hour steps, so a clock change doesn't move an edge.
        func day(_ offset: Int) -> Date { calendar.date(byAdding: .day, value: offset, to: today) ?? today }
        let first = switch self {
        case .today: 0
        case .yesterday: -1
        case .week: -6
        }
        let midnightAfterLast = day(self == .yesterday ? 0 : 1)
        return EventRange(from: day(first), to: midnightAfterLast.addingTimeInterval(-60))
    }
}

/// The pager's `1–50 of 120`, or `no events`.
public func eventRangeLabel(offset: Int, pageSize: Int, total: Int) -> String {
    total == 0 ? "no events" : "\(offset + 1)–\(min(offset + pageSize, total)) of \(total)"
}

// MARK: - Artifacts (the server's artifacts routes)

/// An artifact in the list, without its content.
public struct ArtifactSummary: Decodable, Sendable, Identifiable, Equatable {
    public var id: String
    public var title: String
    public var format: String
    /// `chat`, `heads-down` or `specialist`.
    public var createdBy: String
    public var untrusted: Bool
    public var updatedAt: String

    public init(id: String, title: String, format: String = "markdown", createdBy: String = "chat",
                untrusted: Bool = false, updatedAt: String = "") {
        self.id = id
        self.title = title
        self.format = format
        self.createdBy = createdBy
        self.untrusted = untrusted
        self.updatedAt = updatedAt
    }
}

/// Who wrote an artifact, as the list and the reader name them.
public func artifactWriterLabel(_ createdBy: String?) -> String {
    switch createdBy {
    case "chat": return "Chat"
    case "heads-down": return "Heads-down"
    case "specialist": return "Specialist or job"
    default: return createdBy ?? ""
    }
}

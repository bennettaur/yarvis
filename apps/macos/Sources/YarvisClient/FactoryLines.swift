import Foundation

/// A line's feeder; mirrors `Feeder` in the server's `factory_lines.rs`.
public struct FactoryLineFeeder: Codable, Sendable, Equatable {
    public var kind = "github-issues"
    /// One of the line's repo ids.
    public var repo: String
    /// Numeric GitHub user ids whose issues it may feed. Ids, not logins: a
    /// freed login can be taken by someone else.
    public var authorIds: [Int] = []
    /// How many fed tickets the line keeps queued.
    public var keepQueued = 1
    /// Only issues carrying every one of these labels. Empty means any.
    public var labels: [String] = []
}

/// How many of a line's tickets build at once. `hold` waits at `limit`
/// builds; `warn` starts anyway and shows a warning.
public struct FactoryInFlight: Codable, Sendable, Equatable {
    public var limit: Int
    public var mode: String
}

/// Where a line's tickets are also filed; mirrors `Tracker` in the server's
/// `factory_lines.rs`.
public struct FactoryTracker: Codable, Sendable, Equatable {
    /// `github` (issues in each ticket's own repo) or `azureBoards`, which is
    /// the only one with the fields below.
    public var kind: String
    public var project: String?
    /// The work item type, such as `Task` or `User Story`.
    public var itemType: String?
    /// Nil for the project's root area.
    public var areaPath: String?
}

/// One factory line; mirrors `FactoryLine` in the server's `factory_lines.rs`.
public struct FactoryLine: Codable, Sendable, Equatable, Identifiable {
    /// Lower-case letters, digits and dashes. Runs record it.
    public var id: String
    public var name: String
    /// `low`, `normal`, `high` or `urgent`.
    public var priority = "normal"
    /// Registered repo ids the line builds in.
    public var repos: [String] = []
    /// The harness its builder sessions start with.
    public var harness = ReposRules.builtinHarnessId
    /// `ask`, or `auto` to merge a PR once its review and CI pass.
    public var merge = "ask"
    public var inFlight = FactoryInFlight(limit: 1, mode: "hold")
    /// How many questions refine may ask the user, across the run.
    public var maxQuestionRounds = 3
    /// `stop` fails a run whose ticket is too vague; `ask` waits for the user.
    public var onVague = "stop"
    /// `auto` builds once the criteria are written; `ask` waits for approval.
    public var gateA = "auto"
    /// When the planner splits the work into tickets: `whenTooBig` or `always`.
    /// The server treats a missing value as `whenTooBig`.
    public var breakdown: String?
    /// `auto` or `ask`, for approving the tickets. A missing value follows `gateA`.
    public var gateB: String?
    /// `on` or `skip`.
    public var criteriaReview = "on"
    /// `on` or `skip`, for reading the merged code of a run with several
    /// tickets. The server treats a missing value as `on`.
    public var finalCheck: String?
    /// `auto` or `ask`, for signing such a run off. The server treats a missing
    /// value as `auto`.
    public var gateC: String?
    /// Nil files the tickets nowhere else.
    public var tracker: FactoryTracker?
    public var criteriaReviewRounds = 2
    /// How many times the PR reviewer may send the PR back before the user decides.
    public var fixRounds = 2
    public var feeder: FactoryLineFeeder?
    /// Whether a fed ticket waits for the user to start it. The server treats a
    /// missing value as true.
    public var confirmFed: Bool?
    /// Where its builders run: `host`, `locked` or `container`. The server
    /// treats a missing value as `host`.
    public var builderIsolation: String?
    /// What a container builder's model calls are paid with: `apiKey`,
    /// `oauthToken` or `local`. The server treats a missing value as `apiKey`.
    public var containerCredential: String?
    /// The model server a `local` credential sends to, on loopback.
    public var localModelUrl: String?

    /// The line as the server takes it. `stored` is what the server last sent
    /// for it, whose fields this app doesn't know are kept.
    func json(over stored: JSONValue?) throws -> JSONValue {
        let edited = try Self.known(self)
        guard let stored else { return edited }
        let decoded = try JSONDecoder().decode(FactoryLine.self, from: JSONEncoder().encode(stored))
        return Self.merge(edited, over: stored, known: try Self.known(decoded))
    }

    /// The fields this app knows, without those that are nil.
    private static func known(_ line: FactoryLine) throws -> JSONValue {
        try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(line))
    }

    /// `known` is the part of `stored` this app can read, so a field in it and
    /// not in `edited` was cleared, and one only in `stored` is left alone.
    private static func merge(_ edited: JSONValue, over stored: JSONValue, known: JSONValue) -> JSONValue {
        guard case .object(let edited) = edited, case .object(let stored) = stored, case .object(let known) = known
        else { return edited }
        // A tracker or feeder of another kind has none of the old one's fields.
        guard edited["kind"] == known["kind"] else { return .object(edited) }
        var merged = stored.filter { known[$0.key] == nil || edited[$0.key] != nil }
        for (key, value) in edited {
            if let was = stored[key], let wasKnown = known[key] {
                merged[key] = merge(value, over: was, known: wasKnown)
            } else {
                merged[key] = value
            }
        }
        return .object(merged)
    }
}

/// The factory's lines as the settings store them. A line this app can't read
/// is set aside, so it doesn't fail the read of every other setting.
public struct FactoryLineList: Codable, Sendable, Equatable {
    public private(set) var lines: [FactoryLine] = []
    /// Each of `lines` as the server sent it, with any field this app doesn't know.
    private(set) var stored: [JSONValue] = []
    /// The lines this app can't read, as the server sent them. The
    /// `set_factory_lines` command replaces the whole list, so a save that
    /// leaves these out deletes them. Don't save while there are any.
    public private(set) var unreadable: [JSONValue] = []

    private struct Entry: Decodable {
        var line: FactoryLine?
        var raw: JSONValue

        init(from decoder: Decoder) throws {
            line = try? FactoryLine(from: decoder)
            raw = try JSONValue(from: decoder)
        }
    }

    public init() {}

    public init(from decoder: Decoder) throws {
        let entries = try [Entry](from: decoder)
        lines = entries.compactMap(\.line)
        stored = entries.filter { $0.line != nil }.map(\.raw)
        unreadable = entries.filter { $0.line == nil }.map(\.raw)
    }

    public func encode(to encoder: Encoder) throws {
        var list = encoder.unkeyedContainer()
        for raw in stored + unreadable { try list.encode(raw) }
    }
}

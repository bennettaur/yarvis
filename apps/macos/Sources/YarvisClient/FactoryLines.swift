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

    var json: JSONValue {
        .object([
            "kind": .string(kind), "repo": .string(repo),
            "authorIds": .array(authorIds.map { .number(Double($0)) }),
            "keepQueued": .number(Double(keepQueued)),
            "labels": .array(labels.map(JSONValue.string)),
        ])
    }
}

/// How many of a line's tickets build at once. `hold` waits at `limit`
/// builds; `warn` starts anyway and shows a warning.
public struct FactoryInFlight: Codable, Sendable, Equatable {
    public var limit: Int
    public var mode: String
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
    public var merge = "ask"
    public var inFlight = FactoryInFlight(limit: 1, mode: "hold")
    /// How many questions refine may ask the user, across the run.
    public var maxQuestionRounds = 3
    /// `stop` fails a run whose ticket is too vague; `ask` waits for the user.
    public var onVague = "stop"
    /// `auto` builds once the criteria are written; `ask` waits for approval.
    public var gateA = "auto"
    /// `on` or `skip`.
    public var criteriaReview = "on"
    public var criteriaReviewRounds = 2
    /// How many times the PR reviewer may send the PR back before the user decides.
    public var fixRounds = 2
    public var feeder: FactoryLineFeeder?
    /// The server treats a missing value as true.
    public var confirmFed: Bool?
    /// The server treats a missing value as `host`.
    public var builderIsolation: String?
    /// The server treats a missing value as `apiKey`.
    public var containerCredential: String?
    /// The model server a `local` credential sends to, on loopback.
    public var localModelUrl: String?

    /// What the `set_factory_lines` command takes.
    var json: JSONValue {
        var o: [String: JSONValue] = [
            "id": .string(id), "name": .string(name), "priority": .string(priority),
            "repos": .array(repos.map(JSONValue.string)), "harness": .string(harness), "merge": .string(merge),
            "inFlight": .object(["limit": .number(Double(inFlight.limit)), "mode": .string(inFlight.mode)]),
            "maxQuestionRounds": .number(Double(maxQuestionRounds)), "onVague": .string(onVague),
            "gateA": .string(gateA), "criteriaReview": .string(criteriaReview),
            "criteriaReviewRounds": .number(Double(criteriaReviewRounds)), "fixRounds": .number(Double(fixRounds)),
            "feeder": feeder?.json ?? .null, "localModelUrl": localModelUrl.map(JSONValue.string) ?? .null,
        ]
        if let confirmFed { o["confirmFed"] = .bool(confirmFed) }
        if let builderIsolation { o["builderIsolation"] = .string(builderIsolation) }
        if let containerCredential { o["containerCredential"] = .string(containerCredential) }
        return .object(o)
    }
}

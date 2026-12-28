import Foundation

/// What to queue: an open GitHub issue by number, or a description of work
/// with no issue.
public enum FactorySource: Sendable, Equatable {
    case issue(Int)
    case description(title: String, text: String)
}

extension YarvisClient {
    private static func factoryPath(_ rest: String) -> String { sidecar("/api/factory\(rest)") }
    private static func factoryRunPath(_ id: String, _ rest: String = "") -> String {
        factoryPath("/runs/\(encodePathSegment(id))\(rest)")
    }

    // MARK: Runs

    public func factoryRuns() async throws -> [FactoryRun] {
        struct List: Decodable { var runs: [FactoryRun] }
        return try await get(List.self, Self.factoryPath("/runs")).runs
    }

    public func factoryRunDetail(id: String) async throws -> FactoryRunDetail {
        try await get(FactoryRunDetail.self, Self.factoryRunPath(id))
    }

    public func enqueueFactoryRun(lineId: String, repoId: String, _ source: FactorySource) async throws {
        var body: [String: JSONValue] = ["lineId": .string(lineId), "repoId": .string(repoId)]
        switch source {
        case .issue(let number):
            body["number"] = .number(Double(number))
        case .description(let title, let text):
            body["title"] = .string(title)
            body["description"] = .string(text)
        }
        try await send("POST", Self.factoryPath("/runs"), body: .object(body))
    }

    public func cancelFactoryRun(id: String) async throws {
        try await send("POST", Self.factoryRunPath(id, "/cancel"), body: .object([:]))
    }

    /// Builds a failed or closed ticket of a run with several again.
    public func retryFactoryTicket(runId: String, ticketId: String) async throws {
        try await send("POST", Self.factoryRunPath(runId, "/tickets/\(encodePathSegment(ticketId))/retry"),
                       body: .object([:]))
    }

    /// Moves a queued run one place among runs of the same priority.
    public func moveFactoryRun(id: String, up: Bool) async throws {
        try await send("POST", Self.factoryRunPath(id, "/move"),
                       body: .object(["direction": .string(up ? "up" : "down")]))
    }

    public func setFactoryRunPaused(id: String, _ paused: Bool) async throws {
        try await send("POST", Self.factoryRunPath(id, paused ? "/pause" : "/resume"), body: .object([:]))
    }

    /// Leaves the user's note for a run. True when a running step's session
    /// got it now; otherwise the next step reads it.
    public func tellFactoryRun(id: String, text: String) async throws -> Bool {
        struct Told: Decodable { var delivered: Bool }
        return try await post(Told.self, Self.factoryRunPath(id, "/notes"),
                              body: .object(["text": .string(text)])).delivered
    }

    /// Queues a run to fix a problem with what a merged ticket delivered.
    public func reportFactoryProblem(runId: String, ticketId: String, _ form: FactoryProblemForm) async throws {
        try await send("POST", Self.factoryRunPath(runId, "/tickets/\(encodePathSegment(ticketId))/problem"),
                       body: .object(["title": .string(form.title), "details": .string(form.details)]))
    }

    /// How long each line's stages take, and what is taking longer than usual.
    public func factoryTiming() async throws -> FactoryTiming {
        try await get(FactoryTiming.self, Self.factoryPath("/timing"))
    }

    // MARK: Requests

    /// The open requests from every run, in the order to answer them.
    public func factoryRequests() async throws -> [FactoryRequest] {
        struct List: Decodable { var requests: [FactoryRequest] }
        return try await get(List.self, Self.factoryPath("/requests")).requests
    }

    /// Answers a request with one of its options, the user's own words, or
    /// both. Nil once it is sent. Approving a PR on a repo that wants a
    /// security key's signature sends nothing and returns `needsSignature`.
    public func answer(_ request: FactoryRequest, choice: String?, text: String?) async throws -> FactoryCardOutcome? {
        // Read when the user approves, since the setting covers requests that
        // were already waiting.
        if request.approvesPr(choice), request.needsSignature(try await repos()) { return .needsSignature }
        try await answerFactoryRequest(id: request.id, choice: choice, answer: text)
        return nil
    }

    /// Not public, so the app has to go through `answer`, which checks whether a signature is needed.
    func answerFactoryRequest(id: String, choice: String?, answer: String?) async throws {
        var body: [String: JSONValue] = [:]
        if let choice { body["choice"] = .string(choice) }
        if let answer { body["answer"] = .string(answer) }
        try await send("POST", Self.factoryPath("/requests/\(encodePathSegment(id))/answer"), body: .object(body))
    }

    // MARK: The factory

    public func factoryConfig() async throws -> FactoryConfig {
        try await get(FactoryConfig.self, Self.factoryPath("/config"))
    }

    /// Changes part of the config. A save replaces all of it, so this starts
    /// from the server's copy: one read earlier could undo a pause made elsewhere.
    public func updateFactoryConfig(_ change: @Sendable (inout FactoryConfig) -> Void) async throws -> FactoryConfig {
        var config = try await factoryConfig()
        change(&config)
        return try await saveFactoryConfig(config)
    }

    private func saveFactoryConfig(_ config: FactoryConfig) async throws -> FactoryConfig {
        try Self.decode(FactoryConfig.self, await send("PUT", Self.factoryPath("/config"), body: .object([
            "paused": .bool(config.paused), "buildTimeoutMinutes": .number(Double(config.buildTimeoutMinutes)),
        ])))
    }

    public func factoryFeedSkips() async throws -> [FactoryFeedSkip] {
        struct List: Decodable { var skips: [FactoryFeedSkip] }
        return try await get(List.self, Self.factoryPath("/feed-skips")).skips
    }
}

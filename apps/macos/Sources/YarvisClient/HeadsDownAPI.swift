import Foundation

extension YarvisClient {
    private static func headsDownPath(_ rest: String = "") -> String { sidecar("/api/heads-down\(rest)") }

    // MARK: The run

    public func headsDownState() async throws -> HeadsDownState {
        try await get(HeadsDownState.self, Self.headsDownPath())
    }

    /// Leaving `stopAt` out keeps the stop time of a run already going, rather than clearing it.
    public func startHeadsDown(focus: String, stopAt: String? = nil) async throws {
        var body: [String: JSONValue] = ["focus": .string(focus)]
        if let stopAt { body["stopAt"] = .string(stopAt) }
        try await send("POST", Self.headsDownPath("/start"), body: .object(body))
    }

    public func stopHeadsDown() async throws {
        try await send("POST", Self.headsDownPath("/stop"), body: .object([:]))
    }

    public func pauseHeadsDown() async throws {
        try await send("POST", Self.headsDownPath("/pause"), body: .object([:]))
    }

    public func resumeHeadsDown() async throws {
        try await send("POST", Self.headsDownPath("/resume"), body: .object([:]))
    }

    /// Runs a pass now. Refused when no pass could start.
    public func wakeHeadsDown() async throws {
        try await send("POST", Self.headsDownPath("/wake"), body: .object([:]))
    }

    /// Drops every open work stream, deletes the user's messages and dismisses
    /// open questions. Refused while a run is going and not paused.
    public func clearHeadsDown() async throws {
        try await send("POST", Self.headsDownPath("/clear"), body: .object([:]))
    }

    /// Sets when the run stops on its own (an ISO timestamp), or clears it with nil.
    public func setHeadsDownStopAt(_ stopAt: String?) async throws {
        try await send("PUT", Self.headsDownPath("/stop-at"), body: .object(["stopAt": stopAt.map(JSONValue.string) ?? .null]))
    }

    // MARK: Settings

    public func headsDownConfig() async throws -> HeadsDownConfig {
        try await get(HeadsDownConfig.self, Self.headsDownPath("/config"))
    }

    /// `saved` is the config the form started from; see `HeadsDownConfig.body(saved:)`.
    public func saveHeadsDownConfig(_ config: HeadsDownConfig, saved: HeadsDownConfig) async throws {
        try await send("PUT", Self.headsDownPath("/config"), body: config.body(saved: saved))
    }

    public func headsDownAllowedTools() async throws -> [HeadsDownAllowedTool] {
        try await get([HeadsDownAllowedTool].self, Self.headsDownPath("/allowed-tools"))
    }

    public func setHeadsDownToolAllowed(_ id: String, allowed: Bool) async throws {
        try await send("PUT", Self.headsDownPath("/allowed-tools/\(encodePathSegment(id))"),
                       body: .object(["allowed": .bool(allowed)]))
    }

    // MARK: Routines

    public func headsDownRoutines() async throws -> HeadsDownRoutines {
        try await get(HeadsDownRoutines.self, Self.headsDownPath("/routines"))
    }

    /// Reads the routine files again and returns what loaded.
    public func reloadHeadsDownRoutines() async throws -> HeadsDownRoutines {
        try await post(HeadsDownRoutines.self, Self.headsDownPath("/routines/reload"))
    }

    /// Writes a new routine file to the user's folder. A refusal (a taken
    /// name, a bad cadence) throws with the server's reason.
    public func createHeadsDownRoutine(_ routine: NewHeadsDownRoutine) async throws -> HeadsDownRoutines {
        try await post(HeadsDownRoutines.self, Self.headsDownPath("/routines"), body: routine.requestBody)
    }

    /// The user's switch for a routine, kept in the heads-down settings; no file is written.
    public func setHeadsDownRoutineEnabled(name: String, enabled: Bool) async throws -> HeadsDownRoutines {
        try Self.decode(HeadsDownRoutines.self, await send(
            "PUT", Self.headsDownPath("/routines/\(encodePathSegment(name))/enabled"),
            body: .object(["enabled": .bool(enabled)])))
    }

    /// Deletes the user's own routine file. A shipped routine is refused.
    public func deleteHeadsDownRoutine(name: String) async throws -> HeadsDownRoutines {
        try Self.decode(HeadsDownRoutines.self, await send("DELETE", Self.headsDownPath("/routines/\(encodePathSegment(name))")))
    }

    // MARK: Passes and messages

    /// Newest first.
    public func headsDownPasses() async throws -> [HeadsDownPass] {
        try await get([HeadsDownPass].self, Self.headsDownPath("/passes"))
    }

    /// A pass's transcript.
    public func headsDownPassMessages(id: String) async throws -> [HeadsDownPassMessage] {
        struct Pass: Decodable { var messages: [HeadsDownPassMessage] }
        return try await get(Pass.self, Self.headsDownPath("/passes/\(encodePathSegment(id))")).messages
    }

    /// What was said across the passes of the run going now, or of the last one.
    public func headsDownConversation() async throws -> HeadsDownConversation {
        try await get(HeadsDownConversation.self, Self.headsDownPath("/conversation"))
    }

    public func headsDownMessages() async throws -> [HeadsDownMessage] {
        try await get([HeadsDownMessage].self, Self.headsDownPath("/messages"))
    }

    public func sendHeadsDownMessage(_ body: String) async throws {
        try await send("POST", Self.headsDownPath("/messages"), body: .object(["body": .string(body)]))
    }

    /// Tells heads-down mode something about one work stream only.
    public func addWorkStreamComment(streamId: String, _ body: String) async throws {
        try await send("POST", Self.headsDownPath("/messages"),
                       body: .object(["body": .string(body), "streamId": .string(streamId)]))
    }

    /// The server refuses it once a pass has read the comment.
    public func deleteWorkStreamComment(id: String) async throws {
        try await send("DELETE", Self.headsDownPath("/messages/\(encodePathSegment(id))"))
    }

    // MARK: Questions

    public func headsDownQuestions() async throws -> [HeadsDownQuestion] {
        try await get([HeadsDownQuestion].self, Self.headsDownPath("/questions"))
    }

    /// Calls the decision model approved on the user's behalf, newest first.
    public func headsDownAutoApprovals() async throws -> [HeadsDownQuestion] {
        try await get([HeadsDownQuestion].self, Self.headsDownPath("/auto-approvals"))
    }

    /// Answers with one of the offered `choice`s (`approve` or `deny` for an
    /// approval), or with the user's own words.
    public func answerHeadsDownQuestion(id: String, choice: String? = nil, answer: String? = nil) async throws {
        var body: [String: JSONValue] = [:]
        if let choice { body["choice"] = .string(choice) }
        if let answer { body["answer"] = .string(answer) }
        try await send("POST", Self.headsDownPath("/questions/\(encodePathSegment(id))/answer"), body: .object(body))
    }

    /// Approves an MCP tool's call, then lets heads-down mode call the tool
    /// without asking. In that order, so a refused answer allows nothing.
    /// Allows only the definition `hash` names, the one the user was asked about.
    /// Returns why the tool still asks when only the second step failed.
    public func approveAndAlwaysAllow(_ tool: String, hash: String, questionId: String) async throws -> ToolAllowError? {
        try await answerHeadsDownQuestion(id: questionId, choice: "approve")
        let why: String
        do {
            if try await allowInHeadsDown(tool, hash: hash) { return nil }
            why = "it or its suggested risk changed after this prompt was shown, or the server removed it."
        } catch {
            why = error.localizedDescription
        }
        return ToolAllowError(tool: tool, message: "The call was approved, but \(tool) still asks each time: \(why)")
    }

    /// False when nothing was allowed: the tool is gone, or no longer the definition `hash` names.
    private func allowInHeadsDown(_ tool: String, hash: String) async throws -> Bool {
        struct Outcome: Decodable { var updated: [String] }
        let outcome = try Self.decode(Outcome.self, await send(
            "PUT", Self.sidecar("/api/mcp/tools/consent"),
            body: .object(["tools": .array([.object(["id": .string(tool), "contentHash": .string(hash)])]),
                           "headsDown": .bool(true)])))
        return !outcome.updated.isEmpty
    }

    public func dismissHeadsDownQuestion(id: String) async throws {
        try await send("POST", Self.headsDownPath("/questions/\(encodePathSegment(id))/dismiss"), body: .object([:]))
    }

    // MARK: Work streams

    public func workStreams() async throws -> [WorkStream] {
        try await get([WorkStream].self, Self.sidecar("/api/work-streams"))
    }

    /// Changes a stream's `status` (`done`, `dropped`, …) or pauses it.
    public func updateWorkStream(id: String, status: String? = nil, paused: Bool? = nil) async throws {
        var body: [String: JSONValue] = [:]
        if let status { body["status"] = .string(status) }
        if let paused { body["paused"] = .bool(paused) }
        try await send("PATCH", Self.sidecar("/api/work-streams/\(encodePathSegment(id))"), body: .object(body))
    }

    /// The head commit GitHub shows for a ship stream's PR now, to show before marking it.
    public func safeToShipHead(id: String) async throws -> String {
        struct Head: Decodable { var headSha: String }
        return try await get(Head.self, Self.safeToShipPath(id)).headSha
    }

    /// Marks a ship stream's PR safe to ship at `headSha`. Refused when the PR has a newer commit.
    /// Returns the stream's `ship` with the mark on it.
    public func markSafeToShip(id: String, headSha: String) async throws -> WorkStreamShip {
        try await changeSafeToShip("POST", id: id, body: .object(["headSha": .string(headSha)]))
    }

    public func unmarkSafeToShip(id: String) async throws -> WorkStreamShip {
        try await changeSafeToShip("DELETE", id: id)
    }

    private static func safeToShipPath(_ id: String) -> String {
        sidecar("/api/work-streams/\(encodePathSegment(id))/safe-to-ship")
    }

    private func changeSafeToShip(_ method: String, id: String, body: JSONValue? = nil) async throws -> WorkStreamShip {
        // The answer is a stream without its links, so it doesn't decode as a `WorkStream`.
        struct Changed: Decodable { var ship: WorkStreamShip }
        return try Self.decode(Changed.self, await send(method, Self.safeToShipPath(id), body: body)).ship
    }

    /// Review prep's PRs, shown on the Overview.
    public func reviewStream() async throws -> ReviewStream {
        try await get(ReviewStream.self, Self.sidecar("/api/review-prep/stream"))
    }

    // MARK: Live

    /// Live updates for the page. Forward only: after it drops, read the lists again.
    public func headsDownStream() throws -> AsyncThrowingStream<HeadsDownStreamEvent, Error> {
        decodedEventStream(try request("GET", Self.headsDownPath("/stream")), HeadsDownStreamEvent.decode)
    }
}

/// One read of the page's lists. A list whose read failed is nil, so the page
/// keeps what it was showing for it.
public struct HeadsDownLoad: Sendable {
    public var state: HeadsDownState?
    public var questions: [HeadsDownQuestion]?
    public var streams: [WorkStream]?
    public var passes: [HeadsDownPass]?
    public var messages: [HeadsDownMessage]?
    public var autoApprovals: [HeadsDownQuestion]?
    public var routines: HeadsDownRoutines?
    public var reviewStream: ReviewStream?
    /// Why the first of the main lists (state, questions, streams, passes,
    /// messages) failed. Auto-approvals only add to the page, so a failed read
    /// of them leaves the last list up without an error; routines show their
    /// own error in place of the list.
    public var failure: String?
    public var routinesFailure: String?

    /// Reads every list at once.
    public static func read(_ client: YarvisClient) async -> HeadsDownLoad {
        async let state = outcome { try await client.headsDownState() }
        async let questions = outcome { try await client.headsDownQuestions() }
        async let streams = outcome { try await client.workStreams() }
        async let passes = outcome { try await client.headsDownPasses() }
        async let messages = outcome { try await client.headsDownMessages() }
        async let approvals = outcome { try await client.headsDownAutoApprovals() }
        async let routines = outcome { try await client.headsDownRoutines() }
        async let reviewStream = outcome { try await client.reviewStream() }

        var load = HeadsDownLoad()
        var failures: [String] = []
        func main<T>(_ r: Result<T, Error>) -> T? {
            if case .failure(let e) = r { failures.append(e.localizedDescription) }
            return try? r.get()
        }
        load.state = main(await state)
        load.questions = main(await questions)
        load.streams = main(await streams)
        load.passes = main(await passes)
        load.messages = main(await messages)
        load.failure = failures.first
        // Like auto-approvals, the review stream only adds to the page.
        load.autoApprovals = try? (await approvals).get()
        load.reviewStream = try? (await reviewStream).get()
        switch await routines {
        case .success(let r): load.routines = r
        case .failure(let e): load.routinesFailure = e.localizedDescription
        }
        return load
    }
}

private func outcome<T: Sendable>(_ body: @Sendable () async throws -> T) async -> Result<T, Error> {
    do {
        return .success(try await body())
    } catch {
        return .failure(error)
    }
}

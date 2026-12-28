import Foundation

/// A turn of the Omni builder's conversation.
public struct OmniMessage: Codable, Sendable, Equatable {
    /// `user` or `assistant`.
    public var role: String
    public var content: String

    public init(role: String, content: String) {
        self.role = role
        self.content = content
    }
}

/// One event of `POST /api/omni/generate`: `delta` carries model text,
/// `error` a failure, and `done` ends the stream.
public struct OmniEvent: Decodable, Sendable, Equatable {
    public var type: String
    public var text: String?
    public var message: String?
}

/// A saved layout without its spec.
public struct OmniLayoutSummary: Codable, Sendable, Identifiable, Equatable, Hashable {
    public var id: String
    public var name: String
    public var createdAt: String?
    public var updatedAt: String?
}

public struct OmniLayoutDetail: Decodable, Sendable, Equatable {
    public var id: String
    public var name: String
    public var spec: JSONValue
}

extension YarvisClient {
    /// Streams the model's raw answer: prose with spec patch lines mixed in,
    /// which `OmniBuild` splits. Cancelling the consuming task ends the call.
    /// The server adds the system prompt from its component catalog, and
    /// refuses `messages` that don't end on the user's turn, which
    /// `omniRequestMessages` guarantees.
    public func generateOmni(messages: [OmniMessage], provider: String, model: String)
        throws -> AsyncThrowingStream<OmniEvent, Error> {
        let body: JSONValue = .object([
            "messages": .array(messages.map {
                .object(["role": .string($0.role), "content": .string($0.content)])
            }),
            "provider": .string(provider),
            "model": .string(model),
        ])
        let req = try request("POST", Self.sidecar("/api/omni/generate"), body: body)
        return decodedEventStream(req) { try JSONDecoder().decode(OmniEvent.self, from: $0) }
    }

    /// Needs the database: without one the server answers 503.
    public func omniLayouts() async throws -> [OmniLayoutSummary] {
        try await get([OmniLayoutSummary].self, Self.sidecar("/api/omni/layouts"))
    }

    /// Saves under `name`, replacing a layout that already has it.
    public func saveOmniLayout(name: String, spec: JSONValue) async throws -> OmniLayoutSummary {
        try await post(OmniLayoutSummary.self, Self.sidecar("/api/omni/layouts"),
                       body: .object(["name": .string(name), "spec": spec]))
    }

    public func omniLayout(id: String) async throws -> OmniLayoutDetail {
        try await get(OmniLayoutDetail.self, Self.sidecar("/api/omni/layouts/\(encodePathSegment(id))"))
    }

    public func deleteOmniLayout(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/omni/layouts/\(encodePathSegment(id))"))
    }
}

/// How many earlier turns are replayed with a request. The current layout
/// rides in the last turn, so older ones add little. Even, so the replayed
/// request-and-reply pairs start on the user's turn.
public let omniMaxHistoryMessages = 12

/// The server refuses a turn longer than this, counted in UTF-16 code units
/// as JavaScript measures a string.
public let omniMaxMessageLength = 32 * 1024

public enum OmniRequestError: Error, Equatable, LocalizedError {
    /// The new turn, which carries the current layout, is over `omniMaxMessageLength`.
    case tooLong

    public var errorDescription: String? {
        "Too long to send: a message can be at most 32 KB, and this one carries the current layout. "
            + "Shorten the request, or Clear to start a new layout."
    }
}

/// What one Build sends: up to `omniMaxHistoryMessages` earlier turns, then
/// the new request with the current layout in it. Earlier turns alternate
/// starting from the user's, as some providers require: a request the
/// model answered with no prose (patches only, or a failure) has no reply
/// to pair with and is left out, and so is a pair with a turn the server
/// would refuse as too long. The layout carries what those requests changed.
public func omniRequestMessages(history: [OmniMessage], prompt: String,
                                currentSpec: JSONValue?) throws -> [OmniMessage] {
    let turn = OmniMessage(role: "user", content: omniUserPrompt(prompt, currentSpec: currentSpec))
    guard turn.content.utf16.count <= omniMaxMessageLength else { throw OmniRequestError.tooLong }
    func fits(_ message: OmniMessage) -> Bool { message.content.utf16.count <= omniMaxMessageLength }
    var pairs: [OmniMessage] = []
    for (i, reply) in history.enumerated() where reply.role == "assistant" && i > 0 {
        let request = history[i - 1]
        if request.role == "user", fits(request), fits(reply) { pairs += [request, reply] }
    }
    return Array(pairs.suffix(omniMaxHistoryMessages)) + [turn]
}

/// One Build in flight: the layout as patched so far, and the prose the model
/// wrote around the patches.
public struct OmniBuild: Sendable {
    /// Edited in place, so a follow-up changes the layout on screen.
    public private(set) var spec: JSONValue
    public private(set) var prose = ""
    public private(set) var appliedCount = 0
    private var parser = OmniStreamParser()
    private var failure: String?

    public static let noOutputMessage =
        "The model returned no usable output. Check the selected model name and provider key (see the server log)."

    public init(current: JSONValue?) {
        spec = current.flatMap { $0.isOmniSpecWithContent ? $0 : nil } ?? .emptyOmniSpec
    }

    /// Feeds one stream event. True when the layout changed.
    @discardableResult
    public mutating func handle(_ event: OmniEvent) -> Bool {
        switch event.type {
        case "delta":
            guard let text = event.text, !text.isEmpty else { return false }
            return apply(parser.push(text))
        case "error":
            failure = event.message ?? "generation error"
            return false
        default:
            return false
        }
    }

    /// The stream ended, cleanly or with `thrown`. True when the layout changed.
    @discardableResult
    public mutating func finish(thrown: Error? = nil) -> Bool {
        let changed = apply(parser.flush())
        if let thrown { failure = thrown.localizedDescription }
        return changed
    }

    /// The assistant's turn to keep in the conversation, if it wrote any prose.
    public var reply: String? {
        let trimmed = prose.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    /// What to show under the conversation once the build ends. A build
    /// that "worked" but produced nothing says so, rather than going quiet.
    public var error: String? {
        if let failure { return failure }
        return reply == nil && appliedCount == 0 ? Self.noOutputMessage : nil
    }

    private mutating func apply(_ pieces: [OmniStreamParser.Piece]) -> Bool {
        var changed = false
        for piece in pieces {
            switch piece {
            // Lines arrive without their breaks and are joined as they come. The web keeps the breaks.
            case .text(let line): prose += line
            case .patch(let patch):
                // A patch that can't apply (a failed test, a bad array index, a
                // path through a scalar or null) is dropped; the rest still apply.
                if (try? spec.applyOmniPatch(patch)) != nil {
                    appliedCount += 1
                    changed = true
                }
            }
        }
        return changed
    }
}

/// The feature widgets in the server's component catalog (`server/crates/yarvis-server/src/features/omni.rs`).
public let omniWidgetTypes: Set<String> = [
    "Tasks", "Calendar", "CalendarWeek", "CalendarMonth", "CalendarDay", "Memory", "PullRequests",
    "PrDescription", "PrChecks", "PrFileList", "PrFileDiffs", "Sessions", "Alarms", "Settings", "Chat",
    "Terminal", "WorkspaceList", "Workspace",
]

/// A widget's header when the model gave it no `title`.
public func omniWidgetTitle(_ element: OmniElement) -> String? {
    if let title = element.string("title") { return title }
    let number = element.number("number").map { Int64(exactly: $0).map(String.init) ?? String($0) } ?? ""
    switch element.type {
    case "Tasks": return "Tasks"
    case "Calendar": return "Calendar"
    case "CalendarWeek": return "Week"
    case "CalendarMonth": return "Month"
    case "CalendarDay": return "Day"
    case "Memory": return "Memory"
    case "PullRequests": return "Pull Requests"
    case "PrDescription": return "Description #\(number)"
    case "PrChecks": return "Checks #\(number)"
    case "PrFileList": return "Files #\(number)"
    case "PrFileDiffs": return "Diff #\(number)"
    case "Sessions": return "Sessions"
    case "Alarms": return "Alarms"
    case "Settings": return "Settings"
    case "Chat": return "Chat"
    case "Terminal": return "Terminal"
    case "WorkspaceList": return "Workspaces"
    case "Workspace": return "Workspace"
    default: return nil
    }
}

/// The badge naming a widget's type. Terminal shows none, as on the web.
public func omniWidgetBadge(_ element: OmniElement) -> String? {
    element.type == "Terminal" ? nil : element.type
}

/// The Workspace widget's line for one repo's main PR, from the poller's cache.
public func omniWorkspaceRepoPrSummary(_ repo: WorkspaceRepoDetail) -> String {
    guard let pr = repo.pr else { return repo.prsPolledAt == nil ? "not polled" : "no PR" }
    let count = repo.prs?.count ?? 0
    let others = count > 1 ? " · +\(count - 1) more" : ""
    let number = pr.prNumber.map(String.init) ?? ""
    guard pr.lastPolledAt != nil else { return "#\(number) · not polled yet\(others)" }
    let checks: String
    switch pr.checkRollup {
    case "success": checks = "✓ checks passing"
    case "failure": checks = "✗ checks failing"
    case "pending": checks = "● checks running"
    default: checks = "no checks"
    }
    return "#\(number) · \(pr.prState ?? "open") · \(checks)\(others)"
}

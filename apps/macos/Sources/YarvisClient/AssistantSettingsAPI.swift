import Foundation

/// How much room one chat turn gets. Every chat surface reads it per turn.
public struct ChatConfig: Codable, Sendable, Equatable {
    public var maxSteps: Int
    /// Nil leaves the provider's own output limit in place.
    public var maxOutputTokens: Int?
    /// How much of each tool result the chat keeps to show; the model sees all of it.
    public var toolResultChars: Int
    /// Estimated history size, in tokens, past which older messages are summarized.
    public var compactAtTokens: Int

    /// Set explicitly so a nil cap is sent as `null`, which turns the cap off.
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(maxSteps, forKey: .maxSteps)
        try c.encode(maxOutputTokens, forKey: .maxOutputTokens)
        try c.encode(toolResultChars, forKey: .toolResultChars)
        try c.encode(compactAtTokens, forKey: .compactAtTokens)
    }

    /// The cap a ticked "Cap the reply length" starts from.
    public static let defaultOutputCap = 8000
}

/// How Yarvis runs the tasks Claude Code sessions offload to it.
public struct OffloadConfig: Codable, Sendable, Equatable {
    /// Tasks running at once, across every app instance sharing the database.
    public var maxConcurrent: Int
    public var timeoutMinutes: Int
    /// The complexity tier whose model the Yarvis agent uses: low, medium or max.
    public var yarvisTier: String
    /// The agent harness, by id, that runs coding tasks; nil for the built-in agent.
    public var harness: String?

    public init(maxConcurrent: Int, timeoutMinutes: Int, yarvisTier: String, harness: String? = nil) {
        self.maxConcurrent = maxConcurrent
        self.timeoutMinutes = timeoutMinutes
        self.yarvisTier = yarvisTier
        self.harness = harness
    }
}

/// A harness an offloaded coding task can run on.
public struct OffloadHarness: Codable, Sendable, Equatable, Hashable {
    public var id: String
    public var name: String
    /// claude-code or opencode.
    public var kind: String

    /// The id of the built-in agent, which a config with no harness runs.
    public static let builtinID = "claude"
}

/// A whole number typed into a Settings field. The field holds text until
/// Save, so Save sends what is on screen; the server checks the range.
public enum SettingsNumber {
    public struct Problem: Error, Equatable {
        public var message: String
    }

    public static func whole(_ raw: String, label: String) -> Result<Int, Problem> {
        guard let n = Int(raw.trimmingCharacters(in: .whitespaces)) else {
            return .failure(Problem(message: "\(label) must be a whole number."))
        }
        return .success(n)
    }
}

/// A file-defined specialist the chat agent delegates to.
extension Specialist {
    public var badge: String {
        if let extends { return "extends built-in \(extends)" }
        return source == "user" ? "yours" : "built-in"
    }

    public var modelLine: String {
        if let provider, let model { return "\(provider)/\(model)" }
        if let complexityTier { return "\(complexityTier) complexity" }
        return "default model"
    }
}

public struct SpecialistCatalog: Codable, Sendable, Equatable {
    public struct Problem: Codable, Sendable, Equatable {
        public var path: String
        public var message: String
    }

    public var specialists: [Specialist]
    public var problems: [Problem]
    /// Where user definitions are read from.
    public var userDir: String
}

/// Something Yarvis suggested would help it, waiting for an answer or kept as an idea.
public struct ImprovementSuggestion: Codable, Sendable, Equatable, Identifiable {
    /// The whole file accepting a specialist writes, and where.
    public struct File: Codable, Sendable, Equatable {
        public var path: String
        public var content: String
    }

    public var id: String
    /// `specialist`, `improvement` or `tool`.
    public var kind: String
    public var title: String
    public var reason: String
    /// The chat behind it had read text other people wrote.
    public var fromOutsideContent: Bool
    /// `chat` or `heads-down`.
    public var suggestedBy: String
    /// `pending` or `accepted`.
    public var status: String
    /// Only for a specialist.
    public var file: File?

    public var kindLabel: String {
        switch kind {
        case "specialist": return "new specialist"
        case "tool": return "missing tool"
        default: return kind
        }
    }
}

public struct JobStatus: Codable, Sendable, Equatable, Identifiable {
    public struct Schedule: Codable, Sendable, Equatable {
        /// `interval` or `daily`.
        public var kind: String
        public var everyMs: Double?
        public var hour: Int?
    }

    public var name: String
    public var description: String
    public var schedule: Schedule
    public var lastFinishedAt: String?
    public var lastStatus: String?
    public var lastError: String?
    public var running: Bool
    public var due: Bool

    public var id: String { name }

    public var scheduleLine: String {
        if schedule.kind == "interval" { return "every \(Int(((schedule.everyMs ?? 0) / 3_600_000).rounded()))h" }
        return "daily around \(String(format: "%02d", schedule.hour ?? 0)):00"
    }
}

public struct JobRunResult: Codable, Sendable, Equatable {
    public var ran: Bool
    /// `ok`, `error`, `skipped` or `busy`.
    public var status: String
    public var detail: String?

    public func outcome(job: String) -> String {
        "\(job): \(status)" + (detail.map { $0.isEmpty ? "" : " — \($0)" } ?? "")
    }
}

public struct JobConfig: Codable, Sendable, Equatable {
    public var ccDigestEnabled: Bool
    public var ccDigestProjectDirs: [String]
}

public struct JobConfigResult: Codable, Sendable, Equatable {
    public struct ProjectDir: Codable, Sendable, Equatable, Hashable {
        public var dir: String
        public var path: String?
    }

    public var config: JobConfig
    /// Claude Code project directories on the server's machine.
    public var availableProjectDirs: [ProjectDir]
}

/// Labels for the Assistant tab's tiers, matching `ComplexityModelSection`.
public enum ComplexityTiers {
    public static let all: [(tier: String, hint: String)] = [
        ("low", "Cheap, fast calls — a session or activity summary."),
        ("medium", "A bit more judgment — consolidating memory, scouting work."),
        ("max", "Whatever actually needs the best model available."),
    ]
}

extension YarvisClient {
    // MARK: Turn budget

    public func chatConfig() async throws -> ChatConfig {
        struct Wrapped: Decodable { var config: ChatConfig }
        return try await get(Wrapped.self, Self.sidecar("/api/chat/config")).config
    }

    public func saveChatConfig(_ config: ChatConfig) async throws -> ChatConfig {
        struct Wrapped: Decodable { var config: ChatConfig }
        let body = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(config))
        return try Self.decode(Wrapped.self, await send("PUT", Self.sidecar("/api/chat/config"), body: body)).config
    }

    // MARK: Complexity tiers

    public func complexityModelConfig() async throws -> [String: ModelSelection?] {
        try await get([String: ModelSelection?].self, Self.sidecar("/api/complexity-models"))
    }

    public func saveComplexityModel(tier: String, _ selection: ModelSelection?) async throws -> [String: ModelSelection?] {
        try Self.decode([String: ModelSelection?].self, await send(
            "PATCH", Self.sidecar("/api/complexity-models"), body: .object([tier: selection.json])))
    }

    // MARK: Offloaded tasks

    public func offloadConfig() async throws -> OffloadConfig {
        try await get(OffloadConfig.self, Self.sidecar("/api/offload/config"))
    }

    public func offloadHarnesses() async throws -> [OffloadHarness] {
        struct List: Decodable { var harnesses: [OffloadHarness] }
        return try await get(List.self, Self.sidecar("/api/offload/harnesses")).harnesses
    }

    public func saveOffloadConfig(_ config: OffloadConfig) async throws -> OffloadConfig {
        let body = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(config))
        return try Self.decode(OffloadConfig.self, await send("PUT", Self.sidecar("/api/offload/config"), body: body))
    }

    // MARK: Specialists

    public func specialists() async throws -> SpecialistCatalog {
        try await get(SpecialistCatalog.self, Self.sidecar("/api/specialists"))
    }

    /// Re-reads the definition files.
    public func reloadSpecialists() async throws -> SpecialistCatalog {
        try await post(SpecialistCatalog.self, Self.sidecar("/api/specialists/reload"))
    }

    // MARK: Suggestions

    public func improvements() async throws -> [ImprovementSuggestion] {
        struct List: Decodable { var suggestions: [ImprovementSuggestion] }
        return try await get(List.self, Self.sidecar("/api/improvements")).suggestions
    }

    /// Sends back the file that was on screen; the server saves nothing else.
    public func acceptImprovement(_ suggestion: ImprovementSuggestion) async throws {
        _ = try await send("POST", Self.sidecar("/api/improvements/\(suggestion.id)/accept"),
                           body: .object(["file": suggestion.file.map { .string($0.content) } ?? .null]))
    }

    public func dismissImprovement(id: String) async throws {
        _ = try await send("POST", Self.sidecar("/api/improvements/\(id)/dismiss"))
    }

    // MARK: Background jobs

    public func jobs() async throws -> [JobStatus] {
        struct List: Decodable { var jobs: [JobStatus] }
        return try await get(List.self, Self.sidecar("/api/jobs")).jobs
    }

    /// A 409 is the lease refusing a second copy of a run already going: an
    /// outcome to report, read from the body rather than thrown.
    public func runJob(_ name: String) async throws -> JobRunResult {
        let req = try request("POST", Self.sidecar("/api/jobs/\(encodePathSegment(name))/run"), body: .object([:]))
        let (data, res) = try await session.data(for: req, delegate: SameOriginRedirects(origin: baseURL))
        if (res as? HTTPURLResponse)?.statusCode != 409 { try checkAuthed(data, res) }
        return try Self.decode(JobRunResult.self, data)
    }

    public func jobConfig() async throws -> JobConfigResult {
        try await get(JobConfigResult.self, Self.sidecar("/api/jobs/config"))
    }

    public func saveJobConfig(_ config: JobConfig) async throws -> JobConfig {
        struct Wrapped: Decodable { var config: JobConfig }
        return try Self.decode(Wrapped.self, await send("PUT", Self.sidecar("/api/jobs/config"), body: .object([
            "ccDigestEnabled": .bool(config.ccDigestEnabled),
            "ccDigestProjectDirs": .array(config.ccDigestProjectDirs.map(JSONValue.string)),
        ]))).config
    }
}

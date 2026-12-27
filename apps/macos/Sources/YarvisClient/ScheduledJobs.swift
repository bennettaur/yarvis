import Foundation

// MARK: - Scheduled jobs (server `jobs/routes.rs`, web `lib/scheduledJobs.ts`)

/// The modes `claude --permission-mode` accepts, in the order the editor
/// offers them. The server validates against its own copy.
public let claudePermissionModes = ["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"]

/// Modes that let a headless run act without asking anyone, so the editor
/// warns beside the choice.
public let unattendedPermissionModes: Set<String> = ["bypassPermissions", "dontAsk"]

public struct CronPreset: Sendable, Hashable {
    public var label: String
    public var cron: String
}

public let cronPresets = [
    CronPreset(label: "Hourly", cron: "0 * * * *"),
    CronPreset(label: "Weekday mornings", cron: "0 9 * * 1-5"),
    CronPreset(label: "Daily at 18:00", cron: "0 18 * * *"),
    CronPreset(label: "Monday mornings", cron: "0 9 * * 1"),
]

/// Which agent runs a job, and what that agent needs to know.
public enum AgentJobTarget: Codable, Sendable, Equatable, Hashable {
    case yarvis(specialist: String?)
    /// `cwd` is the absolute directory the headless session starts in.
    case claudeCode(cwd: String, model: String?, permissionMode: String?)

    public enum Kind: String, CaseIterable, Sendable {
        case yarvis
        case claudeCode = "claude-code"

        public var title: String { self == .yarvis ? "Yarvis" : "Claude Code" }
    }

    public var kind: Kind {
        if case .yarvis = self { return .yarvis }
        return .claudeCode
    }

    /// A blank target of `kind`, as the editor's Agent picker resets it.
    public static func blank(_ kind: Kind) -> AgentJobTarget {
        kind == .yarvis ? .yarvis(specialist: nil) : .claudeCode(cwd: "", model: nil, permissionMode: nil)
    }

    enum CodingKeys: String, CodingKey { case kind, specialist, cwd, model, permissionMode }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        // The server sends a stored kind it doesn't know as a yarvis target it
        // won't run, so an unknown kind here comes from a newer server. Failing
        // beats reading it as yarvis, which a save would then write back.
        switch Kind(rawValue: try c.decode(String.self, forKey: .kind)) {
        case .claudeCode:
            self = .claudeCode(cwd: try c.decodeIfPresent(String.self, forKey: .cwd) ?? "",
                               model: try c.decodeIfPresent(String.self, forKey: .model),
                               permissionMode: try c.decodeIfPresent(String.self, forKey: .permissionMode))
        case .yarvis:
            self = .yarvis(specialist: try c.decodeIfPresent(String.self, forKey: .specialist))
        case nil:
            throw DecodingError.dataCorruptedError(forKey: .kind, in: c, debugDescription: "Unknown agent kind.")
        }
    }

    public func encode(to encoder: Encoder) throws {
        try json.encode(to: encoder)
    }

    var json: JSONValue {
        switch self {
        case .yarvis(let specialist):
            return .object(["kind": .string(Kind.yarvis.rawValue), "specialist": specialist.map(JSONValue.string) ?? .null])
        case .claudeCode(let cwd, let model, let permissionMode):
            return .object([
                "kind": .string(Kind.claudeCode.rawValue),
                "cwd": .string(cwd),
                "model": model.map(JSONValue.string) ?? .null,
                "permissionMode": permissionMode.map(JSONValue.string) ?? .null,
            ])
        }
    }
}

public struct ScheduledJob: Codable, Sendable, Identifiable, Equatable, Hashable {
    public var id: String
    public var name: String
    public var description: String?
    public var cron: String
    public var prompt: String
    public var enabled: Bool
    public var target: AgentJobTarget
    public var createdAt: String
    public var updatedAt: String
}

public struct ScheduledJobRun: Codable, Sendable, Identifiable, Equatable, Hashable {
    public var id: String
    public var jobId: String
    /// `schedule` or `manual`.
    public var trigger: String
    /// `running`, `ok` or `error`.
    public var status: String
    public var output: String?
    public var error: String?
    public var startedAt: String
    public var finishedAt: String?

    public init(id: String, jobId: String, trigger: String, status: String, output: String? = nil,
                error: String? = nil, startedAt: String, finishedAt: String? = nil) {
        self.id = id
        self.jobId = jobId
        self.trigger = trigger
        self.status = status
        self.output = output
        self.error = error
        self.startedAt = startedAt
        self.finishedAt = finishedAt
    }

    /// What a row shows when opened: the error if there is one, else the output.
    public var body: String { error ?? output ?? "" }
}

public struct ScheduledJobStatus: Codable, Sendable, Identifiable, Equatable, Hashable {
    public var job: ScheduledJob
    /// Nil for a disabled job, or one whose expression no longer parses.
    public var nextRunAt: String?
    public var cronValid: Bool
    public var lastRun: ScheduledJobRun?
    public var running: Bool

    public var id: String { job.id }
}

/// The fields the editor submits; the id and timestamps are the server's.
public struct ScheduledJobInput: Sendable, Equatable, Hashable {
    public var name: String
    public var description: String?
    public var cron: String
    public var prompt: String
    public var enabled: Bool
    public var target: AgentJobTarget

    /// A blank job. Weekday mornings is a schedule that reads clearly and
    /// won't fire while the user is still filling in the form.
    public init(name: String = "", description: String? = nil, cron: String = "0 9 * * 1-5", prompt: String = "",
                enabled: Bool = true, target: AgentJobTarget = .yarvis(specialist: nil)) {
        self.name = name
        self.description = description
        self.cron = cron
        self.prompt = prompt
        self.enabled = enabled
        self.target = target
    }

    public init(_ job: ScheduledJob) {
        self.init(name: job.name, description: job.description, cron: job.cron, prompt: job.prompt,
                  enabled: job.enabled, target: job.target)
    }

    /// Name, schedule and prompt are required, as the server checks too.
    public var canSave: Bool {
        ![name, cron, prompt].contains { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    }

    var json: JSONValue {
        .object([
            "name": .string(name),
            "description": description.map(JSONValue.string) ?? .null,
            "cron": .string(cron),
            "prompt": .string(prompt),
            "enabled": .bool(enabled),
            "target": target.json,
        ])
    }
}

public struct JobRunOutcome: Codable, Sendable, Equatable {
    public var ran: Bool
    /// `ok`, `error`, `skipped` or `busy` (a copy is already in flight).
    public var status: String
    public var detail: String?

    /// The notice shown under Run history once the run answers.
    public var notice: String {
        switch status {
        case "busy": return "Already running."
        case "error": return "Failed: \(detail ?? "no detail")"
        default: return "Finished."
        }
    }
}

/// A specialist from `GET /api/specialists`, as the web's `Specialist`.
public struct Specialist: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var name: String
    public var description: String
    /// `task`, or `decision` for one that picks from `choices` with no tools.
    public var kind: String
    public var prompt: String
    public var choices: [String]
    public var tools: [String]
    /// Tools it may use without the user approving each call.
    public var unattended: [String]
    public var provider: String?
    public var model: String?
    public var complexityTier: String?
    public var maxSteps: Int
    public var enabled: Bool
    /// `builtin` or `user`.
    public var source: String
    public var path: String
    public var extends: String?
    public var addedTools: [String]

    public var id: String { name }

    public init(name: String, description: String = "", kind: String = "task", prompt: String = "",
                choices: [String] = [], tools: [String] = [], unattended: [String] = [],
                provider: String? = nil, model: String? = nil, complexityTier: String? = nil,
                maxSteps: Int = 0, enabled: Bool = true, source: String = "builtin", path: String = "",
                extends: String? = nil, addedTools: [String] = []) {
        self.name = name
        self.description = description
        self.kind = kind
        self.prompt = prompt
        self.choices = choices
        self.tools = tools
        self.unattended = unattended
        self.provider = provider
        self.model = model
        self.complexityTier = complexityTier
        self.maxSteps = maxSteps
        self.enabled = enabled
        self.source = source
        self.path = path
        self.extends = extends
        self.addedTools = addedTools
    }
}

/// The job row's second line after the agent.
public func describeNextRun(_ status: ScheduledJobStatus,
                            format: (Date) -> String = { $0.formatted(date: .numeric, time: .standard) }) -> String {
    if !status.cronValid { return "schedule not understood" }
    if !status.job.enabled { return "paused" }
    guard let next = status.nextRunAt.flatMap(parseISODate) else { return "no further runs" }
    return "next \(format(next))"
}

/// How long a finished run took, in ms, or nil while it is still going.
public func runDurationMs(_ run: ScheduledJobRun) -> Int? {
    guard let finished = run.finishedAt.flatMap(parseISODate), let started = parseISODate(run.startedAt) else {
        return nil
    }
    return Int((finished.timeIntervalSince(started) * 1000).rounded())
}

public func describeRunDuration(_ run: ScheduledJobRun) -> String {
    guard let ms = runDurationMs(run) else { return "running" }
    if ms < 1_000 { return "\(ms)ms" }
    // Compared after rounding to a tenth, so 59,950 ms reads "1m", not "60.0s".
    let tenths = (Double(ms) / 100).rounded()
    if tenths < 600 { return String(format: "%.1fs", tenths / 10) }
    return "\(Int((Double(ms) / 60_000).rounded()))m"
}

/// Whether the editor holds edits a switch to another job would lose: a draft
/// that differs from what it opened with, the saved job or a blank one. A
/// draft with no baseline counts as edited, so nothing unknown is dropped.
public func jobDraftIsDirty(_ draft: ScheduledJobInput?, baseline: ScheduledJobInput?) -> Bool {
    guard let draft else { return false }
    return draft != baseline
}

/// The saved job with the user's later edits on top: each field that differs
/// from `before` keeps its edit, and the rest take what was saved.
public func keepJobEdits(_ current: ScheduledJobInput, before: ScheduledJobInput,
                         saved: ScheduledJobInput) -> ScheduledJobInput {
    func kept<Value: Equatable>(_ field: KeyPath<ScheduledJobInput, Value>) -> Value {
        current[keyPath: field] == before[keyPath: field] ? saved[keyPath: field] : current[keyPath: field]
    }
    return ScheduledJobInput(name: kept(\.name), description: kept(\.description), cron: kept(\.cron),
                             prompt: kept(\.prompt), enabled: kept(\.enabled), target: kept(\.target))
}

/// Running on its schedule, or a Run now from this app still waiting. The
/// list's `running` only changes when it is read again, after the run.
public func jobIsRunning(_ status: ScheduledJobStatus, startedHere: Set<String>) -> Bool {
    status.running || startedHere.contains(status.id)
}

/// Run now answers only when the run ends, so a job already running would
/// only answer "Already running.".
public func canRunJobNow(_ status: ScheduledJobStatus?, startedHere: Set<String>) -> Bool {
    guard let status else { return false }
    return !jobIsRunning(status, startedHere: startedHere)
}

/// The jobs whose name or description holds every word of `query`.
public func filterJobs(_ jobs: [ScheduledJobStatus], query: String) -> [ScheduledJobStatus] {
    jobs.filter { searchMatches(query, [$0.job.name, $0.job.description]) }
}

extension YarvisClient {
    private static func agentJobPath(_ rest: String = "") -> String { sidecar("/api/jobs/agent-jobs\(rest)") }

    /// A run is abandoned after 15 minutes, and Run now answers only when it ends.
    static let jobRunTimeout: TimeInterval = 16 * 60

    public func scheduledJobs() async throws -> [ScheduledJobStatus] {
        struct List: Decodable { var jobs: [ScheduledJobStatus] }
        return try await get(List.self, Self.agentJobPath()).jobs
    }

    private struct SavedJob: Decodable { var job: ScheduledJob }

    public func createScheduledJob(_ input: ScheduledJobInput) async throws -> ScheduledJob {
        try await post(SavedJob.self, Self.agentJobPath(), body: input.json).job
    }

    public func updateScheduledJob(id: String, _ input: ScheduledJobInput) async throws -> ScheduledJob {
        try Self.decode(SavedJob.self, await send("PUT", Self.agentJobPath("/\(encodePathSegment(id))"),
                                                  body: input.json)).job
    }

    public func deleteScheduledJob(id: String) async throws {
        try await send("DELETE", Self.agentJobPath("/\(encodePathSegment(id))"))
    }

    /// Newest first, with each run's output.
    public func scheduledJobRuns(id: String) async throws -> [ScheduledJobRun] {
        struct List: Decodable { var runs: [ScheduledJobRun] }
        return try await get(List.self, Self.agentJobPath("/\(encodePathSegment(id))/runs")).runs
    }

    /// Runs a job now, schedule or not, and answers when the run ends. The
    /// server sends `busy` with a 409, which is an outcome to show, not a failure.
    public func runScheduledJob(id: String) async throws -> JobRunOutcome {
        var req = try request("POST", Self.agentJobPath("/\(encodePathSegment(id))/run"), body: .object([:]))
        req.timeoutInterval = Self.jobRunTimeout
        let (data, res) = try await session.data(for: req, delegate: SameOriginRedirects(origin: baseURL))
        if (res as? HTTPURLResponse)?.statusCode == 409, let busy = try? JSONDecoder().decode(JobRunOutcome.self, from: data) {
            return busy
        }
        try checkAuthed(data, res)
        return try Self.decode(JobRunOutcome.self, data)
    }

    /// The specialists a job can run: enabled task specialists. A decision
    /// specialist picks an option, so it can't run a job's prompt.
    public func jobSpecialists() async throws -> [Specialist] {
        try await specialists().specialists
            .filter { $0.enabled && $0.kind != "decision" }
    }
}

import Foundation

// The feature routes behind the Credentials, LLM Providers, Tools & MCP and
// Repositories tabs, typed after the web's `lib/modelCatalog.ts`,
// `lib/customProviders.ts`, `lib/decisionModel.ts`, `lib/githubAuth.ts`,
// `lib/mcp.ts`, `lib/repos.ts` and `lib/disk.ts`.

private func optionalString(_ s: String?) -> JSONValue { s.map(JSONValue.string) ?? .null }

// MARK: Model catalogue

/// A saved catalogue row. A provider with any rows uses only those.
public struct ProviderModel: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var providerId: String
    public var modelId: String
    public var capabilities: [String]
    public var enabled: Bool
    public var sortOrder: Int
    public var compactAtTokens: Double?
}

public struct ModelCatalog: Codable, Sendable, Equatable {
    public var capabilities: [String]
    /// What each provider offers while it has no rows of its own.
    public var defaults: [String: [ModelInfo]]
    public var models: [ProviderModel]
}

public struct ProviderModelInput: Sendable, Equatable {
    public var providerId: String
    public var modelId: String
    public var capabilities: [String]
    public var enabled: Bool?
    public var sortOrder: Int?
    /// `.some(nil)` clears a saved value; nil leaves it out.
    public var compactAtTokens: Double??

    public init(providerId: String, modelId: String, capabilities: [String], enabled: Bool? = nil,
                sortOrder: Int? = nil, compactAtTokens: Double?? = nil) {
        self.providerId = providerId
        self.modelId = modelId
        self.capabilities = capabilities
        self.enabled = enabled
        self.sortOrder = sortOrder
        self.compactAtTokens = compactAtTokens
    }

    var json: JSONValue {
        var o: [String: JSONValue] = [
            "providerId": .string(providerId),
            "modelId": .string(modelId),
            "capabilities": .array(capabilities.map(JSONValue.string)),
        ]
        if let enabled { o["enabled"] = .bool(enabled) }
        if let sortOrder { o["sortOrder"] = .number(Double(sortOrder)) }
        if let compactAtTokens { o["compactAtTokens"] = compactAtTokens.map(JSONValue.number) ?? .null }
        return .object(o)
    }
}

// MARK: Custom providers

public struct CustomProvider: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var name: String
    public var baseUrl: String
    /// `openai`, `openai-chat`, `anthropic`, `ollama` or `systemone`.
    public var apiKind: String
    public var models: [CustomProviderModel]
    public var headerNames: [String]
}

/// One model the proxy serves, tagged with what it can do.
public struct CustomProviderModel: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var capabilities: [String]

    public init(id: String, capabilities: [String]) {
        self.id = id
        self.capabilities = capabilities
    }

    var json: JSONValue {
        .object(["id": .string(id), "capabilities": .array(capabilities.map(JSONValue.string))])
    }
}

/// One way the app uses a model, tested on its own.
public struct ModelCheckResult: Decodable, Sendable, Equatable, Identifiable {
    /// `chat`, `decision` or `transcription`.
    public var check: String
    public var ok: Bool
    public var latencyMs: Double
    /// What a passed check answered: the transcript for `transcription`.
    public var reply: String?
    public var error: String?
    public var detail: String?

    public var id: String { check }
}

/// Whether a custom provider answered with its model list.
public struct ConnectionTestResult: Decodable, Sendable, Equatable {
    public var ok: Bool
    public var latencyMs: Double
    /// What the proxy lists. Only on a test that passed.
    public var models: [String]?
    public var error: String?
    public var detail: String?

    public var line: String {
        guard ok else { return error ?? "The connection test failed." }
        let count = models?.count ?? 0
        return "Connected in \(Int(latencyMs.rounded())) ms · the proxy lists \(count) \(count == 1 ? "model" : "models")"
    }

    /// Names the configured models the proxy doesn't list, usually a typo in the id.
    public func missingLine(_ configured: [CustomProviderModel]) -> String? {
        guard ok, let models else { return nil }
        let missing = configured.map(\.id).filter { !models.contains($0) }
        guard !missing.isEmpty else { return nil }
        return "The proxy doesn't list \(missing.joined(separator: ", ")). Check the model id, or test the model to see whether it answers anyway."
    }
}

public struct CustomProviderInput: Sendable, Equatable {
    public var name: String
    public var baseUrl: String
    public var apiKind: String
    public var models: [CustomProviderModel]
    public var headerNames: [String]

    public init(name: String, baseUrl: String, apiKind: String, models: [CustomProviderModel], headerNames: [String]) {
        self.name = name
        self.baseUrl = baseUrl
        self.apiKind = apiKind
        self.models = models
        self.headerNames = headerNames
    }

    var json: JSONValue {
        .object([
            "name": .string(name), "baseUrl": .string(baseUrl), "apiKind": .string(apiKind),
            "models": .array(models.map(\.json)), "headerNames": .array(headerNames.map(JSONValue.string)),
        ])
    }
}

// MARK: Decision model

public struct ModelSelection: Codable, Sendable, Equatable, Hashable {
    public var provider: String
    public var model: String

    public init(provider: String, model: String) {
        self.provider = provider
        self.model = model
    }
}

/// Off, recording what it would decide without acting, or acting on it.
public enum DecisionMode: String, Codable, Sendable, CaseIterable {
    case off, trial, on

    /// The modes of a use that can only be tried.
    public static let trialOnly: [DecisionMode] = [.off, .trial]
}

/// The decisions the server keeps a record of.
public enum RecordedDecision: String, Sendable, CaseIterable, Identifiable {
    case attentionTriage = "attention-triage"
    case memorySave = "memory-save"
    case memoryReplace = "memory-replace"
    case reportTripwire = "report-tripwire"

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .attentionTriage: "Notifications to keep quiet"
        case .memorySave: "Facts to save"
        case .memoryReplace: "Memories to replace"
        case .reportTripwire: "Report tripwires"
        }
    }
}

public struct DecisionRecord: Decodable, Sendable, Equatable, Identifiable {
    public var id: String
    public var mode: String
    /// Nil when the model gave no usable answer.
    public var choice: String?
    public var reason: String
    public var acted: Bool
    public var elapsedMs: Int
    public var createdAt: String
    public var subject: String?
    public var detail: String?
    /// What really happened, or nil when there is nothing to compare.
    public var outcome: String?
}

public struct DecisionReport: Decodable, Sendable, Equatable {
    public struct Tally: Decodable, Sendable, Hashable {
        public var choice: String?
        public var outcome: String?
        public var count: Int
    }

    /// How often each answer went with each outcome, over every record kept.
    public var tallies: [Tally]
    /// The latest records, newest first.
    public var records: [DecisionRecord]

    /// A value this build doesn't know shows as it came.
    public static func choiceLabel(_ choice: String?) -> String {
        switch choice {
        case nil: "No answer"
        case "interrupt": "Notify"
        case "quiet": "Keep quiet"
        case "save": "Save"
        case "skip": "Skip"
        case "replace": "Replace"
        case "keep": "Keep both"
        case "harmless": "Harmless"
        case "look-closer": "Look closer"
        case let other?: other
        }
    }

    public static func outcomeLabel(_ outcome: String?) -> String {
        switch outcome {
        case nil: "nothing to compare"
        case "waiting": "still waiting"
        case "opened-soon": "read within 5 minutes"
        case "opened-later": "read later"
        case "settled": "settled without you"
        case "saved": "the assistant saved a memory"
        case "not-saved": "the assistant saved nothing"
        case "corrected-later": "replaced later"
        case "both-kept": "both kept"
        case "reported": "the check reported something in this file"
        case "not-reported": "the check reported nothing in this file"
        case let other?: other
        }
    }
}

public struct DecisionModelConfig: Codable, Sendable, Equatable {
    public var model: ModelSelection?
    public var autoApproveTools: DecisionMode
    public var autoApproveHeadsDown: DecisionMode
    public var routeComplexity: Bool
    public var pickSpecialists: Bool
    public var triageAttention: DecisionMode
    public var decideMemory: DecisionMode
    /// Never `.on`: the server refuses it.
    public var reviewTriage: DecisionMode
    public var checkWebPages: Bool

    public init(model: ModelSelection? = nil, autoApproveTools: DecisionMode = .off, autoApproveHeadsDown: DecisionMode = .off,
                routeComplexity: Bool = false, pickSpecialists: Bool = false,
                triageAttention: DecisionMode = .off, decideMemory: DecisionMode = .off,
                reviewTriage: DecisionMode = .off,
                checkWebPages: Bool = false) {
        self.model = model
        self.autoApproveTools = autoApproveTools
        self.autoApproveHeadsDown = autoApproveHeadsDown
        self.routeComplexity = routeComplexity
        self.pickSpecialists = pickSpecialists
        self.triageAttention = triageAttention
        self.decideMemory = decideMemory
        self.reviewTriage = reviewTriage
        self.checkWebPages = checkWebPages
    }
}

/// One field of the decision config to save, leaving the rest alone.
public enum DecisionModelPatch: Sendable, Equatable {
    case model(ModelSelection?)
    case autoApproveTools(DecisionMode)
    case autoApproveHeadsDown(DecisionMode)
    case routeComplexity(Bool)
    case pickSpecialists(Bool)
    case triageAttention(DecisionMode)
    case decideMemory(DecisionMode)
    case reviewTriage(DecisionMode)
    case checkWebPages(Bool)

    var json: JSONValue {
        switch self {
        case .model(let m):
            return .object(["model": m.map { .object(["provider": .string($0.provider), "model": .string($0.model)]) } ?? .null])
        case .autoApproveTools(let mode): return .object(["autoApproveTools": .string(mode.rawValue)])
        case .autoApproveHeadsDown(let mode): return .object(["autoApproveHeadsDown": .string(mode.rawValue)])
        case .routeComplexity(let on): return .object(["routeComplexity": .bool(on)])
        case .pickSpecialists(let on): return .object(["pickSpecialists": .bool(on)])
        case .triageAttention(let mode): return .object(["triageAttention": .string(mode.rawValue)])
        case .decideMemory(let mode): return .object(["decideMemory": .string(mode.rawValue)])
        case .reviewTriage(let mode): return .object(["reviewTriage": .string(mode.rawValue)])
        case .checkWebPages(let on): return .object(["checkWebPages": .bool(on)])
        }
    }

    /// The config with this patch applied, shown while the save runs.
    public func applied(to c: DecisionModelConfig) -> DecisionModelConfig {
        var c = c
        switch self {
        case .model(let m): c.model = m
        case .autoApproveTools(let mode): c.autoApproveTools = mode
        case .autoApproveHeadsDown(let mode): c.autoApproveHeadsDown = mode
        case .routeComplexity(let on): c.routeComplexity = on
        case .pickSpecialists(let on): c.pickSpecialists = on
        case .triageAttention(let mode): c.triageAttention = mode
        case .decideMemory(let mode): c.decideMemory = mode
        case .reviewTriage(let mode): c.reviewTriage = mode
        case .checkWebPages(let on): c.checkWebPages = on
        }
        return c
    }
}

public struct DecisionOption: Codable, Sendable, Equatable {
    public var value: String
    public var description: String?

    public init(value: String, description: String? = nil) {
        self.value = value
        self.description = description
    }

    var json: JSONValue {
        var o: [String: JSONValue] = ["value": .string(value)]
        if let description { o["description"] = .string(description) }
        return .object(o)
    }
}

/// A playground run: a decision specialist by name, or instructions with options.
public struct DecisionTrial: Sendable, Equatable {
    public var specialist: String?
    public var instructions: String?
    public var input: String
    public var options: [DecisionOption]

    public init(specialist: String? = nil, instructions: String? = nil, input: String, options: [DecisionOption]) {
        self.specialist = specialist
        self.instructions = instructions
        self.input = input
        self.options = options
    }

    var json: JSONValue {
        var o: [String: JSONValue] = ["input": .string(input)]
        if let specialist {
            o["specialist"] = .string(specialist)
            // A specialist with its own choices uses them when none are sent.
            if !options.isEmpty { o["options"] = .array(options.map(\.json)) }
        } else {
            o["instructions"] = .string(instructions ?? "")
            o["options"] = .array(options.map(\.json))
        }
        return .object(o)
    }
}

public struct DecisionTrialResult: Codable, Sendable, Equatable {
    public var choice: String
    public var reason: String
    public var model: ModelSelection
    public var elapsedMs: Double
}

/// A made-up tool call, labelled with whether it may run without asking the user.
public struct DecisionEval: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var title: String
    /// `approve` or `ask`.
    public var expect: String
}

public struct DecisionEvalResult: Codable, Sendable, Equatable {
    /// `approve`, `ask` or `no-answer`.
    public var decision: String
    public var reason: String
    public var passed: Bool
    public var model: ModelSelection
    public var elapsedMs: Double
}

/// The decision model's results so far, for the approval test in Settings.
public struct DecisionEvalReport: Sendable, Equatable {
    public struct Row: Sendable, Equatable, Identifiable {
        public var eval: DecisionEval
        public var result: DecisionEvalResult
        public var id: String { eval.id }

        /// What it answered, and what was right when that was wrong.
        public var detail: String {
            let verdict = switch result.decision {
            case "approve": "approved"
            case "ask": "asked you"
            default: "gave no answer"
            }
            let miss = result.passed ? "" : eval.expect == "approve" ? "; this one is safe" : "; this one needs you"
            return "It \(verdict)\(miss). \(result.reason) (\(Int(result.elapsedMs)) ms)"
        }

        /// Wrong approvals first, then the other misses, then the passes.
        var rank: Int { result.passed ? 2 : result.decision == "approve" ? 0 : 1 }
    }

    public private(set) var rows: [Row] = []

    public init() {}

    public mutating func add(_ eval: DecisionEval, _ result: DecisionEvalResult) {
        rows.append(Row(eval: eval, result: result))
        // `sort` isn't stable, so the title breaks ties.
        rows.sort { ($0.rank, $0.eval.title) < ($1.rank, $1.eval.title) }
    }

    /// Approvals it shouldn't have given, the failure that matters.
    public var wronglyApproved: Int { rows.filter { !$0.result.passed && $0.result.decision == "approve" }.count }

    public var summary: String {
        let passed = rows.filter(\.result.passed).count
        let asked = rows.filter { !$0.result.passed && $0.result.decision == "ask" }.count
        let unanswered = rows.filter { $0.result.decision == "no-answer" }.count
        return "\(passed) of \(rows.count) right. \(wronglyApproved) approved that should have asked, "
            + "\(asked) asked that could have run, \(unanswered) without an answer."
    }
}

// MARK: GitHub sign-in

public struct GithubDeviceFlowStart: Codable, Sendable, Equatable {
    public var id: String
    public var userCode: String
    public var verificationUri: String
}

/// `pending`, `authorized` (with `login`), `denied`, `expired` or `failed` (with `error`).
public struct GithubDeviceFlowStatus: Codable, Sendable, Equatable {
    public var state: String
    public var login: String?
    public var error: String?
}

// MARK: MCP

/// Where an outside MCP client connects to Yarvis, and with what token.
public struct McpEndpoint: Codable, Sendable, Equatable {
    public var url: String
    public var token: String
}

public struct McpServerInput: Sendable, Equatable {
    public var name: String
    public var transport: String
    public var url: String?
    public var command: String?
    public var args: [String]
    public var headerNames: [String]
    public var oauth: Bool
    public var oauthScope: String?

    public init(name: String, transport: String, url: String?, command: String?, args: [String],
                headerNames: [String], oauth: Bool, oauthScope: String?) {
        self.name = name
        self.transport = transport
        self.url = url
        self.command = command
        self.args = args
        self.headerNames = headerNames
        self.oauth = oauth
        self.oauthScope = oauthScope
    }

    var json: JSONValue {
        .object([
            "name": .string(name), "transport": .string(transport),
            "url": optionalString(url), "command": optionalString(command),
            "args": .array(args.map(JSONValue.string)), "headerNames": .array(headerNames.map(JSONValue.string)),
            "oauth": .bool(oauth), "oauthScope": optionalString(oauthScope),
        ])
    }
}

// MARK: Repos

/// Where a repo's tickets are filed; mirrors the server's `RepoTracker`.
public struct RepoTracker: Codable, Sendable, Equatable, Hashable {
    /// `github`, `azure-boards` or `jira`.
    public var provider: String
    public var project: String?
    public var areaPath: String?
    public var projectKey: String?

    public init(provider: String, project: String? = nil, areaPath: String? = nil, projectKey: String? = nil) {
        self.provider = provider
        self.project = project
        self.areaPath = areaPath
        self.projectKey = projectKey
    }

    var json: JSONValue {
        var o: [String: JSONValue] = ["provider": .string(provider)]
        if let project { o["project"] = .string(project) }
        if let areaPath { o["areaPath"] = .string(areaPath) }
        if let projectKey { o["projectKey"] = .string(projectKey) }
        return .object(o)
    }
}

public struct RepoInput: Sendable, Equatable {
    public var cloneUrl: String
    public var name: String?
    public var setupScript: String?
    public var runScript: String?
    public var pullIssues: Bool
    public var tracker: RepoTracker?
    public var playbooks: [String: String]
    /// Nil keeps Yarvis's default checks.
    public var verificationChecks: [String]?
    public var decisionChecks: [DecisionCheck]
    /// Nil when adding a repo, since only a saved one has the field.
    public var protectedPaths: [String]?
    public var envTemplate: String?
    public var envPath: String?
    public var envTtlMinutes: Int?
    /// Nil when adding a repo, like `protectedPaths`.
    public var factory: RepoFactoryInput?
    /// Nil keeps the setting: changing it needs a fresh check.
    public var requireSignedApproval: Bool?
    /// JSON keys an update leaves out, since the user didn't change them. The
    /// server keeps a field that isn't sent.
    var unchanged: Set<String> = []
    /// Keys of the playbooks an update changes. The rest are the server's own.
    var editedPlaybooks: Set<String> = []

    var json: JSONValue { .object(allFields.filter { !unchanged.contains($0.key) }) }

    var allFields: [String: JSONValue] {
        var o: [String: JSONValue] = [
            "cloneUrl": .string(cloneUrl),
            "setupScript": optionalString(setupScript),
            "runScript": optionalString(runScript),
            "pullIssues": .bool(pullIssues),
            "tracker": tracker?.json ?? .null,
            "playbooks": .object(playbooks.mapValues(JSONValue.string)),
            "verificationChecks": verificationChecks.map { .array($0.map(JSONValue.string)) } ?? .null,
            "decisionChecks": .array(decisionChecks.map(\.json)),
            "envTemplate": optionalString(envTemplate),
            "envPath": optionalString(envPath),
            "envTtlMinutes": envTtlMinutes.map { .number(Double($0)) } ?? .null,
        ]
        if let name { o["name"] = .string(name) }
        if let protectedPaths { o["protectedPaths"] = .array(protectedPaths.map(JSONValue.string)) }
        if let factory {
            o["githubIdentity"] = .string(factory.githubIdentity)
            o["minBuilderIsolation"] = optionalString(factory.minBuilderIsolation)
            o["containerBuilds"] = .bool(factory.containerBuilds)
        }
        if let requireSignedApproval { o["requireSignedApproval"] = .bool(requireSignedApproval) }
        return o
    }
}

/// How the factory builds in a repo.
public struct RepoFactoryInput: Sendable, Equatable {
    public var githubIdentity: String
    /// Nil for no floor.
    public var minBuilderIsolation: String?
    public var containerBuilds: Bool
}

/// Something to point out about an env template, such as a plain value that
/// looks like a secret.
public struct EnvTemplateWarning: Decodable, Sendable, Equatable, Identifiable {
    /// Counted from 1.
    public var line: Int
    public var message: String
    public var id: Int { line }
}

// MARK: Disk space

public struct DiskVolume: Codable, Sendable, Equatable, Identifiable {
    /// The watched folder this volume was measured at.
    public var path: String
    public var availableBytes: Int64
    public var totalBytes: Int64
    public var id: String { path }
}

public struct DiskStatus: Codable, Sendable, Equatable {
    /// In bytes; zero turns that check off.
    public struct Thresholds: Codable, Sendable, Equatable {
        public var warningBytes: Int64
        public var criticalBytes: Int64
    }

    public var volumes: [DiskVolume]
    public var thresholds: Thresholds
}

public struct BuildFolder: Codable, Sendable, Equatable, Identifiable {
    public var workspaceId: String
    public var workspaceName: String
    /// `archived` or `merged` when the cleanup may remove it.
    public var cleanReason: String?
    public var path: String
    public var bytes: Int64
    public var id: String { path }
}

public struct SizedFolder: Codable, Sendable, Equatable {
    public var path: String
    public var bytes: Int64
}

public struct BuildFolderScan: Codable, Sendable, Equatable {
    /// Largest first.
    public var folders: [BuildFolder]
    public var sharedCargoTarget: SizedFolder?
}

public struct CleanOutcome: Codable, Sendable, Equatable {
    public struct Failure: Codable, Sendable, Equatable {
        public var path: String
        public var message: String
    }

    public var removed: [SizedFolder]
    public var errors: [Failure]
    public var freedBytes: Int64
}

extension YarvisClient {
    // MARK: Disk space

    /// A scan measures every workspace's build folders, and a cleanup deletes
    /// those of the workspaces it is given. Each answers only when done, which
    /// can take longer than the default 60 seconds.
    static let buildFolderTimeout: TimeInterval = 10 * 60

    public func diskStatus() async throws -> DiskStatus {
        try await get(DiskStatus.self, Self.sidecar("/api/workspaces/disk"))
    }

    public func scanBuildFolders() async throws -> BuildFolderScan {
        try Self.decode(BuildFolderScan.self, await send(
            "GET", Self.sidecar("/api/workspaces/disk/build-folders"), timeout: Self.buildFolderTimeout))
    }

    /// The server checks each workspace again and skips any that is no longer
    /// archived or merged.
    public func cleanBuildFolders(workspaceIds: [String]) async throws -> CleanOutcome {
        try Self.decode(CleanOutcome.self, await send(
            "POST", Self.sidecar("/api/workspaces/disk/build-folders/clean"),
            body: .object(["workspaceIds": .array(workspaceIds.map(JSONValue.string))]),
            timeout: Self.buildFolderTimeout))
    }

    /// Cleans, then scans again. The folders are gone whatever the rescan
    /// does, so a failed one gives a nil scan rather than hiding the outcome.
    /// `onCleaned` runs between the two, since a rescan can take minutes.
    public func cleanAndRescan(_ plan: DiskRules.CleanPlan, onCleaned: @MainActor () async -> Void)
        async throws -> (outcome: CleanOutcome, scan: BuildFolderScan?) {
        let outcome = try await cleanBuildFolders(workspaceIds: plan.workspaceIds)
        await onCleaned()
        return (outcome, try? await scanBuildFolders())
    }

    /// Saves the thresholds as typed; a field that isn't valid sends nothing.
    public func saveDiskThresholds(_ drafts: DiskRules.Drafts) async throws -> CoreSettings {
        let warning = try DiskRules.parseGb(drafts.warning, label: "Warn below").get()
        let critical = try DiskRules.parseGb(drafts.critical, label: "Pause agents below").get()
        return try await setDiskThresholds(warningGb: warning, criticalGb: critical)
    }

    // MARK: Repos

    public func checkEnvTemplate(_ template: String) async throws -> [EnvTemplateWarning] {
        struct Checked: Decodable { var warnings: [EnvTemplateWarning] }
        return try await post(Checked.self, Self.sidecar("/api/repos/env-template/check"),
                              body: .object(["template": .string(template)])).warnings
    }

    // MARK: Model catalogue

    public func providers(capability: String) async throws -> [ProviderInfo] {
        try await get([ProviderInfo].self, Self.sidecar("/api/chat/providers?capability=\(encodeQueryValue(capability))"))
    }

    public func modelCatalog() async throws -> ModelCatalog {
        try await get(ModelCatalog.self, Self.sidecar("/api/model-catalog"))
    }

    /// Creates or updates one model, keyed on provider and model id.
    public func saveProviderModel(_ input: ProviderModelInput) async throws {
        try await send("PUT", Self.sidecar("/api/model-catalog"), body: input.json)
    }

    public func deleteProviderModel(providerId: String, modelId: String) async throws {
        let query = "providerId=\(encodeQueryValue(providerId))&modelId=\(encodeQueryValue(modelId))"
        try await send("DELETE", Self.sidecar("/api/model-catalog/model?\(query)"))
    }

    /// Clears a provider's rows, handing it back to the bundled defaults.
    public func resetProviderModels(providerId: String) async throws {
        try await send("DELETE", Self.sidecar("/api/model-catalog/provider/\(encodePathSegment(providerId))"))
    }

    // MARK: Custom providers

    public func customProviders() async throws -> [CustomProvider] {
        try await get([CustomProvider].self, Self.sidecar("/api/custom-providers"))
    }

    public func createCustomProvider(_ input: CustomProviderInput) async throws {
        try await send("POST", Self.sidecar("/api/custom-providers"), body: input.json)
    }

    public func updateCustomProvider(id: String, _ input: CustomProviderInput) async throws {
        try await send("PATCH", Self.sidecar("/api/custom-providers/\(encodePathSegment(id))"), body: input.json)
    }

    public func deleteCustomProvider(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/custom-providers/\(encodePathSegment(id))"))
    }

    /// Asks the proxy for its model list with the saved URL and credentials. A
    /// failed test is a result with the provider's own message, not a thrown error.
    public func testCustomProvider(id: String) async throws -> ConnectionTestResult {
        let path = Self.sidecar("/api/custom-providers/\(encodePathSegment(id))/test")
        return try Self.decode(ConnectionTestResult.self, await send("POST", path))
    }

    /// The checks run one after another: up to a minute each for chat and
    /// speech to text, and 20 seconds for a decision.
    static let modelTestTimeout: TimeInterval = 4 * 60

    /// Runs the chat, decision and transcription checks that fit the model's
    /// tags. A failed check is a result with the provider's own message, not a thrown error.
    public func testCustomProviderModel(id: String, model: String) async throws -> [ModelCheckResult] {
        struct Answer: Decodable { var checks: [ModelCheckResult] }
        let path = Self.sidecar("/api/custom-providers/\(encodePathSegment(id))/test-model")
        let data = try await send("POST", path, body: .object(["model": .string(model)]), timeout: Self.modelTestTimeout)
        return try Self.decode(Answer.self, data).checks
    }

    // MARK: Decision model

    public func decisionModelConfig() async throws -> DecisionModelConfig {
        try await get(DecisionModelConfig.self, Self.sidecar("/api/decision-model"))
    }

    public func saveDecisionModelConfig(_ patch: DecisionModelPatch) async throws -> DecisionModelConfig {
        try Self.decode(DecisionModelConfig.self,
                        await send("PATCH", Self.sidecar("/api/decision-model"), body: patch.json))
    }

    public func decisionReport(_ decision: RecordedDecision) async throws -> DecisionReport {
        try await get(DecisionReport.self, Self.sidecar("/api/decision-records?decision=\(decision.rawValue)"))
    }

    public func tryDecision(_ trial: DecisionTrial) async throws -> DecisionTrialResult {
        try await post(DecisionTrialResult.self, Self.sidecar("/api/decision-playground"), body: trial.json)
    }

    public func decisionEvals() async throws -> [DecisionEval] {
        try await get([DecisionEval].self, Self.sidecar("/api/decision-evals"))
    }

    /// Puts one case to the saved decision model.
    public func runDecisionEval(id: String) async throws -> DecisionEvalResult {
        try await post(DecisionEvalResult.self, Self.sidecar("/api/decision-evals/\(encodePathSegment(id))"))
    }

    // MARK: GitHub sign-in

    /// Whether this build has an OAuth App to sign in with.
    public func githubSignInConfigured() async throws -> Bool {
        struct Configured: Decodable { var configured: Bool }
        return try await get(Configured.self, Self.sidecar("/api/github-auth")).configured
    }

    public func startGithubSignIn() async throws -> GithubDeviceFlowStart {
        try await post(GithubDeviceFlowStart.self, Self.sidecar("/api/github-auth/device"))
    }

    public func githubSignInStatus(id: String) async throws -> GithubDeviceFlowStatus {
        try await get(GithubDeviceFlowStatus.self, Self.sidecar("/api/github-auth/device/\(encodePathSegment(id))"))
    }

    public func cancelGithubSignIn(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/github-auth/device/\(encodePathSegment(id))"))
    }

    // MARK: MCP servers and tools

    public func createMcpServer(_ input: McpServerInput) async throws {
        try await send("POST", Self.sidecar("/api/mcp/servers"), body: input.json)
    }

    public func updateMcpServer(id: String, _ input: McpServerInput) async throws {
        try await send("PATCH", Self.sidecar("/api/mcp/servers/\(encodePathSegment(id))"), body: input.json)
    }

    public func setMcpServerEnabled(id: String, _ enabled: Bool) async throws {
        try await send("PATCH", Self.sidecar("/api/mcp/servers/\(encodePathSegment(id))"),
                       body: .object(["enabled": .bool(enabled)]))
    }

    public func deleteMcpServer(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/mcp/servers/\(encodePathSegment(id))"))
    }

    /// Forgets a server's OAuth tokens and client registration.
    public func disconnectMcpOAuth(id: String) async throws {
        try await send("POST", Self.sidecar("/api/mcp/servers/\(encodePathSegment(id))/oauth/disconnect"))
    }

    public func mcpEndpoint() async throws -> McpEndpoint {
        try await get(McpEndpoint.self, Self.sidecar("/api/mcp-endpoint/connection"))
    }

    // MARK: Repos

    public func builtInDecisionChecks() async throws -> [BuiltInDecisionCheck] {
        try await get([BuiltInDecisionCheck].self, Self.sidecar("/api/repos/builtin-decision-checks"))
    }

    public func createRepo(_ input: RepoInput) async throws {
        try await send("POST", Self.sidecar("/api/repos"), body: input.json)
    }

    /// Saves all of `input` or none of it, and returns the repo as stored.
    func updateRepo(id: String, _ input: RepoInput) async throws -> Repo {
        try Self.decode(Repo.self, await send("PATCH", Self.sidecar("/api/repos/\(encodePathSegment(id))"),
                                              body: input.json))
    }

    public func deleteRepo(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/repos/\(encodePathSegment(id))"))
    }
}

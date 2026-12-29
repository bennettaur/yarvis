import Foundation

/// The search behind the PR page's "Needs review" list, and how far back
/// "Reviewing" looks.
public struct GhPrConfig: Codable, Sendable, Equatable {
    public var reviewQuery: String
    public var reviewingLookbackDays: Int

    public init(reviewQuery: String, reviewingLookbackDays: Int) {
        self.reviewQuery = reviewQuery
        self.reviewingLookbackDays = reviewingLookbackDays
    }
}

/// The part of review prep's settings the page can change.
public struct ReviewPrepConfig: Codable, Sendable, Equatable {
    /// How many PRs may be prepared or being prepared at once.
    public var maxReady: Int

    public init(maxReady: Int) {
        self.maxReady = maxReady
    }
}

/// The settings page's rules for the PR review tab, matching the web's
/// `PrReviewSection`, `PrModelSection`, `ReviewPrepSection` and `MutationTestingSection`.
public enum PrSettingsRules {
    public struct Preset: Sendable, Equatable {
        public var label: String
        public var query: String
        public var hint: String
    }

    public static let searchDocs =
        "https://docs.github.com/en/search-github/searching-on-github/searching-issues-and-pull-requests"

    public static let presets: [Preset] = [
        Preset(label: "Requested of me", query: "is:open is:pr review-requested:@me",
               hint: "Review requested from you directly or via one of your teams"),
        Preset(label: "Requested of me, no drafts", query: "is:open is:pr review-requested:@me -is:draft",
               hint: "Same, minus PRs the author hasn't published yet"),
        Preset(label: "Requested of me, not yet reviewed",
               query: "is:open is:pr review-requested:@me -reviewed-by:@me -is:draft",
               hint: "Drops PRs you've already left a review on"),
    ]

    // MARK: Mutation testing

    public enum MutationNumber: String, CaseIterable, Sendable {
        case planningBudgetUsd, explanationBudgetUsd, maxMutants, testTimeoutCapSeconds

        public var label: String {
            switch self {
            case .planningBudgetUsd: return "Planning budget (USD)"
            case .explanationBudgetUsd: return "Explanation budget (USD)"
            case .maxMutants: return "Most mutants per run"
            case .testTimeoutCapSeconds: return "Longest test run (seconds)"
            }
        }

        /// The server's limits. The budgets
        /// have no upper limit because nothing stops a pass that goes over them.
        public var limits: (min: Double, max: Double?) {
            switch self {
            case .planningBudgetUsd: return (0.1, nil)
            case .explanationBudgetUsd: return (0.05, nil)
            case .maxMutants: return (1, 30)
            case .testTimeoutCapSeconds: return (30, 3600)
            }
        }

        /// A budget can also be 0, for none.
        public var isBudget: Bool { self == .planningBudgetUsd || self == .explanationBudgetUsd }

        public var integer: Bool { self == .maxMutants || self == .testTimeoutCapSeconds }

        public func value(in config: MutationTestingConfig) -> Double {
            switch self {
            case .planningBudgetUsd: return config.planningBudgetUsd
            case .explanationBudgetUsd: return config.explanationBudgetUsd
            case .maxMutants: return Double(config.maxMutants)
            case .testTimeoutCapSeconds: return Double(config.testTimeoutCapSeconds)
            }
        }
    }

    public static let mutationModelAliases = ["haiku", "sonnet", "opus"]

    /// The model choices, with a saved model that isn't an alias kept on the list.
    public static func mutationModels(current: String?) -> [String] {
        guard let current, !mutationModelAliases.contains(current) else { return mutationModelAliases }
        return mutationModelAliases + [current]
    }

    /// What a typed number commits to: nil when it equals the saved value,
    /// `.failure` with the web's message when it's out of range.
    public static func commit(_ raw: String, _ field: MutationNumber,
                              saved: MutationTestingConfig) -> Result<Double, NumberProblem>? {
        let typed = raw.trimmingCharacters(in: .whitespaces)
        let value = field.isBudget && typed.isEmpty ? 0 : Double(typed)
        if value == field.value(in: saved) { return nil }
        if field.isBudget, value == 0 { return .success(0) }
        let (min, max) = field.limits
        guard let value, value.isFinite, value >= min, max.map({ value <= $0 }) ?? true,
              !field.integer || value.rounded() == value else {
            return .failure(NumberProblem(message: max.map { "\(field.label) must be from \(format(min)) to \(format($0))." }
                ?? "\(field.label) must be at least \(format(min))."))
        }
        return .success(value)
    }

    public struct NumberProblem: Error, Equatable {
        public var message: String
    }

    /// A number as JavaScript's `String()` prints it: `1`, not `1.0`.
    public static func format(_ n: Double) -> String {
        n.rounded() == n && abs(n) < 1e15 ? String(Int(n)) : String(n)
    }

    /// A saved budget as its field shows it: 0 is no budget, an empty field.
    public static func budgetText(_ budget: Double) -> String {
        budget == 0 ? "" : format(budget)
    }

    public static func text(_ field: MutationNumber, in config: MutationTestingConfig) -> String {
        let value = field.value(in: config)
        return field.isBudget ? budgetText(value) : format(value)
    }

    // MARK: Review prep

    public static let maxReadyLabel = "PRs ready at once"
    /// The server's limit, `MAX_READY` in `review_prep/config.rs`.
    public static let maxReadyLimit = 50

    /// The number a typed value commits to; nil leaves it as saved.
    public static func commitMaxReady(_ raw: String, saved: Int) -> Result<Int, NumberProblem>? {
        guard let value = Int(raw.trimmingCharacters(in: .whitespaces)), (1...maxReadyLimit).contains(value) else {
            return .failure(NumberProblem(message: "\(maxReadyLabel) must be a whole number from 1 to \(maxReadyLimit)."))
        }
        return value == saved ? nil : .success(value)
    }

    // MARK: Review models

    public static let featureLabels: [(feature: String, label: String, hint: String)] = [
        ("guide", "Guided review", "Reads the whole change and plans the walkthrough."),
        ("ask", "Line questions", "Answers a question about the lines you selected."),
    ]

    /// Mirrors `VERIFICATION_BUDGET_MIN_USD` in `server/crates/yarvis-server/src/features/pr/models.rs`.
    public static let verificationBudgetMinUsd = 0.25

    public static let verificationModels = ["sonnet", "opus", "haiku"]
    public static let verificationEfforts = ["low", "medium", "high", "xhigh", "max"]

    public static func verificationModelLabel(_ model: String) -> String {
        switch model {
        case "sonnet": return "Claude Sonnet"
        case "opus": return "Claude Opus"
        case "haiku": return "Claude Haiku"
        default: return model
        }
    }

    public static func tierName(_ tier: String) -> String {
        switch tier {
        case "opus": return "Opus"
        case "sonnet": return "Sonnet"
        case "haiku": return "Haiku"
        default: return tier
        }
    }

    public static func tierHint(_ tier: String) -> String {
        switch tier {
        case "opus": return "the hardest checks (risk, malicious intent)"
        case "sonnet": return "most checks"
        case "haiku": return "the lightest checks (comments, observability)"
        default: return ""
        }
    }

    /// The budget a typed value commits to, 0 (or nothing) being none; nil leaves it as saved.
    public static func commitBudget(_ raw: String, saved: Double) -> Result<Double, NumberProblem>? {
        let typed = raw.trimmingCharacters(in: .whitespaces)
        guard let budget = typed.isEmpty ? 0 : Double(typed), budget.isFinite,
              budget == 0 || budget >= verificationBudgetMinUsd else {
            return .failure(NumberProblem(message: "The budget must be at least $\(format(verificationBudgetMinUsd))."))
        }
        return budget == saved ? nil : .success(budget)
    }

    /// Mirrors `valid_harness_model` in `server/crates/yarvis-server/src/features/pr/models.rs`.
    nonisolated(unsafe) private static let harnessModelPattern =
        /^[A-Za-z0-9][\w.-]*\/[^\s#]+(#[\w.-]+)?$/

    /// Whether `model` is a `provider/model` the harness takes: Pi has no `#variant`.
    public static func modelFitsHarness(kind: String, _ model: String) -> Bool {
        model.wholeMatch(of: harnessModelPattern) != nil && (kind != "pi" || !model.contains("#"))
    }

    /// The CLI's display name for a harness kind that takes a model per tier, or nil.
    public static func tierCliName(_ kind: String?) -> String? {
        switch kind {
        case "opencode": return "OpenCode"
        case "pi": return "Pi"
        default: return nil
        }
    }
}

/// A model and effort for one verification check; nil means its default.
/// A change to the verification run settings: only the fields set are sent.
public struct VerificationRunConfigPatch: Sendable, Equatable {
    /// 0 clears it.
    public var maxBudgetUsd: Double?
    public var sections: [String: RunChoice]?
    /// `.some(nil)` goes back to the built-in agent.
    public var harness: String??
    /// A nil tier map clears that harness's.
    public var harnessModels: [String: [String: String]?]?
    public var secondOpinionEnabled: Bool?
    /// `.some(nil)` goes back to the checks' harness.
    public var secondOpinionHarness: String??
    public var startOnLink: Bool?

    public init(maxBudgetUsd: Double? = nil, sections: [String: RunChoice]? = nil, harness: String?? = nil,
                harnessModels: [String: [String: String]?]? = nil, secondOpinionEnabled: Bool? = nil,
                secondOpinionHarness: String?? = nil, startOnLink: Bool? = nil) {
        self.maxBudgetUsd = maxBudgetUsd
        self.sections = sections
        self.harness = harness
        self.harnessModels = harnessModels
        self.secondOpinionEnabled = secondOpinionEnabled
        self.secondOpinionHarness = secondOpinionHarness
        self.startOnLink = startOnLink
    }

    /// `config` with this change made, to show before the save returns, so a
    /// second change made meanwhile builds on it rather than undoing it.
    public func applied(to config: VerificationRunConfig) -> VerificationRunConfig {
        var next = config
        if let maxBudgetUsd { next.maxBudgetUsd = maxBudgetUsd }
        if let sections { next.sections = (config.sections ?? [:]).merging(sections) { _, new in new } }
        if let harness { next.harness = harness }
        if let harnessModels {
            var models = config.harnessModels ?? [:]
            for (id, tiers) in harnessModels { models[id] = tiers }
            next.harnessModels = models
        }
        if let secondOpinionEnabled { next.secondOpinion?.enabled = secondOpinionEnabled }
        if let secondOpinionHarness { next.secondOpinion?.harness = secondOpinionHarness }
        if let startOnLink { next.startOnLink = startOnLink }
        return next
    }
}

public struct RunChoice: Codable, Sendable, Equatable, Hashable {
    public var model: String?
    public var effort: String?

    public init(model: String? = nil, effort: String? = nil) {
        self.model = model
        self.effort = effort
    }

    var json: JSONValue {
        var o: [String: JSONValue] = [:]
        if let model { o["model"] = .string(model) }
        if let effort { o["effort"] = .string(effort) }
        return .object(o)
    }
}

extension YarvisClient {
    // MARK: PR search

    public func ghPrConfig() async throws -> GhPrConfig {
        try await get(GhPrConfig.self, Self.sidecar("/api/github/config"))
    }

    public func saveGhPrConfig(_ config: GhPrConfig) async throws -> GhPrConfig {
        try Self.decode(GhPrConfig.self, await send("PUT", Self.sidecar("/api/github/config"), body: .object([
            "reviewQuery": .string(config.reviewQuery),
            "reviewingLookbackDays": .number(Double(config.reviewingLookbackDays)),
        ])))
    }

    // MARK: Review models

    /// Keyed by feature (`guide`, `ask`); nil uses the default chat model.
    public func prModelConfig() async throws -> [String: ModelSelection?] {
        try await get([String: ModelSelection?].self, Self.sidecar("/api/pr-models"))
    }

    public func savePrModel(feature: String, _ selection: ModelSelection?) async throws -> [String: ModelSelection?] {
        try Self.decode([String: ModelSelection?].self, await send(
            "PATCH", Self.sidecar("/api/pr-models"), body: .object([feature: selection.json])))
    }

    /// Saves only the fields given. `harness: .some(nil)` goes back to the
    /// built-in agent; a nil tier map in `harnessModels` clears that harness's.
    public func saveVerificationRunConfig(maxBudgetUsd: Double? = nil, sections: [String: RunChoice]? = nil,
                                          harness: String?? = nil,
                                          harnessModels: [String: [String: String]?]? = nil)
        async throws -> VerificationRunConfig {
        try await saveVerificationRunConfig(VerificationRunConfigPatch(
            maxBudgetUsd: maxBudgetUsd, sections: sections, harness: harness, harnessModels: harnessModels))
    }

    public func saveVerificationRunConfig(_ patch: VerificationRunConfigPatch) async throws -> VerificationRunConfig {
        var body: [String: JSONValue] = [:]
        if let maxBudgetUsd = patch.maxBudgetUsd { body["maxBudgetUsd"] = .number(maxBudgetUsd) }
        if let sections = patch.sections { body["sections"] = .object(sections.mapValues(\.json)) }
        if let harness = patch.harness { body["harness"] = harness.map(JSONValue.string) ?? .null }
        if let harnessModels = patch.harnessModels {
            body["harnessModels"] = .object(harnessModels.mapValues { tiers in
                tiers.map { .object($0.mapValues(JSONValue.string)) } ?? .null
            })
        }
        var second: [String: JSONValue] = [:]
        if let enabled = patch.secondOpinionEnabled { second["enabled"] = .bool(enabled) }
        if let harness = patch.secondOpinionHarness { second["harness"] = harness.map(JSONValue.string) ?? .null }
        if !second.isEmpty { body["secondOpinion"] = .object(second) }
        if let startOnLink = patch.startOnLink { body["startOnLink"] = .bool(startOnLink) }
        return try Self.decode(VerificationRunConfig.self, await send(
            "PATCH", Self.sidecar("/api/pr-models/verification"), body: .object(body)))
    }

    public func saveRereviewRunConfig(model: String? = nil, maxBudgetUsd: Double? = nil,
                                      autoStart: Bool? = nil) async throws -> RereviewRunConfig {
        var body: [String: JSONValue] = [:]
        if let model { body["model"] = .string(model) }
        if let maxBudgetUsd { body["maxBudgetUsd"] = .number(maxBudgetUsd) }
        if let autoStart { body["autoStart"] = .bool(autoStart) }
        return try Self.decode(RereviewRunConfig.self, await send(
            "PATCH", Self.sidecar("/api/pr-models/rereview"), body: .object(body)))
    }

    // MARK: Review prep

    public func reviewPrepConfig() async throws -> ReviewPrepConfig {
        try await get(ReviewPrepConfig.self, Self.sidecar("/api/review-prep/config"))
    }

    public func saveReviewPrepConfig(_ config: ReviewPrepConfig) async throws -> ReviewPrepConfig {
        try Self.decode(ReviewPrepConfig.self, await send(
            "PATCH", Self.sidecar("/api/review-prep/config"),
            body: .object(["maxReady": .number(Double(config.maxReady))])))
    }

    // MARK: Mutation testing

    public func saveMutationTestingConfig(_ patch: [String: JSONValue]) async throws -> MutationTestingConfig {
        try Self.decode(MutationTestingConfig.self, await send(
            "PATCH", Self.sidecar("/api/mutation-testing-config"), body: .object(patch)))
    }
}

extension Optional where Wrapped == ModelSelection {
    var json: JSONValue {
        guard let self else { return .null }
        return .object(["provider": .string(self.provider), "model": .string(self.model)])
    }
}

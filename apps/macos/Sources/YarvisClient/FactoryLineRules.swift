import Foundation

/// Choices, labels and limits of Settings → Repositories → Factory lines, as
/// the web's `FactoryLinesSection` and `lib/settings.ts`.
public enum FactoryLineRules {
    // The server's limits.
    public static let inFlightRange = 1...8
    public static let questionRoundsRange = 0...10
    public static let criteriaReviewRoundsRange = 1...5
    public static let fixRoundsRange = 0...5
    public static let keepQueuedRange = 1...10

    public static let priorities = ["low", "normal", "high", "urgent"]
    public static let atLimitChoices: [(value: String, label: String)] = [
        ("hold", "Hold: wait for a slot"), ("warn", "Warn: start anyway"),
    ]
    public static let vagueChoices: [(value: String, label: String)] = [
        ("stop", "Stop: fail the run"), ("ask", "Ask: wait for me"),
    ]
    public static let criteriaApprovalChoices: [(value: String, label: String)] = [
        ("auto", "Auto: build once written"), ("ask", "Ask: I approve first"),
    ]
    public static let criteriaCheckerChoices: [(value: String, label: String)] = [
        ("on", "On: review the criteria"), ("skip", "Skip"),
    ]
    /// Least isolated first.
    public static let isolationChoices: [(value: String, label: String)] = [
        ("host", "Host: runs as you"),
        ("locked", "Locked: Claude Code's sandbox, locked down"),
        ("container", "Container: a Linux VM (not yet)"),
    ]
    /// The modes the server accepts yet; it refuses the others on save.
    public static let availableIsolation = ["host", "locked"]
    public static let credentialChoices: [(value: String, label: String)] = [
        ("apiKey", "API key (factory_anthropic_api_key)"),
        ("oauthToken", "Claude subscription (factory_claude_oauth_token, not yet verified)"),
        ("local", "A model server on this Mac"),
    ]

    /// The harnesses a line may name: the built-in one and those the
    /// assistant may start. One the line already names stays in the list.
    public static func harnessChoices(_ settings: CoreSettings?, current: String) -> [(id: String, name: String)] {
        let builtin = (id: ReposRules.builtinHarnessId, name: settings?.agentName ?? settings?.defaultAgentName ?? "Claude")
        let stored = (settings?.agentHarnesses ?? [])
            .filter { $0.assistantMayUse == true || $0.id == settings?.defaultAgentHarness }
            .map { (id: $0.id, name: $0.name.isEmpty ? $0.id : $0.name) }
        let choices = [builtin] + stored
        return choices.contains { $0.id == current } ? choices : [(id: current, name: "\(current) (unavailable)")] + choices
    }

    /// Numbers from a comma- or space-separated list; anything else is dropped.
    public static func parseIds(_ text: String) -> [Int] {
        text.split { $0.isWhitespace || $0 == "," }
            .filter { digits(String($0)) == $0 }
            .compactMap { Int($0) }
    }

    public static func parseLabels(_ text: String) -> [String] {
        text.split(separator: ",").map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
    }

    /// The typed warning threshold: digits only, and nil for no warning.
    public static func warning(_ text: String) -> Int? { Int(digits(text)) }

    public static func digits(_ text: String) -> String { text.filter { $0.isASCII && $0.isNumber } }
}

/// A line as Settings edits it. The feeder's lists are kept as typed, so a
/// half-written one isn't rewritten under the cursor.
public struct FactoryLineDraft: Sendable, Equatable, Identifiable {
    /// The line's own id can be edited, so rows are told apart by this.
    public let id: UUID
    public var line: FactoryLine
    public var authorsText: String {
        didSet { line.feeder?.authorIds = FactoryLineRules.parseIds(authorsText) }
    }
    public var labelsText: String {
        didSet { line.feeder?.labels = FactoryLineRules.parseLabels(labelsText) }
    }

    public init(_ line: FactoryLine, id: UUID = UUID()) {
        self.id = id
        self.line = line
        authorsText = line.feeder?.authorIds.map(String.init).joined(separator: ", ") ?? ""
        labelsText = line.feeder?.labels.joined(separator: ", ") ?? ""
    }

    /// A new line, under the first `line-N` id not taken.
    public static func new(after drafts: [FactoryLineDraft]) -> FactoryLineDraft {
        var n = drafts.count + 1
        while drafts.contains(where: { $0.line.id == "line-\(n)" }) { n += 1 }
        return FactoryLineDraft(FactoryLine(id: "line-\(n)", name: "", confirmFed: true, builderIsolation: "host",
                                            containerCredential: "apiKey"))
    }

    public mutating func toggleRepo(_ id: String) {
        if line.repos.contains(id) { line.repos.removeAll { $0 == id } } else { line.repos.append(id) }
    }

    /// Repos deleted since the line was saved. They are listed so they can be
    /// unticked, since the server refuses a line naming one.
    public func missingRepos(_ repos: [Repo]) -> [String] {
        line.repos.filter { id in !repos.contains { $0.id == id } }
    }

    public var credential: String {
        get { line.containerCredential ?? "apiKey" }
        set {
            line.containerCredential = newValue
            line.localModelUrl = newValue == "local" ? line.localModelUrl ?? "" : nil
        }
    }

    /// Whoever writes the ticket defines the spec: nothing checks the criteria.
    public var criteriaUnchecked: Bool { line.criteriaReview == "skip" && line.gateA == "auto" }

    public var canTurnFeederOn: Bool { !line.repos.isEmpty }

    public mutating func setFeeder(on: Bool) {
        line.feeder = on ? FactoryLineFeeder(repo: line.repos.first ?? "") : nil
        authorsText = ""
        labelsText = ""
    }

    /// Adds a looked-up author to the list as it is typed.
    public mutating func addAuthor(_ id: Int) {
        guard line.feeder != nil, !FactoryLineRules.parseIds(authorsText).contains(id) else { return }
        var kept = authorsText
        while let last = kept.last, last.isWhitespace || last == "," { kept.removeLast() }
        authorsText = kept.isEmpty ? String(id) : "\(kept), \(id)"
    }
}

extension YarvisClient {
    public func setFactoryLines(_ lines: [FactoryLine]) async throws -> CoreSettings {
        try Self.decode(CoreSettings.self, await core("set_factory_lines", ["lines": .array(lines.map(\.json))]))
    }

    /// Nil turns the warning off.
    public func setFactoryInFlightWarning(_ value: Int?) async throws -> CoreSettings {
        try Self.decode(CoreSettings.self, await core("set_factory_in_flight_warning",
                                                      ["value": value.map { .number(Double($0)) } ?? .null]))
    }

    /// The numeric id behind a GitHub login.
    public func githubUserId(login: String) async throws -> Int {
        struct Found: Decodable { var id: Int }
        return try await get(Found.self, Self.sidecar("/api/factory/github-user-id?login=\(encodeQueryValue(login))")).id
    }
}

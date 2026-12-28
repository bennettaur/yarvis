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
        ("on", "On: review criteria and tickets"), ("skip", "Skip"),
    ]
    public static let breakdownChoices: [(value: String, label: String)] = [
        ("whenTooBig", "When too big for one PR"), ("always", "Always"),
    ]
    public static let ticketApprovalChoices: [(value: String, label: String)] = [
        ("auto", "Auto: build once split"), ("ask", "Ask: I approve first"),
    ]
    public static let finalCheckChoices: [(value: String, label: String)] = [
        ("on", "On: read the merged code"), ("skip", "Skip"),
    ]
    public static let signOffChoices: [(value: String, label: String)] = [
        ("auto", "Auto: finish once checked"), ("ask", "Ask: I sign off"),
    ]
    public static let mergeChoices: [(value: String, label: String)] = [
        ("ask", "You merge every PR"), ("auto", "When its review and CI pass"),
    ]
    public static let trackerChoices: [(value: String, label: String)] = [
        ("", "Nowhere: only in Yarvis"), ("github", "GitHub issues"), ("azureBoards", "Azure Boards"),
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

    /// `choices` with the current value in it, so one a newer server added
    /// shows as what it is rather than as blank.
    public static func choices(_ choices: [(value: String, label: String)], current: String)
        -> [(value: String, label: String)] {
        choices.contains { $0.value == current }
            ? choices : choices + [(current, "\(current) (not known to this version of the app)")]
    }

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

    /// The typed warning threshold, or nil for no warning when it is empty.
    public static func warning(_ text: String) throws -> Int? {
        let typed = digits(text)
        if typed.isEmpty { return nil }
        guard let warning = Int(typed) else { throw SettingsFormError("That number is too big.") }
        return warning
    }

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

    /// The line as the server sent it when this draft was made, or nil for one
    /// added here. A save starts from this, so it keeps the fields this app
    /// doesn't know.
    private let stored: JSONValue?

    public init(_ line: FactoryLine, stored: JSONValue? = nil, id: UUID = UUID()) {
        self.id = id
        self.line = line
        self.stored = stored
        authorsText = line.feeder?.authorIds.map(String.init).joined(separator: ", ") ?? ""
        labelsText = line.feeder?.labels.joined(separator: ", ") ?? ""
    }

    /// The lines to edit. A line in `previous` keeps its row.
    public static func drafts(_ list: FactoryLineList, previous: [FactoryLineDraft] = []) -> [FactoryLineDraft] {
        let rows = Dictionary(previous.map { ($0.line.id, $0.id) }, uniquingKeysWith: { a, _ in a })
        var taken: Set<UUID> = []
        return zip(list.lines, list.stored).map { line, stored in
            let row = rows[line.id].flatMap { taken.insert($0).inserted ? $0 : nil }
            return FactoryLineDraft(line, stored: stored, id: row ?? UUID())
        }
    }

    func json() throws -> JSONValue { try line.json(over: stored) }

    /// `""` for no tracker.
    public var trackerKind: String {
        get { line.tracker?.kind ?? "" }
        set {
            guard newValue != trackerKind else { return }
            switch newValue {
            case "": line.tracker = nil
            case "azureBoards": line.tracker = FactoryTracker(kind: newValue, project: "", itemType: "Task")
            default: line.tracker = FactoryTracker(kind: newValue)
            }
        }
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

/// Why the lines weren't saved. The command replaces the whole list, so a save
/// that would drop what this app didn't read is refused.
public enum FactoryLinesSaveError: Error, Equatable, LocalizedError {
    case unreadable(Int)
    case changedElsewhere

    public var errorDescription: String? {
        switch self {
        case .unreadable(let count):
            return "This version of the app can't read \(count) of your factory lines, and saving here would delete "
                + "\(count == 1 ? "it" : "them"). Change your lines in the web UI, or update the app."
        case .changedElsewhere:
            return "Your factory lines aren't the ones that were read here any more, so nothing was saved. "
                + "They may have been changed somewhere else, or by an earlier save from here that seemed to fail. "
                + "Reload them, then make your changes again."
        }
    }
}

/// The lines being edited, and what they were read as.
public struct FactoryLinesForm: Sendable, Equatable {
    public var drafts: [FactoryLineDraft] = []
    /// The lines as last read or saved here, which a save checks against the server's.
    public private(set) var opened = FactoryLineList()
    /// A save was refused because of what the server has now, so only a reload helps.
    public private(set) var needsReload = false

    public init() {}

    /// Why Save is off, when this app can't read every line.
    public var unreadableMessage: String? {
        opened.unreadable.isEmpty
            ? nil : FactoryLinesSaveError.unreadable(opened.unreadable.count).localizedDescription
    }

    /// Whether a reload or an import would throw away something edited here.
    public var hasEdits: Bool {
        let asOpened = try? FactoryLineDraft.drafts(opened).map { try $0.json() }
        return (try? drafts.map { try $0.json() }) != asOpened
    }

    /// Shows the server's lines. A line already here keeps its row, so a login
    /// lookup still under way finds it.
    public mutating func adopt(_ settings: CoreSettings) {
        opened = settings.factoryLines ?? FactoryLineList()
        drafts = FactoryLineDraft.drafts(opened, previous: drafts)
        needsReload = false
    }

    /// Takes on the answer to a save of `sent`. False when the lines were
    /// edited while it ran: those edits stay, to be saved next.
    public mutating func saved(_ settings: CoreSettings, sent: [FactoryLineDraft]) -> Bool {
        guard drafts == sent else {
            opened = settings.factoryLines ?? FactoryLineList()
            return false
        }
        adopt(settings)
        return true
    }

    /// Records that a save failed. The edits stay.
    public mutating func failed(_ error: any Error) {
        if error is FactoryLinesSaveError { needsReload = true }
    }
}

extension YarvisClient {
    /// Saves the lines, unless this app can't read one or the saved ones
    /// aren't those `opened` holds any more.
    public func setFactoryLines(_ drafts: [FactoryLineDraft], opened: FactoryLineList) async throws -> CoreSettings {
        try await saveFactoryLines(drafts.map { try $0.json() }, opened: opened)
    }

    func saveFactoryLines(_ lines: [JSONValue], opened: FactoryLineList) async throws -> CoreSettings {
        let current = try await coreSettings().factoryLines ?? FactoryLineList()
        guard current.unreadable.isEmpty else { throw FactoryLinesSaveError.unreadable(current.unreadable.count) }
        guard current == opened else { throw FactoryLinesSaveError.changedElsewhere }
        return try Self.decode(CoreSettings.self, await core("set_factory_lines", ["lines": .array(lines)]))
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

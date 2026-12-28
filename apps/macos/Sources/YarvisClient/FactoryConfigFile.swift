import Foundation

// The factory's setup as one file, to move it to another machine, as the
// web's `lib/factoryConfigFile.ts`. Lines stay as raw JSON throughout, so a
// setting this app doesn't know is still moved, compared and shown.

public struct FactoryConfigFileError: Error, Equatable, LocalizedError {
    public let message: String
    init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}

/// What an export is made from, and an import is compared with.
public struct FactoryConfigNow: Sendable, Equatable {
    var lineList: FactoryLineList
    public var inFlightWarning: Int?
    public var repos: [Repo]
    public var buildTimeoutMinutes: Int
    /// The harnesses a line may name.
    var harnessIds: [String]

    /// Fails when there is a line this app can't read, since an import
    /// replaces the whole list and an export would leave the line out.
    init(settings: CoreSettings, repos: [Repo], config: FactoryConfig) throws {
        lineList = settings.factoryLines ?? FactoryLineList()
        guard lineList.unreadable.isEmpty else { throw FactoryLinesSaveError.unreadable(lineList.unreadable.count) }
        inFlightWarning = settings.factoryInFlightWarning
        self.repos = repos
        buildTimeoutMinutes = config.buildTimeoutMinutes
        harnessIds = FactoryLineRules.harnessChoices(settings, current: ReposRules.builtinHarnessId).map(\.id)
    }

    var lines: [JSONObject] { lineList.stored.compactMap(\.objectValue) }

    /// The repos some line builds in.
    public var lineRepoIds: Set<String> { Set(lineList.lines.flatMap(\.repos)) }
}

typealias JSONObject = [String: JSONValue]

extension JSONValue {
    fileprivate var objectValue: JSONObject? {
        if case .object(let o) = self { return o }
        return nil
    }

    fileprivate var arrayValue: [JSONValue]? {
        if case .array(let a) = self { return a }
        return nil
    }

    /// Nil unless every entry is a string.
    fileprivate var stringsValue: [String]? {
        guard let array = arrayValue else { return nil }
        let strings = array.compactMap(\.stringValue)
        return strings.count == array.count ? strings : nil
    }

    fileprivate var intValue: Int? {
        if case .number(let n) = self { return Int(exactly: n) }
        return nil
    }
}

extension Repo {
    /// The repo's place at its provider, which is the same on every machine.
    public var configKey: String {
        azureRemote(cloneUrl).map { "\($0.org)/\($0.project)/\($0.repo)" } ?? fullName
    }
}

public struct FactoryConfigFile: Sendable, Equatable {
    struct RepoEntry: Sendable, Equatable {
        var repo: String
        var playbooks: [String: String]
        var protectedPaths: [String]
    }

    /// As in Settings, with each repo as its `configKey`: ids differ per machine.
    var lines: [JSONObject]
    var inFlightWarning: Int?
    var buildTimeoutMinutes: Int
    var repos: [RepoEntry]

    // MARK: Export

    /// The file, with the playbooks and protected paths of the `picked` repo ids.
    public init(_ now: FactoryConfigNow, picked: Set<String>) {
        let keys = Dictionary(now.repos.map { ($0.id, $0.configKey) }, uniquingKeysWith: { _, last in last })
        lines = now.lines.map { line in
            var line = line
            let ids = line["repos"]?.stringsValue ?? []
            line["repos"] = .array(ids.compactMap { keys[$0] }.map(JSONValue.string))
            var feeder = line["feeder"]?.objectValue
            if let key = feeder?["repo"]?.stringValue.flatMap({ keys[$0] }) {
                feeder?["repo"] = .string(key)
            } else {
                feeder = nil
            }
            line["feeder"] = feeder.map(JSONValue.object) ?? .null
            return line
        }
        inFlightWarning = now.inFlightWarning
        buildTimeoutMinutes = now.buildTimeoutMinutes
        repos = now.repos.filter { picked.contains($0.id) }.map {
            RepoEntry(repo: $0.configKey, playbooks: $0.playbooks ?? [:], protectedPaths: $0.protectedPaths ?? [])
        }
    }

    public var text: String {
        JSONValue.object([
            "yarvisFactory": .number(1),
            "lines": .array(lines.map(JSONValue.object)),
            "inFlightWarning": inFlightWarning.map { .number(Double($0)) } ?? .null,
            "buildTimeoutMinutes": .number(Double(buildTimeoutMinutes)),
            "repos": .array(repos.map { entry in
                .object(["repo": .string(entry.repo), "playbooks": .object(entry.playbooks.mapValues(JSONValue.string)),
                         "protectedPaths": .array(entry.protectedPaths.map(JSONValue.string))])
            }),
        ]).prettyPrinted
    }

    struct TextToScan: Sendable, Equatable {
        /// Named in the answer, such as "the CI playbook of acme/widget".
        var place: String
        var text: String
    }

    /// What to look for credentials in: each playbook as the user wrote it,
    /// since JSON escapes its line breaks, then the file for everything else.
    var textsToScan: [TextToScan] {
        repos.flatMap { entry in
            ReposRules.playbookFields.compactMap { field in
                guard let text = entry.playbooks[field.key], !text.isEmpty else { return nil }
                return TextToScan(place: "the \(field.label) playbook of \(entry.repo)", text: text)
            }
        } + [TextToScan(place: "the file", text: text)]
    }

    // MARK: Reading

    /// Reads a file someone may have handed the user. The server checks each
    /// line's values when it is saved, so this checks only what the comparison
    /// reads. It refuses invisible characters anywhere, since the user has to
    /// see what a playbook tells their builders.
    public init(parsing text: String) throws {
        guard let file = try? JSONDecoder().decode(JSONValue.self, from: Data(text.utf8)) else {
            throw FactoryConfigFileError("This isn't a factory config file: it isn't valid JSON.")
        }
        if let key = Self.keyHoldingInvisible(file, under: "") {
            throw FactoryConfigFileError("\"\(showInvisible(key))\" holds invisible characters, so what you see isn't all it says. Nothing was imported.")
        }
        let unreadable = FactoryConfigFileError("This isn't a factory config file this version of Yarvis can read.")
        guard file["yarvisFactory"]?.intValue == 1,
              let lines = file["lines"]?.arrayValue?.map(\.objectValue), lines.allSatisfy({ $0.map(Self.isLine) ?? false }),
              let entries = file["repos"]?.arrayValue?.map(Self.repoEntry), !entries.contains(nil),
              let timeout = file["buildTimeoutMinutes"]?.intValue,
              let warning = file["inFlightWarning"], warning == .null || warning.intValue != nil
        else { throw unreadable }
        self.lines = lines.compactMap { $0 }
        repos = entries.compactMap { $0 }
        buildTimeoutMinutes = timeout
        inFlightWarning = warning.intValue
        // Two entries for one thing would both be shown, but only one saved.
        guard Set(self.lines.map { $0["id"] }).count == self.lines.count,
              Set(repos.map { $0.repo.lowercased() }).count == repos.count
        else { throw unreadable }
    }

    private static func keyHoldingInvisible(_ value: JSONValue, under key: String) -> String? {
        func hides(_ text: String) -> Bool { showInvisible(text) != text }
        switch value {
        case .string(let text): return hides(text) ? key : nil
        case .array(let items):
            return items.lazy.compactMap { keyHoldingInvisible($0, under: key) }.first
        case .object(let fields):
            return fields.sorted { $0.key < $1.key }.lazy
                .compactMap { hides($0.key) ? $0.key : keyHoldingInvisible($0.value, under: $0.key) }.first
        default: return nil
        }
    }

    /// Settings the server takes as one word. It also reads `{"auto": null}` as
    /// `auto`, which the comparison wouldn't, so only the word itself is let in.
    private static let oneWord = [
        "priority", "merge", "onVague", "gateA", "breakdown", "gateB", "criteriaReview", "finalCheck", "gateC",
        "builderIsolation", "containerCredential", "localModelUrl",
    ]

    private static func isLine(_ line: JSONObject) -> Bool {
        guard line["repos"]?.stringsValue != nil,
              ["id", "name", "harness"].allSatisfy({ line[$0]?.stringValue != nil }),
              oneWord.allSatisfy({ (line[$0] ?? .null) == .null || line[$0]?.stringValue != nil }),
              line["inFlight"]?["mode"]?.stringValue != nil
        else { return false }
        switch line["confirmFed"] {
        case nil, .bool: break
        default: return false
        }
        guard let feeder = line["feeder"], feeder != .null else { return true }
        return feeder["repo"]?.stringValue != nil && feeder["authorIds"]?.arrayValue != nil
            && (feeder["labels"] == nil || feeder["labels"]?.stringsValue != nil)
    }

    private static func repoEntry(_ value: JSONValue) -> RepoEntry? {
        guard let repo = value["repo"]?.stringValue, let paths = value["protectedPaths"]?.stringsValue,
              let playbooks = value["playbooks"]?.objectValue else { return nil }
        let texts = playbooks.compactMapValues(\.stringValue)
        let known = Set(ReposRules.playbookFields.map(\.key))
        guard texts.count == playbooks.count, texts.keys.allSatisfy(known.contains) else { return nil }
        return RepoEntry(repo: repo, playbooks: texts, protectedPaths: paths)
    }
}

// MARK: Comparing

/// What importing a file would change here. Lines and playbooks the file
/// doesn't mention stay as they are, and no protected path is removed.
public struct FactoryConfigImport: Sendable, Equatable {
    public struct Line: Sendable, Equatable, Identifiable {
        var json: JSONObject
        public var id: String
        public var name: String
        public var isNew: Bool
        /// Each setting that differs, as "setting: before → after", named as in Settings.
        public var changes: [String]
        /// What the change lets the factory do that it couldn't, each to be confirmed.
        public var loosens: [String]

        public func confirmation(_ loosened: String) -> String { "\(id): \(loosened)" }
    }

    public struct Playbook: Sendable, Equatable, Identifiable {
        public var key: String
        public var label: String
        public var text: String
        public var replaces: Bool
        public var id: String { key }
    }

    public struct RepoChange: Sendable, Equatable, Identifiable {
        public var repo: Repo
        /// The prompts that differ, in full.
        public var playbooks: [Playbook]
        public var addedPaths: [String]
        public var id: String { repo.id }
    }

    public private(set) var lines: [Line] = []
    public private(set) var repos: [RepoChange] = []
    public private(set) var inFlightWarning: Int?
    public private(set) var buildTimeoutMinutes: Int?
    /// What the file has that can't be imported here as it is, and why.
    public private(set) var notes: [String] = []

    public var isEmpty: Bool {
        lines.isEmpty && repos.isEmpty && inFlightWarning == nil && buildTimeoutMinutes == nil
    }

    /// Every box the user has to tick before the import is allowed.
    public var confirmations: Set<String> { Set(lines.flatMap { line in line.loosens.map(line.confirmation) }) }

    public func isAllowed(confirmed: Set<String>) -> Bool { !isEmpty && confirmations.isSubset(of: confirmed) }

    public init(_ file: FactoryConfigFile, into now: FactoryConfigNow) {
        let byKey = Dictionary(now.repos.map { ($0.configKey.lowercased(), $0) }, uniquingKeysWith: { _, last in last })
        let names = Dictionary(now.repos.map { ($0.id, $0.configKey) }, uniquingKeysWith: { _, last in last })
        let repoName = { (id: String) in names[id] ?? id }
        var missing: [String] = []
        func find(_ key: String) -> Repo? { byKey[key.lowercased()] }
        func findOrNote(_ key: String) -> Repo? {
            if let repo = find(key) { return repo }
            if !missing.contains(key) { missing.append(key) }
            return nil
        }

        for raw in file.lines {
            let name = raw["name"]?.stringValue ?? "", id = raw["id"]?.stringValue ?? ""
            let builds = (raw["repos"]?.stringsValue ?? []).compactMap { findOrNote($0)?.id }
            if builds.isEmpty {
                notes.append("The line \"\(name)\" is left out: none of its repos are registered here.")
                continue
            }
            var line = raw
            line["repos"] = .array(builds.map(JSONValue.string))
            var feeder = raw["feeder"]?.objectValue
            if let key = feeder?["repo"]?.stringValue {
                if let repo = find(key) {
                    feeder?["repo"] = .string(repo.id)
                } else {
                    feeder = nil
                    notes.append("The line \"\(name)\" gets no feeder: \(key) isn't registered here.")
                }
            }
            line["feeder"] = feeder.map(JSONValue.object) ?? .null
            let harness = raw["harness"]?.stringValue ?? ""
            if !now.harnessIds.contains(harness) {
                notes.append("The line \"\(name)\" gets the built-in harness: \"\(harness)\" isn't set up here, or the assistant may not start it.")
                line["harness"] = .string(ReposRules.builtinHarnessId)
            }
            let before = now.lines.first { $0["id"]?.stringValue == id }
            let from = before ?? Self.newLine(id)
            let was = Self.describe(from, repoName), becomes = Self.describe(line, repoName)
            var labels = was.map(\.label)
            labels += becomes.map(\.label).filter { !labels.contains($0) }
            let changes = labels.compactMap { label -> String? in
                let a = was.first { $0.label == label }?.value ?? "none"
                let b = becomes.first { $0.label == label }?.value ?? "none"
                if a == b { return nil }
                return before == nil ? "\(label): \(b)" : "\(label): \(a) → \(b)"
            }
            if before != nil, changes.isEmpty { continue }
            let had = before?["repos"]?.stringsValue
            let added = had.map { had in builds.filter { !had.contains($0) } } ?? []
            lines.append(Line(json: line, id: id, name: name, isNew: before == nil, changes: changes,
                              loosens: added.map { "Also builds in \(repoName($0))" } + Self.loosened(from, line)))
        }

        for entry in file.repos {
            guard let repo = findOrNote(entry.repo) else { continue }
            let playbooks = ReposRules.playbookFields.compactMap { field -> Playbook? in
                let had = repo.playbooks?[field.key]
                guard let text = entry.playbooks[field.key], text != had,
                      !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
                return Playbook(key: field.key, label: field.label, text: text, replaces: !(had ?? "").isEmpty)
            }
            let addedPaths = entry.protectedPaths.filter { !(repo.protectedPaths ?? []).contains($0) }
            if !playbooks.isEmpty || !addedPaths.isEmpty {
                repos.append(RepoChange(repo: repo, playbooks: playbooks, addedPaths: addedPaths))
            }
        }
        notes += missing.map { "\($0) isn't registered here. Add it under Repositories, then import again." }
        if file.inFlightWarning != now.inFlightWarning { inFlightWarning = file.inFlightWarning }
        if file.buildTimeoutMinutes != now.buildTimeoutMinutes { buildTimeoutMinutes = file.buildTimeoutMinutes }
    }

    /// What **Add line** starts with.
    private static func newLine(_ id: String) -> JSONObject {
        var line = (try? FactoryLineDraft.new(after: []).json())?.objectValue ?? [:]
        line["id"] = .string(id)
        return line
    }

    /// The server's defaults for what a line leaves out.
    private static let defaults: JSONObject = [
        "breakdown": .string("whenTooBig"), "gateA": .string("auto"), "gateC": .string("auto"),
        "criteriaReview": .string("on"), "finalCheck": .string("on"), "confirmFed": .bool(true),
        "onVague": .string("stop"), "maxQuestionRounds": .number(3), "criteriaReviewRounds": .number(2),
        "fixRounds": .number(2), "builderIsolation": .string("host"), "containerCredential": .string("apiKey"),
    ]

    /// A line with those defaults filled in, so leaving a gate out of the file
    /// reads as what it does.
    private static func withDefaults(_ line: JSONObject) -> JSONObject {
        var filled = line.filter { $0.value != .null }.merging(defaults) { own, _ in own }
        filled["gateB"] = filled["gateB"] ?? filled["gateA"]
        return filled
    }

    private static func loosened(_ beforeLine: JSONObject, _ afterLine: JSONObject) -> [String] {
        let before = withDefaults(beforeLine), after = withDefaults(afterLine)
        var found: [String] = []
        func loosensTo(_ key: String, to value: JSONValue, _ says: String) {
            if before[key] != value, after[key] == value { found.append(says) }
        }
        loosensTo("merge", to: .string("auto"), "Merges its own PRs without asking you")
        loosensTo("gateA", to: .string("auto"), "Builds without you approving the criteria (gate A)")
        loosensTo("gateB", to: .string("auto"), "Builds a split into tickets without you approving it (gate B)")
        loosensTo("gateC", to: .string("auto"), "Ends a run with several tickets without your sign-off (gate C)")
        loosensTo("criteriaReview", to: .string("skip"), "Skips the criteria checker")
        loosensTo("finalCheck", to: .string("skip"), "Skips the final check of the merged code")
        loosensTo("confirmFed", to: .bool(false), "Builds issues it was fed without asking you first")
        if after["harness"] != before["harness"] {
            found.append("Starts its builders with the \"\(after["harness"]?.stringValue ?? "")\" harness")
        }
        let isolation = FactoryLineRules.isolationChoices.map(\.value)
        let isolationRank = { (line: JSONObject) in isolation.firstIndex(of: line["builderIsolation"]?.stringValue ?? "") ?? -1 }
        if isolationRank(after) < isolationRank(before) {
            found.append("Isolates its builders less: \(after["builderIsolation"]?.stringValue ?? "")")
        }
        if let url = after["localModelUrl"]?.stringValue, !url.isEmpty, after["localModelUrl"] != before["localModelUrl"] {
            found.append("Sends its builders' model calls to \(url)")
        }
        if let feeder = after["feeder"] {
            let was = before["feeder"]?["repo"] == feeder["repo"] ? before["feeder"] : nil
            for author in feeder["authorIds"]?.arrayValue ?? []
            where !(was?["authorIds"]?.arrayValue ?? []).contains(author) {
                found.append("Is fed issues by GitHub user \(show(author))")
            }
            for label in was?["labels"]?.stringsValue ?? []
            where !(feeder["labels"]?.stringsValue ?? []).contains(label) {
                found.append("Is fed issues without the \"\(label)\" label")
            }
        }
        return found
    }

    private static let settingLabels: [(key: String, label: String)] = [
        ("name", "Name"), ("priority", "Priority"), ("harness", "Harness"), ("merge", "Merge"),
        ("maxQuestionRounds", "Questions the planner may ask"), ("onVague", "Too vague to build"),
        ("gateA", "Criteria approval"), ("breakdown", "Split into tickets"), ("gateB", "Ticket approval"),
        ("finalCheck", "Final check"), ("gateC", "Sign-off"), ("tracker", "File tickets in"),
        ("criteriaReview", "Criteria checker"), ("criteriaReviewRounds", "Checker rounds"),
        ("fixRounds", "PR fix rounds"), ("confirmFed", "Ask before building a fed ticket"),
        ("builderIsolation", "Builder isolation"), ("containerCredential", "Container model credential"),
        ("localModelUrl", "Local model URL"),
    ]

    private static func show(_ value: JSONValue?) -> String {
        switch value {
        case nil, .null: return "none"
        case .bool(let b): return String(b)
        case .number(let n): return Int(exactly: n).map(String.init) ?? String(n)
        case .string(let s): return s.isEmpty ? "none" : s
        case .array(let items): return items.isEmpty ? "none" : items.map(show).joined(separator: ", ")
        case .object(let fields):
            return fields.sorted { $0.key < $1.key }.map { "\($0.key) \(show($0.value))" }.joined(separator: ", ")
        }
    }

    /// A line's settings under the names the user knows. A setting this version
    /// doesn't know keeps the file's name for it, so nothing is left unshown.
    private static func describe(_ line: JSONObject, _ repoName: (String) -> String) -> [(label: String, value: String)] {
        let line = withDefaults(line)
        let feeder = line["feeder"]
        var settings: [(String, JSONValue?)] = [
            ("Repos", .array((line["repos"]?.stringsValue ?? []).map { .string(repoName($0)) })),
            ("Builds at once", line["inFlight"]?["limit"]),
            ("At the limit", line["inFlight"]?["mode"]),
            ("Fed issues from", feeder?["repo"]?.stringValue.map { .string(repoName($0)) }),
            ("Fed issues by GitHub users", feeder?["authorIds"]),
            ("Fed issues labelled", feeder?["labels"]),
            ("Fed issues kept queued", feeder?["keepQueued"]),
        ]
        settings += settingLabels.map { ($0.label, line[$0.key]) }
        let shown = Set(["id", "repos", "inFlight", "feeder"] + settingLabels.map(\.key))
        settings += line.filter { !shown.contains($0.key) }.sorted { $0.key < $1.key }.map { ($0.key, $0.value) }
        return settings.map { (label: $0.0, value: show($0.1)) }
    }
}

// MARK: Calls

extension YarvisClient {
    /// Read fresh for each export and comparison, since repos and lines are edited elsewhere too.
    public func factoryConfigNow() async throws -> FactoryConfigNow {
        async let settings = coreSettings()
        async let repos = repos()
        async let config = factoryConfig()
        return try await FactoryConfigNow(settings: settings, repos: repos, config: config)
    }

    /// What in the file looks like a credential, or nil.
    public func scanFactoryConfig(_ file: FactoryConfigFile) async throws -> String? {
        struct Scan: Decodable { var found: String? }
        return try await post(Scan.self, Self.sidecar("/api/factory/config-file/scan"), body: .object([
            "texts": .array(file.textsToScan.map { .object(["place": .string($0.place), "text": .string($0.text)]) }),
        ])).found
    }

    /// Saves what the user confirmed. Lines go first: the server checks them
    /// most strictly, and refuses the whole list before anything else is
    /// written. A failure after that leaves part of it saved, and importing
    /// again saves the rest.
    public func applyFactoryImport(_ plan: FactoryConfigImport, over now: FactoryConfigNow) async throws {
        if !plan.lines.isEmpty {
            var incoming = plan.lines
            let kept = now.lines.map { line in
                guard let i = incoming.firstIndex(where: { $0.id == line["id"]?.stringValue }) else { return line }
                return incoming.remove(at: i).json
            }
            _ = try await saveFactoryLines((kept + incoming.map(\.json)).map(JSONValue.object), opened: now.lineList)
        }
        if let warning = plan.inFlightWarning { _ = try await setFactoryInFlightWarning(warning) }
        if let minutes = plan.buildTimeoutMinutes {
            _ = try await updateFactoryConfig { $0.buildTimeoutMinutes = minutes }
        }
        for change in plan.repos {
            let playbooks = (change.repo.playbooks ?? [:])
                .merging(change.playbooks.map { ($0.key, $0.text) }) { _, imported in imported }
            try await send("PATCH", Self.sidecar("/api/repos/\(encodePathSegment(change.repo.id))"), body: .object([
                "playbooks": .object(playbooks.mapValues(JSONValue.string)),
                "protectedPaths": .array(((change.repo.protectedPaths ?? []) + change.addedPaths).map(JSONValue.string)),
            ]))
        }
    }
}

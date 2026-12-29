import Foundation

// A repo's decision checks: yes/no questions the decision model answers about
// a PR. Experimental, and apart from the verification report: nothing here
// feeds the report or its verdict. Mirrors the server's
// `review_workspaces/decision_checks.rs`.

public struct DecisionCheck: Codable, Sendable, Equatable, Hashable {
    public var name: String
    /// "Yes" means the change breaks the rule.
    public var question: String
    /// The built-in check this is. The server fills in its name and question.
    public var builtin: String?
    /// The user's own definition; without one the built-in uses Yarvis's.
    public var definition: String?

    public init(name: String, question: String, builtin: String? = nil, definition: String? = nil) {
        self.name = name
        self.question = question
        self.builtin = builtin
        self.definition = definition
    }

    var json: JSONValue {
        var o: [String: JSONValue] = ["name": .string(name), "question": .string(question)]
        if let builtin { o["builtin"] = .string(builtin) }
        if let definition { o["definition"] = .string(definition) }
        return .object(o)
    }
}

/// A decision check Yarvis ships, off until turned on for a repo.
public struct BuiltInDecisionCheck: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var name: String
    public var description: String
    public struct Definition: Codable, Sendable, Equatable {
        public var label: String
        public var text: String
    }

    /// The part of its question a repo can replace; nil when there is none.
    public var definition: Definition?
}

/// One check as the repo form edits it.
public struct DecisionCheckDraft: Sendable, Equatable {
    public var name = ""
    public var question = ""
    public private(set) var builtin: String?
    public var definition: String?
    /// A built-in switched off in this form, kept so switching it back on loses nothing.
    public fileprivate(set) var off = false

    public init() {}

    init(_ shipped: BuiltInDecisionCheck) {
        builtin = shipped.id
        name = shipped.name
    }

    public init(_ check: DecisionCheck) {
        name = check.name
        question = check.question
        builtin = check.builtin
        definition = check.definition
    }

    var check: DecisionCheck {
        DecisionCheck(name: name, question: question, builtin: builtin, definition: definition)
    }

    /// Whether the user wrote their own definition for this built-in. Saving
    /// with the check off drops it.
    public var hasEdits: Bool { definition != nil }
}

extension [DecisionCheckDraft] {
    /// The repo's entry for a built-in check, if it is switched on.
    public func switchedOn(_ id: String) -> DecisionCheckDraft? {
        first { $0.builtin == id && !$0.off }
    }

    public mutating func toggle(_ shipped: BuiltInDecisionCheck) {
        if contains(where: { $0.builtin == shipped.id }) {
            toggle(id: shipped.id)
        } else {
            append(DecisionCheckDraft(shipped))
        }
    }

    public mutating func toggle(id: String) {
        edit(id) { $0.off.toggle() }
    }

    public mutating func edit(_ id: String, _ change: (inout DecisionCheckDraft) -> Void) {
        guard let i = firstIndex(where: { $0.builtin == id }) else { return }
        change(&self[i])
    }

    /// Built-ins a newer Yarvis turned on. A save has to keep them, so the form shows them too.
    public func unknown(to shipped: [BuiltInDecisionCheck]) -> [DecisionCheckDraft] {
        filter { draft in draft.builtin != nil && !shipped.contains { $0.id == draft.builtin } }
    }
}

public struct DecisionChecksState: Codable, Sendable, Equatable {
    public struct File: Codable, Sendable, Equatable {
        /// For a claim, the path cited for it. Empty when there is none.
        public var path: String
        /// Set when this is about a claim rather than a file.
        public var claim: String?
        /// The line cited for the claim.
        public var line: Int?
        public var status: String
        /// How likely the model thought the rule is broken; nil when it doesn't say.
        public var probability: Double?
        /// The model's reason, or why it wasn't judged.
        public var note: String?
    }

    public struct Result: Codable, Sendable, Equatable {
        /// `failed`, `notJudged`, `unsure` or `passed`.
        public var status: String
        /// Every file or claim that didn't pass, worst first.
        public var files: [File]
        public var passedFiles: Int
        public var skippedBinary: Int
        /// Nil from a server that doesn't skip them.
        public var skippedLockfiles: Int?
    }

    public struct Check: Codable, Sendable, Equatable {
        public var name: String
        public var question: String
        /// `changedFiles` or `claims`. Nil from a server that only asks about files.
        public var asksAbout: String?
        /// Nil until the check is judged as it is saved now.
        public var result: Result?
    }

    public struct Run: Codable, Sendable, Equatable {
        public var id: String
        public var status: String
        public var error: String?
        /// Whether it runs in this Yarvis instance, which is the one that can cancel it.
        public var live: Bool
    }

    /// Whether a usable decision model is saved. Always false for a repo with no checks.
    public var modelReady: Bool
    public var checks: [Check]
    /// What the results were judged on, and by which model; nil with no result to show.
    public var resultHeadSha: String?
    public var resultMergeBaseSha: String?
    public var resultModel: String?
    public var run: Run?
}

/// What to call results that aren't for the PR as it is now; nil when they
/// are, or when there are none. A new base can add files to the diff without
/// moving the head.
public func decisionChecksOlder(_ state: DecisionChecksState, headSha: String?, mergeBaseSha: String?) -> String? {
    guard let judged = state.resultHeadSha else { return nil }
    if judged != headSha { return "older head (\(reportSha(judged)))" }
    return state.resultMergeBaseSha == mergeBaseSha ? nil : "older base"
}

public func decisionCheckChip(_ status: String) -> ReportChip {
    switch status {
    case "failed": return ReportChip("Failed", .bad)
    case "unsure": return ReportChip("Unsure", .warn)
    case "passed": return ReportChip("Passed", .good)
    default: return ReportChip("Not judged", .warn)
    }
}

/// Changes with the claim ledger's newest result, and with whether it holds at
/// the head. An answer about claims shows only while they are the newest, so
/// the checks are read again when this does.
public func claimsResultKey(_ checklist: VerificationChecklist?) -> String {
    guard let result = checklist?.items.first(where: { $0.section == "claims" })?.result else { return "" }
    return result.id + (result.current ? "" : " old")
}

/// What a percentage beside an answer means.
public func decisionCheckProbabilityHelp(asksAbout: String?) -> String {
    asksAbout == "claims"
        ? "How likely the model thinks the code doesn't support this claim"
        : "How likely the model thinks this breaks the rule"
}

/// Which files or claims the answer covers, for what their list doesn't show.
public func decisionCheckCoverage(_ result: DecisionChecksState.Result, asksAbout: String? = nil) -> String {
    var parts: [String] = []
    if result.passedFiles > 0 { parts.append("\(result.passedFiles) passed") }
    if result.skippedBinary > 0 { parts.append("\(result.skippedBinary) binary skipped") }
    if let locks = result.skippedLockfiles, locks > 0 {
        parts.append("\(locks) \(locks == 1 ? "lockfile" : "lockfiles") skipped")
    }
    if asksAbout == "claims" { return parts.isEmpty ? "" : "Claims: \(parts.joined(separator: ", "))." }
    let nothingJudged = result.files.isEmpty && result.passedFiles == 0
    if parts.isEmpty { return nothingJudged ? "No changed file was judged." : "" }
    return "Files: \(parts.joined(separator: ", "))\(nothingJudged ? ", so nothing was judged" : "")."
}

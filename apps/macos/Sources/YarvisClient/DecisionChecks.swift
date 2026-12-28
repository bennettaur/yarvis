import Foundation

// A repo's decision checks: yes/no questions the decision model answers about
// a PR. Experimental, and apart from the verification report: nothing here
// feeds the report or its verdict. Mirrors the server's
// `review_workspaces/decision_checks.rs`.

public struct DecisionCheck: Codable, Sendable, Equatable, Hashable {
    public var name: String
    /// "Yes" means the change breaks the rule.
    public var question: String
    /// Globs from the repo's root; empty covers every changed file.
    public var paths: [String]

    public init(name: String, question: String, paths: [String]) {
        self.name = name
        self.question = question
        self.paths = paths
    }

    var json: JSONValue {
        .object(["name": .string(name), "question": .string(question),
                 "paths": .array(paths.map(JSONValue.string))])
    }
}

/// One check as the repo form edits it.
public struct DecisionCheckDraft: Sendable, Equatable {
    public var name = ""
    public var question = ""
    /// One glob per line.
    public var paths = ""

    public init() {}

    public init(_ check: DecisionCheck) {
        name = check.name
        question = check.question
        paths = check.paths.joined(separator: "\n")
    }

    var check: DecisionCheck {
        DecisionCheck(name: name, question: question, paths: paths.split(whereSeparator: \.isNewline).map(String.init))
    }
}

public struct DecisionChecksState: Codable, Sendable, Equatable {
    public struct File: Codable, Sendable, Equatable {
        public var path: String
        public var status: String
        /// How likely the model thought the rule is broken; nil when it doesn't say.
        public var probability: Double?
        /// The model's reason, or why the file wasn't judged.
        public var note: String?
    }

    public struct Result: Codable, Sendable, Equatable {
        /// `failed`, `notJudged`, `unsure` or `passed`.
        public var status: String
        /// Every file that didn't pass, worst first.
        public var files: [File]
        public var passedFiles: Int
        public var skippedBinary: Int
        /// Lockfiles that none of the check's patterns names. Nil from a
        /// server that doesn't skip them.
        public var skippedLockfiles: Int?
    }

    public struct Check: Codable, Sendable, Equatable {
        public var name: String
        public var question: String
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

/// Which files the answer covers, for what the file list doesn't show.
public func decisionCheckCoverage(_ result: DecisionChecksState.Result) -> String {
    var parts: [String] = []
    if result.passedFiles > 0 { parts.append("\(result.passedFiles) passed") }
    if result.skippedBinary > 0 { parts.append("\(result.skippedBinary) binary skipped") }
    if let locks = result.skippedLockfiles, locks > 0 {
        parts.append("\(locks) \(locks == 1 ? "lockfile" : "lockfiles") skipped")
    }
    let nothingJudged = result.files.isEmpty && result.passedFiles == 0
    if parts.isEmpty { return nothingJudged ? "No changed file matches its paths." : "" }
    return "Files: \(parts.joined(separator: ", "))\(nothingJudged ? ", so nothing was judged" : "")."
}

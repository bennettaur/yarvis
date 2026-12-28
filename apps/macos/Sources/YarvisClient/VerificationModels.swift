import Foundation

// The verification report and mutation testing shapes, from the web's
// `src/lib/reviewWorkspaces/{verification,mutation}.ts` and the server's
// `reviewWorkspaces/checklist.ts`. All of the report's text is model-written
// from the PR's code, so it is shown as plain text, never Markdown.

/// What the second opinion made of another check's finding. It only adds to
/// the finding: a disagreement never lowers or hides one.
public struct FindingOpinion: Codable, Sendable, Equatable, Hashable {
    /// "agree", "disagree" or "unsure".
    public var verdict: String
    public var reason: String
    /// The code that backs the verdict.
    public var path: String?
    public var line: Int?
    /// The text of the line it cites, as the server found it there.
    public var quote: String?
    /// True when the check that found it ran on the second opinion's model.
    public var sameModel: Bool?

    public var label: String {
        switch verdict {
        case "agree": return "Second opinion agrees"
        case "disagree": return "Second opinion disagrees"
        default: return "Second opinion is unsure"
        }
    }
}

/// The check that judges the others' findings; its own are what they missed.
public struct SecondOpinionCheck: Codable, Sendable, Equatable {
    public struct RanOn: Codable, Sendable, Equatable {
        public var harness: String
        public var model: String
    }

    /// `outdated` counts verdicts on checks that have run again since.
    public struct Tally: Codable, Sendable, Equatable {
        public var agree: Int
        public var disagree: Int
        public var unsure: Int
        public var outdated: Int
    }

    public var status: String
    public var findings: [VerificationFinding]
    /// Findings it was given and didn't answer on.
    public var unjudged: Int
    public var ranOn: RanOn
    /// The checks it judged that ran on its own model.
    public var sameModelSections: [String]
    public var tally: Tally

    /// Set when it shares a model with a check it judged.
    public var sameModelWarning: String? { secondOpinionSameModelText(sameModelSections) }

    /// What it made of the other checks' findings, and what it ran on.
    public var summary: [String] {
        var lines = [
            "Ran on \(ranOn.model) with the \(ranOn.harness) harness. Of the other checks' findings, it agrees with \(tally.agree), disagrees with \(tally.disagree) and is unsure about \(tally.unsure).",
        ]
        if let sameModelWarning { lines.append(sameModelWarning) }
        if unjudged > 0 { lines.append("It gave no verdict on \(unjudged) it was given.") }
        if tally.outdated > 0 {
            lines.append("\(tally.outdated) of its verdicts are about results that have been replaced since, so they aren't shown.")
        }
        return lines
    }
}

/// The warning that the second opinion runs on the model of the checks named, or nil when it shares none.
public func secondOpinionSameModelText(_ sections: [String]) -> String? {
    if sections.isEmpty { return nil }
    let labels = sections.map { key in ReposRules.reportSections.first { $0.key == key }?.label ?? key }
    return "Same model as \(labels.joined(separator: ", ")), so it may share their blind spots."
}

/// A finding's text with its fix, for a comment. Mirrors the server's review drafts.
private func commentText(_ detail: String, fix: String?) -> String {
    guard let fix, !fix.isEmpty else { return detail }
    return detail.isEmpty ? "Suggested fix: \(fix)" : "\(detail)\n\nSuggested fix: \(fix)"
}

/// The same as the web stores it with feedback and shows it. Mirrors its `withFix`.
private func textWithFix(_ detail: String, fix: String?) -> String {
    guard let fix, !fix.isEmpty else { return detail }
    return "\(detail)\nSuggested fix: \(fix)"
}

/// What the session that wrote the PR said to a finding before opening it. It
/// only adds to the finding: the reviewer judges the reason.
public struct SessionAnswer: Codable, Sendable, Equatable, Hashable {
    public static let disagreesLabel = "Coding session disagrees"

    /// "disagree".
    public var answer: String
    public var reason: String
}

public struct VerificationFinding: Codable, Sendable, Equatable, Hashable {
    public var title: String
    public var detail: String
    /// "high", "medium" or "low".
    public var severity: String
    public var path: String?
    public var line: Int?
    /// The other lists that reported the same problem; see `findingListLabel`.
    public var alsoIn: [String]?
    /// Nil when no second opinion judged it.
    public var secondOpinion: FindingOpinion?
    /// Set when the coding session that wrote the PR disagreed with it before opening the PR.
    public var sessionAnswer: SessionAnswer?
    /// What would put it right. Nil on older reports, which say it in `detail`.
    public var fix: String?
    /// The text of the line it cites, as the server found it there.
    public var quote: String?
    /// The server found no line for what it quotes, so it has none to open or post on.
    public var noLine: Bool?
    /// Set by the server when the second opinion's disproof or the reviewer's rejection takes it out of view.
    public var folded: Bool?
    /// Set by the server when the reviewer rejected it, or one like it.
    public var rejectedBefore: RejectedBefore?

    public var commentDetail: String { commentText(detail, fix: fix) }
    public var detailWithFix: String { textWithFix(detail, fix: fix) }
}

/// The reviewer's rejections that match a finding, on this run or an earlier one.
public struct RejectedBefore: Codable, Sendable, Equatable, Hashable {
    /// What to clear to take one of them back.
    public struct Answer: Codable, Sendable, Equatable, Hashable {
        public var runId: String
        public var section: String
        public var kind: String
        public var itemKey: String
        public var item: FeedbackItem
    }

    /// The closest one's, then the newest's.
    public var reason: String?
    /// Empty when they were only of findings like it.
    public var answers: [Answer]
    /// Set when they are why the finding is out of view. Without it they are only noted on it.
    public var folds: Bool?

    public var note: String { answers.isEmpty ? "You rejected one like this before" : "You rejected this before" }
}

/// One check's verdict and what it found.
public struct VerificationCheck: Codable, Sendable, Equatable {
    /// "pass", "issues", or "incomplete" when it found nothing but a command
    /// it asked for didn't run.
    public var status: String
    public var findings: [VerificationFinding]
    /// Why no agent ran, when the change gave the check nothing to look at.
    public var notNeeded: String?
}

/// A command the repo's instructions asked for, run by the server. `status` is
/// "passed", "failed", "not-run" or "couldnt-run".
public struct RepoCommand: Codable, Sendable, Equatable {
    public var argv: [String]
    public var why: String?
    public var status: String
    public var reason: String?
    /// Written by the PR's code: shown as plain text.
    public var output: String?

    /// It says nothing for the PR either way.
    public var hasNoResult: Bool { status == "not-run" || status == "couldnt-run" }

    public var statusLabel: String {
        switch status {
        case "passed": return "Passed"
        case "failed": return "Failed"
        case "couldnt-run": return "Couldn't run"
        default: return "Not run"
        }
    }
}

/// A step the repo's instructions gave that a read-only run couldn't take.
public struct SkippedStep: Codable, Sendable, Equatable {
    public var step: String
    public var reason: String
}

/// The instruction files the check followed, and the commit they came from.
public struct RepoInstructions: Codable, Sendable, Equatable {
    public var branch: String
    public var commit: String
    public var files: [String]
    public var omitted: Int

    public var sentence: String {
        let more = omitted > 0 ? ", and \(omitted) more left out" : ""
        let list = files.isEmpty ? "the repo has none" : files.joined(separator: ", ") + more
        return "Instructions from \(branch) at \(commit.prefix(7)): \(list)."
    }
}

/// The check that follows the repo's own instructions.
public struct RepoVerifyCheck: Codable, Sendable, Equatable {
    public var status: String
    public var findings: [VerificationFinding]
    public var instructions: RepoInstructions?
    public var commands: [RepoCommand]?
    public var skipped: [SkippedStep]?
}

/// The check that follows the user's playbook for the repo.
public struct PlaybookVerifyCheck: Codable, Sendable, Equatable {
    public var status: String
    public var findings: [VerificationFinding]
    public var skipped: [SkippedStep]?
}

/// The malicious-intent check, plus what the server's fixed rules found.
public struct MaliceCheck: Codable, Sendable, Equatable {
    public var status: String
    public var findings: [VerificationFinding]
    public var tripwires: [VerificationTripwire]?
    public var tripwiresOmitted: Int?
}

/// `kind` is "build", "binary", "hidden-text", "opaque-blob" or "test-tampering".
public struct VerificationTripwire: Codable, Sendable, Equatable, Hashable {
    public var kind: String
    public var path: String
    public var line: Int?
    public var note: String
}

public struct VerificationConcern: Codable, Sendable, Equatable, Hashable {
    public var title: String
    public var detail: String
    public var path: String?
    public var line: Int?
    /// The other lists that reported the same problem; see `findingListLabel`.
    public var alsoIn: [String]?
    /// Nil when no second opinion judged it.
    public var secondOpinion: FindingOpinion?
    /// Set when the coding session that wrote the PR disagreed with it before opening the PR.
    public var sessionAnswer: SessionAnswer?
    /// The change that would resolve or contain it; may be empty.
    public var fix: String?
    /// The text of the line it cites, as the server found it there.
    public var quote: String?
    /// The server found no line for what it quotes, so it has none to open or post on.
    public var noLine: Bool?
    /// "high", "medium" or "low". Nil on a report from before concerns carried it.
    public var severity: String?
    /// Set by the server when the second opinion's disproof or the reviewer's rejection takes it out of view.
    public var folded: Bool?
    /// Set by the server when the reviewer rejected it, or one like it.
    public var rejectedBefore: RejectedBefore?

    public var commentDetail: String { commentText(detail, fix: fix) }
    public var detailWithFix: String { textWithFix(detail, fix: fix) }
}

/// A place in the code backing a claim: the test that proves a change, or the guard that contains it.
public struct VerificationProof: Codable, Sendable, Equatable, Hashable {
    public var text: String
    public var path: String?
    public var line: Int?

    public init(text: String, path: String? = nil, line: Int? = nil) {
        self.text = text
        self.path = path
        self.line = line
    }
}

/// A control that limits a risk. `addresses` is the title of the concern or
/// change it limits, empty when the agent didn't say.
public struct VerificationMitigation: Codable, Sendable, Equatable, Hashable, ExpressibleByStringLiteral {
    public var text: String
    public var addresses: String
    public var path: String?
    public var line: Int?

    public init(text: String, addresses: String = "", path: String? = nil, line: Int? = nil) {
        self.text = text
        self.addresses = addresses
        self.path = path
        self.line = line
    }

    public init(stringLiteral value: String) { self.init(text: value) }

    /// A report from before mitigations were tied to a risk stores a bare string.
    public init(from decoder: Decoder) throws {
        if let text = try? decoder.singleValueContainer().decode(String.self) {
            self.init(text: text)
            return
        }
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.init(text: try c.decode(String.self, forKey: .text),
                  addresses: try c.decodeIfPresent(String.self, forKey: .addresses) ?? "",
                  path: try c.decodeIfPresent(String.self, forKey: .path),
                  line: try c.decodeIfPresent(Int.self, forKey: .line))
    }
}

/// A scored change from the server's `verify/impact.rs`. `band` is 1–5.
public struct VerificationChange: Codable, Sendable, Equatable, Hashable {
    /// "passive", "reorganization", "addition", "removal", "interface" or "logic".
    public var kind: String
    public var title: String
    /// "leaf", "local", "shared" or "core".
    public var reach: String
    /// "proven", "partial" or "unproven".
    public var evidence: String
    public var sensitive: Bool
    public var `internal`: Bool?
    public var count: Int
    /// What a reviewer should confirm; empty below the attention band.
    public var check: String
    public var path: String?
    public var line: Int?
    public var band: Int
    /// The test that shows it works. Nil when there is none, and on older reports.
    public var proof: VerificationProof?
    /// What to add to the PR to prove or contain it; empty or nil for a proven change.
    public var fix: String?
}

public struct VerificationImpact: Codable, Sendable, Equatable {
    public var band: Int
    /// Below `band` when the number of changes raised it.
    public var highestChangeBand: Int
    public var load: Double
    public var raisedByVolume: Double
    /// Keyed by change kind.
    public var counts: [String: Int]
    /// Highest band first.
    public var changes: [VerificationChange]
    /// The band with no change proven: the risk before the PR's tests count. Nil on older reports.
    public var potentialBand: Int?
}

public struct VerificationRisk: Codable, Sendable, Equatable {
    /// "low", "medium" or "high".
    public var level: String
    public var clientImpact: String
    public var mitigations: [VerificationMitigation]
    public var concerns: [VerificationConcern]
    public var impact: VerificationImpact?
}

public struct VerificationMustRead: Codable, Sendable, Equatable, Hashable {
    public struct Flag: Codable, Sendable, Equatable, Hashable {
        public var note: String
        public var line: Int?
    }

    public var path: String
    /// What the file's change does or is trying to do. Older reports lack it.
    public var purpose: String?
    public var reason: String
    public var lines: LineRange?
    public var flags: [Flag]?
    /// What goes wrong if a mistake here is missed. Nil or empty on older reports.
    public var why: String?
}

/// Which changed files the run's agents read, counted by the server. When
/// counting failed the server sends only `{unknown: true}`.
public struct ReportCoverage: Codable, Sendable, Equatable {
    public struct Skimmed: Codable, Sendable, Equatable, Hashable {
        public var path: String
        public var kind: String
    }

    public struct NotExamined: Codable, Sendable, Equatable, Hashable {
        public var path: String
        public var reason: String
    }

    public struct LaneGap: Codable, Sendable, Equatable, Hashable {
        public var check: String
        public var paths: [String]
    }

    public var unknown: Bool?
    public var examined: Int?
    public var total: Int?
    public var skimmed: [Skimmed]?
    public var notExamined: [NotExamined]?
    public var laneGaps: [LaneGap]?

    public var isKnown: Bool { unknown != true && examined != nil }
}

/// The flow the change sits in. It has no `graph` and an empty `mermaid` when
/// there was none to draw.
public struct VerificationFlow: Codable, Sendable, Equatable {
    public var title: String
    public var explanation: String
    /// An older report's drawing, as a Mermaid flowchart.
    public var mermaid: String
    /// An older report's drawing was over the size limit, so it was dropped.
    public var tooLarge: Bool?
    /// Its steps, the changed ones marked by the server from the diff.
    public var graph: PrGuideGraph?
}

/// `rating` is "no-simpler", "simpler", "much-simpler" or "unrated".
public struct VerificationApproach: Codable, Sendable, Equatable {
    public var rating: String
    public var reason: String
    public var alternative: String
    public var path: String?
    public var line: Int?
}

/// "none" is for a theme no mistake in can hurt anyone: accurate docs, tests, a passive rename.
public func themeRiskLabel(_ risk: String) -> String { risk == "none" ? "no risk" : "\(risk) risk" }

public struct ChangeTheme: Codable, Sendable, Equatable, Hashable {
    public struct File: Codable, Sendable, Equatable, Hashable {
        public var path: String
        public var lines: LineRange?
    }

    public var title: String
    public var description: String
    /// "none", "low", "medium" or "high".
    public var risk: String
    /// "core", "supporting" or "outlier".
    public var cohesion: String
    /// For an outlier, what to ask the author; empty otherwise.
    public var question: String
    public var files: [File]
    /// What breaks, and for whom, if the theme is wrong. Nil on older reports.
    public var riskWhy: String?
    /// What in the PR shows the risk is handled. Nil on older reports.
    public var proofs: [VerificationProof]?
    /// What the proofs leave uncovered, as what to add. Nil on older reports.
    public var unmitigated: String?

    public var riskLabel: String { themeRiskLabel(risk) }
}

public struct VerificationChangeMap: Codable, Sendable, Equatable {
    public var intent: String
    public var themes: [ChangeTheme]
    /// Changed files no theme names.
    public var unmapped: [String]
}

/// What running a claim's test on the base and head showed.
public struct ClaimProof: Codable, Sendable, Equatable, Hashable {
    /// "proved", "weak", "unchanged", "not-proved", "failed", "flaky", "couldnt-run" or "not-run".
    public var outcome: String
    public var reason: String
    /// False once the PR has moved past the commit it ran on; it counts for nothing then.
    public var current: Bool

    /// Its test ran on this head and didn't show the claim, so it counts against it.
    public var isWrong: Bool { current && ["not-proved", "failed", "flaky"].contains(outcome) }

    public var label: String { Self.labels[outcome] ?? outcome }

    static let labels = [
        "proved": "Proved",
        "weak": "Weaker proof",
        "unchanged": "Unchanged",
        "not-proved": "Not proved",
        "failed": "Test fails",
        "flaky": "Flaky test",
        "couldnt-run": "Couldn't run",
        "not-run": "Not run",
    ]
}

public struct VerificationClaim: Codable, Sendable, Equatable, Hashable {
    public var claim: String
    /// "title", "description", or a ticket's key.
    public var source: String
    /// "verified", "partial", "missing", "contradicted" or "unverifiable".
    public var status: String
    public var evidence: String
    public var path: String?
    public var line: Int?
    /// For an unmet claim, the list holding a finding about the same problem
    /// (see `findingListLabel`). That finding is the one drafted as a comment.
    public var coveredBy: String?
    /// Set when the coding session that wrote the PR disagreed with it before opening the PR.
    public var sessionAnswer: SessionAnswer?
    /// How well the code backs it: "tested", "argued" or "unverified". Nil on a
    /// report from before the claim ledger.
    public var support: String?
    /// The test that checks it, on a "tested" claim.
    public var test: TestPlace?
    public var proof: ClaimProof?
    /// A test that could show it, which the reviewer can have run.
    public var proofTest: ProofTest?
    /// What the code does that this claim accounts for.
    public var behaviours: [SeenBehaviour]?

    public struct TestPlace: Codable, Sendable, Equatable, Hashable {
        public var path: String
        public var line: Int?
    }

    public struct ProofTest: Codable, Sendable, Equatable, Hashable {
        public var name: String
        public var reason: String
        public var slow: Bool?
        /// It checks something the change leaves alone, so it should pass either way.
        public var keepsBehaviour: Bool?

        public var summary: String {
            let speed = slow.map { $0 ? " (slow)" : " (quick)" } ?? ""
            return "\(name): \(reason)\(speed)"
        }
    }

    /// The proof that counts against it.
    public var wrongProof: ClaimProof? { proof.flatMap { $0.isWrong ? $0 : nil } }

    /// The check it came from: the claim ledger, or the Claims check it replaced.
    public var sourceLabel: String { support?.isEmpty == false ? claimLedgerLabel : "Claims" }
}

public struct VerificationClaims: Codable, Sendable, Equatable {
    public struct Ticket: Codable, Sendable, Equatable, Hashable {
        public var key: String
        public var title: String
        public var url: String
    }

    public var items: [VerificationClaim]
    /// Unfinished work no claim covers.
    public var gaps: [VerificationFinding]
    public var tickets: [Ticket]?
    /// Tickets named but not read, and why.
    public var ticketNotes: [String]?
    /// What no claim accounts for: a place to look deeper, not a problem. Nil on
    /// a report from before the claim ledger.
    public var unclaimed: [SeenBehaviour]?
    /// Claims past the limit or passed over, any of which could cover something in `unclaimed`.
    public var claimsNotMatched: Int?
    /// What the ledger missed, left out or saw too much of.
    public var blindNotes: [String]?

    /// What the section is called: the claim ledger, or the Claims check it replaced.
    public var label: String { unclaimed != nil ? claimLedgerLabel : "Claims" }

    /// With claims left unmatched, one of them may cover what `unclaimed` lists.
    public var unclaimedLabel: String {
        (claimsNotMatched ?? 0) > 0 ? "No listed claim covers this" : "Not in the description"
    }
}

public let claimLedgerLabel = "Claim ledger"

/// Each section's newest result put together. A section with no result is absent.
public struct VerificationReport: Codable, Sendable, Equatable {
    public var summary: String?
    /// The server leaves it out when there is no summary result.
    public var mustRead: [VerificationMustRead]?
    public var changeMap: VerificationChangeMap?
    public var claims: VerificationClaims?
    public var risk: VerificationRisk?
    public var malice: MaliceCheck?
    public var security: VerificationCheck?
    public var rollout: VerificationCheck?
    public var externalServices: VerificationCheck?
    public var tests: VerificationCheck?
    public var complexity: VerificationCheck?
    public var performance: VerificationCheck?
    public var comments: VerificationCheck?
    public var observability: VerificationCheck?
    public var quality: VerificationCheck?
    public var bugs: VerificationCheck?
    public var improvements: VerificationCheck?
    public var repoVerify: RepoVerifyCheck?
    public var playbookVerify: PlaybookVerifyCheck?
    public var secondOpinion: SecondOpinionCheck?
    public var approach: VerificationApproach?
    public var flow: VerificationFlow?
    public var coverage: ReportCoverage?

    /// The findings-only checks by key; the malicious-intent check's findings
    /// come from `malice`, and the second opinion's from `secondOpinion`.
    public func check(_ key: String) -> VerificationCheck? {
        switch key {
        case "malice": return malice.map { VerificationCheck(status: $0.status, findings: $0.findings) }
        case "security": return security
        case "rollout": return rollout
        case "externalServices": return externalServices
        case "tests": return tests
        case "complexity": return complexity
        case "performance": return performance
        case "comments": return comments
        case "observability": return observability
        case "quality": return quality
        case "repoVerify": return repoVerify.map { VerificationCheck(status: $0.status, findings: $0.findings) }
        case "bugs": return bugs
        case "improvements": return improvements
        case "playbookVerify": return playbookVerify.map { VerificationCheck(status: $0.status, findings: $0.findings) }
        case "secondOpinion": return secondOpinion.map { VerificationCheck(status: $0.status, findings: $0.findings) }
        default: return nil
        }
    }
}

/// What the agents won't read whole.
public struct VerificationSize: Codable, Sendable, Equatable {
    public var binary: [String]
    public var truncated: [String]
    public var skimmed: [String]
}

/// A run's state, without its answer. `status` is "running", "succeeded",
/// "failed" or "cancelled".
public struct ChecklistRun: Codable, Sendable, Equatable {
    public var id: String
    public var status: String
    /// this server is running it, so its events can be followed.
    public var live: Bool
    public var headSha: String?
    /// True when `headSha` is the PR's head now, or nothing it read has changed since,
    /// and the PR's text is what it read.
    public var current: Bool
    /// True when it ran before the PR opened and read a description the PR didn't open with.
    public var storyOutdated: Bool?
    public var error: String?
    public var costUsd: Double?
    public var startedAt: String
    public var finishedAt: String?
    /// Why its answer covers only part of the change, on a result where it does.
    public var incomplete: String?
    /// The commit the answer is from, when nothing the check read has changed since.
    public var reusedFrom: String?
}

public struct ChecklistItem: Codable, Sendable, Equatable {
    /// One of `VerificationSections.all`.
    public var section: String
    /// "understand", "correctness", "risk" or "maintainability".
    public var theme: String
    public var label: String
    public var description: String
    /// The newest run that wrote this section, whatever its outcome.
    public var latest: ChecklistRun?
    /// The newest run that answered for it: the one the report shows.
    public var result: ChecklistRun?
}

/// The runs whose results the Verification tab shows. The flow diagram has a
/// tab of its own.
public func shownVerificationRuns(_ items: [ChecklistItem]) -> [String] {
    var seen: Set<String> = []
    return items.compactMap { $0.section == "flow" ? nil : $0.result?.id }.filter { seen.insert($0).inserted }
}

public struct VerificationChecklist: Codable, Sendable, Equatable {
    public struct Theme: Codable, Sendable, Equatable, Hashable {
        public var id: String
        public var label: String
    }

    public var headSha: String?
    public var themes: [Theme]
    /// In report order.
    public var items: [ChecklistItem]
    public var report: VerificationReport?
    /// Nil until the PR is ready to read.
    public var size: VerificationSize?
    /// The tickets named for the newest run that read tickets, to offer again.
    public var namedTickets: [String]
    /// The sections the PR's repo runs when none are picked.
    public var defaultSections: [String]?
    /// Set while the second opinion waits for the checks, or runs.
    public var secondOpinionPending: Bool?
    /// What would stop a finding in the report from recurring, newest first.
    public var prevention: [PreventionSuggestion]?
    /// What looking for those cost at this head, over every run.
    public var preventionCostUsd: Double?
    /// Set when a session on those would run on an agent whose tools Yarvis can't limit.
    public var preventionUnlimitedTools: Bool?
    /// The newest run of the shown claims' tests. Its results are on the claims.
    public var claimProof: ClaimProofRun?
}

public struct ClaimProofRun: Codable, Sendable, Equatable {
    public var id: String
    /// "running", "succeeded", "failed" or "cancelled".
    public var status: String
    /// Why no test ran.
    public var error: String?
    public var current: Bool
}

/// A check that would have caught some of the report's findings.
public struct PreventionSuggestion: Codable, Sendable, Equatable, Identifiable {
    public struct Finding: Codable, Sendable, Equatable {
        public var section: String
        public var title: String
        public var path: String?
        public var line: Int?
    }

    public struct JoinedCheck: Codable, Sendable, Equatable {
        public var name: String
        public var path: String
        public var line: Int
    }

    public struct PastCase: Codable, Sendable, Equatable {
        public var pr: PrRef
        public var title: String
        public var path: String?
        public var line: Int?
    }

    public struct Place: Codable, Sendable, Equatable {
        public var path: String
        public var line: Int
    }

    public var id: String
    /// "lint-rule", "hook", "test" or "custom-tool".
    public var kind: String
    public var change: String
    /// The report's findings it would have caught, most severe first.
    public var findings: [Finding]
    /// The command it joins, and the line that defines it.
    public var check: JoinedCheck
    /// Problems on the repo's other PRs that the reviewer agreed with.
    public var pastCases: [PastCase]
    public var falseAlarms: [Place]
    /// The reviewer sent it to a session.
    public var started: Bool
    /// The session's workspace, until it is deleted.
    public var workspaceId: String?

    public var kindLabel: String { Self.kindLabels[kind] ?? kind }

    static let kindLabels = [
        "lint-rule": "a lint rule", "hook": "a hook", "test": "a test", "custom-tool": "a custom check",
    ]

    /// How often it came up and what it would cost, as "seen on 2 other PRs · …".
    public var facts: String {
        let prs = Set(pastCases.map(\.pr)).count
        var parts = ["seen on \(reportPlural(prs, "other PR", "other PRs"))"]
        if !falseAlarms.isEmpty { parts.append(reportPlural(falseAlarms.count, "likely false alarm", "likely false alarms")) }
        parts.append("runs in \(check.name)")
        return parts.joined(separator: " · ")
    }
}

/// The claims whose tests can be run at this commit, and their newest run.
public struct ClaimTests: Sendable, Equatable {
    public var headSha: String
    public var claimsRunId: String
    public var runnable: [VerificationClaim]
    public var run: ClaimProofRun?

    /// A start the server refused, with the claims and newest run it was asked for with.
    public struct StartFailure: Sendable, Equatable {
        var headSha: String
        var claimsRunId: String
        var runId: String?
        var message: String

        public init(_ tests: ClaimTests, message: String) {
            headSha = tests.headSha
            claimsRunId = tests.claimsRunId
            runId = tests.run?.id
            self.message = message
        }
    }

    /// Nil without a claims result for the PR's head.
    public init?(_ checklist: VerificationChecklist) {
        guard let head = checklist.headSha, let result = checklist.items.first(where: { $0.section == "claims" })?.result,
              result.current else { return nil }
        headSha = head
        claimsRunId = result.id
        runnable = (checklist.report?.claims?.items ?? []).filter { $0.proofTest != nil }
        run = checklist.claimProof
    }

    /// How many haven't been run on this commit.
    public var unproven: Int {
        runnable.filter { $0.proof?.current != true || $0.proof?.outcome == "not-run" }.count
    }

    /// Why the tests didn't run. A refused start says nothing about another commit's claims or a later run.
    public func failure(_ start: StartFailure?) -> String? {
        if let start, start.headSha == headSha, start.claimsRunId == claimsRunId, start.runId == run?.id {
            return start.message
        }
        return run?.error
    }

    /// The last run left no claim to try again.
    public var isDone: Bool {
        guard let run else { return false }
        return run.status != "running" && run.error == nil && unproven == 0
    }

    /// Once done, running them again is a detail of the claims, if any are listed.
    public func isInFold(of claims: [VerificationClaim]) -> Bool { isDone && !claims.isEmpty }

    public var title: String {
        let count = runnable.count
        if unproven == 0 { return "Run the claims' tests again" }
        if unproven < count { return "\(unproven) of \(count) claims' tests haven't run yet" }
        return count == 1 ? "1 claim has a test that could prove it" : "\(count) claims have a test that could prove them"
    }
}

/// The report's sections, in report order, as the server lists them.
public enum VerificationSections {
    public static let checks = ["malice", "security", "rollout", "externalServices", "bugs", "tests", "complexity", "performance", "comments", "observability", "quality", "repoVerify", "playbookVerify", "improvements", "secondOpinion"]
    public static let all = ["summary", "changeMap", "claims", "risk"] + checks + ["approach", "flow"]
    /// The checks that follow instructions written for the repo.
    public static let repoSections = ["repoVerify", "playbookVerify"]
    /// What runs when none are picked, for a repo with no checks of its own
    /// picked: everything but the diagram, the simpler-approach rating, the
    /// second opinion, which judges the others once they have finished, and the repo's own checks.
    public static let defaults = all.filter { !(["flow", "approach", "secondOpinion"] + repoSections).contains($0) }
    /// Mirrors the server's `MAX_NAMED_TICKETS`.
    public static let maxNamedTickets = 5
}

public struct StartedCheck: Codable, Sendable, Equatable {
    public var section: String
    public var runId: String
    /// True when nothing new started: a run was already going, or the last result was reused.
    public var existing: Bool
    /// Its last result is shown again, since nothing it read has changed.
    public var reused: Bool?
}

public struct StartedVerification: Codable, Sendable, Equatable {
    public struct Failure: Codable, Sendable, Equatable {
        public var section: String
        public var error: String
    }

    public var runs: [StartedCheck]
    public var failed: [Failure]
}

/// A model and effort for every check of one run, over the Settings choice.
public struct VerificationRunChoice: Sendable, Equatable {
    /// "sonnet", "opus" or "haiku".
    public var model: String?
    /// "low", "medium", "high", "xhigh" or "max".
    public var effort: String?

    public init(model: String? = nil, effort: String? = nil) {
        self.model = model
        self.effort = effort
    }
}

/// `GET /api/pr-models/verification`: the tab reads the harnesses and the
/// Settings defaults from it.
public struct VerificationRunConfig: Codable, Sendable, Equatable {
    public struct Harness: Codable, Sendable, Equatable, Hashable {
        public var id: String
        public var name: String
        /// `claude-code`, `opencode` or `pi`.
        public var kind: String?
    }

    public struct SectionDefault: Codable, Sendable, Equatable, Hashable {
        public var section: String
        public var label: String
        public var model: String
        public var effort: String
    }

    /// 0 is no budget.
    public var maxBudgetUsd: Double
    public var harness: String?
    public var harnesses: [Harness]
    public var sectionDefaults: [SectionDefault]?
    /// The user's overrides, by section name.
    public var sections: [String: RunChoice]?
    /// By harness id: the `provider/model` an OpenCode or Pi harness runs each
    /// tier on, since a section's model is a Claude Code alias.
    public var harnessModels: [String: [String: String]]?
    /// The check that judges the others' findings, off until turned on.
    public var secondOpinion: SecondOpinionConfig?
    /// The checks that, with these settings, run on the second opinion's model.
    public var secondOpinionSameModel: [String]?
    /// Start a report for a PR a coding session links, when its commit has none.
    public var startOnLink: Bool?
}

public struct SecondOpinionConfig: Codable, Sendable, Equatable {
    public var enabled: Bool
    /// The harness it runs with; nil is the same one as the checks.
    public var harness: String?
}

// MARK: CI evidence and the stack above

public struct EvidenceEntry: Codable, Sendable, Equatable, Hashable {
    public var source: String
    public var title: String
    public var detail: String
    /// "high", "medium", "low" or "info".
    public var severity: String
    public var path: String?
    public var line: Int?
    public var url: String?
}

public struct EvidenceItem: Codable, Sendable, Equatable {
    /// "ci-checks", "code-scanning", "security-bots", "coverage-bots" or "other-bots".
    public var id: String
    public var theme: String
    public var label: String
    public var description: String
    public var summary: String
    /// "good", "warn", "bad" or "muted".
    public var tone: String
    public var entries: [EvidenceEntry]
    public var hiddenEntries: Int
    public var note: String?
}

/// CI checks, code scanning and bot comments for the PR's head.
public struct VerificationEvidence: Codable, Sendable, Equatable {
    public var headSha: String
    public var items: [EvidenceItem]
}

/// What the PRs stacked above this one change, so a finding they touch can say so.
public struct VerificationUpstack: Codable, Sendable, Equatable {
    public struct Layer: Codable, Sendable, Equatable {
        public struct File: Codable, Sendable, Equatable {
            public var path: String
            /// Nil when the whole file counts.
            public var ranges: [LineRange]?
        }

        public var number: Int
        public var url: String
        public var stale: Bool
        public var files: [File]
    }

    public var headSha: String?
    public var layers: [Layer]
    public var note: String?
}

// MARK: Mutation testing

public struct BaselineResult: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var id: String
    public var argv: [String]
    public var testFiles: [String]
    public var passed: Bool
    public var exitCode: Int?
    public var durationMs: Double
    public var testCount: Int?
    public var problem: String?
    public var excerpt: String?
}

public struct MutantResult: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var id: String
    public var path: String
    public var line: Int
    public var oldText: String
    public var newText: String
    public var description: String
    public var rationale: String?
    public var testCommandId: String?
    public var testFiles: [String]
    /// "killed", "survived", "timeout", "error", "uncovered" or "equivalent".
    public var outcome: String
    public var durationMs: Double?
    public var testCount: Int?
    public var evidence: String
}

public struct MutationExecution: Codable, Sendable, Equatable {
    public var baselines: [BaselineResult]
    public var positiveControls: [MutantResult]?
    public var mutants: [MutantResult]
    public var planned: Int?
}

public struct MutationSummary: Codable, Sendable, Equatable {
    public var killed: Int
    public var survived: Int
    public var timeouts: Int
    public var errors: Int
    public var uncovered: Int
    public var equivalent: Int
    public var valid: Int
    public var killRate: Double?
    /// "strong", "mixed", "weak" or "inconclusive".
    public var verdict: String
    public var notes: [String]
}

public struct MutationFinding: Codable, Sendable, Equatable, Hashable {
    public var mutantId: String
    public var path: String
    public var line: Int
    public var title: String
    public var detail: String
    public var severity: String
    public var suggestion: String
}

public struct MutationRun: Codable, Sendable, Equatable {
    public var id: String
    public var headSha: String
    /// "running", "succeeded", "failed" or "cancelled".
    public var status: String
    /// "copying", "planning", "baseline", "control", "mutants", "explaining" or "done".
    public var phase: String
    public var execution: MutationExecution?
    public var summary: MutationSummary?
    public var findings: [MutationFinding]?
    public var error: String?
    public var costUsd: Double?
    public var startedAt: String
    public var finishedAt: String?
    public var isCurrentHead: Bool
    public var live: Bool

    /// The score, when a pass has finished for the PR's head.
    public var currentSummary: MutationSummary? { isCurrentHead && status == "succeeded" ? summary : nil }
}

public struct MutationTestingState: Codable, Sendable, Equatable {
    public struct Blocked: Codable, Sendable, Equatable {
        public var reason: String
        /// The repo has no setup script, so starting means agreeing to run the PR's tests as they are.
        public var needsTestConfirmation: Bool?
    }

    public var run: MutationRun?
    public var headSha: String?
    public var blocked: Blocked?
    public var sandboxNotes: String
}

public struct StartedMutation: Codable, Sendable, Equatable {
    public var runId: String
    public var existing: Bool
}

public struct MutationTestingConfig: Codable, Sendable, Equatable {
    public var planningModel: String?
    /// 0 is no budget, here and for the explanation.
    public var planningBudgetUsd: Double
    public var explanationModel: String?
    public var explanationBudgetUsd: Double
    public var maxMutants: Int
    public var testTimeoutCapSeconds: Int

    /// What the tab shows when the config can't be read.
    public static let defaults = MutationTestingConfig(
        planningModel: "sonnet", planningBudgetUsd: 0, explanationModel: "sonnet", explanationBudgetUsd: 0,
        maxMutants: 12, testTimeoutCapSeconds: 300)
}

/// One event of a mutation pass (`…/mutation-testing/progress`). Replay
/// repeats results, so whoever folds them upserts by id.
public enum MutationProgressEvent: Sendable, Equatable {
    case phase(String, agentRunId: String?)
    /// `phase` is "planning" or "explaining".
    case agent(phase: String, event: AgentRunEvent)
    case baseline(BaselineResult)
    case mutant(MutantResult, index: Int, total: Int, control: Bool)
    case error(String)
    case done(status: String)

    public static func decode(_ json: Data) throws -> MutationProgressEvent {
        let decoder = JSONDecoder()
        let v = try decoder.decode(JSONValue.self, from: json)
        func field<T: Decodable>(_ type: T.Type, _ key: String) throws -> T {
            guard let raw = v[key] else { throw YarvisError.badResponse }
            return try decoder.decode(T.self, from: JSONEncoder().encode(raw))
        }
        switch v["type"]?.stringValue {
        case "phase": return .phase(v["phase"]?.stringValue ?? "", agentRunId: v["agentRunId"]?.stringValue)
        case "agent":
            guard let event = v["event"] else { throw YarvisError.badResponse }
            return .agent(phase: v["phase"]?.stringValue ?? "", event: try AgentRunEvent.decode(event))
        case "baseline": return .baseline(try field(BaselineResult.self, "result"))
        case "mutant":
            return .mutant(try field(MutantResult.self, "result"), index: try field(Int.self, "index"),
                           total: try field(Int.self, "total"), control: (try? field(Bool.self, "control")) ?? false)
        case "error": return .error(v["message"]?.stringValue ?? "")
        case "done": return .done(status: v["status"]?.stringValue ?? "")
        default: throw YarvisError.badResponse
        }
    }
}

// MARK: What the report says about a file

/// What each check is called, in the report, on the diff and in drafted comments.
public let verificationCheckLabels: [String: String] = [
    "malice": "Malicious intent",
    "security": "Security",
    "rollout": "Rollout",
    "externalServices": "External services",
    "tests": "Test quality",
    "complexity": "Complexity",
    "performance": "Performance",
    "comments": "Comment quality",
    "observability": "Observability",
    "quality": "Code quality",
    "bugs": "Bugs",
    "improvements": "Improvements",
    "repoVerify": "Repo verification",
    "playbookVerify": "Playbook verification",
    "secondOpinion": "Second opinion",
]

/// What the report calls each list a problem can be reported in: a check's
/// findings, unfinished work (`gaps`) or risk concerns (`concerns`). Mirrors
/// the web's `findingListLabel`; the keys are the server's `FindingList::key`.
public func findingListLabel(_ key: String) -> String? {
    switch key {
    case "gaps": return "Unfinished work"
    case "concerns": return "Risk"
    default: return verificationCheckLabels[key]
    }
}

/// The other sections that reported a problem, by name, or "" when none did.
public func alsoInLabels(_ alsoIn: [String]?) -> String {
    (alsoIn ?? []).compactMap(findingListLabel).joined(separator: ", ")
}

public let claimStatusLabels: [String: String] = [
    "verified": "Verified",
    "partial": "Partial",
    "missing": "Missing",
    "contradicted": "Contradicted",
    "unverifiable": "Can't tell",
]

/// A claim the code doesn't fully meet.
public func isUnmetClaim(_ status: String) -> Bool {
    ["partial", "missing", "contradicted"].contains(status)
}

/// One thing the report says about a line of a file. Model-written, so
/// shown as plain text.
public struct FileNote: Sendable, Equatable, Hashable {
    /// The check that raised it, "Risk", "Unfinished work", "Claim …", or
    /// "Looks off" for a must-read's flag.
    public var source: String
    public var title: String
    public var detail: String?
    public var severity: String?
    public var line: Int

    /// The hover text for the line it marks.
    public var hoverText: String {
        let severity = severity.map { " (\($0))" } ?? ""
        return "\(source)\(severity): \(title)\(detail.map { ". \($0)" } ?? "")"
    }
}

/// The report's findings, risk concerns, unmet claims and must-read flags
/// that cite a line of `path`, in line order. One with no line stays in the
/// report alone.
public func fileNotes(_ report: VerificationReport?, path: String) -> [FileNote] {
    guard let report else { return [] }
    var notes: [FileNote] = []
    for flag in report.mustRead?.first(where: { $0.path == path })?.flags ?? [] {
        if let line = flag.line, line > 0 { notes.append(FileNote(source: "Looks off", title: flag.note, line: line)) }
    }
    for c in report.risk?.concerns ?? [] where c.path == path && c.folded != true {
        if let line = c.line, line > 0 { notes.append(FileNote(source: "Risk", title: c.title, detail: c.detail, line: line)) }
    }
    // Skip a covered claim: its finding is already a note, so it would show twice.
    for c in report.claims?.items ?? [] where c.path == path && isUnmetClaim(c.status) && c.coveredBy == nil {
        if let line = c.line, line > 0 {
            let label = (claimStatusLabels[c.status] ?? c.status).lowercased()
            notes.append(FileNote(source: "Claim \(label)", title: c.claim, detail: c.evidence, line: line))
        }
    }
    for g in report.claims?.gaps ?? [] where g.path == path && g.folded != true {
        if let line = g.line, line > 0 {
            notes.append(FileNote(source: "Unfinished work", title: g.title, detail: g.detail, severity: g.severity,
                                  line: line))
        }
    }
    for key in VerificationSections.checks {
        for f in report.check(key)?.findings ?? [] where f.path == path && f.folded != true {
            if let line = f.line, line > 0 {
                notes.append(FileNote(source: verificationCheckLabels[key] ?? key, title: f.title, detail: f.detail,
                                      severity: f.severity, line: line))
            }
        }
    }
    // Stable, so notes on one line keep the order above.
    return notes.enumerated().sorted { ($0.element.line, $0.offset) < ($1.element.line, $1.offset) }.map(\.element)
}

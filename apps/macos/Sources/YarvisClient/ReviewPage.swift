import Foundation

// What the review page shows and in what order, from the verification report,
// the checklist and CI: the web's `src/lib/reviewWorkspaces/reviewPage.ts`.
// Every problem lands in one place: "Needs an answer", or one counted fold.
//
// What may be folded is a safety rule. Malicious-intent and security findings,
// and anything that keeps the verdict from being ready, always stay in view,
// and a rejection doesn't change that. The one exception is what the server
// marked `folded`: a low or medium finding the second opinion disproved or the
// reviewer rejected, on this run or an earlier one.

/// Most must-reads shown before the rest fold away.
private let maxReads = 4
/// How close two lines must be to be about the same place; the server's `NEARBY_LINES`.
private let nearbyLines = 3
/// The server's note on a provider that never has alerts; every other note is a gap.
private let noScanningNote = "This provider has no code scanning alerts."
/// The title the server gives a check whose agent never answered (`CHECK_FAILED_TITLE`).
private let checkFailedTitle = "Check did not complete"

public enum ReviewVerdict: String, Sendable, Equatable {
    case changesNeeded = "changes_needed"
    case ready
    case readFirst = "read_first"
    case unknown

    public var label: String {
        switch self {
        case .changesNeeded: return "Changes needed"
        case .ready: return "Ready"
        case .readFirst: return "No issues, worth a read"
        case .unknown: return "Can't tell yet"
        }
    }

    init(_ suggestion: ReviewSuggestion) {
        switch suggestion {
        case .requestChanges: self = .changesNeeded
        case .approve: self = .ready
        case .readFirst: self = .readFirst
        case .reviewDeeper, .runChecks: self = .unknown
        }
    }
}

private let supportLabels = ["tested": "Tested", "argued": "Argued", "unverified": "Unverified"]

extension VerificationClaim {
    /// What its test showed on this commit.
    public var proofOutcome: String? { proof?.current == true ? proof?.outcome : nil }

    /// What its badge says: how well it is backed when it holds, else what is wrong with it.
    public var badge: String {
        if let outcome = proofOutcome, let label = ClaimProof.labels[outcome],
           ["proved", "weak", "unchanged"].contains(outcome) {
            return label
        }
        let statusLabel = claimStatusLabels[status] ?? status
        guard let support, !support.isEmpty, status != "missing" else { return statusLabel }
        let supportLabel = supportLabels[support] ?? support
        if status == "partial" || (status == "contradicted" && support == "unverified") {
            return "\(statusLabel), \(supportLabel.lowercased())"
        }
        return status == "contradicted" ? statusLabel : supportLabel
    }
}

/// How many claims there are of each kind, as in "2 tested, 1 partial".
public func claimCounts(_ claims: [VerificationClaim]) -> String {
    countsInOrder(claims.map { c in
        (isUnmetClaim(c.status) ? claimStatusLabels[c.status] ?? c.status : c.badge).lowercased()
    }).map { "\($0.count) \($0.key)" }.joined(separator: ", ")
}

/// How often each key comes up, in the order they first do.
private func countsInOrder(_ keys: [String]) -> [(key: String, count: Int)] {
    var counts: [(key: String, count: Int)] = []
    for key in keys {
        if let at = counts.firstIndex(where: { $0.key == key }) { counts[at].count += 1 } else { counts.append((key, 1)) }
    }
    return counts
}

private func isSimplerWay(_ rating: String) -> Bool { rating == "simpler" || rating == "much-simpler" }

/// What the reviewer's feedback, posts and follow-up questions on an item are about.
public struct ItemTarget: Sendable, Equatable {
    public struct Place: Sendable, Equatable {
        public var path: String
        public var line: Int?
    }

    public var section: String
    /// The run it came from, when that isn't the one that wrote `section`.
    public var runId: String?
    /// How the section is named on a posted comment and in a follow-up question.
    public var sectionLabel: String
    public var kind: FeedbackKind
    /// Its title, path and line key the saved feedback, so they must not change.
    public var item: FeedbackItem
    /// "high", "medium" or "low", for a posted comment's tag.
    public var severity: String?
    /// Where a comment or question goes, when that isn't the item's own line.
    public var place: Place?
    public var lines: LineRange?
    public var canPost: Bool
    /// A risk the reviewer accepts, rather than a finding they agree with.
    public var risk = false
    public var ratings: [FeedbackRating] = []
}

public struct PageItem: Sendable, Equatable, Identifiable {
    /// What it was made from, for the parts only that kind has.
    public enum Source: Sendable, Equatable {
        case finding
        case concern(VerificationConcern)
        case claim
        case theme(ChangeTheme)
        case approach
        case evidence(from: String, entry: EvidenceEntry?)
        case risk([VerificationChange])
        case mutation(MutationRun)

        var name: String {
            switch self {
            case .finding: return "finding"
            case .concern: return "concern"
            case .claim: return "claim"
            case .theme: return "theme"
            case .approach: return "approach"
            case .evidence: return "evidence"
            case .risk: return "risk"
            case .mutation: return "mutation"
            }
        }
    }

    public struct Detail: Sendable, Equatable {
        public var label: String?
        public var text: String
    }

    public var id = ""
    /// Drives the order and the colour; `badge` is what is shown.
    public var severity: String
    public var badge: String
    public var title: String
    /// What goes wrong, then the fix.
    public var details: [Detail] = []
    public var path: String?
    public var line: Int?
    /// The server didn't find the code it quotes, so it names no line.
    public var noLine = false
    /// The checks that reported it, by name.
    public var foundBy: [String]
    /// False when its check last answered at an older commit, whose lines may have moved.
    public var current: Bool
    public var opinion: FindingOpinion?
    /// Why the session that wrote the PR disagreed with it.
    public var sessionAnswer: SessionAnswer?
    /// The second opinion's disproof or the reviewer's rejection took it out of view.
    public var folded = false
    public var rejectedBefore: RejectedBefore?
    /// Whether tests cover the place, where the risk check scored a change there.
    public var tests: String?
    /// Unmet claims about this same problem.
    public var claims: [VerificationClaim] = []
    /// What would stop this kind of problem from recurring.
    public var prevention: PreventionSuggestion?
    public var source: Source
    /// Nil for the overall risk, and for what CI, a scanner or mutation testing said.
    public var target: ItemTarget?
}

/// Something the checks didn't look at, or an answer that doesn't hold for this commit.
public struct NotCovered: Sendable, Equatable, Identifiable {
    public struct File: Sendable, Equatable {
        public var path: String
        public var reason: String?
    }

    public var id: String
    public var text: String
    /// Files it is about, each with why when known.
    public var files: [File]
}

/// One thing keeping the verdict from ready: something found, or what checks or CI didn't clear.
public struct VerdictReason: Sendable, Equatable {
    public enum Kind: Sendable, Equatable { case found, checks, ci }
    public enum List: Sendable, Equatable { case needsAnswer, notCovered }

    public var kind: Kind
    /// Counts, or what CI said: the section names each one.
    public var text: String
    /// The section that lists what it counts; nil when the text already says it all.
    public var listedIn: List?
}

public struct ReviewPage: Sendable, Equatable {
    public struct CI: Sendable, Equatable {
        public var text: String
        public var tone: String
    }

    public struct Read: Sendable, Equatable {
        public var entry: VerificationMustRead
        /// A problem above is already about its lines.
        public var raisedAbove: Bool
    }

    public var verdict: ReviewVerdict
    /// Why the verdict isn't ready; empty when it is.
    public var reasons: [VerdictReason]
    public var assessment: ReviewAssessment
    public var ci: CI
    /// Which commit the checks ran at; empty when `reasons` says it all.
    public var ranAt: String
    public var intent: String?
    /// Whether any check has a result, whatever its commit.
    public var anyResult: Bool
    /// Checks with a result for the PR's head, of the ones that can run.
    public var ran: Int
    public var total: Int
    /// The checks whose answer is for the PR's head; only these can post or be asked about.
    public var currentSections: Set<String>
    /// Problems to settle before approving, worst first.
    public var needsAnswer: [PageItem]
    /// Those with something that looks off come first.
    public var reads: [VerificationMustRead]
    /// Past the first few, then those whose lines a problem above is already about.
    public var moreReads: [Read]
    public var notCovered: [NotCovered]
    public var low: [PageItem]
    public var followUps: [PageItem]
    /// Disproved by the second opinion: they don't count towards the verdict.
    public var disproved: [PageItem]
    /// Rejected by the reviewer, on this run or an earlier one, where that may fold them.
    public var rejected: [PageItem]
    /// The rest of the claims: verified, can't tell, and unmet ones shown on a problem above.
    public var claims: [VerificationClaim]
    /// What the code does that no claim covers, and what to call it. It never affects the verdict.
    public var unclaimed: [SeenBehaviour]
    public var unclaimedLabel: String
    /// Every theme but the outliers, which are problems above.
    public var themes: [ChangeTheme]
}

public struct ReviewPageInput: Sendable {
    public var report: VerificationReport?
    /// CI and scanner results for the PR's head; nil when there are none for it.
    public var evidence: [EvidenceItem]?
    /// Why `evidence` is nil, or what else to say about reading it.
    public var evidenceNote: String?
    public var items: [ChecklistItem]
    /// The checks the repo runs by default.
    public var defaultSections: [String]
    public var headSha: String?
    public var mutation: MutationRun?
    public var upstack: VerificationUpstack?
    public var prevention: [PreventionSuggestion]
    /// Whether the reviewer rejected an item.
    public var isRejected: @Sendable (ItemTarget) -> Bool

    public init(report: VerificationReport?, evidence: [EvidenceItem]?, evidenceNote: String? = nil,
                items: [ChecklistItem], defaultSections: [String] = [], headSha: String?,
                mutation: MutationRun? = nil, upstack: VerificationUpstack? = nil,
                prevention: [PreventionSuggestion] = [],
                isRejected: @escaping @Sendable (ItemTarget) -> Bool = { _ in false }) {
        self.report = report
        self.evidence = evidence
        self.evidenceNote = evidenceNote
        self.items = items
        self.defaultSections = defaultSections
        self.headSha = headSha
        self.mutation = mutation
        self.upstack = upstack
        self.prevention = prevention
        self.isRejected = isRejected
    }
}

// MARK: What each item's buttons are about

private let severityRatings: [FeedbackRating] = [.low, .medium, .high]

private func sectionLabel(_ key: String) -> String {
    verificationCheckLabels[key] ?? ReposRules.reportSections.first { $0.key == key }?.label ?? key
}

private func lines(_ parts: String?...) -> String {
    parts.compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: "\n")
}

/// What a theme's post says: the question for an outlier, else what the proofs leave uncovered.
private func themePostText(_ theme: ChangeTheme) -> String {
    if !theme.question.isEmpty { return theme.question }
    if let unmitigated = theme.unmitigated, !unmitigated.isEmpty {
        return lines(theme.riskWhy, "Not covered: \(unmitigated)")
    }
    return theme.riskWhy.flatMap { $0.isEmpty ? nil : $0 } ?? theme.description
}

public func themeTarget(_ theme: ChangeTheme) -> ItemTarget {
    let first = theme.files.first
    return ItemTarget(
        section: "changeMap", sectionLabel: sectionLabel("changeMap"), kind: .theme,
        item: FeedbackItem(title: theme.title, detail: themePostText(theme), rating: theme.risk, path: first?.path,
                           line: first.map { $0.lines?.start ?? 1 }),
        lines: first?.lines,
        // Worth posting only when there is something to ask or add. The page shows
        // what's not covered only for a theme with a risk.
        canPost: !theme.question.isEmpty || (theme.risk != "none" && theme.unmitigated?.isEmpty == false),
        risk: theme.risk != "none", ratings: FeedbackRating.allCases)
}

public func claimTarget(_ c: VerificationClaim) -> ItemTarget {
    let wrong = c.wrongProof
    let state = wrong?.label ?? claimStatusLabels[c.status] ?? c.status
    return ItemTarget(
        section: "claims", sectionLabel: "\(c.sourceLabel): \(state.lowercased())", kind: .claim,
        item: FeedbackItem(title: c.claim, detail: wrong?.reason ?? c.evidence, rating: c.status, path: c.path, line: c.line),
        place: wrong == nil ? nil : c.test.map { ItemTarget.Place(path: $0.path, line: $0.line) },
        canPost: isUnmetClaim(c.status) || wrong != nil)
}

/// `label` is what the report calls it (`VerificationClaims.unclaimedLabel`).
public func unclaimedTarget(_ u: SeenBehaviour, label: String) -> ItemTarget {
    ItemTarget(section: "claims", sectionLabel: label, kind: .unclaimed,
               item: FeedbackItem(title: u.behaviour, detail: "\(label).", path: u.path, line: u.line), canPost: true)
}

public func changeTarget(_ c: VerificationChange) -> ItemTarget {
    let fix = c.fix.flatMap { $0.isEmpty ? nil : $0 }
    return ItemTarget(
        section: "risk", sectionLabel: "Impact", kind: .change,
        item: FeedbackItem(title: c.title, detail: lines(c.check, fix.map { "To prove it: \($0)" }),
                           rating: "\(c.band)/5", path: c.path, line: c.line),
        // Worth posting only when it says what to add.
        canPost: fix != nil, risk: true)
}

public func approachTarget(_ approach: VerificationApproach) -> ItemTarget {
    ItemTarget(
        section: "approach", sectionLabel: sectionLabel("approach"), kind: .approach,
        item: FeedbackItem(title: approachLabels[approach.rating] ?? approach.rating,
                           detail: [approach.reason, approach.alternative].filter { !$0.isEmpty }.joined(separator: " "),
                           path: approach.path, line: approach.line),
        canPost: isSimplerWay(approach.rating))
}

// The titles below key saved feedback, so the level, score or result goes in `rating` instead.

public func riskLevelTarget(_ risk: VerificationRisk) -> ItemTarget {
    ItemTarget(section: "risk", sectionLabel: "Risk", kind: .riskLevel,
               item: FeedbackItem(title: "Overall risk level", detail: risk.clientImpact, rating: risk.level),
               canPost: false, ratings: severityRatings)
}

public func impactTarget(_ risk: VerificationRisk, _ impact: VerificationImpact) -> ItemTarget {
    ItemTarget(section: "risk", sectionLabel: "Impact", kind: .impact,
               item: FeedbackItem(title: "Impact score", detail: risk.clientImpact, rating: "\(impact.band)/5"),
               canPost: false, ratings: severityRatings.filter { $0.rawValue != riskLevel(forBand: impact.band) })
}

/// Nil until a pass has a result for the PR's head.
public func mutationTarget(_ run: MutationRun?) -> ItemTarget? {
    guard let run, let s = run.currentSummary else { return nil }
    return ItemTarget(
        section: "tests", runId: run.id, sectionLabel: "Mutation testing", kind: .mutation,
        item: FeedbackItem(
            title: "Mutation testing",
            detail: "Of \(s.valid) mutants scored, \(s.killed) caught and \(s.survived) missed; \(s.uncovered) in code no test runs.",
            rating: s.verdict),
        canPost: false)
}

/// The suggested verdict, filed under the first section current, since any
/// check may have settled it, or under the one that already has an answer,
/// which then doesn't vanish when an earlier check finishes.
public func verdictFeedbackTarget(_ page: ReviewPage, feedback all: [ReportFeedback],
                                  runId: (String) -> String?) -> ItemTarget? {
    let targets = VerificationSections.all.filter(page.currentSections.contains).map { verdictTarget(page, section: $0) }
    return targets.first { t in
        feedback(all, runId: runId(t.section), section: t.section, kind: t.kind, item: t.item)?.verdict != nil
    } ?? targets.first
}

/// The suggested verdict. The label is in its title, and so its key, so what
/// was said about one verdict doesn't show beside another. No single run writes
/// it, so the caller picks which current `section` to file it under.
public func verdictTarget(_ page: ReviewPage, section: String) -> ItemTarget {
    // Counts and names first, since claims run long.
    let said: [(String, [String])] = [
        ("Why", page.reasons.map(\.text)),
        ("Not run on this commit", page.assessment.notRun),
        ("Needs changes for", page.assessment.blockers),
        ("Needs a closer look for", page.assessment.concerns),
    ]
    let detail = said.filter { !$0.1.isEmpty }.map { "\($0.0): \($0.1.joined(separator: "; "))." }.joined(separator: " ")
    return ItemTarget(section: section, sectionLabel: "Suggested verdict", kind: .verdict,
                      item: FeedbackItem(title: page.verdict.label, detail: detail, rating: page.verdict.rawValue),
                      canPost: false)
}

// MARK: Problems

private let safetyChecks: Set<String> = ["malice", "security"]

/// Whether a malicious-intent or security check reported it, itself or as the same problem.
private func isSafety(_ section: String, alsoIn: [String]?) -> Bool {
    safetyChecks.contains(section) || (alsoIn ?? []).contains(where: safetyChecks.contains)
}

/// The server's own note that part of a check never answered, not a claim about the code.
private func isFailedCheck(title: String, severity: String?, path: String?) -> Bool {
    title == checkFailedTitle && (path ?? "").isEmpty && (severity ?? "low") == "low"
}

private func rank(_ severity: String) -> Int { severity == "high" ? 0 : severity == "medium" ? 1 : 2 }

private func isNear(_ path: String?, _ line: Int?, _ otherPath: String?, _ otherLine: Int?) -> Bool {
    guard let path, !path.isEmpty, path == otherPath, let line, line != 0, let otherLine, otherLine != 0 else { return false }
    return abs(line - otherLine) <= nearbyLines
}

/// The index of the one of `places` nearest `path` and `line`, among those about the same place.
private func nearest(_ places: [(path: String?, line: Int?)], path: String?, line: Int?) -> Int? {
    places.indices
        .filter { isNear(places[$0].path, places[$0].line, path, line) }
        .min { (abs((places[$0].line ?? 0) - (line ?? 0)), $0) < (abs((places[$1].line ?? 0) - (line ?? 0)), $1) }
}

/// Sorted by the numbers `keys` gives, leaving equal ones in the order they came.
private func sortedStably<T>(_ list: [T], by keys: (T) -> [Int]) -> [T] {
    list.enumerated()
        .map { (key: keys($0.element) + [$0.offset], element: $0.element) }
        .sorted { $0.key.lexicographicallyPrecedes($1.key) }
        .map(\.element)
}

private func testsText(_ evidence: String) -> String? {
    switch evidence {
    case "unproven": return "No test runs these lines."
    case "partial": return "Tests run only part of this."
    case "proven": return "A test covers this change."
    default: return nil
    }
}

private func hasPath(_ e: EvidenceEntry) -> Bool { e.path?.isEmpty == false }

/// What CI, a scanner or a bot reported that needs an answer, and what it left out.
private func evidenceProblems(_ evidence: [EvidenceItem]) -> [PageItem] {
    var drafts: [PageItem] = []
    func add(_ item: EvidenceItem, _ entry: EvidenceEntry?, severity: String? = nil, badge: String? = nil,
             title: String? = nil, path: String? = nil, line: Int? = nil) {
        let entrySeverity = entry.map { $0.severity == "info" ? "low" : $0.severity }
        let found = entry.flatMap { $0.title.hasPrefix($0.source) ? nil : $0.source } ?? item.label
        drafts.append(PageItem(
            severity: severity ?? entrySeverity ?? "medium", badge: badge ?? entry?.severity ?? "unread",
            title: title ?? entry?.title ?? "",
            details: entry.flatMap { $0.detail.isEmpty ? nil : [PageItem.Detail(text: $0.detail)] } ?? [],
            path: path ?? entry?.path, line: line ?? entry?.line, foundBy: [found], current: true,
            source: .evidence(from: item.id, entry: entry)))
    }
    for item in evidence {
        if item.id == "ci-checks" {
            func annotated(_ severity: String) -> [EvidenceEntry] {
                item.entries.filter { $0.severity == severity && hasPath($0) }
            }
            if item.tone == "bad" {
                // A failing check's annotations are left out: they are on the PR's lines.
                let failing = item.entries.filter { $0.severity == "high" && !hasPath($0) }
                let shown = failing.isEmpty ? annotated("high") : failing
                for e in shown { add(item, e, badge: "failing") }
                if shown.isEmpty { add(item, nil, severity: "high", badge: "failing", title: "CI: \(item.summary)") }
            } else if item.tone == "warn" {
                let warnings = annotated("medium")
                add(item, nil, badge: "warnings",
                    title: warnings.isEmpty
                        ? "CI: \(item.summary)"
                        : "CI left \(reportPlural(warnings.count, "warning", "warnings")), listed under Checks and scores",
                    path: warnings.first?.path, line: warnings.first?.line)
            }
            if item.tone != "bad" { continue }
        } else if item.id == "code-scanning" || item.id == "security-bots" {
            for e in item.entries { add(item, e) }
        } else {
            continue
        }
        if item.hiddenEntries > 0 {
            add(item, nil, title: "\(item.label): \(item.hiddenEntries) more not shown here; read them on the PR.")
        }
    }
    return drafts
}

// MARK: What wasn't covered

/// Sections by the reason they share, so ten failed checks read as one line.
private func grouped(_ items: [ChecklistItem], _ reason: (ChecklistItem) -> String) -> [(why: String, labels: String)] {
    var groups: [(why: String, labels: String)] = []
    for i in items {
        let why = reason(i)
        if let at = groups.firstIndex(where: { $0.why == why }) {
            groups[at].labels += ", \(i.label)"
        } else {
            groups.append((why, i.label))
        }
    }
    return groups
}

/// CI checks without a result: still running, cancelled or unknown.
private func unfinishedCi(_ ci: EvidenceItem) -> [EvidenceEntry] {
    ci.entries.filter { !hasPath($0) && ($0.severity == "low" || $0.severity == "info") }
}

/// What CI and the scanners couldn't say, which a clean tally would hide.
private func evidenceGaps(_ evidence: [EvidenceItem]) -> [String] {
    var gaps: [String] = []
    for item in evidence {
        if let note = item.note, !note.isEmpty, note != noScanningNote { gaps.append("\(item.label): \(note)") }
        guard item.id == "ci-checks" else { continue }
        let unfinished = unfinishedCi(item)
        if !unfinished.isEmpty {
            gaps.append("CI checks without a result: \(unfinished.map(\.title).joined(separator: ", ")).")
        } else if item.tone == "muted", !item.entries.isEmpty {
            gaps.append("CI left notices, so it isn't counted as clean; see Checks and scores.")
        }
        if item.tone != "bad", item.hiddenEntries > 0 {
            gaps.append("CI checks: \(item.hiddenEntries) more not shown here; read them on the PR.")
        }
    }
    return gaps
}

private func commandsWithoutResult(_ report: VerificationReport?) -> [RepoCommand] {
    report?.repoVerify?.commands?.filter(\.hasNoResult) ?? []
}

/// Why a check's own answer is incomplete, naming the commands that gave no result.
private func incompleteWhy(_ report: VerificationReport?, _ section: String) -> String? {
    guard VerificationSections.checks.contains(section) else { return nil }
    let unrun = section == "repoVerify" ? commandsWithoutResult(report) : []
    if unrun.isEmpty {
        // With every command run, one failed, and what it found shows under another check.
        return report?.check(section)?.status == "incomplete" ? " Not every command passed; see Checks and scores." : nil
    }
    func named(_ status: String, _ label: String) -> String {
        let commands = unrun.filter { $0.status == status }.map { $0.argv.joined(separator: " ") }
        return commands.isEmpty ? "" : " \(label): \(commands.joined(separator: ", "))."
    }
    return "\(named("couldnt-run", "Couldn't run"))\(named("not-run", "Not run")) See why under Checks and scores."
}

private func shortCommit(_ sha: String?) -> String {
    sha.flatMap { $0.isEmpty ? nil : String($0.prefix(7)) } ?? "an unknown commit"
}

private func notCovered(_ input: ReviewPageInput, _ assessment: ReviewAssessment,
                        failedSections: Set<String>) -> [NotCovered] {
    let (report, items) = (input.report, input.items)
    var gaps: [NotCovered] = []
    func add(_ text: String, _ files: [NotCovered.File] = []) {
        gaps.append(NotCovered(id: "\(gaps.count):\(text)", text: text, files: files))
    }
    func files(_ paths: [String]) -> [NotCovered.File] { paths.map { NotCovered.File(path: $0) } }

    let running = items.filter { $0.latest?.status == "running" }
    let failed = items.filter { $0.latest?.status == "failed" || $0.latest?.status == "cancelled" }
    let missing = items.filter { i in
        // The verdict waits on some checks a repo may not have picked.
        (input.defaultSections.contains(i.section) || assessment.notRun.contains(i.label))
            && i.result == nil && !running.contains(i) && !failed.contains(i)
    }
    if !running.isEmpty { add("Still running: \(running.map(\.label).joined(separator: ", ")).") }
    if !items.isEmpty, items.allSatisfy({ $0.latest == nil && $0.result == nil }) {
        add("No check has run on this PR yet.")
    } else if !missing.isEmpty {
        add("Never run: \(missing.map(\.label).joined(separator: ", ")).")
    }
    for group in grouped(failed, { i in
        guard i.latest?.status == "failed" else { return "Last run cancelled" }
        return "Last run failed\(i.latest?.error.flatMap { $0.isEmpty ? nil : " (\($0))" } ?? "")"
    }) {
        add("\(group.why): \(group.labels).")
    }
    let outdated = items.filter { $0.result.map { !$0.current } ?? false }
    let readOlderDescription = outdated.filter { $0.result?.storyOutdated == true }
    if !readOlderDescription.isEmpty {
        add("Read an older description of the PR: \(readOlderDescription.map(\.label).joined(separator: ", ")).")
    }
    let older = outdated.filter { $0.result?.storyOutdated != true }
    for group in grouped(older, { shortCommit($0.result?.headSha) }) {
        add("Checked at \(group.why), but the PR is now at \(shortCommit(input.headSha)): \(group.labels).")
    }

    let coverage = report?.coverage
    var laneGaps = coverage?.isKnown == true ? coverage?.laneGaps ?? [] : []
    // Checks whose unrun commands are named with their other gap, so neither repeats.
    var saidWith = Set<String>()
    for i in items {
        guard let reason = i.result?.incomplete.flatMap({ $0.isEmpty ? nil : $0 })
            ?? (failedSections.contains(i.section) ? "part of it failed" : nil) else { continue }
        let gap = laneGaps.firstIndex { $0.check == i.label }.map { laneGaps.remove(at: $0) }
        saidWith.insert(i.section)
        add("\(i.label) is incomplete: \(reason).\(incompleteWhy(report, i.section) ?? "")", files(gap?.paths ?? []))
    }
    if let coverage, coverage.isKnown {
        let unread = coverage.notExamined ?? []
        if !unread.isEmpty {
            add("No check read \(unread.count) of the \(reportPlural(coverage.total ?? 0, "changed file", "changed files")). Review \(unread.count == 1 ? "it" : "them") yourself.",
                unread.map { NotCovered.File(path: $0.path, reason: $0.reason) })
        }
        for gap in laneGaps {
            add("Not examined by \(gap.check): \(reportPlural(gap.paths.count, "file", "files")).", files(gap.paths))
        }
    } else if coverage != nil {
        add("Yarvis couldn't count which files the checks read, so this report may not cover every changed file.")
    } else if report != nil {
        add("This report doesn't record which files its checks read. Re-run it to find out.")
    }
    if let map = report?.changeMap, map.themes.isEmpty, !map.unmapped.isEmpty {
        add("The change map grouped no files, so it says nothing about unrelated changes.")
    }
    if let approach = report?.approach, approach.rating == "unrated" {
        add("Simpler approach not rated: \(approach.reason)")
    }
    for (key, skipped) in [("repoVerify", report?.repoVerify?.skipped), ("playbookVerify", report?.playbookVerify?.skipped)] {
        guard let skipped, !skipped.isEmpty else { continue }
        add("\(sectionLabel(key)): \(reportPlural(skipped.count, "step", "steps")) left for you, listed under Checks and scores.")
    }
    for key in VerificationSections.checks where !saidWith.contains(key) {
        if let why = incompleteWhy(report, key) { add("\(sectionLabel(key)) is incomplete.\(why)") }
    }
    if let mutation = input.mutation, mutation.isCurrentHead, mutation.status == "failed" {
        add("Mutation testing: the last pass failed.")
    }
    for note in (report?.claims?.ticketNotes ?? []) + (report?.claims?.blindNotes ?? []) { add(note) }
    if let note = input.evidenceNote, !note.isEmpty { add(note) }
    for gap in evidenceGaps(input.evidence ?? []) { add(gap) }
    return gaps
}

// MARK: The verdict

/// Whether a listed problem keeps the verdict from ready, by `assessReview`'s rules. CI's are in `ciVerdictReasons`.
private func holdsVerdict(_ item: PageItem) -> Bool {
    if !item.claims.isEmpty { return true }
    switch item.source {
    case .finding:
        return item.severity != "low" && item.target.map { !followUpChecks.contains($0.section) } ?? false
    case .concern: return item.severity == "high"
    // How risky a change is isn't a problem with it.
    case .risk: return false
    case .evidence(let from, let entry):
        return from == "code-scanning" ? entry?.severity == "high" : from == "security-bots" && entry != nil
    case .claim, .theme, .approach, .mutation: return true
    }
}

/// Why a required check doesn't count yet, or nil when it does.
private func unfinishedState(_ item: ChecklistItem) -> String? {
    if let result = item.result, result.current { return result.incomplete?.isEmpty == false ? "incomplete" : nil }
    switch item.latest?.status {
    case "running": return "still running"
    case "failed": return "failed"
    case "cancelled": return "cancelled"
    default: return item.result == nil ? "not run" : "out of date"
    }
}

/// Why CI holds the verdict. Its summary counts only failed and running checks, so it can say all passed.
private func ciVerdictReasons(_ item: EvidenceItem?, text: String, evidenceNote: String?) -> [VerdictReason] {
    guard let item else {
        return [VerdictReason(kind: .ci, text: text, listedIn: evidenceNote?.isEmpty == false ? .notCovered : nil)]
    }
    if item.tone == "good" { return [] }
    var reasons: [VerdictReason] = []
    if item.tone != "muted" {
        let entries = item.entries.filter { $0.severity == (item.tone == "bad" ? "high" : "medium") }
        let onlyAnnotated = !entries.isEmpty && entries.allSatisfy(hasPath)
        reasons.append(VerdictReason(
            kind: .ci, text: onlyAnnotated ? "CI left \(item.tone == "bad" ? "errors" : "warnings")" : text,
            listedIn: .needsAnswer))
    }
    let unfinished = unfinishedCi(item).count
    if unfinished > 0 {
        reasons.append(VerdictReason(kind: .ci, text: "CI: \(reportPlural(unfinished, "check", "checks")) without a result",
                                     listedIn: .notCovered))
    } else if reasons.isEmpty {
        reasons.append(VerdictReason(kind: .ci, text: item.entries.isEmpty ? text : "CI left notices",
                                     listedIn: evidenceGaps([item]).isEmpty ? nil : .notCovered))
    }
    return reasons
}

/// Why the verdict isn't ready. Every reason in `assessReview` has to be counted in one of these.
private func verdictReasons(_ input: ReviewPageInput, needs: [PageItem], ci: ReviewPage.CI) -> [VerdictReason] {
    var reasons: [VerdictReason] = []
    let found = needs.filter(holdsVerdict).count
    if found > 0 {
        reasons.append(VerdictReason(kind: .found, text: "\(reportPlural(found, "finding", "findings")) to answer",
                                     listedIn: .needsAnswer))
    }
    let states = countsInOrder(input.items.filter { isRequiredCheck($0.section) }.compactMap(unfinishedState))
    if !states.isEmpty {
        let text = states.enumerated().map { at, state in
            "\(at == 0 ? reportPlural(state.count, "check", "checks") : "\(state.count)") \(state.key)"
        }.joined(separator: ", ")
        reasons.append(VerdictReason(kind: .checks, text: text, listedIn: .notCovered))
    }
    // It holds the verdict without being a required check.
    if incompleteWhy(input.report, "repoVerify") != nil {
        let unrun = commandsWithoutResult(input.report).count
        reasons.append(VerdictReason(
            kind: .checks,
            text: unrun > 0 ? "\(reportPlural(unrun, "repo command", "repo commands")) without a result" : "Repo verification is incomplete",
            listedIn: .notCovered))
    }
    let ciChecks = input.evidence?.first { $0.id == "ci-checks" }
    reasons += ciVerdictReasons(ciChecks, text: ci.text, evidenceNote: input.evidenceNote)
    // Being risky isn't a problem to answer, so it is said only when nothing else is.
    if reasons.isEmpty, needs.contains(where: { if case .risk = $0.source { true } else { false } }) {
        reasons.append(VerdictReason(kind: .found, text: "High risk or impact", listedIn: .needsAnswer))
    }
    return reasons
}

/// Empty when no check ran at the head and the reasons already say why.
private func ranAt(_ items: [ChecklistItem], headSha: String?, reasons: [VerdictReason]) -> String {
    let results = items.compactMap(\.result)
    let current = results.filter(\.current).count
    let saidAbove = reasons.contains { $0.kind == .checks }
    if saidAbove, current == 0 { return "" }
    if results.isEmpty { return "No check has run" }
    let readOlderDescription = results.contains { $0.storyOutdated == true }
    if current == 0 {
        return readOlderDescription ? "Every check is out of date"
            : "Every check ran at an older commit than \(shortCommit(headSha))"
    }
    // Nothing the check read has changed since the commit its result came from.
    let reused = results.compactMap { $0.current ? $0.reusedFrom : nil }
    let commits = Set(reused)
    let from = commits.count == 1 ? shortCommit(reused.first) : "earlier commits"
    let said = reused.isEmpty ? "Checks ran at \(shortCommit(headSha))"
        : "Checks hold at \(shortCommit(headSha)), \(reused.count) reused from \(from)"
    if saidAbove || current == results.count { return said }
    return "\(said), \(reportPlural(results.count - current, "check", "checks")) \(readOlderDescription ? "out of date" : "at an older commit")"
}

/// Puts a suggestion on the item in `items` its finding is about, unless that
/// has one or the reviewer rejected it. False when there is none to put it on.
private func attach(_ suggestion: PreventionSuggestion, to f: PreventionSuggestion.Finding, in items: inout [PageItem],
                    _ input: ReviewPageInput) -> Bool {
    guard let at = items.firstIndex(where: { i in
        guard let target = i.target, i.prevention == nil, i.rejectedBefore?.answers.isEmpty != false else { return false }
        return target.section == f.section && i.title == f.title && i.path == f.path && i.line == f.line
            && !input.isRejected(target)
    }) else { return false }
    items[at].prevention = suggestion
    return true
}

/// A rejected finding takes its suggestion with it.
public func shownPrevention(_ page: ReviewPage) -> [PreventionSuggestion] {
    (page.needsAnswer + page.low + page.followUps).compactMap(\.prevention)
}

/// The ticked suggestions still shown and not started.
public func preventionToSend(_ page: ReviewPage, ticked: Set<String>) -> [String] {
    shownPrevention(page).filter { !$0.started && ticked.contains($0.id) }.map(\.id)
}

/// The changes scored high enough to need the reviewer's attention.
public func attentionChanges(_ report: VerificationReport?) -> [VerificationChange] {
    report?.risk?.impact?.changes.filter { $0.band >= highImpactBand } ?? []
}

/// What approving would pass over, or nil when nothing above is unsettled.
public func approvalWarning(_ page: ReviewPage) -> String? {
    let problems = page.needsAnswer.count
    let unsettled = problems == 0 && !(page.assessment.blockers + page.assessment.concerns).isEmpty
    let notRun = page.assessment.notRun.count
    guard problems > 0 || unsettled || !page.notCovered.isEmpty else { return nil }
    var said: [String] = []
    if problems > 0 { said.append("\(problems == 1 ? "One thing above needs" : "\(problems) things above need") an answer.") }
    if unsettled { said.append("CI or a check above hasn't given a clean result.") }
    if notRun > 0 { said.append("\(notRun == 1 ? "One check hasn't" : "\(notRun) checks haven't") run on this commit.") }
    if notRun == 0, !page.notCovered.isEmpty { said.append("Something above wasn't covered.") }
    return (said + ["Approve only if you've looked for yourself."]).joined(separator: " ")
}

/// Whether a must-read was worth reading.
public func mustReadTarget(_ entry: VerificationMustRead) -> ItemTarget {
    ItemTarget(section: "summary", sectionLabel: "Must read", kind: .mustRead,
               item: FeedbackItem(title: entry.reason, detail: entry.why ?? "", path: entry.path, line: entry.lines?.start),
               lines: entry.lines, canPost: false)
}

/// Something that looks off in a must-read's file.
public func mustReadFlagTarget(_ flag: VerificationMustRead.Flag, in entry: VerificationMustRead) -> ItemTarget {
    ItemTarget(section: "summary", sectionLabel: "Looks off", kind: .mustReadFlag,
               item: FeedbackItem(title: flag.note, detail: entry.reason, path: entry.path,
                                  line: flag.line ?? entry.lines?.start),
               canPost: true)
}

// MARK: Scores

private func isSameTitle(_ a: String, _ b: String) -> Bool {
    func key(_ s: String) -> String { s.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
    return key(a) == key(b)
}

/// The mitigations that name this risk by its title.
public func mitigationsLimiting(_ title: String, in all: [VerificationMitigation]) -> [VerificationMitigation] {
    all.filter { !$0.addresses.isEmpty && isSameTitle($0.addresses, title) }
}

/// The mitigations that name no concern or attention change of the report, so nothing lists them.
public func unplacedMitigations(_ report: VerificationReport) -> [VerificationMitigation] {
    let titles = (report.risk?.concerns ?? []).map(\.title) + attentionChanges(report).map(\.title)
    return (report.risk?.mitigations ?? []).filter { m in
        m.addresses.isEmpty || !titles.contains { isSameTitle($0, m.addresses) }
    }
}

public struct ThemedChanges: Sendable, Equatable {
    /// Nil without a change map, when one group holds every change.
    public var theme: String?
    public var changes: [VerificationChange]
}

/// Every scored change, under the change map theme its file belongs to.
public func changesByTheme(_ impact: VerificationImpact, _ map: VerificationChangeMap?) -> [ThemedChanges] {
    let files = (map?.themes ?? []).flatMap { t in t.files.map { (path: $0.path, theme: t.title) } }
    func theme(of path: String?) -> String? {
        guard let path, !path.isEmpty else { return nil }
        if let exact = files.first(where: { $0.path == path }) { return exact.theme }
        // A folded change can name a folder.
        let folder = path.hasSuffix("/") ? path : path + "/"
        return files.first { $0.path.hasPrefix(folder) }?.theme
    }
    var groups: [ThemedChanges] = []
    for c in impact.changes {
        let theme = map == nil ? nil : theme(of: c.path) ?? "In no theme"
        if let at = groups.firstIndex(where: { $0.theme == theme }) {
            groups[at].changes.append(c)
        } else {
            groups.append(ThemedChanges(theme: theme, changes: [c]))
        }
    }
    return groups
}

/// The claims counted, with the unmet ones last, as "raised above".
public func claimsDetail(_ claims: [VerificationClaim]) -> String {
    let raised = claims.filter { isUnmetClaim($0.status) }.count
    let counts = claimCounts(claims.filter { !isUnmetClaim($0.status) })
    return [counts, raised > 0 ? "\(raised) raised above" : ""].filter { !$0.isEmpty }.joined(separator: ", ")
}

/// An item with an id made from its content, for a list whose rows hold what
/// the reviewer is typing: by position, that would move to another item when
/// the list changes. Repeats get a suffix.
public struct Keyed<Item>: Identifiable {
    public var id: String
    public var item: Item
}

public func keyed<Item>(_ items: [Item], by key: (Item) -> String) -> [Keyed<Item>] {
    var ids: Set<String> = []
    return items.map { item in
        let base = key(item)
        var id = base
        var n = 2
        while !ids.insert(id).inserted {
            id = "\(base)#\(n)"
            n += 1
        }
        return Keyed(id: id, item: item)
    }
}

// MARK: The page

/// The lists a page's problems land in, with each one's id.
private struct ProblemLists {
    var needs: [PageItem] = []
    var low: [PageItem] = []
    var followUps: [PageItem] = []
    var disproved: [PageItem] = []
    var rejected: [PageItem] = []
    private var ids = Set<String>()

    mutating func place(_ draft: PageItem, in list: WritableKeyPath<ProblemLists, [PageItem]> = \.needs) {
        var item = draft
        let base = [draft.target?.kind.rawValue ?? draft.source.name, draft.foundBy.first ?? "", draft.title,
                    draft.path ?? "", draft.line.map(String.init) ?? ""].joined(separator: ":")
        item.id = base
        var n = 2
        while !ids.insert(item.id).inserted {
            item.id = "\(base)#\(n)"
            n += 1
        }
        self[keyPath: list].append(item)
    }

    /// Puts a finding, gap or concern in the fold it may go in, or in view.
    mutating func route(_ draft: PageItem, section: String, alsoIn: [String]?) {
        if isSafety(section, alsoIn: alsoIn) { return place(draft) }
        if draft.folded { return place(draft, in: draft.rejectedBefore?.folds == true ? \.rejected : \.disproved) }
        if followUpChecks.contains(section) { return place(draft, in: \.followUps) }
        place(draft, in: draft.severity == "low" ? \.low : \.needs)
    }
}

private func findingProblem(_ f: VerificationFinding, section: String, label: String, kind: FeedbackKind,
                            current: Bool) -> PageItem {
    let target = ItemTarget(
        section: section, sectionLabel: label, kind: kind,
        item: FeedbackItem(title: f.title, detail: f.detailWithFix, rating: f.severity, path: f.path, line: f.line),
        severity: f.severity, canPost: true, ratings: severityRatings)
    return PageItem(
        severity: f.severity, badge: f.severity, title: f.title, details: problemDetails(f.detail, fix: f.fix),
        path: f.path, line: f.line, noLine: f.noLine == true,
        foundBy: [label] + (f.alsoIn ?? []).compactMap(findingListLabel), current: current, opinion: f.secondOpinion,
        sessionAnswer: f.sessionAnswer,
        folded: f.folded == true, rejectedBefore: f.rejectedBefore, source: .finding, target: target)
}

private func concernProblem(_ c: VerificationConcern, current: Bool) -> PageItem {
    let target = ItemTarget(
        section: "risk", sectionLabel: "Risk", kind: .concern,
        item: FeedbackItem(title: c.title, detail: c.detailWithFix, rating: c.severity, path: c.path, line: c.line),
        canPost: true, risk: true, ratings: severityRatings)
    return PageItem(
        // One from before concerns carried a severity reads as medium, as in `draftComments`.
        severity: c.severity ?? "medium", badge: c.severity ?? "unrated", title: c.title,
        details: problemDetails(c.detail, fix: c.fix), path: c.path, line: c.line, noLine: c.noLine == true,
        foundBy: ["Risk"] + (c.alsoIn ?? []).compactMap(findingListLabel), current: current, opinion: c.secondOpinion,
        sessionAnswer: c.sessionAnswer,
        folded: c.folded == true, rejectedBefore: c.rejectedBefore, source: .concern(c), target: target)
}

private func problemDetails(_ detail: String, fix: String?) -> [PageItem.Detail] {
    details((nil, detail), ("Suggested fix:", fix))
}

private func details(_ parts: (String?, String?)...) -> [PageItem.Detail] {
    parts.compactMap { label, text in
        text.flatMap { $0.isEmpty ? nil : PageItem.Detail(label: label, text: $0) }
    }
}

public func reviewPage(_ input: ReviewPageInput) -> ReviewPage {
    let (report, evidence, items) = (input.report, input.evidence, input.items)
    let assessment = assessReview(report: report, evidence: evidence, items: items, mutation: input.mutation,
                                  upstack: input.upstack)
    let currentSections = Set(items.filter { $0.result?.current == true }.map(\.section))
    let impact = report?.risk?.impact
    var lists = ProblemLists()
    var failedSections = Set<String>()

    func withTests(_ draft: PageItem) -> PageItem {
        let changes = impact?.changes ?? []
        guard draft.target?.section != "tests", draft.current == currentSections.contains("risk"),
              let at = nearest(changes.map { ($0.path, $0.line) }, path: draft.path, line: draft.line) else { return draft }
        var item = draft
        item.tests = testsText(changes[at].evidence)
        return item
    }

    for key in VerificationSections.checks {
        for f in report?.check(key)?.findings ?? [] {
            if isFailedCheck(title: f.title, severity: f.severity, path: f.path) {
                failedSections.insert(key)
                continue
            }
            let draft = findingProblem(f, section: key, label: sectionLabel(key), kind: .finding,
                                       current: currentSections.contains(key))
            lists.route(withTests(draft), section: key, alsoIn: f.alsoIn)
        }
    }
    for g in report?.claims?.gaps ?? [] {
        let draft = findingProblem(g, section: "claims", label: "Unfinished work", kind: .gap,
                                   current: currentSections.contains("claims"))
        lists.route(withTests(draft), section: "claims", alsoIn: g.alsoIn)
    }
    for c in report?.risk?.concerns ?? [] {
        if isFailedCheck(title: c.title, severity: c.severity, path: c.path) {
            failedSections.insert("risk")
            continue
        }
        lists.route(withTests(concernProblem(c, current: currentSections.contains("risk"))), section: "risk",
                    alsoIn: c.alsoIn)
    }

    let claimsCurrent = currentSections.contains("claims")
    var foldedClaims: [VerificationClaim] = []
    for claim in report?.claims?.items ?? [] {
        let foundBy = ["\(claim.sourceLabel), from \(claim.source)"]
        if let wrong = claim.wrongProof {
            lists.place(PageItem(
                severity: "medium", badge: "claim \(wrong.label.lowercased())", title: claim.claim,
                details: [PageItem.Detail(text: wrong.reason)], path: claim.test?.path, line: claim.test?.line,
                foundBy: foundBy, current: claimsCurrent, sessionAnswer: claim.sessionAnswer, source: .claim, target: claimTarget(claim)))
            continue
        }
        guard isUnmetClaim(claim.status) else {
            foldedClaims.append(claim)
            continue
        }
        // Listed on the finding about the same problem, when that finding is in view.
        if let label = claim.coveredBy.flatMap(findingListLabel) {
            let same = lists.needs.indices.filter {
                lists.needs[$0].foundBy.first == label && lists.needs[$0].current == claimsCurrent
            }
            if let at = nearest(same.map { (lists.needs[$0].path, lists.needs[$0].line) }, path: claim.path, line: claim.line) {
                lists.needs[same[at]].claims.append(claim)
                foldedClaims.append(claim)
                continue
            }
        }
        let covers = claim.behaviours?.map(\.behaviour).joined(separator: "; ")
        lists.place(PageItem(
            severity: claim.status == "partial" ? "medium" : "high", badge: "claim \(claim.badge.lowercased())",
            title: claim.claim, details: details((nil, claim.evidence), ("Covers:", covers)),
            path: claim.path, line: claim.line, foundBy: foundBy, current: claimsCurrent, sessionAnswer: claim.sessionAnswer, source: .claim,
            target: claimTarget(claim)))
    }

    let themes = report?.changeMap?.themes ?? []
    for theme in themes where theme.cohesion == "outlier" {
        let first = theme.files.first
        let asked = !theme.question.isEmpty
        lists.place(PageItem(
            severity: "medium", badge: "ask",
            title: asked ? theme.question : "\(theme.title) doesn't seem to belong to this PR",
            details: asked ? [PageItem.Detail(label: "Unrelated change:", text: theme.title)] : [],
            path: first?.path, line: first?.lines?.start, foundBy: [sectionLabel("changeMap")],
            current: currentSections.contains("changeMap"), source: .theme(theme), target: themeTarget(theme)))
    }
    if let risk = report?.risk, risk.level == "high" || (impact?.band ?? 0) >= highImpactBand {
        lists.place(PageItem(
            severity: "medium", badge: "high risk",
            title: risk.clientImpact.isEmpty ? "A mistake here would spread far" : risk.clientImpact,
            foundBy: ["Risk"], current: currentSections.contains("risk"), source: .risk(attentionChanges(report))))
    }
    if let approach = report?.approach, isSimplerWay(approach.rating) {
        lists.place(PageItem(
            severity: "medium", badge: "approach", title: approachLabels[approach.rating] ?? approach.rating,
            details: details(("Simpler way:", approach.alternative), ("Why:", approach.reason)),
            path: approach.path, line: approach.line, foundBy: [sectionLabel("approach")],
            current: currentSections.contains("approach"), source: .approach, target: approachTarget(approach)))
    }
    if let mutation = input.mutation, let mutants = mutation.currentSummary,
       mutants.verdict == "weak" || mutants.verdict == "mixed" {
        lists.place(PageItem(
            severity: "medium", badge: "tests: \(mutants.verdict)",
            title: mutants.survived > 0
                ? "The tests missed \(reportPlural(mutants.survived, "deliberate bug", "deliberate bugs")) of \(mutants.valid)"
                : "Too few deliberate bugs reached a test to call the tests strong",
            foundBy: ["Mutation testing"], current: true, source: .mutation(mutation)))
    }
    for draft in evidenceProblems(evidence ?? []) { lists.place(draft) }

    // Malice and security lead their severity. A missing or contradicted claim
    // blocks, so it lifts the finding it is listed on.
    var needs = sortedStably(lists.needs) { item in
        [item.claims.contains { $0.status != "partial" } ? 0 : rank(item.severity),
         item.target.map { safetyChecks.contains($0.section) } == true ? 0 : 1, item.noLine ? 1 : 0]
    }
    func byRank(_ list: [PageItem]) -> [PageItem] {
        sortedStably(list) { [rank($0.severity), $0.noLine ? 1 : 0] }
    }

    var (low, followUps) = (byRank(lists.low), byRank(lists.followUps))
    for suggestion in input.prevention {
        // Its findings come most severe first, so it shows once, on the worst one in view.
        for f in suggestion.findings {
            if attach(suggestion, to: f, in: &needs, input) || attach(suggestion, to: f, in: &low, input)
                || attach(suggestion, to: f, in: &followUps, input) { break }
        }
    }

    func isRaisedAbove(_ read: VerificationMustRead) -> Bool {
        // What looks off in it is said nowhere else.
        guard let lines = read.lines, read.flags?.isEmpty != false else { return false }
        return needs.contains { n in
            guard let kind = n.target?.kind, [.finding, .gap, .concern, .claim].contains(kind), let line = n.line else { return false }
            return n.current == currentSections.contains("summary") && n.path == read.path
                && line >= lines.start && line <= lines.end
        }
    }
    let mustRead = (report?.mustRead ?? []).map { ReviewPage.Read(entry: $0, raisedAbove: isRaisedAbove($0)) }
    let toRead = sortedStably(mustRead.filter { !$0.raisedAbove }) { [$0.entry.flags?.isEmpty == false ? 0 : 1] }

    let ci = evidence?.first { $0.id == "ci-checks" }.map { ReviewPage.CI(text: "CI: \($0.summary)", tone: $0.tone) }
        ?? ReviewPage.CI(text: "CI: no results for this commit", tone: "warn")
    let reasons = verdictReasons(input, needs: needs, ci: ci)
    let intent = report?.changeMap?.intent
    return ReviewPage(
        verdict: ReviewVerdict(assessment.suggestion), reasons: reasons, assessment: assessment, ci: ci,
        ranAt: ranAt(items, headSha: input.headSha, reasons: reasons),
        intent: intent?.isEmpty == false ? intent : report?.summary,
        anyResult: items.contains { $0.result != nil }, ran: currentSections.count, total: items.count,
        currentSections: currentSections, needsAnswer: needs, reads: toRead.prefix(maxReads).map(\.entry),
        moreReads: Array(toRead.dropFirst(maxReads)) + mustRead.filter(\.raisedAbove),
        notCovered: notCovered(input, assessment, failedSections: failedSections),
        low: low, followUps: followUps, disproved: byRank(lists.disproved),
        rejected: byRank(lists.rejected), claims: foldedClaims, unclaimed: report?.claims?.unclaimed ?? [],
        unclaimedLabel: report?.claims?.unclaimedLabel ?? "Not in the description",
        themes: themes.filter { $0.cohesion != "outlier" })
}

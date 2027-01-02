import Foundation

// What the verification checklist adds up to: a suggested decision on the
// PR with the reasons for it, and the comments a "request changes" review
// would carry. The rules are few and visible: the review page keeps everything
// behind a suggestion in view (`ReviewPage.swift`), so the reviewer can disagree.

public enum ReviewSuggestion: String, Sendable, Equatable {
    case approve
    case readFirst = "read_first"
    case requestChanges = "request_changes"
    case reviewDeeper = "review_deeper"
    case runChecks = "run_checks"

    /// What it says in an exported report.
    public var label: String {
        switch self {
        case .approve: return "Looks ready to approve"
        case .readFirst: return "No issues, but read the risky parts yourself"
        case .requestChanges: return "Changes needed"
        case .reviewDeeper: return "Review deeper first"
        case .runChecks: return "Run the checks first"
        }
    }
}

public struct ReviewAssessment: Sendable, Equatable {
    public var suggestion: ReviewSuggestion
    /// Why changes are needed: each one is enough on its own.
    public var blockers: [String]
    /// What deserves a closer look before approving.
    public var concerns: [String]
    /// What makes the change worth a person's reading though nothing is wrong
    /// with it. The author can't fix these, so they never read as problems.
    public var attention: [String] = []
    /// Labels of the default checks with no result for the PR's head.
    public var notRun: [String]
}

/// Impact bands run 1 to 5; 4 and 5 are the ones the server calls high.
public let highImpactBand = 4

/// Checks whose findings are follow-ups, not reasons to hold the PR: they
/// never block, change the suggestion or start ticked in a drafted review, and
/// a run of one that hasn't happened isn't waited on.
let followUpChecks: Set<String> = ["improvements"]

/// Whether a section's check has to run, whole, before the verdict can be ready.
func isRequiredCheck(_ section: String) -> Bool {
    VerificationSections.defaults.contains(section) && !followUpChecks.contains(section)
}

private func countFindings(_ report: VerificationReport, severity: String) -> Int {
    let inChecks = VerificationSections.checks.filter { !followUpChecks.contains($0) }
        .flatMap { report.check($0)?.findings ?? [] }
    return (inChecks + (report.claims?.gaps ?? [])).filter { $0.severity == severity && $0.folded != true }.count
}

/// The suggested decision. Changes are needed when CI fails, a scanner raised
/// a high alert, a claim isn't met, or a check found something high. A closer
/// look is due for an outlier, a partial claim, a claim its test doesn't show,
/// a medium finding, a high risk concern, a simpler approach, a security bot's
/// comment, CI that hasn't passed, or a check not run on the PR's head or that
/// covered only part of it. A high-risk change with none of that has no issues,
/// and is one to read before approving.
///
/// `evidence` is nil when there is none for the PR's head: not loaded yet, or
/// read at another commit.
public func assessReview(report: VerificationReport?, evidence: [EvidenceItem]?, items: [ChecklistItem],
                         mutation: MutationRun? = nil, upstack: VerificationUpstack? = nil) -> ReviewAssessment {
    var blockers: [String] = []
    var concerns: [String] = []
    var attention: [String] = []
    let judged = items.filter { isRequiredCheck($0.section) }
    let notRun = judged.filter { $0.result?.current != true }.map(\.label)

    if let ci = evidence?.first(where: { $0.id == "ci-checks" }) {
        if ci.tone == "bad" { blockers.append("CI: \(ci.summary)") } else if ci.tone != "good" { concerns.append("CI: \(ci.summary)") }
    } else {
        concerns.append("No CI results for this commit yet")
    }
    // A check that finds nothing in files it never read hasn't cleared them.
    for item in judged {
        if let result = item.result, result.current, let incomplete = result.incomplete {
            concerns.append("\(item.label) is incomplete: \(incomplete)")
        }
    }
    let highAlerts = evidence?.first(where: { $0.id == "code-scanning" })?.entries.filter { $0.severity == "high" }.count ?? 0
    if highAlerts > 0 {
        blockers.append(reportPlural(highAlerts, "high code scanning alert", "high code scanning alerts"))
    }
    if let bots = evidence?.first(where: { $0.id == "security-bots" }), !bots.entries.isEmpty {
        concerns.append("Security bots commented: \(bots.summary)")
    }

    if let report {
        for c in report.claims?.items ?? [] where c.status == "missing" || c.status == "contradicted" {
            blockers.append("Claim \(c.status): \(c.claim)")
        }
        let partial = report.claims?.items.filter { $0.status == "partial" }.count ?? 0
        if partial > 0 { concerns.append(reportPlural(partial, "claim only partly met", "claims only partly met")) }
        let unproved = report.claims?.items.filter { $0.wrongProof != nil }.count ?? 0
        if unproved > 0 {
            concerns.append(reportPlural(unproved, "claim its test doesn't show", "claims their tests don't show"))
        }

        let high = countFindings(report, severity: "high")
        if high > 0 { blockers.append(reportPlural(high, "high finding", "high findings")) }
        // Still a blocker: the PR's author controls the layer above, so it can
        // only point at where a fix may be. Only results for the current
        // commit have line numbers the layer's can be matched against.
        let current = Set(items.filter { $0.result?.current == true }.map(\.section))
        let above = VerificationSections.checks.filter { current.contains($0) && !followUpChecks.contains($0) }
            .flatMap { report.check($0)?.findings ?? [] }
            .filter { $0.severity == "high" }
            .compactMap { changedUpstack(upstack, path: $0.path, line: $0.line) }
        if !above.isEmpty {
            var layers: [String] = []
            for l in above where !layers.contains("#\(l.number)") { layers.append("#\(l.number)") }
            concerns.append("\(reportPlural(above.count, "high finding is", "high findings are")) on lines that \(layers.joined(separator: ", ")) (stacked above) changes; check whether \(above.count == 1 ? "it's" : "they're") fixed there")
        }
        let medium = countFindings(report, severity: "medium")
        if medium > 0 { concerns.append(reportPlural(medium, "medium finding", "medium findings")) }

        let risky = report.risk?.concerns.filter { $0.severity == "high" && $0.folded != true }.count ?? 0
        if risky > 0 { concerns.append(reportPlural(risky, "high risk concern", "high risk concerns")) }

        let unrun = report.repoVerify?.commands?.filter(\.hasNoResult).count ?? 0
        if unrun > 0 {
            concerns.append("Repo verification: \(reportPlural(unrun, "command", "commands")) didn't run, so nothing is known from \(unrun == 1 ? "it" : "them")")
        } else if report.repoVerify?.status == "incomplete" {
            concerns.append("Repo verification is incomplete: not every command passed")
        }

        if let risk = report.risk, risk.level == "high" || (risk.impact?.band ?? 0) >= highImpactBand {
            attention.append("High risk: \(risk.clientImpact)")
        }
        let outliers = report.changeMap?.themes.filter { $0.cohesion == "outlier" } ?? []
        if !outliers.isEmpty {
            concerns.append("\(reportPlural(outliers.count, "change doesn't", "changes don't")) seem to belong to the PR's goal: \(outliers.map(\.title).joined(separator: ", "))")
        }
        if let rating = report.approach?.rating, rating == "simpler" || rating == "much-simpler" {
            concerns.append(rating == "much-simpler" ? "A much simpler way exists" : "A simpler way exists")
        }
    }

    // Mutation testing runs the PR's code, so it is opt-in: not having run it isn't a gap.
    if let summary = mutation?.currentSummary, summary.verdict == "weak" || summary.verdict == "mixed" {
        concerns.append("Mutation testing: \(summary.verdict), \(reportPlural(summary.survived, "mutant", "mutants")) the tests missed")
    }

    let nothingRun = !judged.isEmpty && notRun.count == judged.count
    let suggestion: ReviewSuggestion
    if !blockers.isEmpty {
        suggestion = .requestChanges
    } else if nothingRun {
        suggestion = .runChecks
    } else if !concerns.isEmpty || !notRun.isEmpty {
        suggestion = .reviewDeeper
    } else {
        suggestion = attention.isEmpty ? .approve : .readFirst
    }
    return ReviewAssessment(suggestion: suggestion, blockers: blockers, concerns: concerns, attention: attention,
                            notRun: notRun)
}

/// A comment a "request changes" review can carry, drafted from the report.
public struct DraftComment: Sendable, Equatable, Identifiable {
    /// Built from what the comment is about, so it names the same comment when the report refreshes.
    public var id: String
    /// Where it came from, as the report labels it.
    public var source: String
    public var title: String
    /// The comment text, made safe to post; the reviewer can edit it.
    public var body: String
    public var severity: String
    /// With both, it goes on its line; without, into the review's summary.
    public var path: String?
    public var line: Int?
    /// Ticked at first: the ones a reviewer would almost always raise.
    public var pickedByDefault: Bool
    /// The `sourceKey` of the draft the server makes from the same item, when it makes one.
    public var draftKey: String?
    /// The report item it came from, so posting it is kept as feedback on that item. Nil for CI.
    public var about: About?
    /// What it is about is out of view: disproved, or with `rejectedBefore`, rejected.
    public var folded = false
    public var rejectedBefore: RejectedBefore?

    public struct About: Sendable, Equatable {
        public var section: String
        public var kind: FeedbackKind
        public var item: FeedbackItem
    }

    public var isOnLine: Bool { path != nil && line != nil }
}

/// What the reviewer did to the drafted comments in the request-changes form.
public struct DraftPicks: Sendable, Equatable {
    public var ticks: [String: Bool] = [:]
    public var edits: [String: String] = [:]
    /// Posted from the diff as draft comments, so they aren't part of this review.
    public var inDrafts: Set<String>

    public init(ticks: [String: Bool] = [:], edits: [String: String] = [:], inDrafts: Set<String> = []) {
        self.ticks = ticks
        self.edits = edits
        self.inDrafts = inDrafts
    }

    public func isPicked(_ d: DraftComment) -> Bool {
        !inDrafts.contains(d.id) && (ticks[d.id] ?? d.pickedByDefault)
    }

    /// One the reviewer ticked or edited stays when its finding leaves the page.
    public func shown(_ drafts: [DraftComment]) -> [DraftComment] {
        drafts.filter { !$0.folded || ticks[$0.id] == true || edits[$0.id] != nil }
    }

    /// What goes into the review, as edited.
    public func chosen(_ drafts: [DraftComment]) -> [DraftComment] {
        shown(drafts).filter(isPicked).map { d in
            var d = d
            d.body = edits[d.id] ?? d.body
            return d
        }
    }
}

/// Comments for a "request changes" review: unmet claims, outlier questions,
/// unfinished work, high and medium findings, risk concerns, and failing CI.
/// Only results for the PR's head go on a line, since an older head's line
/// numbers may point at different code now; `currentSections` names those. So
/// do only lines in `changedPaths`, when given: GitHub refuses a comment on a
/// file the PR doesn't change, which a bug or improvement can cite. What the
/// server folded is marked, so a form can keep one the reviewer already picked.
public func draftComments(report: VerificationReport?, evidence: [EvidenceItem]?, currentSections: Set<String>,
                          changedPaths: Set<String>? = nil) -> [DraftComment] {
    var drafts: [DraftComment] = []
    var ids = Set<String>()
    var foldedIds = Set<String>()
    func add(section: String, source: String, title: String, detail: String, severity: String,
             path: String? = nil, line: Int? = nil, pickedByDefault: Bool, draftKey: String? = nil,
             about: DraftComment.About? = nil, folded: Bool? = nil, rejectedBefore: RejectedBefore? = nil) {
        let located = currentSections.contains(section) && path?.isEmpty == false && (line ?? 0) != 0
            && (changedPaths == nil || changedPaths?.contains(path ?? "") == true)
        let base = "\(section):\(path ?? ""):\(line.map(String.init) ?? ""):\(title)"
        var id = base
        // Two identical results would share an id; the next gets a suffix.
        var n = 2
        while ids.contains(id) {
            id = "\(base)#\(n)"
            n += 1
        }
        ids.insert(id)
        if folded == true { foldedIds.insert(id) }
        drafts.append(DraftComment(
            id: id, source: source, title: title,
            body: findingCommentBody(title: title, detail: detail, severity: severity, section: source),
            severity: severity, path: located ? path : nil, line: located ? line : nil,
            pickedByDefault: pickedByDefault, draftKey: draftKey, about: about, folded: folded == true,
            rejectedBefore: folded == true ? rejectedBefore : nil))
    }
    func about(_ section: String, _ kind: FeedbackKind, title: String, detail: String, rating: String?,
               path: String?, line: Int?) -> DraftComment.About {
        DraftComment.About(section: section, kind: kind,
                           item: FeedbackItem(title: title, detail: detail, rating: rating, path: path, line: line))
    }
    // As the server's `verification_drafts` has it: a draft needs a line, and
    // the first item with a key keeps it, a low one included. A folded item gets
    // no new draft, but one posted before it folded has its key.
    var keys = Set<String>()
    func takeDraftKey(_ kind: String, _ title: String, path: String?, line: Int?, folded: Bool? = nil) -> String? {
        guard let path, !path.isEmpty, let line, line != 0 else { return nil }
        let words = title.lowercased().split(whereSeparator: \.isWhitespace).joined(separator: " ")
        let key = "\(kind):\(path):\(words)"
        if folded == true { return key }
        return keys.insert(key).inserted ? key : nil
    }

    if let report {
        // Skip a covered claim: its finding is drafted from its own list.
        for c in report.claims?.items ?? []
        where c.status != "verified" && c.status != "unverifiable" && c.coveredBy == nil {
            let severity = c.status == "partial" ? "medium" : "high"
            // The line given for a contradiction may not be there, so the reviewer decides.
            let unsureLine = c.status == "contradicted" && c.support == "unverified"
            add(section: "claims", source: "\(c.sourceLabel): \(c.status)", title: c.claim, detail: c.evidence,
                severity: severity, path: c.path, line: c.line, pickedByDefault: severity == "high" && !unsureLine,
                draftKey: takeDraftKey("claim", c.claim, path: c.path, line: c.line),
                about: about("claims", .claim, title: c.claim, detail: c.evidence, rating: c.status, path: c.path, line: c.line))
        }
        for t in report.changeMap?.themes ?? [] {
            guard t.cohesion == "outlier", !t.question.isEmpty, let first = t.files.first else { continue }
            add(section: "changeMap", source: "Change map", title: t.title, detail: t.question, severity: "medium",
                path: first.path, line: first.lines?.start ?? 1, pickedByDefault: true,
                about: about("changeMap", .theme, title: t.title, detail: t.question, rating: t.risk, path: first.path,
                             line: first.lines?.start ?? 1))
        }
        for g in report.claims?.gaps ?? [] {
            let draftKey = takeDraftKey("gap", g.title, path: g.path, line: g.line, folded: g.folded)
            if g.severity == "low" { continue }
            add(section: "claims", source: "Unfinished work", title: g.title, detail: g.commentDetail, severity: g.severity,
                path: g.path, line: g.line, pickedByDefault: g.severity == "high", draftKey: draftKey,
                about: about("claims", .gap, title: g.title, detail: g.detailWithFix, rating: g.severity, path: g.path, line: g.line),
                folded: g.folded, rejectedBefore: g.rejectedBefore)
        }
        for key in VerificationSections.checks {
            for f in report.check(key)?.findings ?? [] {
                let draftKey = takeDraftKey(key, f.title, path: f.path, line: f.line, folded: f.folded)
                if f.severity == "low" { continue }
                add(section: key, source: verificationCheckLabels[key] ?? key, title: f.title, detail: f.commentDetail,
                    severity: f.severity, path: f.path, line: f.line,
                    pickedByDefault: f.severity == "high" && !followUpChecks.contains(key), draftKey: draftKey,
                    about: about(key, .finding, title: f.title, detail: f.detailWithFix, rating: f.severity, path: f.path, line: f.line),
                    folded: f.folded, rejectedBefore: f.rejectedBefore)
            }
        }
        for c in report.risk?.concerns ?? [] {
            // Concerns from before they carried a severity read as medium.
            let severity = c.severity ?? "medium"
            add(section: "risk", source: "Risk", title: c.title, detail: c.commentDetail, severity: severity,
                path: c.path, line: c.line, pickedByDefault: severity == "high",
                draftKey: takeDraftKey("risk", c.title, path: c.path, line: c.line, folded: c.folded),
                about: about("risk", .concern, title: c.title, detail: c.detailWithFix, rating: c.severity, path: c.path, line: c.line),
                folded: c.folded, rejectedBefore: c.rejectedBefore)
        }
    }

    // A failing check, for the summary. Its annotations are left out: they
    // already show on the PR's lines, where the check put them.
    for e in evidence?.first(where: { $0.id == "ci-checks" })?.entries ?? [] where e.severity == "high" && e.path == nil {
        add(section: "evidence", source: "CI", title: e.title, detail: e.detail, severity: "high", pickedByDefault: true)
    }
    for i in drafts.indices where foldedIds.contains(drafts[i].id) && drafts[i].draftKey.map(keys.contains) == true {
        drafts[i].draftKey = nil
    }
    return drafts
}

/// The review's summary: each picked comment with no line, whole, then how
/// many went on the diff.
public func reviewSummary(_ picked: [DraftComment]) -> String {
    let onDiff = picked.filter(\.isOnLine)
    var parts = ["Requesting changes based on the verification report."]
    parts += picked.filter { !$0.isOnLine }.map(\.body)
    if !onDiff.isEmpty {
        parts.append("\(reportPlural(onDiff.count, "more comment is", "more comments are")) on the diff.")
    }
    return parts.joined(separator: "\n\n")
}

/// How a "request changes" attempt ended.
public struct RequestChangesOutcome: Sendable, Equatable {
    /// Drafts on the PR that a retry at the same head must not post again.
    /// Empty once the verdict is sent.
    public var posted: Set<String>
    /// Nil when the verdict went through.
    public var error: String?
    /// The drafts this attempt put on the PR, on a line or in the summary.
    public var landed: [DraftComment] = []
}

/// Posts each chosen draft that has a line, one at a time, then the verdict.
/// The verdict is sent only once every comment is up, so a failure never
/// leaves it pointing at comments that aren't there. Drafts in `posted` are
/// skipped; a draft without a path and line is never posted as a line
/// comment, since its text is already in `summary`. `reportSeen` is the head the
/// report's line numbers count in, and `seen` the one the verdict is on.
public func sendChangesRequest(client: YarvisClient, ref: PrRef, chosen: [DraftComment], summary: String,
                           seen: SeenCommits, reportSeen: SeenCommits, posted: Set<String>) async -> RequestChangesOutcome {
    var posted = posted
    var landed: [DraftComment] = []
    do {
        for d in chosen {
            guard let path = d.path, let line = d.line, !posted.contains(d.id) else { continue }
            _ = try await client.postPrComment(ref, NewPrComment(path: path, line: line, body: d.body), seen: reportSeen)
            posted.insert(d.id)
            landed.append(d)
        }
        try await client.applyReviewAction(ref, .requestChanges, body: summary, seen: seen)
        // The reviewer may have written a ticked comment out of the summary.
        landed += chosen.filter { d in
            let text = d.body.trimmingCharacters(in: .whitespacesAndNewlines)
            return !d.isOnLine && !text.isEmpty && summary.contains(text)
        }
        return RequestChangesOutcome(posted: [], error: nil, landed: landed)
    } catch {
        return RequestChangesOutcome(posted: posted, error: error.localizedDescription, landed: landed)
    }
}

/// Feedback saying each draft was posted, under the run that wrote its item. CI entries have none.
public func postedFeedback(_ drafts: [DraftComment], items: [ChecklistItem]) -> [FeedbackInput] {
    drafts.compactMap { d in
        guard let about = d.about, let run = items.first(where: { $0.section == about.section })?.result else { return nil }
        return FeedbackInput(runId: run.id, section: about.section, kind: about.kind, item: about.item, change: .action(.postedPr))
    }
}

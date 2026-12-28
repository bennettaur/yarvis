import Foundation
import Testing
@testable import YarvisClient

private let head = "abc1234ffff"

private func run(_ status: String = "succeeded", head sha: String = head, error: String? = nil,
                 incomplete: String? = nil) -> ChecklistRun {
    ChecklistRun(id: "r", status: status, live: false, headSha: sha, current: sha == head, error: error, startedAt: "",
                 incomplete: incomplete)
}

private let stale = run(head: "0ld5678eeee")

private let checklistLabels = [
    "summary": "Summary and must-read files", "changeMap": "Change map", "claims": "Claim ledger", "risk": "Risk",
    "approach": "Simpler approach",
]

private struct Runs {
    var latest: ChecklistRun? = run()
    var result: ChecklistRun? = run()
}

/// Every default check with a result at the head, but for those in `over`.
private func items(_ over: [String: Runs] = [:]) -> [ChecklistItem] {
    VerificationSections.defaults.map { s in
        let runs = over[s] ?? Runs()
        return ChecklistItem(section: s, theme: "correctness", label: checklistLabels[s] ?? verificationCheckLabels[s] ?? s, description: "",
                             latest: runs.latest, result: runs.result)
    }
}

private func entry(_ title: String = "test: failed", _ severity: String = "high", path: String? = nil,
                   line: Int? = nil) -> EvidenceEntry {
    EvidenceEntry(source: "test", title: title, detail: "", severity: severity, path: path, line: line)
}

private func evidence(_ id: String = "ci-checks", label: String = "CI checks", summary: String = "All 4 passed",
                      tone: String = "good", entries: [EvidenceEntry] = [], hidden: Int = 0,
                      note: String? = nil) -> EvidenceItem {
    EvidenceItem(id: id, theme: "correctness", label: label, description: "", summary: summary, tone: tone, entries: entries,
                 hiddenEntries: hidden, note: note)
}

private func finding(_ title: String, _ severity: String = "medium", path: String? = nil, line: Int? = nil,
                     _ change: (inout VerificationFinding) -> Void = { _ in }) -> VerificationFinding {
    var f = VerificationFinding(title: title, detail: "d", severity: severity, path: path, line: line)
    change(&f)
    return f
}

private func check(_ findings: VerificationFinding...) -> VerificationCheck {
    VerificationCheck(status: "issues", findings: findings)
}

private func claim(_ text: String = "Works offline", status: String = "missing", support: String? = nil, path: String? = nil,
                   line: Int? = nil, coveredBy: String? = nil) -> VerificationClaim {
    VerificationClaim(claim: text, source: "description", status: status, evidence: "e", path: path, line: line,
                      coveredBy: coveredBy, support: support)
}

private func claims(_ items: VerificationClaim..., gaps: [VerificationFinding] = []) -> VerificationClaims {
    VerificationClaims(items: items, gaps: gaps)
}

private func change(_ title: String = "c", band: Int = 2, path: String? = nil, line: Int? = nil) -> VerificationChange {
    VerificationChange(kind: "logic", title: title, reach: "core", evidence: "unproven", sensitive: false, count: 1, check: "",
                       path: path, line: line, band: band)
}

private func impact(_ band: Int, _ changes: [VerificationChange] = []) -> VerificationImpact {
    VerificationImpact(band: band, highestChangeBand: band, load: 1, raisedByVolume: 0, counts: ["logic": 1], changes: changes)
}

private func risk(_ level: String = "low", concerns: [VerificationConcern] = [],
                  impact: VerificationImpact? = nil) -> VerificationRisk {
    VerificationRisk(level: level, clientImpact: "Uploads fail", mitigations: [], concerns: concerns, impact: impact)
}

private func outlier(question: String = "") -> VerificationChangeMap {
    VerificationChangeMap(intent: "", themes: [
        ChangeTheme(title: "Bump the timeout", description: "", risk: "low", cohesion: "outlier", question: question,
                    files: [.init(path: "http.ts")]),
    ], unmapped: [])
}

private func mutation(_ verdict: String = "weak", status: String = "succeeded", killed: Int = 0, survived: Int = 5,
                      uncovered: Int = 0, valid: Int = 8) -> MutationRun {
    let summary = MutationSummary(killed: killed, survived: survived, timeouts: 0, errors: 0, uncovered: uncovered, equivalent: 0,
                                  valid: valid, killRate: nil, verdict: verdict, notes: [])
    return MutationRun(id: "m1", headSha: head, status: status, phase: "done",
                       summary: status == "succeeded" ? summary : nil, startedAt: "", isCurrentHead: true, live: false)
}

private let clean = VerificationReport(
    mustRead: [], coverage: ReportCoverage(examined: 3, total: 3, skimmed: [], notExamined: [], laneGaps: []))

private func report(_ change: (inout VerificationReport) -> Void) -> VerificationReport {
    var r = clean
    change(&r)
    return r
}

private func page(_ report: VerificationReport = clean, evidence ev: [EvidenceItem]? = [evidence()], note: String? = nil,
                  items its: [ChecklistItem] = items(), defaults: [String] = VerificationSections.defaults,
                  mutation: MutationRun? = nil, prevention: [PreventionSuggestion] = [],
                  isRejected: @escaping @Sendable (ItemTarget) -> Bool = { _ in false }) -> ReviewPage {
    let shown = reviewPage(ReviewPageInput(report: report, evidence: ev, evidenceNote: note, items: its,
                                           defaultSections: defaults, headSha: head, mutation: mutation,
                                           prevention: prevention, isRejected: isRejected))
    // Checked on every page here, so a rule added to the verdict can't leave it unexplained.
    #expect(shown.reasons.isEmpty == (shown.verdict == .ready))
    return shown
}

private func titles(_ list: [PageItem]) -> [String] { list.map(\.title) }

private let disagree = FindingOpinion(verdict: "disagree", reason: "no")

@Suite struct ReviewPageVerdictTests {
    @Test func isReadyOnlyWithEveryCheckCleanAtTheHeadAndCIPassed() {
        let ready = page()
        #expect(ready.verdict == .ready)
        #expect(ready.ci == .init(text: "CI: All 4 passed", tone: "good"))
        #expect(ready.ranAt == "Checks ran at abc1234")
        #expect(ready.needsAnswer.isEmpty && ready.notCovered.isEmpty)
        #expect(approvalWarning(ready) == nil)
    }

    @Test func aContradictedClaimAloneNeedsChanges() {
        let shown = page(report { $0.claims = claims(claim(status: "contradicted")) })
        #expect(shown.verdict == .changesNeeded)
        #expect(shown.needsAnswer.map(\.severity) == ["high"])
        #expect(shown.assessment.blockers == ["Claim contradicted: Works offline"])
    }

    /// Each thing that can keep the verdict from ready, alone, is on the list and is the one reason given.
    @Test func keepsWhateverHoldsTheVerdictInView() {
        let reports: [(String, VerificationReport)] = [
            ("a high finding", report { $0.bugs = check(finding("x", "high")) }),
            ("a medium finding", report { $0.quality = check(finding("x")) }),
            ("unfinished work", report { $0.claims = claims(gaps: [finding("x")]) }),
            ("a missing claim", report { $0.claims = claims(claim()) }),
            ("a missing claim on a low security finding", report {
                $0.security = check(finding("x", "low", path: "a.ts", line: 10))
                $0.claims = claims(claim(path: "a.ts", line: 11, coveredBy: "security"))
            }),
            ("a partial claim", report { $0.claims = claims(claim(status: "partial")) }),
            ("a high risk concern", report {
                $0.risk = risk(concerns: [VerificationConcern(title: "r", detail: "d", severity: "high")])
            }),
            ("an outlier with no question", report { $0.changeMap = outlier() }),
            ("a simpler approach", report {
                $0.approach = VerificationApproach(rating: "simpler", reason: "r", alternative: "a")
            }),
        ]
        let found = VerdictReason(kind: .found, text: "1 finding to answer", listedIn: .needsAnswer)
        for (name, r) in reports {
            let shown = page(r)
            #expect(shown.needsAnswer.count == 1, "\(name)")
            #expect(shown.reasons == [found], "\(name)")
        }
        for verdict in ["weak", "mixed"] {
            let shown = page(mutation: mutation(verdict))
            #expect(shown.needsAnswer.count == 1, "\(verdict)")
            #expect(shown.reasons == [found], "\(verdict)")
        }
        for ev in [evidence("code-scanning", entries: [entry()]), evidence("security-bots", entries: [entry("t", "low")])] {
            let shown = page(evidence: [evidence(), ev])
            #expect(shown.needsAnswer.count == 1, "\(ev.id)")
            #expect(shown.reasons == [found], "\(ev.id)")
        }
        for ev in [evidence(summary: "1 failing", tone: "bad", entries: [entry()]), evidence(tone: "bad")] {
            let shown = page(evidence: [ev])
            #expect(shown.needsAnswer.count == 1)
            #expect(shown.reasons == [VerdictReason(kind: .ci, text: shown.ci.text, listedIn: .needsAnswer)])
        }
    }

    @Test func findsNoIssuesInAPRThatIsOnlyHighRiskAndPointsToWhatToRead() {
        for r in [report { $0.risk = risk("high") }, report { $0.risk = risk(impact: impact(4)) }] {
            let shown = page(r)
            #expect(shown.verdict == .readFirst)
            #expect(shown.needsAnswer.count == 1)
            #expect(shown.reasons == [VerdictReason(kind: .found, text: "High risk or impact", listedIn: .needsAnswer)])
        }
        let alsoWrong = page(report { $0.risk = risk("high"); $0.quality = check(finding("x")) })
        #expect(alsoWrong.verdict == .unknown)
        #expect(alsoWrong.reasons.map(\.text) == ["1 finding to answer"])
    }

    @Test func saysWhatNoListItemCan() {
        let pending = page(evidence: [evidence(summary: "2 running", tone: "warn")])
        #expect(pending.verdict == .unknown)
        #expect(pending.ci == .init(text: "CI: 2 running", tone: "warn"))

        let noCi = page(evidence: nil, note: "CI results are for 0ld5678")
        #expect(noCi.ci.tone == "warn")
        #expect(noCi.reasons == [VerdictReason(kind: .ci, text: "CI: no results for this commit", listedIn: .notCovered)])
        #expect(noCi.notCovered.map(\.text) == ["CI results are for 0ld5678"])
        #expect(page(evidence: nil).reasons == [VerdictReason(kind: .ci, text: "CI: no results for this commit")])

        for over in [Runs(latest: nil, result: nil), Runs(latest: run("failed", error: "boom"), result: nil),
                     Runs(latest: run("running"), result: nil), Runs(latest: stale, result: stale),
                     Runs(result: run(incomplete: "1 changed file not read"))] {
            let gap = page(items: items(["security": over]))
            #expect(gap.verdict == .unknown)
            #expect(gap.notCovered.map(\.text).joined().contains("Security"))
        }
    }

    @Test func saysHowEachUnfinishedCheckIsUnfinishedApartFromWhatWasFound() {
        let shown = page(report {
            $0.bugs = check(finding("x"))
            $0.quality = check(finding("y", "high"))
        }, items: items([
            "security": Runs(latest: run("running"), result: stale),
            "tests": Runs(latest: stale, result: stale),
            "performance": Runs(latest: stale, result: stale),
            "comments": Runs(latest: run("failed"), result: nil),
            "claims": Runs(latest: nil, result: nil),
            "rollout": Runs(latest: run("cancelled"), result: nil),
            // A re-run doesn't undo the result it would replace.
            "complexity": Runs(latest: run("running")),
            "observability": Runs(latest: run("failed")),
            "risk": Runs(result: run(incomplete: "1 changed file not read")),
            // Follow-ups never hold the verdict.
            "improvements": Runs(latest: nil, result: nil),
        ]))
        #expect(shown.reasons.count == 2)
        #expect(shown.reasons.first?.text == "2 findings to answer")
        #expect(shown.reasons.last?.kind == .checks && shown.reasons.last?.listedIn == .notCovered)
        let parts = shown.reasons.last?.text.replacingOccurrences(of: "checks", with: "check").components(separatedBy: ", ").sorted()
        #expect(parts == ["1 cancelled", "1 check not run", "1 failed", "1 incomplete", "1 still running", "2 out of date"])
    }

    @Test func givesCIAsTheReasonUntilItFinishes() {
        #expect(page(evidence: [evidence(summary: "No checks", tone: "muted")]).reasons
            == [VerdictReason(kind: .ci, text: "CI: No checks")])
        #expect(page(evidence: [evidence(summary: "1 running", tone: "muted", entries: [entry("lint: running", "info")])]).reasons
            == [VerdictReason(kind: .ci, text: "CI: 1 check without a result", listedIn: .notCovered)])
        // The summary says all passed when a check left only notices.
        #expect(page(evidence: [evidence(tone: "muted", entries: [entry("n", "info", path: "a.ts", line: 1)])]).reasons
            == [VerdictReason(kind: .ci, text: "CI left notices", listedIn: .notCovered)])
    }

    @Test func keepsCIApartFromTheFindings() {
        func reasons(_ ev: EvidenceItem) -> [String] {
            page(report { $0.bugs = check(finding("x")) }, evidence: [ev]).reasons.map(\.text)
        }
        #expect(reasons(evidence(summary: "1 running", tone: "warn", entries: [
            entry("w", "medium", path: "a.ts", line: 1), entry("lint: running", "info"),
        ])) == ["1 finding to answer", "CI left warnings", "CI: 1 check without a result"])
        #expect(reasons(evidence(summary: "2 of 8 failing", tone: "bad", entries: [entry(), entry()], hidden: 7))
            == ["1 finding to answer", "CI: 2 of 8 failing"])
        #expect(reasons(evidence(tone: "bad", entries: [entry(path: "a.ts", line: 1)])).last == "CI left errors")
    }

    @Test func doesntGiveAsAReasonWhatDoesntHoldTheVerdict() {
        let shown = page(report {
            $0.security = check(finding("s", "low"))
            $0.improvements = check(finding("i") { $0.alsoIn = ["security"] })
            $0.risk = risk(concerns: [VerificationConcern(title: "r", detail: "d")])
        }, evidence: [evidence(), evidence("code-scanning", entries: [entry("l", "low"), entry("m", "medium")])])
        #expect(shown.needsAnswer.count == 5)
        #expect(shown.verdict == .ready)
        #expect(approvalWarning(shown) == "5 things above need an answer. Approve only if you've looked for yourself.")
    }

    @Test func countsASecurityBotsCommentsNotTheHiddenNote() {
        let bots = evidence("security-bots", entries: [entry("t", "low")], hidden: 3)
        #expect(page(evidence: [evidence(), bots]).reasons.map(\.text) == ["1 finding to answer"])
    }

    @Test func namesAMixedMutationResultThatMissedNoBug() {
        let item = page(mutation: mutation("mixed", survived: 0)).needsAnswer.first
        #expect(item?.badge == "tests: mixed")
        #expect(item?.title == "Too few deliberate bugs reached a test to call the tests strong")
    }

    @Test func approvingSaysWhatItWouldPassOver() {
        #expect(approvalWarning(page(report { $0.bugs = check(finding("x")) }))
            == "One thing above needs an answer. Approve only if you've looked for yourself.")
        #expect(approvalWarning(page(items: items(["bugs": Runs(latest: nil, result: nil)])))
            == "One check hasn't run on this commit. Approve only if you've looked for yourself.")
        #expect(approvalWarning(page(evidence: [evidence(summary: "No checks", tone: "muted")]))
            == "CI or a check above hasn't given a clean result. Approve only if you've looked for yourself.")
        #expect(approvalWarning(page(report { $0.coverage = nil }))
            == "Something above wasn't covered. Approve only if you've looked for yourself.")
    }
}

@Suite struct ReviewPageTargetTests {
    @Test func keepsTheVerdictsKeyWhileItsReasonsChange() {
        let one = verdictTarget(page(report { $0.bugs = check(finding("x")) }), section: "summary")
        let two = verdictTarget(page(report { $0.bugs = check(finding("x"), finding("y")) }), section: "summary")
        #expect(one.item == FeedbackItem(
            title: "Can't tell yet", detail: "Why: 1 finding to answer. Needs a closer look for: 1 medium finding.",
            rating: "unknown"))
        #expect(two.item.detail.contains("2 medium findings"))
        #expect(two.item.title == one.item.title)
        #expect(verdictTarget(page(), section: "summary").item.title == "Ready")
    }

    @Test func keepsTheVerdictsAnswerWhenAnEarlierCheckFinishes() {
        let shown = page()
        let runId: (String) -> String? = { "run-\($0)" }
        func row(_ section: String, _ verdict: String?) -> ReportFeedback {
            let t = verdictTarget(shown, section: section)
            return ReportFeedback(id: section, runId: "run-\(section)", section: section, kind: t.kind.rawValue,
                                  itemKey: feedbackItemKey(t.kind, t.item), verdict: verdict)
        }
        #expect(verdictFeedbackTarget(shown, feedback: [], runId: runId)?.section == "summary")
        // One taken back is no answer.
        #expect(verdictFeedbackTarget(shown, feedback: [row("summary", nil), row("tests", "accepted")], runId: runId)?.section
            == "tests")
        let none = page(items: items(Dictionary(uniqueKeysWithValues: VerificationSections.defaults.map {
            ($0, Runs(latest: stale, result: stale))
        })))
        #expect(verdictFeedbackTarget(none, feedback: [], runId: runId) == nil)
    }

    @Test func keysTheRiskLevelAsTheWebDoes() {
        let target = riskLevelTarget(risk("high"))
        #expect(feedbackItemKey(target.kind, target.item) == #"["riskLevel","Overall risk level","",""]"#)
        #expect(target.item.rating == "high" && !target.canPost)
    }

    @Test func aScoredChangePostsOnlyWhatWouldProveIt() {
        var scored = change("Retry", band: 4, path: "a.ts", line: 3)
        scored.check = "It retries once"
        #expect(changeTarget(scored).item
            == FeedbackItem(title: "Retry", detail: "It retries once", rating: "4/5", path: "a.ts", line: 3))
        #expect(!changeTarget(scored).canPost)
        scored.fix = "Test a second failure"
        #expect(changeTarget(scored).item.detail == "It retries once\nTo prove it: Test a second failure")
        #expect(changeTarget(scored).canPost)
    }

    @Test func aThemePostsItsQuestionOrWhatItsProofsLeaveOut() {
        var theme = ChangeTheme(title: "Retries", description: "Adds retries", risk: "medium", cohesion: "core", question: "",
                                files: [.init(path: "http.ts")])
        #expect(themeTarget(theme).item.detail == "Adds retries")
        #expect(!themeTarget(theme).canPost)
        theme.riskWhy = "Every call goes through it"
        theme.unmitigated = "a timeout"
        #expect(themeTarget(theme).item.detail == "Every call goes through it\nNot covered: a timeout")
        #expect(themeTarget(theme).canPost)
        theme.question = "Why here?"
        #expect(themeTarget(theme).item.detail == "Why here?")
    }

    @Test func aThemeWithNoRiskPostsOnlyItsQuestion() {
        var theme = ChangeTheme(title: "Retries", description: "Adds retries", risk: "none", cohesion: "core", question: "",
                                files: [.init(path: "http.ts")])
        theme.unmitigated = "a timeout"
        #expect(!themeTarget(theme).canPost)
        theme.risk = "low"
        #expect(themeTarget(theme).canPost)
        theme.risk = "none"
        theme.question = "Why here?"
        #expect(themeTarget(theme).canPost)
    }

    @Test func anApproachIsWorthPostingOnlyWhenASimplerOneExists() {
        func target(_ rating: String) -> ItemTarget {
            approachTarget(VerificationApproach(rating: rating, reason: "Two paths.", alternative: "Use one.", path: nil, line: nil))
        }
        #expect(target("simpler").canPost && !target("no-simpler").canPost)
        #expect(target("simpler").item.detail == "Two paths. Use one.")
    }

    @Test func offersAnImpactScoreOnlyTheLevelsItIsntAt() {
        let target = impactTarget(risk(), impact(4))
        #expect(target.item.rating == "4/5")
        #expect(target.ratings == [.low, .medium])
    }

    @Test func filesAMutationResultUnderItsOwnRunOnceItHasOneForThisCommit() {
        var done = mutation(killed: 3, uncovered: 1)
        #expect(mutationTarget(done)?.runId == "m1")
        #expect(mutationTarget(done)?.item == FeedbackItem(
            title: "Mutation testing", detail: "Of 8 mutants scored, 3 caught and 5 missed; 1 in code no test runs.", rating: "weak"))
        done.isCurrentHead = false
        #expect(mutationTarget(done) == nil)
        #expect(mutationTarget(mutation(status: "running")) == nil)
    }

    @Test func mustReadsAndTheirFlagsAreJudgedApart() {
        let flag = VerificationMustRead.Flag(note: "Inverted?")
        let entry = VerificationMustRead(path: "a.ts", reason: "Is it safe?", lines: LineRange(start: 4, end: 9), flags: [flag], why: "Core")
        #expect(mustReadTarget(entry).item == FeedbackItem(title: "Is it safe?", detail: "Core", path: "a.ts", line: 4))
        #expect(!mustReadTarget(entry).canPost)
        #expect(mustReadFlagTarget(flag, in: entry).item
            == FeedbackItem(title: "Inverted?", detail: "Is it safe?", path: "a.ts", line: 4))
        #expect(mustReadFlagTarget(flag, in: entry).canPost)
    }

    @Test func aDraftedCommentIsAboutTheSameItemTheButtonsSaveFeedbackOn() {
        let r = report {
            $0.changeMap = outlier(question: "Why?")
            $0.claims = claims(claim(path: "offline.ts", line: 3),
                               gaps: [finding("TODO left", path: "todo.ts", line: 8) { $0.fix = "Finish it" }])
            $0.tests = check(finding("No eviction test", path: "cache.ts", line: 12) { $0.fix = "Add one" })
            $0.risk = risk(concerns: [VerificationConcern(title: "Stale reads", detail: "d", fix: "Clear it")])
        }
        let drafted = draftComments(report: r, evidence: nil, currentSections: []).compactMap(\.about)
        let shown = page(r)
        let targets = (shown.needsAnswer + shown.low + shown.followUps).compactMap(\.target)
        #expect(drafted.count == 5)
        #expect(Set(drafted.map { "\($0.section) \(feedbackItemKey($0.kind, $0.item)) \($0.item)" })
            == Set(targets.map { "\($0.section) \(feedbackItemKey($0.kind, $0.item)) \($0.item)" }))
    }
}

@Suite struct ReviewPageFoldTests {
    @Test func putsEveryItemInOnePlace() {
        let shown = page(report {
            $0.bugs = check(finding("high", "high"), finding("low", "low"))
            $0.improvements = check(finding("idea", "high"))
            $0.quality = check(finding("disproved") { $0.secondOpinion = disagree; $0.folded = true })
            $0.performance = check(finding("disputed") { $0.secondOpinion = disagree })
            $0.risk = risk(concerns: [VerificationConcern(title: "unrated", detail: "")])
            $0.claims = claims(claim(status: "verified"), claim())
        })
        #expect(titles(shown.needsAnswer) == ["high", "Works offline", "disputed", "unrated"])
        #expect(titles(shown.low) == ["low"])
        #expect(titles(shown.followUps) == ["idea"])
        #expect(titles(shown.disproved) == ["disproved"])
        #expect(shown.disproved.first?.opinion == disagree)
        #expect(shown.claims.map(\.status) == ["verified"])
    }

    @Test func neverFoldsAMaliciousIntentOrSecurityFinding() {
        func low(_ title: String, alsoIn: [String]? = nil) -> VerificationFinding {
            finding(title, "low") { $0.secondOpinion = disagree; $0.folded = true; $0.alsoIn = alsoIn }
        }
        let shown = page(report {
            $0.malice = MaliceCheck(status: "issues", findings: [low("m")])
            $0.security = check(low("s"))
            $0.quality = check(low("q", alsoIn: ["security"]))
            $0.improvements = check(low("i", alsoIn: ["malice"]))
            $0.risk = risk(concerns: [VerificationConcern(title: "r", detail: "", alsoIn: ["security"], secondOpinion: disagree,
                                                         severity: "low", folded: true)])
        })
        #expect(titles(shown.needsAnswer).sorted() == ["i", "m", "q", "r", "s"])
        #expect((shown.low + shown.followUps + shown.disproved + shown.rejected).isEmpty)
    }

    @Test func leavesADisprovedFindingOutOfTheVerdict() {
        #expect(page(report { $0.bugs = check(finding("b")) }).verdict == .unknown)
        #expect(page(report { $0.bugs = check(finding("b") { $0.folded = true }) }).verdict == .ready)
    }

    @Test func putsWhatTheServerFoldedForARejectionWithTheRejected() {
        let noted = RejectedBefore(reason: "Made up", answers: [])
        let folding = RejectedBefore(reason: "Made up", answers: [], folds: true)
        let shown = page(report {
            $0.bugs = check(finding("again") { $0.rejectedBefore = folding; $0.folded = true })
            $0.quality = check(
                finding("both") { $0.rejectedBefore = folding; $0.folded = true; $0.secondOpinion = disagree },
                finding("noted") { $0.rejectedBefore = noted; $0.folded = true; $0.secondOpinion = disagree })
            $0.tests = check(finding("worse", "high") { $0.rejectedBefore = noted })
            $0.security = check(finding("hole") { $0.rejectedBefore = noted })
        })
        #expect(titles(shown.rejected).sorted() == ["again", "both"])
        #expect(titles(shown.disproved) == ["noted"])
        #expect(titles(shown.needsAnswer) == ["worse", "hole"])
        #expect(shown.needsAnswer.map { $0.rejectedBefore?.reason } == ["Made up", "Made up"])
    }
}

@Suite struct ReviewPageListTests {
    @Test func putsTheWorstFirstAndSafetyFirstAmongEquals() {
        let shown = page(report {
            $0.quality = check(finding("quality high", "high"), finding("quality medium"))
            $0.security = check(finding("security low", "low"), finding("security high", "high"))
            $0.claims = claims(claim(status: "partial"))
        }, evidence: [evidence(tone: "bad", entries: [entry()])])
        #expect(titles(shown.needsAnswer) == ["security high", "quality high", "test: failed", "quality medium", "Works offline",
                                              "security low"])
    }

    @Test func namesEveryCheckThatFoundAProblemAndWhetherATestRunsItsLines() {
        let r = report {
            $0.bugs = check(finding("near", path: "a.ts", line: 10) { $0.alsoIn = ["concerns", "tests"] },
                            finding("far", path: "a.ts", line: 14))
            $0.risk = risk(impact: impact(2, [change(path: "a.ts", line: 9)]))
        }
        let shown = page(r).needsAnswer
        #expect(shown.first?.foundBy == ["Bugs", "Risk", "Test quality"])
        #expect(shown.first?.tests == "No test runs these lines.")
        #expect(shown.last?.tests == nil)
        // Line numbers from two commits can't be compared.
        #expect(page(r, items: items(["risk": Runs(result: stale)])).needsAnswer.first?.tests == nil)
    }

    @Test func listsAnUnmetClaimOnTheFindingAboutTheSameProblem() {
        let covered = claim(path: "a.ts", line: 11, coveredBy: "bugs")
        let shown = page(report {
            $0.bugs = check(finding("elsewhere", path: "a.ts", line: 90), finding("same", path: "a.ts", line: 10))
            $0.claims = claims(covered)
        })
        #expect(titles(shown.needsAnswer) == ["same", "elsewhere"])
        #expect(shown.needsAnswer.first?.claims == [covered])
        #expect(shown.claims == [covered])
        #expect(claimsDetail(shown.claims) == "1 raised above")
    }

    @Test func listsACoveredClaimByItselfWhenItsFindingIsFoldedOrCantBeTold() {
        let covered = claim(path: "a.ts", line: 11, coveredBy: "bugs")
        let folded = page(report {
            $0.bugs = check(finding("same", "low", path: "a.ts", line: 10))
            $0.claims = claims(covered)
        })
        #expect(titles(folded.needsAnswer) == ["Works offline"])
        #expect(folded.claims.isEmpty)
        let older = page(report {
            $0.bugs = check(finding("same", path: "a.ts", line: 10))
            $0.claims = claims(covered)
        }, items: items(["bugs": Runs(result: stale)]))
        #expect(titles(older.needsAnswer) == ["Works offline", "same"])
    }

    @Test func keepsWhatThePRDoesntMentionOutOfTheVerdict() {
        let behaviour = SeenBehaviour(behaviour: "Deletes old rows", path: "a.ts", line: 3)
        let shown = page(report { $0.claims = VerificationClaims(items: [], gaps: [], unclaimed: [behaviour]) })
        #expect(shown.unclaimed == [behaviour])
        #expect(shown.verdict == .ready)
        #expect(shown.needsAnswer.isEmpty)
    }

    @Test func doesntSayTheDescriptionLeavesSomethingOutWhenAClaimWasntMatched() {
        let behaviour = SeenBehaviour(behaviour: "Deletes old rows", path: "a.ts", line: 3)
        let labels = [nil, 0, 2].map { missed in
            page(report {
                $0.claims = VerificationClaims(items: [], gaps: [], unclaimed: [behaviour], claimsNotMatched: missed)
            }).unclaimedLabel
        }
        #expect(labels == ["Not in the description", "Not in the description", "No listed claim covers this"])
        let target = unclaimedTarget(behaviour, label: labels[2])
        #expect(target.sectionLabel == "No listed claim covers this")
        #expect(target.item.detail == "No listed claim covers this.")
    }

    @Test func showsWhatAPartialClaimAccountsForAndWhichCheckItCameFrom() {
        var partial = claim(status: "partial", support: "argued")
        partial.behaviours = [SeenBehaviour(behaviour: "Retries twice", path: "a.ts", line: 3)]
        let ledger = page(report { $0.claims = VerificationClaims(items: [partial], gaps: [], unclaimed: []) }).needsAnswer.first
        #expect(ledger?.details == [.init(text: "e"), .init(label: "Covers:", text: "Retries twice")])
        #expect(ledger?.foundBy == ["Claim ledger, from description"])
        #expect(ledger?.target?.sectionLabel == "Claim ledger: partial")
        let old = page(report { $0.claims = claims(claim(status: "partial")) }).needsAnswer.first
        #expect(old?.foundBy == ["Claims, from description"])
        #expect(old?.target?.sectionLabel == "Claims: partial")
    }

    @Test func saysHowWellAClaimIsBacked() {
        let cases: [(String, String?)] = [
            ("verified", "tested"), ("verified", "argued"), ("partial", "argued"), ("unverifiable", "unverified"),
            ("missing", "unverified"), ("contradicted", "unverified"), ("contradicted", "argued"),
            // From before the ledger.
            ("verified", nil), ("unverifiable", nil),
        ]
        #expect(cases.map { claim(status: $0.0, support: $0.1).badge }
            == ["Tested", "Argued", "Partial, argued", "Unverified", "Missing", "Contradicted, unverified", "Contradicted",
                "Verified", "Can't tell"])
    }

    @Test func bringsUpOnlyAClaimItsTestRanForAndDidntShow() {
        let outcomes = ["proved", "weak", "unchanged", "not-proved", "failed", "flaky", "couldnt-run", "not-run"]
        func proved(current: Bool) -> VerificationReport {
            report {
                $0.claims = VerificationClaims(items: outcomes.map { o in
                    var c = claim(o, status: "verified", support: "tested", path: "a.ts", line: 9)
                    c.test = .init(path: "a.test.ts", line: 3)
                    c.proof = ClaimProof(outcome: o, reason: "why \(o)", current: current)
                    return c
                }, gaps: [])
            }
        }
        let shown = page(proved(current: true))
        #expect(shown.needsAnswer.map(\.badge) == ["claim not proved", "claim test fails", "claim flaky test"])
        #expect(shown.needsAnswer.allSatisfy { $0.path == "a.test.ts" })
        #expect(shown.needsAnswer.first?.details == [.init(text: "why not-proved")])
        #expect(shown.verdict == .unknown)
        #expect(shown.assessment.concerns.contains("3 claims their tests don't show"))
        #expect(shown.claims.map(\.badge) == ["Proved", "Weaker proof", "Unchanged", "Tested", "Tested"])
        // Posted on the test, but still the claim's own feedback.
        let target = shown.needsAnswer[1].target
        #expect(target?.sectionLabel.hasSuffix(": test fails") == true)
        #expect(target?.place == .init(path: "a.test.ts", line: 3))
        #expect(target?.item.path == "a.ts" && target?.item.line == 9)

        let older = page(proved(current: false))
        #expect(older.needsAnswer.isEmpty)
        #expect(claimCounts(older.claims) == "8 tested")
    }

    @Test func keepsScannerAlertsOfAnySeverityAndLeavesOutCIAnnotations() {
        let shown = page(evidence: [
            evidence(tone: "bad", entries: [entry(), entry("expected 2", path: "a.test.ts", line: 3)]),
            evidence("code-scanning", label: "Code scanning alerts", entries: [entry("weak hash", "info")], hidden: 7),
            evidence("coverage-bots", entries: [entry("82%")]),
        ])
        #expect(titles(shown.needsAnswer) == [
            "test: failed", "Code scanning alerts: 7 more not shown here; read them on the PR.", "weak hash",
        ])
    }

    @Test func saysWhatInAPassingCIHoldsTheVerdict() {
        let lint = entry("lint warning", "medium", path: "a.ts", line: 3)
        let warned = page(evidence: [evidence(tone: "warn", entries: [lint, lint])])
        #expect(warned.verdict == .unknown)
        #expect(titles(warned.needsAnswer) == ["CI left 2 warnings, listed under Checks and scores"])
        let annotated = page(evidence: [evidence(tone: "bad", entries: [entry("lint warning", path: "a.ts", line: 3)])])
        #expect(titles(annotated.needsAnswer) == ["lint warning"])
        #expect(annotated.needsAnswer.first?.line == 3)
        let cancelled = page(evidence: [evidence(tone: "muted", entries: [entry("deploy: cancelled", "low")])])
        #expect(cancelled.verdict == .unknown)
        #expect(cancelled.notCovered.map(\.text) == ["CI checks without a result: deploy: cancelled."])
    }

    @Test func putsAFindingWhoseCodeWasntFoundLastAmongEquals() {
        let shown = page(report {
            $0.bugs = check(finding("No place") { $0.noLine = true; $0.fix = "Close it" }, finding("Placed"),
                            finding("Low no place", "low") { $0.noLine = true }, finding("Low placed", "low"))
        })
        #expect(titles(shown.needsAnswer) == ["Placed", "No place"])
        #expect(shown.needsAnswer.map(\.noLine) == [false, true])
        #expect(shown.needsAnswer.last?.target?.item.detail == "d\nSuggested fix: Close it")
        #expect(titles(shown.low) == ["Low placed", "Low no place"])
    }

    @Test func keepsTwoIdenticalFindingsApart() {
        let shown = page(report { $0.bugs = check(finding("x"), finding("x")) })
        #expect(Set(shown.needsAnswer.map(\.id)).count == 2)
    }

    @Test func aProblemKeepsItsIdWhenAnotherIsListedAboveIt() {
        let before = page(report { $0.bugs = check(finding("b")) })
        let after = page(report { $0.bugs = check(finding("a"), finding("b")) })
        #expect(titles(after.needsAnswer) == ["a", "b"])
        #expect(after.needsAnswer.last?.id == before.needsAnswer.first?.id)
    }

    @Test func marksWhatACheckSaidAboutAnOlderCommit() {
        let shown = page(report {
            $0.bugs = check(finding("old"))
            $0.tests = check(finding("new"))
        }, items: items(["bugs": Runs(result: stale)]))
        #expect(titles(shown.needsAnswer) == ["old", "new"])
        #expect(shown.needsAnswer.map(\.current) == [false, true])
        #expect(shown.ranAt == "Checks ran at abc1234")
        #expect(!shown.currentSections.contains("bugs"))
    }

    @Test func saysAResultIsOutOfDateNotAtAnOlderCommitWhenOnlyTheDescriptionChanged() {
        var story = run()
        story.current = false
        story.storyOutdated = true
        let one = page(items: items(["claims": Runs(result: story)]))
        #expect(!one.ranAt.contains("older commit"))
        let gaps = one.notCovered.map(\.text)
        #expect(gaps.contains("Read an older description of the PR: Claim ledger."))
        #expect(!gaps.joined().contains("Checked at"))
    }

    @Test func keepsWhyTheCodingSessionDisagreedWithAFindingOrAClaim() {
        let answer = SessionAnswer(answer: "disagree", reason: "Callers check it.")
        var unmet = claim()
        unmet.sessionAnswer = answer
        let shown = page(report {
            $0.bugs = check(finding("x") { $0.sessionAnswer = answer })
            $0.claims = claims(unmet)
        })
        #expect(shown.needsAnswer.map(\.sessionAnswer) == [answer, answer])
    }

    @Test func saysWhichCommitReusedResultsAreFrom() {
        func kept(_ from: String) -> Runs {
            var result = run()
            result.reusedFrom = from
            return Runs(result: result)
        }
        var kepts = ["bugs": kept("0ld5678eeee"), "tests": kept("0ld5678eeee")]
        #expect(page(items: items(kepts)).ranAt == "Checks hold at abc1234, 2 reused from 0ld5678")
        kepts["risk"] = kept("1111111eeee")
        #expect(page(items: items(kepts)).ranAt == "Checks hold at abc1234, 3 reused from earlier commits")
    }

    @Test func namesThePickedChecksThatWereNotRunUntilThePrMoves() {
        let kept = KeptChecks(headSha: head, started: [
            StartedCheck(section: "bugs", runId: "r1", existing: true, reused: true),
            StartedCheck(section: "risk", runId: "r2", existing: false),
            StartedCheck(section: "tests", runId: "r3", existing: true),
        ])
        #expect(kept.sections(at: head) == ["bugs"])
        #expect(kept.sections(at: "another").isEmpty)
        #expect(KeptChecks().sections(at: nil).isEmpty)
        #expect(KeptChecks.text(1) == "1 check not run: nothing it read has changed.")
        #expect(KeptChecks.text(2) == "2 checks not run: nothing they read has changed.")
    }
}

@Suite struct ReviewPagePreventionTests {
    private func suggestion(_ id: String, _ caught: String...) -> PreventionSuggestion {
        PreventionSuggestion(id: id, kind: "lint-rule", change: "Ban it", findings: caught.map { .init(section: "bugs", title: $0) },
                             check: .init(name: "bun run check", path: "package.json", line: 9), pastCases: [], falseAlarms: [],
                             started: false)
    }

    private let found = report {
        $0.bugs = check(finding("worst", "high"), finding("minor", "low"))
        $0.quality = check(finding("elsewhere"))
    }

    private func shownOn(_ prevention: [PreventionSuggestion], rejected: String? = nil) -> [[String]] {
        let p = page(found, prevention: prevention, isRejected: { $0.item.title == rejected })
        return (p.needsAnswer + p.low + p.followUps + p.disproved + p.rejected).compactMap { i in
            i.prevention.map { [i.title, $0.id] }
        }
    }

    @Test func showsOnceOnTheWorstFindingItWouldHaveCaught() {
        #expect(shownOn([suggestion("a", "worst", "minor")]) == [["worst", "a"]])
        // Another check's finding of the same name isn't the one it is about.
        #expect(shownOn([suggestion("a", "elsewhere")]) == [])
    }

    @Test func goesOnTheFindingAtItsLineWhenTwoShareATitle() {
        var about = suggestion("a")
        about.findings = [.init(section: "bugs", title: "same", path: "a.ts", line: 40)]
        let p = page(report {
            $0.bugs = check(finding("same", "high", path: "a.ts", line: 3), finding("same", "high", path: "a.ts", line: 40))
        }, prevention: [about])
        #expect(p.needsAnswer.filter { $0.prevention != nil }.map(\.line) == [40])
    }

    @Test func givesEachFindingAtMostOne() {
        #expect(shownOn([suggestion("a", "worst", "minor"), suggestion("b", "worst", "minor")]) == [["worst", "a"], ["minor", "b"]])
    }

    @Test func leavesOutAFindingTheReviewerRejected() {
        #expect(shownOn([suggestion("a", "worst", "minor")], rejected: "worst") == [["minor", "a"]])
        #expect(shownOn([suggestion("a", "minor")], rejected: "minor") == [])
        func suggests(_ answers: [RejectedBefore.Answer]) -> Bool {
            let p = page(report {
                $0.bugs = check(finding("hole") { $0.rejectedBefore = RejectedBefore(reason: "no", answers: answers) })
            }, prevention: [suggestion("a", "hole")])
            return p.needsAnswer.contains { $0.prevention != nil }
        }
        #expect(!suggests([.init(runId: "r", section: "bugs", kind: "finding", itemKey: "k", item: FeedbackItem(title: "hole", detail: ""))]))
        // Only one like it was rejected.
        #expect(suggests([]))
    }

    @Test func sendsOnlyTickedSuggestionsStillWaiting() {
        var started = suggestion("b", "minor")
        started.started = true
        let shown = page(found, prevention: [suggestion("a", "worst"), started])
        #expect(preventionToSend(shown, ticked: ["a", "b", "gone"]) == ["a"])
        #expect(preventionToSend(shown, ticked: []) == [])
        var later = suggestion("c")
        later.findings = [.init(section: "improvements", title: "tidy")]
        let folded = page(report {
            $0.bugs = check(finding("minor", "low"))
            $0.improvements = check(finding("tidy"))
        }, prevention: [suggestion("a", "minor"), later])
        #expect(folded.low.first?.prevention?.id == "a" && folded.followUps.first?.prevention?.id == "c")
        #expect(preventionToSend(folded, ticked: ["a", "c"]) == ["a", "c"])
        let rejected = page(found, prevention: [suggestion("a", "worst")], isRejected: { $0.item.title == "worst" })
        #expect(preventionToSend(rejected, ticked: ["a"]) == [])
    }

    @Test func countsEachPastPrOnceAndNamesFalseAlarmsOnlyWhenThereAreSome() {
        var s = suggestion("a")
        s.kind = "custom-tool"
        func past(_ number: Int) -> PreventionSuggestion.PastCase {
            .init(pr: .github(owner: "o", repo: "r", number: number), title: "t")
        }
        s.pastCases = [past(1), past(1)]
        #expect(s.kindLabel == "a custom check")
        #expect(s.facts == "seen on 1 other PR · runs in bun run check")
        s.pastCases.append(past(2))
        s.falseAlarms = [.init(path: "a.ts", line: 1)]
        #expect(s.facts == "seen on 2 other PRs · 1 likely false alarm · runs in bun run check")
    }
}

@Suite struct ClaimTestsTests {
    private func provable(_ text: String, _ proof: ClaimProof? = nil) -> VerificationClaim {
        var c = claim(text, status: "verified")
        c.proofTest = .init(name: "retries", reason: "Fails unless it retries", slow: true)
        c.proof = proof
        return c
    }

    private func tests(_ claimed: [VerificationClaim], run: ClaimProofRun? = nil) throws -> ClaimTests {
        var list = VerificationChecklist(headSha: head, themes: [], items: items(),
                                         report: report { $0.claims = VerificationClaims(items: claimed, gaps: []) }, namedTickets: [])
        list.claimProof = run
        return try #require(ClaimTests(list))
    }

    private let ended = ClaimProofRun(id: "p", status: "succeeded", current: true)
    private let proved = ClaimProof(outcome: "proved", reason: "", current: true)

    @Test func saysHowManyTestsAreLeftToRun() throws {
        #expect(try tests([provable("a"), claim()]).title == "1 claim has a test that could prove it")
        #expect(try tests([provable("a"), provable("b")]).title == "2 claims have a test that could prove them")
        #expect(try tests([provable("a", proved), provable("b")]).title == "1 of 2 claims' tests haven't run yet")
        #expect(try tests([provable("a", proved)]).title == "Run the claims' tests again")
        #expect(try tests([claim()]).runnable.isEmpty)
    }

    @Test func isDoneOnlyOnceARunLeftNothingToTryAgain() throws {
        #expect(try tests([provable("a", proved)], run: ended).isDone)
        #expect(try !tests([provable("a", proved)]).isDone)
        #expect(try !tests([provable("a", proved)], run: .init(id: "p", status: "running", current: true)).isDone)
        #expect(try !tests([provable("a", proved)], run: .init(id: "p", status: "failed", error: "no sandbox", current: true)).isDone)
        #expect(try !tests([provable("a", ClaimProof(outcome: "not-run", reason: "", current: true))], run: ended).isDone)
        // One from an older commit counts for nothing.
        #expect(try !tests([provable("a", ClaimProof(outcome: "proved", reason: "", current: false))], run: ended).isDone)
    }

    @Test func aRefusedStartIsSaidOnlyOfTheClaimsItWasForUntilTheyRun() throws {
        let failed = try tests([provable("a")], run: .init(id: "p", status: "failed", error: "no sandbox", current: true))
        #expect(failed.failure(nil) == "no sandbox")
        #expect(failed.failure(.init(failed, message: "refused")) == "refused")
        var (moved, reread, before) = (failed, failed, failed)
        moved.headSha = "old"
        reread.claimsRunId = "older"
        before.run = nil
        for other in [moved, reread, before] {
            #expect(failed.failure(.init(other, message: "refused")) == "no sandbox")
        }
        #expect(try tests([provable("a")], run: ended).failure(nil) == nil)
    }

    @Test func movesInWithTheClaimsOnlyWhenSomeAreListed() throws {
        let done = try tests([provable("a", proved)], run: ended)
        #expect(done.isInFold(of: [claim()]) && !done.isInFold(of: []))
        #expect(try !tests([provable("a")], run: ended).isInFold(of: [claim()]))
    }

    @Test func needsAClaimsResultForThisCommit() {
        func offered(_ claims: Runs, headSha: String?) -> Bool {
            ClaimTests(VerificationChecklist(headSha: headSha, themes: [], items: items(["claims": claims]), namedTickets: [])) != nil
        }
        #expect(offered(Runs(), headSha: head))
        #expect(!offered(Runs(), headSha: nil))
        #expect(!offered(Runs(result: stale), headSha: head))
        #expect(!offered(Runs(result: nil), headSha: head))
    }

    @Test func saysWhatATestShowsAndHowLongItTakes() {
        var test = VerificationClaim.ProofTest(name: "retries", reason: "Fails unless it retries", slow: true)
        #expect(test.summary == "retries: Fails unless it retries (slow)")
        test.slow = false
        #expect(test.summary == "retries: Fails unless it retries (quick)")
        test.slow = nil
        #expect(test.summary == "retries: Fails unless it retries")
    }
}

@Suite struct ReviewPageReadTests {
    private func read(_ path: String, _ lines: LineRange? = nil, flags: [VerificationMustRead.Flag]? = nil) -> VerificationMustRead {
        VerificationMustRead(path: path, reason: "\(path)?", lines: lines, flags: flags)
    }

    @Test func showsFourAndKeepsTheRestWithThoseAProblemAboveIsAbout() {
        let shown = page(report {
            $0.mustRead = [read("raised.ts", LineRange(start: 1, end: 20))] + ["a", "b", "c", "d", "e"].map { read($0) }
            $0.bugs = check(finding("x", path: "raised.ts", line: 20))
        })
        #expect(shown.reads.map(\.path) == ["a", "b", "c", "d"])
        #expect(shown.moreReads.map(\.entry.path) == ["e", "raised.ts"])
        #expect(shown.moreReads.map(\.raisedAbove) == [false, true])
    }

    @Test func putsPlacesThatLookOffFirstAndNeverHidesOneBehindAProblem() {
        let shown = page(report {
            $0.mustRead = ["a", "b", "c", "d"].map { read($0) }
                + [read("off.ts", LineRange(start: 1, end: 9), flags: [.init(note: "Inverted?")])]
            $0.bugs = check(finding("x", path: "off.ts", line: 5))
        })
        #expect(shown.reads.map(\.path) == ["off.ts", "a", "b", "c"])
    }

    @Test func keepsAPlaceWhoseQuestionNoShownProblemAnswers() {
        func reads(_ entry: VerificationMustRead, line: Int, severity: String = "medium", bugs: Runs = Runs()) -> Int {
            page(report {
                $0.mustRead = [entry]
                $0.bugs = check(finding("x", severity, path: "a.ts", line: line))
            }, items: items(["bugs": bugs])).reads.count
        }
        let place = read("a.ts", LineRange(start: 1, end: 20))
        #expect(reads(place, line: 5) == 0)
        #expect(reads(place, line: 21) == 1)
        #expect(reads(place, line: 5, severity: "low") == 1)
        #expect(reads(read("a.ts"), line: 5) == 1)
        // Line numbers from two commits can't be compared.
        #expect(reads(place, line: 5, bugs: Runs(result: stale)) == 1)
    }
}

@Suite struct ReviewPageNotCoveredTests {
    private func texts(_ report: VerificationReport = clean, items its: [ChecklistItem] = items(),
                       mutation: MutationRun? = nil) -> [String] {
        page(report, items: its, mutation: mutation).notCovered.map(\.text)
    }

    @Test func saysSoWhenNothingHasRunWithoutNamingEveryCheck() {
        let none = reviewPage(ReviewPageInput(
            report: nil, evidence: nil, items: items().map { i in
                var i = i
                i.latest = nil
                i.result = nil
                return i
            }, defaultSections: VerificationSections.defaults, headSha: head))
        #expect(none.verdict == .unknown)
        #expect(!none.anyResult)
        #expect(none.ran == 0)
        #expect(none.ranAt == "")
        #expect(none.notCovered.map(\.text) == ["No check has run on this PR yet."])
    }

    @Test func namesACheckTheVerdictWaitsOnThatTheRepoDidntPick() {
        let shown = page(items: items(["security": Runs(latest: nil, result: nil)]), defaults: ["bugs"])
        #expect(shown.verdict == .unknown)
        #expect(shown.notCovered.map(\.text) == ["Never run: Security."])
    }

    @Test func namesAPlaybookCheckTheRepoRunsByDefault() {
        let playbook = ChecklistItem(section: "playbookVerify", theme: "repo", label: "Playbook verification", description: "")
        let shown = page(items: items() + [playbook], defaults: ["playbookVerify"])
        #expect(shown.notCovered.map(\.text) == ["Never run: Playbook verification."])
    }

    @Test func saysWhatCIAndTheScannersCouldntRead() {
        func scanning(_ note: String) -> EvidenceItem {
            evidence("code-scanning", label: "Code scanning alerts", tone: "muted", note: note)
        }
        #expect(page(evidence: [evidence(note: "Some checks are hidden."), scanning("No access.")]).notCovered.map(\.text)
            == ["CI checks: Some checks are hidden.", "Code scanning alerts: No access."])
        #expect(page(evidence: [evidence(), scanning("This provider has no code scanning alerts.")]).notCovered.isEmpty)
    }

    @Test func groupsFailedCancelledRunningAndOlderChecksByWhy() {
        let failed = Runs(latest: run("failed", error: "no key"))
        #expect(texts(items: items([
            "bugs": failed, "tests": failed, "quality": Runs(latest: run("cancelled")),
            "risk": Runs(latest: run("running"), result: nil), "security": Runs(result: stale),
        ])) == [
            "Still running: Risk.",
            "Last run failed (no key): Bugs, Test quality.",
            "Last run cancelled: Code quality.",
            "Checked at 0ld5678, but the PR is now at abc1234: Security.",
        ])
    }

    @Test func listsUnreadFilesAndAChecksOwnGapsOnce() {
        let gaps = page(report {
            $0.coverage = ReportCoverage(examined: 1, total: 2, skimmed: [],
                                         notExamined: [.init(path: "big.ts", reason: "too large")],
                                         laneGaps: [.init(check: "Bugs", paths: ["a.ts"]), .init(check: "Test quality", paths: ["b.ts"])])
        }, items: items(["bugs": Runs(result: run(incomplete: "1 changed file not read"))])).notCovered
        #expect(gaps.map(\.text) == [
            "Bugs is incomplete: 1 changed file not read.",
            "No check read 1 of the 2 changed files. Review it yourself.",
            "Not examined by Test quality: 1 file.",
        ])
        #expect(gaps.map { $0.files.map(\.path) } == [["a.ts"], ["big.ts"], ["b.ts"]])
    }

    @Test func movesAChecksOwnFailureNoteOutOfTheFindings() {
        let shown = page(report {
            $0.malice = MaliceCheck(status: "issues", findings: [finding("Check did not complete", "low")])
            $0.risk = risk(concerns: [VerificationConcern(title: "Check did not complete", detail: "")])
        })
        #expect(shown.notCovered.map(\.text)
            == ["Risk is incomplete: part of it failed.", "Malicious intent is incomplete: part of it failed."])
        #expect((shown.needsAnswer + shown.low).isEmpty)
    }

    @Test func coversOldReportsFailedPartsUnreadTicketsAndStepsLeft() {
        #expect(texts(report { $0.coverage = nil }).first?.contains("doesn't record which files") == true)
        #expect(texts(report { $0.coverage = ReportCoverage(unknown: true) }).first?.contains("couldn't count which files") == true)
        #expect(texts(report { $0.changeMap = VerificationChangeMap(intent: "", themes: [], unmapped: ["a"]) }).first?
            .contains("The change map grouped no files") == true)
        #expect(texts(report { $0.approach = VerificationApproach(rating: "unrated", reason: "r", alternative: "") })
            == ["Simpler approach not rated: r"])
        #expect(texts(report { $0.claims = VerificationClaims(items: [], gaps: [], ticketNotes: ["No access to X-1"]) })
            == ["No access to X-1"])
        #expect(texts(report { $0.claims = VerificationClaims(items: [], gaps: [], unclaimed: [], blindNotes: ["Not read: a.ts"]) })
            == ["Not read: a.ts"])
        #expect(texts(report {
            $0.playbookVerify = PlaybookVerifyCheck(status: "pass", findings: [], skipped: [SkippedStep(step: "s", reason: "r")])
        }) == ["Playbook verification: 1 step left for you, listed under Checks and scores."])
        #expect(texts(mutation: mutation(status: "failed")) == ["Mutation testing: the last pass failed."])
    }

    @Test func listsAnIncompleteCheckWithTheCommandsThatGaveNoResult() {
        func command(_ status: String, _ argv: String...) -> RepoCommand { RepoCommand(argv: argv, status: status) }
        let commands = [command("passed", "bun", "test"), command("couldnt-run", "bun", "run", "lint"),
                        command("not-run", "make", "e2e")]
        for verify in [RepoVerifyCheck(status: "incomplete", findings: [], commands: commands),
                       RepoVerifyCheck(status: "issues", findings: [finding("A command failed")], commands: commands)] {
            let shown = page(report { $0.repoVerify = verify })
            #expect(shown.verdict == .unknown)
            #expect(shown.notCovered.map(\.text)
                == ["Repo verification is incomplete. Couldn't run: bun run lint. Not run: make e2e. See why under Checks and scores."])
            #expect(shown.reasons.contains(
                VerdictReason(kind: .checks, text: "2 repo commands without a result", listedIn: .notCovered)))
        }
        let label = "Repo verification"
        let both = page(report { $0.repoVerify = RepoVerifyCheck(status: "incomplete", findings: [], commands: commands) }, items: [
            ChecklistItem(section: "repoVerify", theme: "repo", label: label, description: "", latest: run(),
                          result: run(incomplete: "1 file not read")),
        ])
        #expect(both.notCovered.map(\.text) == ["Repo verification is incomplete: 1 file not read. Couldn't run: bun run lint. Not run: make e2e. See why under Checks and scores."])
        // The failed command's finding is listed under the check that reported it first.
        let failed = page(report {
            $0.repoVerify = RepoVerifyCheck(status: "incomplete", findings: [], commands: [command("failed", "bun", "test")])
        })
        #expect(failed.reasons.map(\.text) == ["Repo verification is incomplete"])
        #expect(failed.notCovered.map(\.text)
            == ["Repo verification is incomplete. Not every command passed; see Checks and scores."])
    }
}

@Suite struct ReviewPageScoreTests {
    @Test func aMitigationIsShownUnderTheRiskItNamesOrWithTheRest() {
        let flag = VerificationMitigation(text: "Flag", addresses: " stale READS ")
        let limit = VerificationMitigation(text: "Limit", addresses: "Bulk delete")
        let loose = VerificationMitigation(text: "Rollout", addresses: "")
        let r = report {
            $0.risk = risk(concerns: [VerificationConcern(title: "Stale reads", detail: "")],
                           impact: impact(4, [change("Bulk delete", band: 4), change("Small", band: 2)]))
            $0.risk?.mitigations = [flag, limit, loose]
        }
        #expect(mitigationsLimiting("Stale reads", in: [flag, limit, loose]) == [flag])
        #expect(unplacedMitigations(r) == [loose])
    }

    @Test func rowsAreKeyedByContentSoOneKeepsItsIdWhenTheListShifts() {
        #expect(keyed(["a", "b", "a"], by: { $0 }).map(\.id) == ["a", "b", "a#2"])
        #expect(keyed(["a", "a", "a#2"], by: { $0 }).map(\.id) == ["a", "a#2", "a#2#2"])
        #expect(keyed(["new", "a", "b"], by: { $0 }).map(\.id) == ["new", "a", "b"])
    }

    @Test func groupsScoredChangesByTheThemeTheirFileOrFolderIsIn() {
        let map = VerificationChangeMap(intent: "", themes: [
            ChangeTheme(title: "Cache", description: "", risk: "low", cohesion: "core", question: "",
                        files: [.init(path: "src/cache/a.ts"), .init(path: "src/b.ts")]),
        ], unmapped: [])
        let scored = impact(2, [change("a", path: "src/b.ts"), change("b", path: "src/cache"), change("c", path: "docs/x.md"), change("d")])
        let groups = changesByTheme(scored, map)
        #expect(groups.map(\.theme) == ["Cache", "In no theme"])
        #expect(groups.map { $0.changes.map(\.title) } == [["a", "b"], ["c", "d"]])
        #expect(changesByTheme(scored, nil).map(\.theme) == [nil])
    }
}

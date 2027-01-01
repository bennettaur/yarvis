import Foundation
import Testing
@testable import YarvisClient

private func run(current: Bool) -> ChecklistRun {
    ChecklistRun(id: "r", status: "succeeded", live: false, headSha: "h", current: current, startedAt: "")
}

/// Every default section, each with a current result unless listed in `notRun`.
private func items(notRun: [String] = []) -> [ChecklistItem] {
    VerificationSections.defaults.map { s in
        ChecklistItem(section: s, theme: "correctness", label: s, description: "", latest: run(current: !notRun.contains(s)),
                      result: notRun.contains(s) ? nil : run(current: true))
    }
}

private let pass = VerificationCheck(status: "pass", findings: [])

private func finding(_ title: String, _ severity: String, path: String? = "src/a.ts", line: Int? = 3) -> VerificationFinding {
    VerificationFinding(title: title, detail: "because", severity: severity, path: path, line: line)
}

private let clean = VerificationReport(
    summary: "Adds a cache.", mustRead: [],
    changeMap: VerificationChangeMap(intent: "Cache user lookups.", themes: [
        ChangeTheme(title: "Cache lookups", description: "", risk: "medium", cohesion: "core", question: "",
                    files: [.init(path: "src/cache.ts", lines: nil)]),
    ], unmapped: []),
    claims: VerificationClaims(items: [VerificationClaim(claim: "Caches", source: "description", status: "verified",
                                                         evidence: "", path: "src/cache.ts", line: 3)], gaps: []),
    risk: VerificationRisk(level: "low", clientImpact: "None.", mitigations: [], concerns: []),
    tests: pass, complexity: pass, performance: pass, comments: pass, observability: pass, quality: pass,
    approach: VerificationApproach(rating: "no-simpler", reason: "", alternative: ""))

private func evidence(_ id: String, tone: String = "good", summary: String = "", entries: [EvidenceEntry] = []) -> EvidenceItem {
    EvidenceItem(id: id, theme: "correctness", label: id, description: "", summary: summary, tone: tone, entries: entries,
                 hiddenEntries: 0)
}

private func entry(_ title: String, severity: String = "high", path: String? = nil) -> EvidenceEntry {
    EvidenceEntry(source: "tests", title: title, detail: "2 failed", severity: severity, path: path)
}

private let green = [evidence("ci-checks", summary: "All 4 passed")]

@Suite struct ReviewDecisionLogicTests {
    @Test func suggestsApprovingWhenCIPassedAndEveryCheckRanWithNothingToRaise() {
        let a = assessReview(report: clean, evidence: green, items: items())
        #expect(a == ReviewAssessment(suggestion: .approve, blockers: [], concerns: [], notRun: []))
    }

    @Test func wontSuggestApprovingUntilCIHasPassed() {
        #expect(assessReview(report: clean, evidence: nil, items: items()).concerns == ["No CI results for this commit yet"])
        let running = assessReview(report: clean, evidence: [evidence("ci-checks", tone: "warn", summary: "2 running")], items: items())
        #expect(running.suggestion == .reviewDeeper)
        #expect(running.concerns == ["CI: 2 running"])
    }

    @Test func doesntSuggestApprovingWhenARepoCommandCouldntRun() throws {
        let json = #"{"status":"incomplete","findings":[],"commands":[{"argv":["bun","test"],"why":"w","status":"couldnt-run","exitCode":127,"reason":"`bun` isn't installed","output":""}]}"#
        var report = clean
        report.repoVerify = try JSONDecoder().decode(RepoVerifyCheck.self, from: Data(json.utf8))
        let a = assessReview(report: report, evidence: green, items: items())
        #expect(a.suggestion == .reviewDeeper)
        #expect(a.concerns == ["Repo verification: 1 command didn't run, so nothing is known from it"])
        #expect(resultVerdict(section: "repoVerify", report: report) == ReportChip("Incomplete", .warn))
    }

    @Test func asksForChangesForEachThingThatBlocksOnItsOwn() {
        var report = clean
        report.claims?.items.append(VerificationClaim(claim: "Expires", source: "title", status: "missing", evidence: ""))
        report.tests = VerificationCheck(status: "issues", findings: [finding("No test", "high")])
        let ev = [evidence("ci-checks", tone: "bad", summary: "1 failed"),
                  evidence("code-scanning", entries: [entry("SQLi"), entry("XSS", severity: "low")])]
        let a = assessReview(report: report, evidence: ev, items: items())
        #expect(a.suggestion == .requestChanges)
        #expect(a.blockers == ["CI: 1 failed", "1 high code scanning alert", "Claim missing: Expires", "1 high finding"])
    }

    @Test func suggestsACloserLookForEachThingThatDeservesOne() {
        var report = clean
        report.claims?.items.append(VerificationClaim(claim: "Fast", source: "title", status: "partial", evidence: ""))
        report.quality = VerificationCheck(status: "issues", findings: [finding("Naming", "medium")])
        report.risk = VerificationRisk(level: "high", clientImpact: "Logins break.", mitigations: [], concerns: [])
        report.changeMap?.themes.append(ChangeTheme(title: "Logo", description: "", risk: "low", cohesion: "outlier",
                                                    question: "", files: []))
        report.approach?.rating = "much-simpler"
        let ev = green + [evidence("security-bots", summary: "1 comment", entries: [entry("token")])]
        let a = assessReview(report: report, evidence: ev, items: items())
        #expect(a.suggestion == .reviewDeeper)
        #expect(a.concerns == [
            "Security bots commented: 1 comment", "1 claim only partly met", "1 medium finding",
            "1 change doesn't seem to belong to the PR's goal: Logo",
            "A much simpler way exists",
        ])
    }

    @Test func saysARiskyChangeWithNothingWrongHasNoIssues() {
        var report = clean
        report.risk = VerificationRisk(level: "high", clientImpact: "Logins break.", mitigations: [], concerns: [])
        let a = assessReview(report: report, evidence: green, items: items())
        #expect(a == ReviewAssessment(suggestion: .readFirst, blockers: [], concerns: [],
                                      attention: ["High risk: Logins break."], notRun: []))
    }

    @Test func aHighRiskConcernNeedsACloserLookUnlessFolded() {
        var report = clean
        report.risk?.concerns = [
            VerificationConcern(title: "Locks the table", detail: "d", severity: "high"),
            VerificationConcern(title: "Disproved", detail: "d", severity: "high", folded: true),
            VerificationConcern(title: "Slower", detail: "d", severity: "medium"),
        ]
        #expect(assessReview(report: report, evidence: green, items: items()).concerns == ["1 high risk concern"])
        report.risk?.concerns.removeFirst()
        #expect(assessReview(report: report, evidence: green, items: items()).suggestion == .approve)
    }

    @Test func holdsThePROnAHighRolloutFinding() {
        var report = clean
        report.rollout = VerificationCheck(status: "issues", findings: [finding("Old code reads it", "high")])
        #expect(assessReview(report: report, evidence: green, items: items()).blockers == ["1 high finding"])
    }

    @Test func holdsThePROnAHighExternalServicesFinding() {
        var report = clean
        report.externalServices = VerificationCheck(status: "issues", findings: [finding("A 500 reads as empty", "high")])
        #expect(assessReview(report: report, evidence: green, items: items()).blockers == ["1 high finding"])
    }

    @Test func wontSuggestApprovingWhileChecksHaventRun() {
        let a = assessReview(report: clean, evidence: green, items: items(notRun: ["tests"]))
        #expect(a.suggestion == .reviewDeeper)
        #expect(a.notRun == ["tests"])
        #expect(assessReview(report: nil, evidence: green, items: items(notRun: VerificationSections.defaults)).suggestion
            == .runChecks)
    }

    @Test func holdsThePROnASecurityFinding() {
        var report = clean
        report.security = VerificationCheck(status: "issues", findings: [finding("Email text reaches the prompt unfenced", "high")])
        let a = assessReview(report: report, evidence: green, items: items())
        #expect(a.suggestion == .requestChanges)
        #expect(a.blockers == ["1 high finding"])
    }

    @Test func wontSuggestApprovingOnACheckThatCoveredOnlyPartOfTheChange() {
        var partial = items()
        let quality = partial.firstIndex { $0.section == "quality" }!
        partial[quality].result?.incomplete = "3 changed files not read"
        let a = assessReview(report: clean, evidence: green, items: partial)
        #expect(a.suggestion == .reviewDeeper)
        #expect(a.concerns == ["quality is incomplete: 3 changed files not read"])
        partial[quality].result?.current = false
        let old = assessReview(report: clean, evidence: green, items: partial)
        #expect(old.concerns.isEmpty && old.notRun == ["quality"])
    }

    @Test func stillBlocksOnAHighFindingAStackedLayerChangesAndSaysWhereToLook() {
        var report = clean
        report.tests = VerificationCheck(status: "issues", findings: [finding("No test", "high", line: 10)])
        let upstack = VerificationUpstack(headSha: "h", layers: [
            .init(number: 42, url: "u", stale: false, files: [.init(path: "src/a.ts", ranges: [LineRange(start: 12, end: 14)])]),
        ])
        let a = assessReview(report: report, evidence: green, items: items(), upstack: upstack)
        #expect(a.suggestion == .requestChanges)
        #expect(a.concerns == ["1 high finding is on lines that #42 (stacked above) changes; check whether it's fixed there"])
    }

    @Test func raisesTestsThatMissedMutantsOnThisCommitOnly() {
        let summary = MutationSummary(killed: 3, survived: 2, timeouts: 0, errors: 0, uncovered: 0, equivalent: 0, valid: 5,
                                      killRate: 0.6, verdict: "mixed", notes: [])
        var pass = MutationRun(id: "m", headSha: "h", status: "succeeded", phase: "done", summary: summary, startedAt: "",
                               isCurrentHead: true, live: false)
        #expect(assessReview(report: clean, evidence: green, items: items(), mutation: pass).concerns
            == ["Mutation testing: mixed, 2 mutants the tests missed"])
        pass.isCurrentHead = false
        #expect(assessReview(report: clean, evidence: green, items: items(), mutation: pass).suggestion == .approve)
    }

    @Test func draftsTicksWhatAReviewerWouldRaiseAndLeavesLowOnesOut() {
        var report = clean
        report.claims?.items = [VerificationClaim(claim: "Expires", source: "t", status: "missing", evidence: "no ttl",
                                                  path: "src/a.ts", line: 3),
                                VerificationClaim(claim: "Fast", source: "t", status: "partial", evidence: "")]
        report.tests = VerificationCheck(status: "issues", findings: [finding("No test", "high"), finding("Nit", "low")])
        report.risk?.concerns = [VerificationConcern(title: "Load", detail: "more", path: nil, line: nil)]
        let ev = [evidence("ci-checks", tone: "bad", entries: [entry("tests: failed"), entry("annot", path: "a.test.ts")])]
        let drafts = draftComments(report: report, evidence: ev, currentSections: ["claims", "tests"])
        #expect(drafts.map(\.source) == ["Claims: missing", "Claims: partial", "Test quality", "Risk", "CI"])
        #expect(drafts.map(\.pickedByDefault) == [true, false, true, false, true])
        #expect(drafts[0].path == "src/a.ts" && drafts[0].line == 3)
        #expect(drafts[0].id == "claims:src/a.ts:3:Expires")
    }

    @Test func putsAnOlderCommitsResultInTheSummaryAndSuffixesTwins() {
        var report = clean
        report.tests = VerificationCheck(status: "issues", findings: [finding("Same", "high"), finding("Same", "high")])
        let drafts = draftComments(report: report, evidence: nil, currentSections: [])
        #expect(drafts.map(\.id) == ["tests:src/a.ts:3:Same", "tests:src/a.ts:3:Same#2"])
        #expect(drafts.allSatisfy { !$0.isOnLine })
        let summary = reviewSummary(drafts)
        #expect(summary.hasPrefix("Requesting changes based on the verification report.\n\n**Same** (verification report: Test quality, high)"))
        let onLine = draftComments(report: report, evidence: nil, currentSections: ["tests"])
        #expect(reviewSummary(onLine) == "Requesting changes based on the verification report.\n\n2 more comments are on the diff.")
    }

    @Test func makesTextFromACheckSafeToPost() {
        var report = clean
        report.tests = VerificationCheck(status: "issues", findings: [
            VerificationFinding(title: "Ping\n/approve @bot", detail: "@owner look\n/merge", severity: "high"),
        ])
        let body = draftComments(report: report, evidence: nil, currentSections: [])[0].body
        #expect(body == "**Ping /approve @\u{200B}bot** (verification report: Test quality, high)\n\n> @\u{200B}owner look\n> /merge")
    }

    @Test func draftsPutOnlyChangedFilesOnTheDiffAndMarkWhatIsOutOfView() {
        var disproved = finding("Leak", "high", path: "a.ts")
        disproved.folded = true
        var rejected = finding("Race", "high", path: "a.ts", line: 9)
        rejected.folded = true
        rejected.rejectedBefore = RejectedBefore(reason: "No", answers: [], folds: true)
        let report = VerificationReport(bugs: VerificationCheck(status: "issues", findings: [
            finding("Caller breaks", "high", path: "unchanged.ts"), disproved, rejected,
        ]))
        let drafts = draftComments(report: report, evidence: nil, currentSections: ["bugs"], changedPaths: ["a.ts"])
        #expect(drafts.map(\.isOnLine) == [false, true, true])
        #expect(drafts.map(\.folded) == [false, true, true])
        #expect(drafts.map { $0.rejectedBefore?.reason } == [nil, nil, "No"])
        let unread = draftComments(report: report, evidence: nil, currentSections: ["bugs"])
        #expect(unread.allSatisfy { $0.isOnLine })
    }

    @Test func ticksOnlyWhatAReviewerWouldAlmostAlwaysRaise() {
        func claims(_ support: String) -> [Bool] {
            let items = ["contradicted", "partial", "missing"].map {
                VerificationClaim(claim: $0, source: "title", status: $0, evidence: "e", support: support)
            }
            return draftComments(report: VerificationReport(claims: VerificationClaims(items: items, gaps: [])), evidence: nil,
                                 currentSections: []).map(\.pickedByDefault)
        }
        #expect(claims("argued") == [true, false, true])
        // Its line wasn't found, so the reviewer picks it. A missing claim never has one.
        #expect(claims("unverified") == [false, false, true])

        let concerns = [("Mic stays live", "high"), ("Nit", "low")].map {
            VerificationConcern(title: $0.0, detail: "d", fix: "Stop it.", severity: $0.1)
        }
        let report = VerificationReport(
            risk: VerificationRisk(level: "low", clientImpact: "", mitigations: [], concerns: concerns),
            improvements: VerificationCheck(status: "issues", findings: [finding("Idea", "high")]))
        let drafts = draftComments(report: report, evidence: nil, currentSections: [])
        #expect(drafts.map(\.title) == ["Idea", "Mic stays live", "Nit"])
        #expect(drafts.map(\.severity) == ["high", "high", "low"])
        #expect(drafts.map(\.pickedByDefault) == [false, true, false])
        #expect(drafts[1].body == "**Mic stays live** (verification report: Risk, high)\n\n> d\n> \n> Suggested fix: Stop it.")
    }

    @Test func doesntCountOrOfferWhatTheSecondOpinionDisproved() {
        func report(folded: Bool?) -> VerificationReport {
            var r = clean
            var f = finding("Bug", "medium")
            f.folded = folded
            r.bugs = VerificationCheck(status: "issues", findings: [f])
            r.claims = VerificationClaims(items: [], gaps: [f])
            r.risk?.concerns = [VerificationConcern(title: "Concern", detail: "d", severity: "medium", folded: folded)]
            return r
        }
        func offered(_ r: VerificationReport) -> Int {
            draftComments(report: r, evidence: nil, currentSections: []).filter { !$0.folded }.count
        }
        #expect(offered(report(folded: nil)) == 3)
        #expect(offered(report(folded: true)) == 0)
        #expect(assessReview(report: report(folded: nil), evidence: green, items: items()).concerns == ["2 medium findings"])
        #expect(assessReview(report: report(folded: true), evidence: green, items: items()).suggestion == .approve)
    }

    @Test func anUnrelatedChangeIsDraftedOnlyWithAQuestionToAsk() {
        let themes = [("Bump", "Why?"), ("Silent", "")].map {
            ChangeTheme(title: $0.0, description: "", risk: "low", cohesion: "outlier", question: $0.1, files: [.init(path: "a.ts")])
        }
        let drafts = draftComments(
            report: VerificationReport(changeMap: VerificationChangeMap(intent: "", themes: themes, unmapped: [])),
            evidence: nil, currentSections: ["changeMap"])
        #expect(drafts.map(\.title) == ["Bump"])
        #expect(drafts.first?.pickedByDefault == true && drafts.first?.line == 1)
    }

    @Test func improvementsNeverHoldThePR() {
        var report = clean
        report.improvements = VerificationCheck(status: "issues", findings: [finding("Idea", "high", path: "a.ts", line: 4)])
        let up = VerificationUpstack(headSha: "h", layers: [
            .init(number: 8, url: "u", stale: false, files: [.init(path: "a.ts", ranges: [LineRange(start: 1, end: 10)])]),
        ])
        #expect(assessReview(report: report, evidence: green, items: items(), upstack: up).suggestion == .approve)
        #expect(assessReview(report: clean, evidence: green, items: items(notRun: ["improvements"])).suggestion == .approve)
        let partial = items().map { i in
            var i = i
            if ["bugs", "improvements"].contains(i.section) { i.result?.incomplete = "3 changed files not read" }
            return i
        }
        #expect(assessReview(report: clean, evidence: green, items: partial).concerns
            == ["bugs is incomplete: 3 changed files not read"])
    }

    private func draft(_ id: String, path: String? = "a.ts", line: Int? = 3) -> DraftComment {
        DraftComment(id: id, source: "Risk", title: id, body: "body \(id)", severity: "high", path: path, line: line,
                     pickedByDefault: true)
    }

    /// A client whose comment posts fail for bodies naming `failing`, recording every request path.
    private func stubbed(failing: String? = nil) -> (YarvisClient, String) {
        let (session, id) = StubProtocol.session { req, body in
            let url = req.url?.absoluteString ?? ""
            if url.hasSuffix("/comments"), let failing,
               String(decoding: body ?? Data(), as: UTF8.self).contains(failing) {
                return (500, json(#"{"error":"boom"}"#))
            }
            return (200, json(url.hasSuffix("/comments") ? #"{"ok":true,"placement":"line"}"# : "{}"))
        }
        return (YarvisClient(baseURL: URL(string: "https://yarvis.test")!, token: "t", session: session), id)
    }

    private func paths(_ id: String) -> [String] {
        StubProtocol.recorded(id).map { String(($0.0.url?.path ?? "").split(separator: "/").last ?? "") }
    }

    private let ref = PrRef.github(owner: "o", repo: "r", number: 1)

    @Test func requestChangesPostsLineCommentsThenTheVerdict() async {
        let (client, id) = stubbed()
        let outcome = await sendChangesRequest(client: client, ref: ref, chosen: [draft("a"), draft("summary-only", path: nil, line: nil)],
                                           summary: "s", seen: SeenCommits(), reportSeen: SeenCommits(), posted: [])
        #expect(outcome == RequestChangesOutcome(posted: [], error: nil, landed: [draft("a")]))
        #expect(paths(id) == ["comments", "reviews"])
    }

    @Test func requestChangesCommentsAtTheReportsCommitAndVotesAtTheOneOnScreen() async {
        let (client, id) = stubbed()
        let (read, shown) = (String(repeating: "a", count: 40), String(repeating: "b", count: 40))
        _ = await sendChangesRequest(client: client, ref: ref, chosen: [draft("a")], summary: "s",
                                     seen: SeenCommits(headSha: shown), reportSeen: SeenCommits(headSha: read), posted: [])
        #expect(StubProtocol.recorded(id).map { bodyJSON($0.1)?["headSha"]?.stringValue } == [read, shown])
    }

    @Test func requestChangesSendsNoVerdictWhenACommentFails() async {
        let (client, id) = stubbed(failing: "body b")
        let outcome = await sendChangesRequest(client: client, ref: ref, chosen: [draft("a"), draft("b"), draft("c")],
                                           summary: "s", seen: SeenCommits(), reportSeen: SeenCommits(), posted: [])
        #expect(outcome.posted == ["a"])
        #expect(outcome.landed == [draft("a")])
        #expect(outcome.error != nil)
        #expect(paths(id) == ["comments", "comments"])
    }

    @Test func requestChangesRetrySkipsWhatWasPosted() async {
        let (client, id) = stubbed()
        let outcome = await sendChangesRequest(client: client, ref: ref, chosen: [draft("a"), draft("b")], summary: "s",
                                           seen: SeenCommits(), reportSeen: SeenCommits(), posted: ["a"])
        #expect(outcome.error == nil)
        #expect(paths(id) == ["comments", "reviews"])
        let bodies = StubProtocol.recorded(id).compactMap { bodyJSON($0.1)?["body"]?.stringValue }
        #expect(bodies.first == "body b")
        #expect(outcome.landed == [draft("b")])
    }

    @Test func postedCommentsAreKeptAsFeedbackOnTheItemsTheyCameFrom() async {
        let report = VerificationReport(bugs: VerificationCheck(status: "issues", findings: [
            finding("On a line", "high"), finding("In the summary", "high", path: nil, line: nil),
            finding("Written out", "high", path: nil, line: nil),
        ]))
        let ci = [evidence("ci-checks", tone: "bad", entries: [entry("lint")])]
        let drafts = draftComments(report: report, evidence: ci, currentSections: ["bugs"])
        let (client, _) = stubbed()
        let outcome = await sendChangesRequest(client: client, ref: ref, chosen: drafts,
                                               summary: "Please fix.\n\n\(drafts[1].body)\n\n\(drafts[3].body)",
                                               seen: SeenCommits(), reportSeen: SeenCommits(), posted: [])
        let kept = postedFeedback(outcome.landed, items: items())
        #expect(kept.map(\.item.title) == ["On a line", "In the summary"])
        #expect(kept.allSatisfy { $0.runId == "r" && $0.section == "bugs" && $0.change == .action(.postedPr) })
        #expect(postedFeedback(outcome.landed, items: []).isEmpty)
        var rerunning = items()
        let bugs = rerunning.firstIndex { $0.section == "bugs" }!
        rerunning[bugs].result?.id = "wrote-it"
        rerunning[bugs].latest?.id = "newer"
        #expect(postedFeedback(outcome.landed, items: rerunning).map(\.runId) == ["wrote-it", "wrote-it"])
    }

    @Test func anUntouchedFormSendsOnlyTheDraftsTickedByDefault() {
        var optional = draft("b")
        optional.pickedByDefault = false
        #expect(DraftPicks().shown([draft("a"), optional]).map(\.id) == ["a", "b"])
        #expect(DraftPicks().chosen([draft("a"), optional]).map(\.id) == ["a"])
        optional.folded = true
        let edited = DraftPicks(edits: ["b": "typed"])
        #expect(edited.shown([optional]) == [optional] && edited.chosen([optional]).isEmpty)
    }

    @Test func aFoldedDraftIsSentOnlyIfTheReviewerPickedIt() {
        var folded = draft("a")
        folded.folded = true
        folded.pickedByDefault = true
        #expect(DraftPicks().shown([folded]).isEmpty && DraftPicks().chosen([folded]).isEmpty)
        #expect(DraftPicks(ticks: ["a": true]).chosen([folded]) == [folded])
        let unticked = DraftPicks(ticks: ["a": false], edits: ["a": "typed"])
        #expect(unticked.shown([folded]) == [folded] && unticked.chosen([folded]).isEmpty)
        #expect(DraftPicks(ticks: ["a": true], edits: ["a": "typed"]).chosen([folded]).map(\.body) == ["typed"])
        #expect(DraftPicks(ticks: ["a": true], inDrafts: ["a"]).chosen([folded]).isEmpty)
    }

    @Test func requestChangesKeepsWhatWentUpWhenOnlyTheVerdictFails() async {
        let (session, _) = StubProtocol.session { req, _ in
            req.url?.path.hasSuffix("/reviews") == true
                ? (500, json(#"{"error":"boom"}"#)) : (200, json(#"{"ok":true,"placement":"line"}"#))
        }
        let client = YarvisClient(baseURL: URL(string: "https://yarvis.test")!, token: "t", session: session)
        let summaryOnly = draft("s", path: nil, line: nil)
        let outcome = await sendChangesRequest(client: client, ref: ref, chosen: [draft("a"), summaryOnly],
                                               summary: summaryOnly.body, seen: SeenCommits(), reportSeen: SeenCommits(), posted: [])
        #expect(outcome.error != nil)
        #expect(outcome.posted == ["a"])
        #expect(outcome.landed == [draft("a")])
    }
}

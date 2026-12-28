import Foundation
import Testing
@testable import YarvisClient

private let pausedAt = "2026-12-13T10:00:00Z"

private func run(_ status: FactoryRunStatus = .building, _ stage: FactoryStage? = nil,
                 change: (inout FactoryRun) -> Void = { _ in }) -> FactoryRun {
    var r = FactoryRun(id: "1a2b3c4d-5e6f", repoOwner: "acme", repoName: "widget", sourceKind: "github_issue",
                       sourceNumber: 7, sourceTitle: "Fix it", lineId: "main", lineName: "Main", status: status, stage: stage)
    change(&r)
    return r
}

private func ticket(_ id: String = "t1", repo: String = "widget", _ status: FactoryTicketStatus = .prOpen,
                    change: (inout FactoryTicket) -> Void = { _ in }) -> FactoryTicket {
    var t = FactoryTicket(id: id, repoId: "repo-\(repo)", repoOwner: "acme", repoName: repo, status: status)
    change(&t)
    return t
}

private func request(_ purpose: FactoryRequestPurpose, id: String = "q1",
                     change: (inout FactoryRequest) -> Void = { _ in }) -> FactoryRequest {
    var r = FactoryRequest(id: id, runId: "f1", kind: "escalation", status: "open", title: "Title", bodySource: "app",
                           purpose: purpose, createdAt: pausedAt, repoOwner: "acme", repoName: "widget", sourceTitle: "Fix it")
    change(&r)
    return r
}

private func review(round: Int, ticketId: String? = nil) -> FactoryPrReview {
    FactoryPrReview(id: "r\(round)", ticketId: ticketId, round: round, prNumber: 9, verdict: "fix")
}

@Suite struct FactoryBoardTests {
    @Test(arguments: [
        (run(.queued), FactoryColumn.queued, "Waiting for a slot"),
        (run(.queued) { $0.awaitingConfirm = true }, .queued, "Waiting for you to start"),
        (run(.building, .refine), .refine, "Planner writing criteria"),
        (run(.building, .criteriaReview), .criteriaReview, "Checker reviewing criteria"),
        (run(.building, .gateA), .gateA, "Gate A"),
        (run(.building, .breakdown), .breakdown, "Planner splitting the work"),
        (run(.building, .breakdownReview), .breakdown, "Checker reviewing tickets"),
        (run(.building, .gateB), .gateB, "Gate B"),
        (run(.building, .integration), .integration, "Checker reading the merged code"),
        (run(.building, .gateC), .gateC, "Gate C"),
        (run(.building, .buildQueued), .building, "Starting the build"),
        (run(.building, .build), .building, "Builder working"),
        (run(.building), .building, "Builder working"),
        (run(.building, .build) { $0.prReviews = [review(round: 1), review(round: 2)] }, .fixing, "Builder fixing, round 2"),
        (run(.building, .prReview), .prReview, "Reviewer reading the PR"),
        (run(.building, .prReview) { $0.prReviews = [review(round: 1)] }, .prReview, "Reviewer reading the PR"),
        (run(.prOpen), .shipping, "Shipping"),
        (run(.prOpen) { $0.shipStage = "ci" }, .shipping, "Ship stream: CI"),
        (run(.merged), .finished, "Merged"),
        (run(.closed), .finished, "PR closed"),
        (run(.handedOff), .finished, "Handed to you"),
        (run(.failed), .finished, "Failed"),
        (run(.cancelled), .finished, "Cancelled"),
        (run(.prOpen) { $0.pausedAt = pausedAt }, .shipping, "Run paused"),
        (run(.merged) { $0.pausedAt = pausedAt }, .finished, "Merged"),
    ])
    func placesARunAndSaysWhatItWaitsOn(run: FactoryRun, column: FactoryColumn, waiting: String) {
        #expect(run.column == column)
        #expect(run.waitingOn([]) == waiting)
    }

    @Test func anOpenRequestNamesTheUserFirst() {
        let expected: [(FactoryRequestPurpose, String)] = [
            (.question, "Question"), (.blocked, "Blocked"), (.unreported, "No report"), (.gate, "Gate A"),
            (.gateB, "Gate B"), (.gateC, "Gate C"),
            (.vagueRefine, "Vague ticket"), (.reviewFailed, "Plan check failed"), (.publishFailed, "Publish failed"),
            (.prReviewUnresolved, "PR review"), (.prReviewFailed, "PR review failed"),
            (.shipStalled, "Ship stream stalled"), (.prClosed, "PR closed"), (.streamDropped, "Ship stream gone"),
            (.prHeadChanged, "PR changed"), (.fedConfirm, "Start fed ticket"), (.approvePr, "Approve the PR"),
            (.appPrUnpublished, "PR has commits the factory didn't publish"), (.appChecksFailed, "CI failed"),
            (.appHeadMoved, "PR moved after your approval"), (.appMergeRefused, "GitHub refused the merge"),
            (.appMergeBlocked, "Merge stuck"),
        ]
        #expect(expected.count == FactoryRequestPurpose.allCases.count - 1)
        for (purpose, label) in expected {
            #expect(run(.building, .build).waitingOn([request(purpose)]) == "\(label): you")
        }
        #expect(run(.building, .build).waitingOn([request(.question), request(.gate)]) == "Question: you (+1 more)")
        let paused = run(.building, .gateA) { $0.pausedAt = pausedAt }
        #expect(paused.waitingOn([request(.gate)]) == "Run paused · Gate A: you")
    }

    @Test(arguments: [
        (false, false, nil, "Waiting for your approval"),
        (false, false, .approvePr, "Waiting for your approval"),
        (true, false, nil, "Approved, marking ready"),
        (true, true, nil, "Approved, merging once CI passes"),
        (false, false, .prClosed, "PR closed on GitHub"),
        (false, false, .prHeadChanged, "PR changed after review"),
        (false, false, .appPrUnpublished, "PR has commits the factory didn't publish"),
        (true, false, .appChecksFailed, "CI failed"),
        (true, false, .appHeadMoved, "PR moved after your approval"),
        (true, false, .appMergeRefused, "GitHub refused the merge"),
        (true, false, .appMergeBlocked, "Merge stuck"),
    ] as [(Bool, Bool, FactoryRequestPurpose?, String)])
    func anAppPrSaysWhatItWaitsOnRatherThanShipping(approved: Bool, ready: Bool, open: FactoryRequestPurpose?, label: String) {
        let r = run(.prOpen) {
            $0.githubIdentity = "app"
            $0.approvalReviewId = approved ? 9 : nil
            $0.prReadyAt = ready ? pausedAt : nil
            $0.openRequestPurpose = open
        }
        #expect(r.statusLabel == label && r.waitingOn([]) == label && r.column == .shipping)
        let t = ticket { $0.githubIdentity = "app"; $0.approved = approved; $0.markedReady = ready }
        #expect(t.label(open: open.map { [request($0)] } ?? []) == label)
    }

    @Test func aReplacedTicketSaysSo() {
        #expect(ticket("t1", .failed) { $0.replaced = true }.label() == "Failed, replaced")
        #expect(ticket("t1", .closed) { $0.replaced = true }.label() == "PR closed, replaced")
        #expect(ticket("t1", .prOpen) { $0.shipStage = "merge" }.label() == "Shipping (Merge)")
    }

    @Test func aQueuedTicketNamesTheOnesItStillWaitsFor() {
        let queued = ticket("c", .buildQueued) { $0.number = 3; $0.dependsOn = [1, 2] }
        let others = [
            ticket("a", .merged) { $0.number = 1 },
            ticket("b0", .failed) { $0.number = 2; $0.replaced = true },
            ticket("b", .build) { $0.number = 2 },
        ]
        #expect(queued.label(in: others) == "Waiting for ticket 2 to merge")
        // The server fails what waits for a ticket that ended without merging.
        let ended = [ticket("a", .failed) { $0.number = 1 }, ticket("b", .handedOff) { $0.number = 2 }]
        #expect(queued.label(in: ended) == "Waiting to build")
        #expect(ticket("a", .buildQueued).label() == "Starting build")
        #expect(ticket("a", .waiting).label() == "Waiting for the plan")

        var r = run(.building, .buildQueued) { $0.tickets = others + [queued] }
        #expect(r.waitingOn([]) == "Tickets waiting for others to merge")
        r.tickets[2].status = .merged
        #expect(r.waitingOn([]) == "Starting the build")
    }

    /// A PR's own state is a ticket's, so it can't stand for the whole run.
    @Test func aShippingRunShowsItsPrsStateOnlyWithOneTicket() {
        var r = run(.prOpen) { $0.shipStage = "ci" }
        #expect(r.statusLabel == "Shipping (CI)")
        r.tickets = [ticket("a"), ticket("b", repo: "api")]
        #expect(r.statusLabel == "Shipping")
        r.githubIdentity = "app"
        #expect(r.statusLabel == "Shipping")
    }

    @Test func failuresAndMergesHaveTheirOwnTone() {
        #expect(FactoryRunStatus.failed.tone == .bad && FactoryRunStatus.merged.tone == .good)
        #expect(FactoryRunStatus.building.tone == .working && FactoryRunStatus.cancelled.tone == .over)
        #expect(ticket("a", .failed).tone == .bad && ticket("a", .merged).tone == .good)
        #expect(ticket("a", .build).tone == .working && ticket("a", .cancelled).tone == .over)
    }

    @Test func aStageSaysWhereARunIs() {
        let stages: [(FactoryStage, String)] = [
            (.refine, "Refining"), (.criteriaReview, "Checking criteria"), (.gateA, "Criteria to approve"),
            (.buildQueued, "Starting build"), (.build, "Building"), (.prReview, "Reviewing the PR"),
            (.breakdown, "Splitting into tickets"), (.breakdownReview, "Checking tickets"), (.gateB, "Tickets to approve"),
            (.integration, "Final check"), (.gateC, "Ready to sign off"),
        ]
        for (stage, label) in stages { #expect(run(.building, stage).statusLabel == label) }
    }

    @Test func severalReposAreFixingOnlyWhenEveryBuildIs() {
        var r = run(.building, .build) {
            $0.tickets = [ticket("a", repo: "api", .build), ticket("b", repo: "web", .build)]
            $0.prReviews = [review(round: 1, ticketId: "a")]
        }
        #expect(r.column == .building)
        r.prReviews.append(review(round: 2, ticketId: "b"))
        #expect(r.column == .fixing && r.waitingOn([]) == "Builder fixing, round 2")
    }

    @Test func lanesFollowTheLinesAndKeepADeletedLinesRuns() {
        let lines = [FactoryLine(id: "a", name: "A"), FactoryLine(id: "b", name: "B"), FactoryLine(id: "main", name: "Main")]
        let lanes = factoryLanes([
            run { $0.id = "1" },
            run { $0.id = "2"; $0.lineId = "gone"; $0.lineName = "Old line" },
            run { $0.id = "3"; $0.lineId = "a" },
            run { $0.id = "4"; $0.lineId = nil; $0.lineName = nil },
        ], lines: lines)
        #expect(lanes.map(\.name) == ["A", "Main", "Old line", "No line"])
        #expect(lanes.map { $0.runs.map(\.id) } == [["3"], ["1"], ["2"], ["4"]])
    }

    @Test func aQueuedRunMovesOnlyAmongItsPriority() throws {
        let runs = [run(.queued) { $0.id = "1" }, run(.queued) { $0.id = "2"; $0.priority = 1 },
                    run(.queued) { $0.id = "3" }, run(.building) { $0.id = "4" }]
        #expect(try #require(factoryMoves(runs[0], in: runs)) == (false, true))
        #expect(try #require(factoryMoves(runs[1], in: runs)) == (false, false))
        #expect(try #require(factoryMoves(runs[2], in: runs)) == (true, false))
        #expect(factoryMoves(runs[3], in: runs) == nil)
    }

    @Test func countsWarnPastTheirLimits() {
        var warn = FactoryLine(id: "main", name: "Main")
        warn.inFlight = FactoryInFlight(limit: 1, mode: "warn")
        let lines = [warn, FactoryLine(id: "b", name: "B")]
        // A run past its builds waits on a check or the user, so it isn't counted.
        let runs = [run(), run(), run(.queued), run(.building, .integration), run(.building, .gateC)]
        let summary = FactoryInFlightSummary(runs: runs, lines: lines, warningAt: 1)
        #expect(summary.text == "2 building (warning past 1)" && summary.isOver)
        #expect(summary.lines.map(\.text) == ["Main: 2/1 (warn)", "B: 0/1"])
        #expect(summary.lines.map(\.isOver) == [true, false])
        let calm = FactoryInFlightSummary(runs: [run()], lines: [], warningAt: nil)
        #expect(calm.text == "1 building" && !calm.isOver)
    }

    @Test func aRunIsNamedByItsIssueOrDescription() {
        #expect(run().fullTicketRef == "acme/widget#7")
        #expect(run { $0.sourceKind = "description" }.ticketRef == "widget description 1a2b3c4d")
        var many = run { $0.tickets = [ticket("a", repo: "api"), ticket("b", repo: "web"), ticket("c", repo: "api"),
                                       ticket("d", repo: "old") { $0.replaced = true }] }
        #expect(many.ticketRef == "widget#7" && many.fullTicketRef == "acme/widget#7")
        many.sourceKind = "description"
        #expect(many.ticketRef == "api + web description 1a2b3c4d")
        #expect(many.fullTicketRef == "acme/api + acme/web description 1a2b3c4d")
    }
}

@Suite struct FactoryQueueFormTests {
    private let repos = ["r1", "r2", "r3"].map { id in
        try! JSONDecoder().decode(Repo.self, from: json(#"{"id":"\#(id)","name":"\#(id)","owner":"acme","repo":"\#(id)","cloneUrl":"x","defaultBranch":"main","provider":"github","createdAt":"","updatedAt":""}"#))
    }

    @Test func theRepoListFollowsTheLine() {
        let lines = [FactoryLine(id: "a", name: "A", repos: ["r2", "r3"]), FactoryLine(id: "b", name: "B", repos: ["r1"])]
        var form = FactoryQueueForm()
        #expect(form.line(lines)?.id == "a" && form.repo(lines, repos)?.id == "r2")
        form.repoId = "r3"
        #expect(form.repo(lines, repos)?.id == "r3")
        form.lineId = "b"
        #expect(form.repo(lines, repos)?.id == "r1")
        #expect(form.repo([], repos) == nil)
    }

    @Test func queuesOnlyWithSomethingToSend() {
        var form = FactoryQueueForm()
        #expect(form.source == nil)
        form.number = "#12a"
        #expect(form.source == .issue(12))
        form.kind = .description
        #expect(form.source == nil)
        form.title = String(repeating: "x", count: 300)
        form.description = "why"
        #expect(form.source == .description(title: String(repeating: "x", count: 256), text: "why"))
        // Two scalars each, as the server counts them.
        form.title = String(repeating: "e\u{301}", count: 200)
        #expect(form.title.unicodeScalars.count == 256)
        form.clear()
        #expect(form.source == nil && form.kind == .description)
    }

    @Test func theTimeLimitSavesOnlyAChangeInRange() {
        for minutes in [5, 90, 1440] { #expect(factoryTimeLimit(" \(minutes) ", saved: 60) == minutes) }
        for text in ["60", "4", "1441", "", "x"] { #expect(factoryTimeLimit(text, saved: 60) == nil) }
    }
}

@Suite struct FactoryTimeLimitFieldTests {
    /// A field showing the saved limit, with `typed` over it.
    private func field(saved: Int = 60, typed: String) -> FactoryTimeLimitField {
        var field = FactoryTimeLimitField()
        field.show(saved: saved)
        #expect(field.text == String(saved))
        field.text = typed
        return field
    }

    @Test func anInvalidLimitGoesBackToTheSavedOne() {
        var field = field(typed: "4")
        #expect(field.submit(busy: false) == nil)
        #expect(field.text == "60")
    }

    @Test func aFailedSavePutsTheSavedLimitBack() {
        var field = field(typed: "90")
        #expect(field.submit(busy: false) == 90)
        field.finish()
        #expect(field.text == "60")
    }

    @Test func whatIsTypedButNotEnteredStays() {
        var field = field(typed: "12")
        field.show(saved: 60)
        #expect(field.text == "12")
        // As when a pause reads back a limit changed on another device.
        field.show(saved: 80)
        field.finish()
        #expect(field.text == "12")
    }

    /// The first save ends either way, and the second limit may be the one saved before it.
    @Test(arguments: [("120", true), ("120", false), ("60", true)])
    func aLimitEnteredDuringAnotherSaveIsSavedNext(second: String, firstWorks: Bool) {
        var field = field(typed: "90")
        #expect(field.submit(busy: false) == 90)
        field.text = second
        #expect(field.submit(busy: true) == nil)
        if firstWorks { field.show(saved: 90) }
        field.finish()
        #expect(field.submitWaiting() == Int(second))
        field.show(saved: Int(second)!)
        field.finish()
        #expect(field.text == second)
        #expect(field.submitWaiting() == nil)
    }

    @Test func leavingAnUntouchedLimitDuringAPauseKeepsOneSetElsewhere() {
        var field = field(typed: "60")
        #expect(field.submit(busy: true) == nil)
        field.show(saved: 90)
        #expect(field.submitWaiting() == nil)
        #expect(field.text == "90")
    }

    @Test func puttingTheLimitBackDuringAPauseTakesBackTheOneEntered() {
        var field = field(typed: "75")
        #expect(field.submit(busy: true) == nil)
        field.text = "60"
        #expect(field.submit(busy: true) == nil)
        #expect(field.submitWaiting() == nil)
        #expect(field.text == "60")
    }

    @Test func aReadOfTheOldLimitDuringASaveKeepsTheNewOne() {
        var field = field(typed: "90")
        #expect(field.submit(busy: false) == 90)
        field.show(saved: 60)
        field.show(saved: 90)
        field.finish()
        #expect(field.text == "90")
    }

    @Test func theOldLimitTypedDuringASaveStays() {
        var field = field(typed: "90")
        #expect(field.submit(busy: false) == 90)
        field.text = "60"
        field.show(saved: 90)
        field.finish()
        #expect(field.text == "60")
        #expect(field.submit(busy: false) == 60)
    }
}

@Suite struct FactoryRequestTests {
    @Test func someOptionsNeedTheUsersWords() {
        #expect(request(.gate).needsText("Send back"))
        #expect(!request(.gate).needsText("Approve"))
        #expect(request(.gateB).needsText("Send back"))
        // The server takes all of gate C's options without a note.
        #expect(!request(.gateC).needsText("Build a fix"))
        #expect(request(.vagueRefine).needsText("Answer and refine again"))
        #expect(request(.prReviewUnresolved).needsText("Fix again"))
        // A session can name its own buttons, so the label alone means nothing.
        #expect(!request(.question).needsText("Send back"))
    }

    @Test func labelsWhoseWordsTheBodyIs() {
        #expect(request(.question) { $0.kind = "question"; $0.bodySource = "builder" }.bodyLabel == "The builder asks:")
        #expect(request(.gate) { $0.bodySource = "planner" }.bodyLabel == "The planner wrote:")
        #expect(request(.blocked) { $0.bodySource = "builder" }.bodyLabel == "The builder says:")
        #expect(request(.blocked).bodyLabel == nil)
        #expect(request(.gate).notesSpeaker == "The criteria checker says:")
        #expect(request(.gateB) { $0.bodySource = "planner" }.bodyLabel == "The planner wrote:")
        #expect(request(.gateB).notesSpeaker == "The criteria checker says:")
        #expect(request(.gateC).notesSpeaker == "The final check says:")
        #expect(request(.gateB).notePlaceholder == "What the planner should change (needed to send back)")
        #expect(request(.gateC).notePlaceholder == "Optional note, sent to whoever builds a fix")
        #expect(request(.prReviewFailed).notesSpeaker == "The PR reviewer says:")
        #expect(request(.question).notesSpeaker == nil)
    }

    @Test func endingSaysWhatItLeavesAlone() {
        let stop = [FactoryRequestOption(label: "Stop the run", recommended: false)]
        var r = request(.blocked) { $0.ticketId = "t1"; $0.runTickets = 2; $0.options = stop }
        #expect(r.endsOneTicket)
        for label in ["Fail the run", "Leave the PR to me"] {
            r.options = [FactoryRequestOption(label: label, recommended: false)]
            #expect(r.endsOneTicket)
        }
        r.options = [FactoryRequestOption(label: "Try again", recommended: true)]
        #expect(!r.endsOneTicket)
        r.options = stop
        r.runTickets = 1
        #expect(!r.endsOneTicket)
        r.runTickets = 2
        r.ticketId = nil
        #expect(!r.endsOneTicket)
    }

    @Test func onlyApprovingABotsPrNeedsASignature() throws {
        let signed = try JSONDecoder().decode(Repo.self, from: json(#"{"id":"r","name":"w","owner":"Acme","repo":"Widget","cloneUrl":"x","defaultBranch":"main","provider":"github","createdAt":"","updatedAt":"","requireSignedApproval":true}"#))
        #expect(request(.approvePr).approvesPr("Approve") && !request(.approvePr).approvesPr("Close it"))
        #expect(!request(.gate).approvesPr("Approve"))
        #expect(request(.approvePr).needsSignature([signed]))
        #expect(!request(.approvePr) { $0.repoName = "other" }.needsSignature([signed]))
        #expect(!request(.approvePr) { $0.repoOwner = "other" }.needsSignature([signed]))
        for value in [false, nil] {
            var unsigned = signed
            unsigned.requireSignedApproval = value
            #expect(!request(.approvePr).needsSignature([unsigned]))
        }
    }

    @Test func aNoteSaysWhetherASessionGotIt() {
        #expect(FactoryNote.outcome(delivered: true).hasPrefix("Sent to the running session"))
        #expect(FactoryNote.outcome(delivered: false).hasPrefix("Saved on the run."))
    }

    @Test func aNoteIsCutWhereTheServerWouldRefuseIt() {
        let limit = String(repeating: "x", count: FactoryNote.maxChars)
        #expect(FactoryNote.clip(limit) == limit)
        #expect(FactoryNote.clip(limit + "y") == limit)
        // One character on screen, but two to the server.
        let accents = String(repeating: "e\u{301}", count: FactoryNote.maxChars)
        #expect(FactoryNote.clip(accents).unicodeScalars.count == FactoryNote.maxChars)
    }

    @Test func aRequestSaysHowMuchItHoldsUp() {
        #expect(request(.gate) { $0.holdsUp = 3 }.holdsUpText == "Holds up 3 tickets")
        #expect(request(.gate) { $0.holdsUp = 1 }.holdsUpText == nil)
        #expect(request(.gate).holdsUpText == nil)
    }
}

@Suite struct FactoryCardsShownTests {
    private let open = request(.approvePr) { $0.body = "Approve abc1234?" }

    private func shown(_ requests: [FactoryRequest]? = nil, outcomes: [String: FactoryCardOutcome] = [:],
                       run shownRun: FactoryRun? = nil, errors: [String?] = [nil]) -> FactoryCardsShown {
        FactoryCardsShown(requests: requests ?? [open], outcomes: outcomes, run: shownRun ?? run(), errors: errors)
    }

    @Test func everythingAboveTheCardsOnTheBoardCounts() throws {
        let line = try JSONDecoder().decode(FactoryLine.self, from: json(#"""
        {"id":"main","name":"Main","priority":"normal","repos":["r"],"harness":"x","merge":"ask",
        "inFlight":{"limit":1,"mode":"hold"},"maxQuestionRounds":3,"onVague":"stop","gateA":"auto",
        "criteriaReview":"on","criteriaReviewRounds":2,"fixRounds":2}
        """#))
        var renamed = line
        renamed.name = "Other"
        var describing = FactoryQueueForm()
        describing.kind = .description
        var described = FactoryQueueForm()
        described.description = "Build it"
        var pitched = ShapingForm()
        pitched.pitch = "An idea"
        func board(_ requests: [FactoryRequest]? = nil, outcomes: [String: FactoryCardOutcome] = [:],
                   paused: Bool? = false, runs: [FactoryRun] = [], line shownLine: FactoryLine? = nil,
                   noLines: Bool = false, unreadable: Int = 0,
                   form: FactoryQueueForm = FactoryQueueForm(), shaping: [ShapingRun] = [],
                   shapingForm: ShapingForm = ShapingForm(), shapingError: String? = nil) -> FactoryCardsShown {
            FactoryCardsShown(requests: requests ?? [open], outcomes: outcomes, paused: paused,
                              inFlight: FactoryInFlightSummary(runs: runs, lines: [shownLine ?? line], warningAt: nil),
                              noLines: noLines, unreadableLines: unreadable, form: form,
                              shapingRuns: shaping, shapingForm: shapingForm, shapingErrors: [shapingError])
        }
        let changes = [
            board([request(.approvePr) { $0.body = "Approve def5678?" }]), board(outcomes: ["q1": .needsSignature]),
            board(paused: true), board(paused: nil), board(runs: [run()]), board(line: renamed), board(noLines: true),
            board(unreadable: 1), board(form: describing), board(form: described),
            board(shaping: [ShapingRun(id: "s", title: "T", pitch: "P", status: "active", createdAt: "")]),
            board(shapingForm: pitched), board(shapingError: "Offline"),
        ]
        #expect(changes.allSatisfy { $0 != board() })
        #expect(board() == board())
    }

    @Test func anythingACardSaysOrSitsUnderCounts() {
        let changes = [
            shown([request(.approvePr) { $0.body = "Approved on GitHub.\n\nApprove abc1234?" }]),
            shown([request(.approvePr) { $0.body = "Approve abc1234?"; $0.options = [.init(label: "Approve", recommended: true)] }]),
            shown([request(.approvePr) { $0.body = "Approve abc1234?"; $0.holdsUp = 2 }]),
            shown([open, request(.gate, id: "q2")]),
            shown([request(.gate, id: "q2"), open]),
            shown(outcomes: ["q1": .needsSignature]),
            shown(outcomes: ["q1": .failed("offline")]),
            shown(run: run { $0.tickets = [ticket()] }),
            shown(errors: ["offline"]),
        ]
        #expect(changes.allSatisfy { $0 != shown() })
        #expect(shown() == shown())
    }
}

@Suite struct FactoryRequestWalkTests {
    private let all = [request(.gate, id: "a"), request(.question, id: "b"), request(.blocked, id: "c")]

    @Test func showsOneAtATimeAndSkipsTheOnesLeftForLater() throws {
        var walk = try #require(FactoryRequestWalk().following(all))
        #expect(walk.current(in: all)?.id == "a")
        walk = try #require(walk.skipping(all[0], in: all))
        #expect(walk.current(in: all)?.id == "b")
        walk = try #require(walk.skipping(all[1], in: all))
        #expect(walk.current(in: all)?.id == "c")
        #expect(walk.skipping(all[2], in: all) == nil)
    }

    @Test func holdsItsRequestWhenARereadPutsAnotherFirst() throws {
        var walk = try #require(FactoryRequestWalk().following(all))
        let reordered = [all[2], all[0], all[1]]
        walk = try #require(walk.following(reordered))
        #expect(walk.current(in: reordered)?.id == "a")
        // Answered: the next in the server's order comes up.
        walk = try #require(walk.following([all[2], all[1]]))
        #expect(walk.current(in: [all[2], all[1]])?.id == "c")
        #expect(walk.following([]) == nil)
    }
}

@Suite struct FactoryTimingTests {
    @Test func readsTheTimesAndGroupsThemByLine() async throws {
        let (session, id) = StubProtocol.session { _, _ in (200, json(#"""
        {"stages":[
          {"lineId":"main","lineName":"Main","stage":"shipping","stays":6,"medianSeconds":7500.4,"longestSeconds":90000},
          {"lineId":"gone","lineName":null,"stage":"your_answer","stays":5,"medianSeconds":42,"longestSeconds":600},
          {"lineId":"main","lineName":"Main","stage":"a_new_stage","stays":7,"medianSeconds":600,"longestSeconds":1800}],
         "slow":[{"runId":"f1","ticketId":null,"stage":"build","since":"2026-12-13T10:00:00Z","longestSeconds":1800}]}
        """#)) }
        let timing = try await YarvisClient(baseURL: base, token: "t", session: session).factoryTiming()
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/sidecar/api/factory/timing")
        #expect(timing.lines.map(\.name) == ["Main", "gone"])
        #expect(timing.lines[0].stages.map { [$0.label, $0.median, $0.longest] } == [
            ["Shipping", "2h 5m", "25h 0m"], ["a new stage", "10m", "30m"],
        ])
        #expect(timing.lines[1].stages[0].label == "Waiting for your answer")
        let now = try #require(parseISODate("2026-12-13T12:00:00Z"))
        #expect(timing.slow[0].note(now: now) == "Building for 2h 0m, longest before was 30m")
    }
}

@Suite struct FactoryProblemTests {
    @Test func reportsOnTheTicketPickedAmongTheMerged() async throws {
        let split = run(.building) { $0.tickets = [ticket("t1", .merged), ticket("t2"), ticket("t/3", .merged)] }
        #expect(split.mergedTickets.map(\.id) == ["t1", "t/3"])
        var form = FactoryProblemForm()
        #expect(form.ticket(split.mergedTickets)?.id == "t1")
        form.ticketId = "t2"
        #expect(form.ticket(split.mergedTickets)?.id == "t1")
        // The later ticket merged first, so the report is about that one.
        var early = FactoryProblemForm()
        early.settle(on: [])
        early.settle(on: Array(split.mergedTickets.suffix(1)))
        early.settle(on: split.mergedTickets)
        #expect(early.ticket(split.mergedTickets)?.id == "t/3")
        form.ticketId = "t/3"
        form.title = " \n"
        #expect(!form.isReady)
        form.title = String(repeating: "x", count: 300)
        #expect(form.isReady && form.title.count == FactoryProblemForm.maxTitle)
        form.title = "Totals are wrong"
        form.details = "Open a refund"

        let (session, id) = StubProtocol.session { _, _ in (200, json(#"{"run":{}}"#)) }
        let picked = try #require(form.ticket(split.mergedTickets))
        try await YarvisClient(baseURL: base, token: "t", session: session)
            .reportFactoryProblem(runId: "f1", ticketId: picked.id, form)
        let (sent, body) = try #require(StubProtocol.recorded(id).first)
        #expect(sent.httpMethod == "POST")
        #expect(sent.url?.absoluteString.hasSuffix("/api/factory/runs/f1/tickets/t%2F3/problem") == true)
        #expect(bodyJSON(body) == .object(["title": .string("Totals are wrong"), "details": .string("Open a refund")]))
        form.clear()
        #expect(form.title.isEmpty && form.details.isEmpty && form.ticketId == "t/3")
    }
}

@Suite struct FactoryReviewLedgerTests {
    private func review(_ fields: String) throws -> FactoryPrReview {
        try JSONDecoder().decode(FactoryPrReview.self, from: json(
            #"{"id":"r1","round":1,"prNumber":9,"verdict":"pass","#
                + #""requestedAt":"2026-12-13T10:00:00Z","createdAt":"2026-12-13T10:00:00Z"\#(fields)}"#))
    }

    @Test func listsTheSmallExtrasAndWhatAskedForTheRest() throws {
        let r = try review(#"""
        ,"uncovered":[{"behaviour":"Logs the id","path":"a.ts","line":3,"minor":true},
                      {"behaviour":"Deletes rows","path":"b.ts","line":9,"minor":false}],
         "covered":[{"behaviour":"Retries","path":"c.ts","line":1,"criteria":[1,2],"quote":null},
                    {"behaviour":"Shows an error","path":"d.ts","line":null,"criteria":[],"quote":"show an error"}],
         "ledgerNotes":["One reader failed."],"commentsNote":"A comment disagrees.","costUsd":1.234
        """#)
        #expect(r.minorExtrasTitle == "1 minor change nobody asked for")
        #expect(r.minorExtras == ["Logs the id (a.ts:3)"])
        #expect(r.askedForTitle == "2 changes matched to what asked for them")
        #expect(r.askedFor(offset: 2) == ["Retries (c.ts:1): criterion 3, 4", "Shows an error (d.ts): “show an error”"])
        #expect(r.ledgerNotes == ["One reader failed."] && r.commentsNote == "A comment disagrees.")
        #expect(r.costText == "$1.23")
    }

    @Test func aReviewWithoutThemShowsNone() throws {
        for r in [try review(""), try review(#","uncovered":null,"covered":null,"ledgerNotes":null,"costUsd":null"#)] {
            #expect(r.minorExtras.isEmpty && r.askedFor(offset: 0).isEmpty && r.costText == nil)
        }
    }
}

@Suite struct FactoryRunPageTests {
    @Test func eachOpenRequestShowsOnce() {
        let requests = [
            request(.gateC, id: "whole"), request(.blocked, id: "a") { $0.ticketId = "t1" },
            request(.blocked, id: "b") { $0.ticketId = "t2" }, request(.blocked, id: "lost") { $0.ticketId = "gone" },
            request(.gate, id: "old") { $0.status = "answered" },
        ]
        func detail(_ tickets: [FactoryTicket]) -> FactoryRunDetail {
            FactoryRunDetail(run: run { $0.tickets = tickets }, events: [], requests: requests, unreadNoteIds: [])
        }
        #expect(detail([ticket("t1")]).openRequestsForRun.map(\.id) == ["whole", "a", "b", "lost"])
        let several = detail([ticket("t1"), ticket("t2")])
        #expect(several.openRequestsForRun.map(\.id) == ["whole", "lost"])
        #expect(several.run.tickets.map { several.openRequests(for: $0).map(\.id) } == [["a"], ["b"]])
    }

    private var several: FactoryRun {
        run { r in
            r.gateAPassedBy = "user"
            r.tickets = [
                ticket("a0", repo: "api", .failed) { $0.replaced = true; $0.criteria = ["old"] },
                ticket("a", repo: "api", .closed) { $0.criteria = ["one", "two"] },
                ticket("b", repo: "web", .build) { $0.criteria = ["three"] },
            ]
        }
    }

    /// One repo's work split into tickets, the second built again.
    private var split: FactoryRun {
        run { r in
            r.gateAPassedBy = "user"
            r.gateBPassedBy = "auto_after_checker"
            r.breakdown = FactoryBreakdown(checks: ["It all works"])
            r.steps = [FactoryStep(id: "s", kind: .breakdown, status: "done")]
            r.tickets = [
                ticket("a", .merged) { $0.number = 1; $0.criteria = ["one", "two"] },
                ticket("b0", .failed) { $0.number = 2; $0.replaced = true; $0.criteria = ["three"] },
                ticket("b", .failed) { $0.number = 2; $0.criteria = ["three"] },
            ]
        }
    }

    @Test func aSplitRunNamesItsTicketsByNumber() {
        #expect(split.criteriaGroups.map(\.name) == ["acme/widget ticket 1", "acme/widget ticket 2"])
        #expect(split.tickets.map(split.criteriaBefore) == [0, 2, 2])
        #expect(split.criteriaHeading == "Acceptance criteria, as the planner split them between tickets:")
        #expect(split.gateBLabel == "Split into tickets. Let through by the line after the checker passed them")
        #expect(split.checksAfterMerge == ["It all works"])
        let detail = FactoryRunDetail(
            run: split, events: [FactoryEvent(id: "1", ticketId: "b", kind: "auto_merged", createdAt: pausedAt)],
            requests: [], unreadNoteIds: [])
        #expect(detail.timeline.map(\.text) == ["widget ticket 2: Merged the PR"])
    }

    @Test func anUnapprovedSplitShowsAndBuildsNothing() {
        #expect(split.canRetry(split.tickets[2]))
        var r = split
        r.gateBPassedBy = nil
        #expect(!r.canRetry(r.tickets[2]))
        #expect(r.checksAfterMerge.isEmpty && r.gateBLabel == nil)
    }

    @Test func eachKindOfReviewIsWordedForWhatItJudged() {
        func review(_ subject: CriteriaReviewSubject?) -> CriteriaReview {
            CriteriaReview(id: "c", subject: subject, criteria: ["Saves"], round: 1, verdict: "revise")
        }
        let entry = CriterionEvidence(n: 1, ok: false, evidence: "a.swift")
        let problem = CriteriaProblem(kind: "untestable", criterion: 1, repo: nil, detail: "")
        #expect(review(nil).title == "Criteria check")
        #expect(review(nil).line(entry) == "Criterion 1: not met — a.swift")
        #expect(review(nil).lead(problem) == "The checker says (untestable, criterion 1):")
        #expect(review(.breakdown).title == "Ticket check")
        #expect(review(.breakdown).evidenceHeading == "The checker's evidence, ticket by ticket:")
        #expect(review(.breakdown).line(entry) == "Ticket 1: not right — a.swift")
        #expect(review(.breakdown).lead(problem) == "The checker says (can't merge by itself, ticket 1):")
        #expect(review(.breakdown).outcome == "the checker asked for changes")
        #expect(review(.integration).title == "Final check")
        #expect(review(.integration).line(entry) == "Item 1: not met (Saves) — a.swift")
        #expect(review(.integration).outcome == "it found problems in the merged code")
        let outside = CriterionEvidence(n: 9, ok: true, evidence: "b.swift")
        #expect(review(.integration).line(outside) == "Item 9: met — b.swift")
        let placed = CriteriaProblem(kind: "other", criterion: nil, repo: "acme/api", detail: "")
        #expect(review(.integration).lead(placed) == "The checker says (other, in acme/api):")
        #expect(review(nil).lead(CriteriaProblem(kind: "beyond_ticket", detail: "")) == "The checker says (beyond the ticket):")
    }

    @Test func aTicketsTitleSaysWhenItIsThePlanners() {
        #expect(ticket { $0.title = "Add it" }.titleLine == "The planner calls it: Add it")
        #expect(ticket { $0.title = "Fix what the final check found" }.titleLine == "Fix what the final check found")
        #expect(ticket().titleLine == nil)
    }

    @Test func reviewsSayHowTheyEnded() {
        func pr(_ verdict: String?, _ error: String? = nil) -> String {
            FactoryPrReview(id: "p", round: 1, prNumber: 9, verdict: verdict, error: error).outcome
        }
        #expect(pr("pass") == "the reviewer passed it" && pr("fix") == "the reviewer asked for fixes")
        #expect(pr(nil) == "reviewing" && pr(nil, "x") == "the review failed")
        #expect(criterionLine(2, met: true, evidence: "a") == "Criterion 2: met — a")
        #expect(criterionLine(2, met: false, evidence: "a") == "Criterion 2: not met — a")
    }

    @Test func criteriaNumberThroughEveryRepo() {
        #expect(several.criteriaGroups.map(\.start) == [1, 3])
        #expect(several.criteriaGroups.map(\.name) == ["acme/api", "acme/web"])
        #expect(several.criteriaBefore(several.tickets[2]) == 2)
        #expect(PrFinding(kind: "unmet", criterion: 1, location: "a.swift:3", detail: "").lead(offset: 2)
            == "The reviewer says (criterion not met, criterion 3, a.swift:3):")
        #expect(!run().hasCriteriaToShow)
    }

    @Test func theCriteriaHeadingSaysWhoseTheyAre() {
        #expect(run { $0.refineVerdict = "too_big" }.criteriaHeading
            == "Acceptance criteria, as the planner wrote them (it judged the ticket too big for one PR):")
        #expect(run { $0.criteriaAccepted = true }.criteriaHeading == "Acceptance criteria, as you accepted them with the plan:")
    }

    @Test func onlyAnEndedCurrentTicketBuildsAgain() {
        #expect(several.tickets.map(several.canRetry) == [false, true, false])
        var r = several
        r.status = .cancelled
        #expect(!r.canRetry(r.tickets[1]))
        r = several
        r.gateAPassedBy = nil
        #expect(!r.canRetry(r.tickets[1]))
    }

    @Test func aShippingRunPausesOnlyIfItAlreadyWas() {
        #expect(run(.queued).canPauseOrResume && run().canPauseOrResume && !run(.prOpen).canPauseOrResume)
        #expect(run(.prOpen) { $0.pausedAt = pausedAt }.canPauseOrResume)
        #expect(!run(.merged) { $0.pausedAt = pausedAt }.canPauseOrResume)
    }

    @Test func aStepLabelsASessionsWordsOnly() {
        let build = FactoryStep(id: "s", kind: .build, status: "waiting", outcome: "waiting_for_human", summary: "stuck")
        #expect(build.statusLabel == "waiting on you" && build.reported == "reported waiting for human")
        #expect(build.summaryLine == "the builder says stuck")
        let checked = FactoryStep(id: "s", kind: .prReview, status: "done", outcome: "done", summary: "Passed")
        #expect(checked.reported == nil && checked.summaryLine == "Passed")
        let split = FactoryStep(id: "s", kind: .breakdown, status: "done", outcome: "done", summary: "Two tickets")
        #expect(split.title == "Breakdown" && split.summaryLine == "the planner says Two tickets")
        let final = FactoryStep(id: "s", kind: .integration, status: "done", outcome: "done", summary: "Passed")
        #expect(final.title == "Final check" && final.summaryLine == "Passed")
    }

    @Test func theTimelineMergesEventsAndAnswersInOrder() {
        let detail = FactoryRunDetail(
            run: several,
            events: [
                FactoryEvent(id: "2", ticketId: "b", kind: "building", createdAt: "2026-12-13T10:02:00.5Z"),
                FactoryEvent(id: "1", kind: "user_note", detail: "hi", createdAt: "2026-12-13T10:00:00Z"),
                FactoryEvent(id: "3", kind: "some_new_kind", createdAt: "2026-12-13T10:05:00Z"),
            ],
            requests: [request(.gate) {
                $0.status = "answered"; $0.choice = "Send back"; $0.answer = "More"; $0.answeredVia = "chat"
                $0.createdAt = "2026-12-13T10:01:00Z"; $0.answeredAt = "2026-12-13T10:03:00Z"
            }],
            unreadNoteIds: ["1"])
        #expect(detail.timeline.map(\.text) == [
            "You left a note", "Asked you: Title", "web: Build started",
            "You answered (through the assistant): Title", "some new kind",
        ])
        #expect(detail.timeline.map(\.undelivered) == [true, false, false, false, false])
        #expect(detail.timeline[3].detail == "Send back — More")
        #expect(detail.openRequests.isEmpty)
    }

    @Test func metricsSayWhatWasNotRecorded() {
        #expect([42, 420, 7500].map(factoryDuration) == ["42s", "7m", "2h 5m"])
        let m = FactoryRunMetrics(reviewerFixRounds: 1, buildSeconds: 420, inputTokens: 1200, transcripts: 1, bellItems: 0)
        let rows = Dictionary(uniqueKeysWithValues: m.rows(locale: Locale(identifier: "en_US")).map { ($0.label, $0.value) })
        #expect(rows["Isolation"] == "not recorded" && rows["Build time"] == "7m")
        #expect(rows["Tokens (in / out / cache read / cache write)"] == "1,200 / 0 / 0 / 0")
        #expect(m.footnote.hasPrefix("Read from 1 Claude Code transcript. "))
    }
}

@Suite struct FactoryRequestAPITests {
    private func client(_ body: String) -> (YarvisClient, String) {
        let (session, id) = StubProtocol.session { _, _ in (200, json(body)) }
        return (YarvisClient(baseURL: base, token: "t", session: session), id)
    }

    private func sent(_ id: String) throws -> (String, JSONValue?) {
        let (r, body) = try #require(StubProtocol.recorded(id).last)
        return ("\(r.httpMethod ?? "") \(r.url?.path ?? "")", bodyJSON(body))
    }

    /// A run as the server sends it, with a stage this app doesn't know.
    @Test func decodesTheBoard() async throws {
        let (c, id) = client(#"""
        {"runs":[{"id":"f1","repoId":"r","repoOwner":"acme","repoName":"widget","sourceKind":"description",
        "sourceNumber":null,"sourceTitle":"T","sourceUrl":null,"sourceKey":null,"lineId":"main","lineName":"Main",
        "status":"building","stage":"a_new_stage","planningWorkspaceId":null,"criteria":["c"],"refineVerdict":"gaps",
        "refineNotes":null,"gateAPassedBy":null,"criteriaAccepted":false,"tooBig":false,"priority":2,"position":1,
        "workspaceId":null,"prNumber":null,"prUrl":null,"workStreamId":null,"shipStage":null,"shippedHeadSha":null,
        "githubIdentity":"user","approvalReviewId":null,"prReadyAt":null,"builderIsolation":"host",
        "openRequestPurpose":"question","pausedAt":null,"queuedBy":"user","awaitingConfirm":false,"error":null,
        "createdAt":"","startedAt":null,"finishedAt":null,"updatedAt":"",
        "steps":[{"id":"s","runId":"f1","ticketId":null,"kind":"refine","status":"running","outcome":null,"summary":null,
        "data":null,"workspaceId":"w","createdAt":"","finishedAt":null,"updatedAt":""}],
        "criteriaReviews":[],"prReviews":[],
        "tickets":[{"id":"t","repoId":"r","repoOwner":"acme","repoName":"widget","status":"waiting","criteria":[],
        "workspaceId":null,"prNumber":null,"prUrl":null,"shipStage":null,"builderIsolation":null,"githubIdentity":null,
        "shippedHeadSha":null,"approved":false,"markedReady":false,"error":null,"replaced":false}]}]}
        """#)
        let run = try #require(try await c.factoryRuns().first)
        #expect(run.stage == .unknown && run.statusLabel == "Building" && run.column == .building)
        #expect(run.openRequestPurpose == .question && run.steps.first?.kind == .refine)
        #expect(try sent(id).0 == "GET /api/sidecar/api/factory/runs")
    }

    /// The requests list as the server sends it, with a purpose this app doesn't know.
    @Test func decodesTheOpenRequests() async throws {
        let (c, id) = client(#"""
        {"requests":[
        {"id":"q1","runId":"f1","ticketId":null,"stepId":null,"kind":"gate","status":"open","title":"Approve?",
        "body":"1. Works","bodySource":"planner","purpose":"gate","checkerNotes":"Vague",
        "options":[{"label":"Approve","recommended":true},{"label":"Send back","recommended":false}],
        "answer":null,"choice":null,"answeredBy":null,"answeredVia":null,"createdAt":"2026-12-13T10:00:00Z",
        "answeredAt":null,"repoOwner":"acme","repoName":"widget","sourceNumber":7,"sourceTitle":"Fix it","runTickets":2},
        {"id":"q2","runId":"f2","ticketId":"t2","stepId":"s2","kind":"escalation","status":"open","title":"New",
        "body":null,"bodySource":"app","purpose":"a_new_purpose","checkerNotes":null,"options":[],
        "answer":null,"choice":null,"answeredBy":null,"answeredVia":null,"createdAt":"2026-12-13T10:00:00Z",
        "answeredAt":null,"repoOwner":"acme","repoName":"widget","sourceNumber":null,"sourceTitle":"T","runTickets":1}]}
        """#)
        let requests = try await c.factoryRequests()
        #expect(requests.map(\.purpose) == [.gate, .unknown])
        #expect(requests[0].options == [FactoryRequestOption(label: "Approve", recommended: true),
                                        FactoryRequestOption(label: "Send back", recommended: false)])
        #expect(requests[0].checkerNotes == "Vague" && requests[0].runTickets == 2)
        #expect(requests[1].ticketId == "t2" && requests[1].body == nil && requests[1].options.isEmpty)
        #expect(try sent(id).0 == "GET /api/sidecar/api/factory/requests")
    }

    @Test func decodesARunsPage() async throws {
        let (c, id) = client(#"""
        {"run":{"id":"f1","repoOwner":"acme","repoName":"widget","sourceKind":"github_issue","sourceNumber":7,
        "sourceTitle":"T","sourceUrl":"https://github.com/acme/widget/issues/7","lineId":null,"lineName":null,
        "status":"merged","stage":null,"criteria":null,"refineVerdict":null,"refineNotes":null,"gateAPassedBy":"auto",
        "criteriaAccepted":false,"tooBig":false,"priority":0,"prNumber":9,"prUrl":"https://github.com/acme/widget/pull/9",
        "workStreamId":null,"shipStage":null,"shippedHeadSha":"abc","githubIdentity":"app","approvalReviewId":5,
        "prReadyAt":null,"builderIsolation":"locked","openRequestPurpose":null,"pausedAt":null,"awaitingConfirm":false,
        "error":null,"steps":[],"tickets":[],
        "criteriaReviews":[{"id":"c1","round":1,"verdict":"revise","needsHuman":false,"needsHumanReason":null,
        "problems":[{"kind":"untestable","criterion":null,"detail":"Too loose"}],
        "evidence":[{"n":1,"ok":true,"evidence":"a.swift"}],"checkoutDirty":null,"error":null}],
        "prReviews":[{"id":"p1","ticketId":"t1","round":1,"prNumber":9,"headSha":"abc","verdict":"fix",
        "findings":[{"kind":"bug","criterion":1,"location":null,"detail":"Off by one"}],
        "criteriaResults":[{"n":1,"met":false,"evidence":"none"}],"needsHuman":null,"needsHumanReason":null,
        "diffTruncated":false,"appFlag":null,"error":null}]},
        "events":[{"id":"e1","runId":"f1","ticketId":null,"kind":"user_note","detail":"hi","createdAt":"2026-12-13T10:00:00Z"},
        {"id":"e2","runId":"f1","ticketId":"t1","kind":"building","detail":null,"createdAt":"2026-12-13T10:01:00Z"}],
        "requests":[],"unreadNoteIds":["e1"],
        "metrics":{"builderIsolation":"locked","outcome":"merged","outcomeReason":null,"reviewerFixRounds":1,
        "ciFixRounds":null,"buildSeconds":420,"firstCommitSeconds":null,"mergeSeconds":null,"inputTokens":1200,
        "outputTokens":null,"cacheReadTokens":null,"cacheWriteTokens":null,"transcripts":0,"sandboxDenials":null,
        "missingToolCommands":2,"bellItems":3}}
        """#)
        let detail = try await c.factoryRunDetail(id: "f1")
        #expect(detail.run.status == .merged && detail.run.approvalReviewId == 5)
        #expect(detail.run.criteriaReviews.first?.problems?.first?.detail == "Too loose")
        #expect(detail.run.prReviews.first?.findings?.first?.location == nil)
        #expect(detail.unreadNoteIds == ["e1"] && detail.timeline.map(\.undelivered) == [true, false])
        #expect(detail.metrics == FactoryRunMetrics(builderIsolation: "locked", reviewerFixRounds: 1, buildSeconds: 420,
                                                    inputTokens: 1200, transcripts: 0, missingToolCommands: 2, bellItems: 3))
        #expect(detail.timeline.last?.text == "Build started")
        #expect(try sent(id).0 == "GET /api/sidecar/api/factory/runs/f1")
    }

    /// An unknown value reads as `unknown` without an error, so only this
    /// catches a misspelled one.
    @Test func readsEveryValueTheServerSends() throws {
        func read<T: OpenEnum>(_ type: T.Type, _ values: [String]) throws -> [T] {
            try JSONDecoder().decode([T].self, from: JSONEncoder().encode(values))
        }
        #expect(try read(FactoryRunStatus.self, [
            "queued", "building", "pr_open", "merged", "closed", "handed_off", "failed", "cancelled", "new",
        ]) == [.queued, .building, .prOpen, .merged, .closed, .handedOff, .failed, .cancelled, .unknown])
        #expect(try read(FactoryStage.self, [
            "refine", "criteria_review", "gate_a", "breakdown", "breakdown_review", "gate_b", "build_queued", "build",
            "pr_review", "integration", "gate_c", "new",
        ]) == [.refine, .criteriaReview, .gateA, .breakdown, .breakdownReview, .gateB, .buildQueued, .build,
               .prReview, .integration, .gateC, .unknown])
        #expect(try read(FactoryTicketStatus.self, [
            "waiting", "build_queued", "build", "pr_review", "pr_open", "merged", "closed", "handed_off", "failed",
            "cancelled", "new",
        ]) == [.waiting, .buildQueued, .build, .prReview, .prOpen, .merged, .closed, .handedOff, .failed,
               .cancelled, .unknown])
        #expect(try read(FactoryStepKind.self, [
            "refine", "criteria_review", "breakdown", "breakdown_review", "build", "pr_review", "integration", "new",
        ]) == [.refine, .criteriaReview, .breakdown, .breakdownReview, .build, .prReview, .integration, .unknown])
        #expect(try read(CriteriaReviewSubject.self, ["criteria", "breakdown", "integration", "new"])
            == [.criteria, .breakdown, .integration, .unknown])
        #expect(try read(FactoryRequestPurpose.self, [
            "question", "blocked", "unreported", "gate", "gate_b", "gate_c", "vague_refine", "review_failed",
            "pr_review_unresolved", "pr_review_failed", "ship_stalled", "pr_closed", "stream_dropped",
            "pr_head_changed", "fed_confirm", "approve_pr", "app_pr_unpublished", "app_checks_failed",
            "app_head_moved", "app_merge_refused", "app_merge_blocked", "new",
        ]) == [.question, .blocked, .unreported, .gate, .gateB, .gateC, .vagueRefine, .reviewFailed,
               .prReviewUnresolved, .prReviewFailed, .shipStalled, .prClosed, .streamDropped,
               .prHeadChanged, .fedConfirm, .approvePr, .appPrUnpublished, .appChecksFailed,
               .appHeadMoved, .appMergeRefused, .appMergeBlocked, .unknown])
    }

    @Test func readsTheConfigAndWhatTheFeederSkipped() async throws {
        let (c, id) = client(#"{"paused":false,"buildTimeoutMinutes":60}"#)
        #expect(try await c.factoryConfig().buildTimeoutMinutes == 60)
        #expect(try sent(id).0 == "GET /api/sidecar/api/factory/config")
        let (skips, skipsId) = client(#"""
        {"skips":[{"lineId":"main","repoId":"r","number":7,"title":"T","reason":"edited",
        "seenAt":"2026-12-13T10:00:00Z"}]}
        """#)
        #expect(try await skips.factoryFeedSkips()
            == [FactoryFeedSkip(lineId: "main", repoId: "r", number: 7, title: "T", reason: "edited")])
        #expect(try sent(skipsId).0 == "GET /api/sidecar/api/factory/feed-skips")
    }

    /// The fields the server sends only for a run split into tickets.
    @Test func decodesASplitRun() async throws {
        let (c, _) = client(#"""
        {"runs":[{"id":"f1","repoOwner":"acme","repoName":"widget","sourceKind":"github_issue","sourceNumber":7,
        "sourceTitle":"T","status":"building","stage":"gate_c","tooBig":true,"priority":0,"awaitingConfirm":false,
        "gateAPassedBy":"user","gateBPassedBy":"auto","openRequestPurpose":"gate_c",
        "breakdown":{"tickets":[{"repo":"acme/widget","title":"First"}],"checks":["Both work"],"notes":null,"criteria":[]},
        "steps":[{"id":"s1","kind":"breakdown","status":"done"},{"id":"s2","kind":"breakdown_review","status":"done"},
        {"id":"s3","kind":"integration","status":"done"}],
        "criteriaReviews":[{"id":"c1","subject":"integration","round":1,"verdict":"revise","criteria":["Saves"],
        "problems":[{"kind":"other","criterion":1,"repo":"acme/widget","detail":"Broken"}]}],
        "prReviews":[],
        "tickets":[{"id":"t","repoId":"r","repoOwner":"acme","repoName":"widget","number":2,"title":"First","scope":"All",
        "dependsOn":[1],"expectedPaths":["src"],"trackerUrl":"https://example.com/1","status":"merged","criteria":[],
        "approved":false,"markedReady":false,"replaced":false}]}]}
        """#)
        let run = try #require(try await c.factoryRuns().first)
        #expect(run.stage == .gateC && run.openRequestPurpose == .gateC && run.checksAfterMerge == ["Both work"])
        #expect(run.steps.map(\.kind) == [.breakdown, .breakdownReview, .integration])
        let review = try #require(run.criteriaReviews.first)
        #expect(review.subject == .integration && review.criteria == ["Saves"] && review.problems?.first?.repo == "acme/widget")
        let ticket = try #require(run.tickets.first)
        #expect(ticket.name == "acme/widget ticket 2" && ticket.dependsOn == [1])
        #expect(ticket.title == "First" && ticket.scope == "All" && ticket.trackerUrl == "https://example.com/1")
    }

    @Test func aLineThatCantBeReadIsSetAsideNotLost() throws {
        let good = #"""
        {"id":"main","name":"Main","priority":"normal","repos":["r"],"harness":"claude-code","merge":"auto",
        "inFlight":{"limit":1,"mode":"hold"},"maxQuestionRounds":3,"onVague":"stop","gateA":"auto",
        "criteriaReview":"on","criteriaReviewRounds":2,"fixRounds":2}
        """#
        let settings = try JSONDecoder().decode(CoreSettings.self, from: json(
            #"{"agentName":"Claude","maxPtySessions":4,"factoryLines":[{"id":"new","gateA":{"mode":"x"}},\#(good)]}"#))
        #expect(settings.agentName == "Claude" && settings.maxPtySessions == 4)
        let list = try #require(settings.factoryLines)
        #expect(list.lines.map(\.id) == ["main"])
        let raw = JSONValue.object(["id": .string("new"), "gateA": .object(["mode": .string("x")])])
        #expect(list.unreadable == [raw])
        #expect(try JSONDecoder().decode(FactoryLineList.self, from: JSONEncoder().encode(list)) == list)
        #expect(try JSONDecoder().decode(CoreSettings.self, from: json("{}")).factoryLines == nil)
    }

    @Test func decodesTheLinesInSettings() throws {
        let settings = try JSONDecoder().decode(CoreSettings.self, from: json(#"""
        {"factoryInFlightWarning":3,"factoryLines":[
        {"id":"main","name":"Main","priority":"normal","repos":["r"],"harness":"claude-code","merge":"auto",
        "inFlight":{"limit":1,"mode":"hold"},"maxQuestionRounds":3,"onVague":"stop","gateA":"auto",
        "breakdown":"whenTooBig","finalCheck":"on","gateC":"auto","criteriaReview":"on","criteriaReviewRounds":2,
        "fixRounds":2,"feeder":null,"confirmFed":true,"builderIsolation":"host","containerCredential":"apiKey"},
        {"id":"b","name":"B","priority":"high","repos":[],"harness":"x","merge":"ask",
        "inFlight":{"limit":2,"mode":"warn"},"maxQuestionRounds":3,"onVague":"ask","gateA":"ask","breakdown":"always",
        "gateB":"ask","finalCheck":"skip","gateC":"ask","criteriaReview":"skip","criteriaReviewRounds":2,"fixRounds":0,
        "feeder":{"kind":"github-issues","repo":"r","authorIds":[1],"keepQueued":1,"labels":[]},
        "tracker":{"kind":"azureBoards","project":"P","itemType":"Task"},"confirmFed":true,
        "builderIsolation":"locked","containerCredential":"apiKey"}]}
        """#))
        let list = try #require(settings.factoryLines)
        let lines = list.lines
        #expect(list.unreadable.isEmpty && settings.factoryInFlightWarning == 3 && lines.map(\.merge) == ["auto", "ask"])
        #expect(lines[0].gateB == nil && lines[0].tracker == nil && lines[0].breakdown == "whenTooBig")
        #expect(lines[1].gateB == "ask" && lines[1].finalCheck == "skip" && lines[1].gateC == "ask")
        #expect(lines[1].tracker == FactoryTracker(kind: "azureBoards", project: "P", itemType: "Task"))
        #expect(lines[1].feeder?.authorIds == [1])
    }

    @Test func queuesAnIssueOrADescription() async throws {
        let (c, id) = client("{}")
        try await c.enqueueFactoryRun(lineId: "main", repoId: "r", .issue(12))
        #expect(try sent(id) == ("POST /api/sidecar/api/factory/runs",
                                 .object(["lineId": .string("main"), "repoId": .string("r"), "number": .number(12)])))
        try await c.enqueueFactoryRun(lineId: "main", repoId: "r", .description(title: "T", text: "D"))
        #expect(try sent(id).1 == .object(["lineId": .string("main"), "repoId": .string("r"),
                                           "title": .string("T"), "description": .string("D")]))
    }

    @Test func actsOnARun() async throws {
        let (c, id) = client(#"{"delivered":true}"#)
        let runs = "POST /api/sidecar/api/factory/runs/f1"
        try await c.moveFactoryRun(id: "f1", up: true)
        #expect(try sent(id) == ("\(runs)/move", .object(["direction": .string("up")])))
        try await c.setFactoryRunPaused(id: "f1", true)
        #expect(try sent(id).0 == "\(runs)/pause")
        try await c.setFactoryRunPaused(id: "f1", false)
        #expect(try sent(id).0 == "\(runs)/resume")
        try await c.cancelFactoryRun(id: "f1")
        #expect(try sent(id).0 == "\(runs)/cancel")
        try await c.retryFactoryTicket(runId: "f1", ticketId: "t1")
        #expect(try sent(id).0 == "\(runs)/tickets/t1/retry")
        #expect(try await c.tellFactoryRun(id: "f1", text: "hi"))
        #expect(try sent(id) == ("\(runs)/notes", .object(["text": .string("hi")])))
    }

    @Test func answersWithOnlyWhatTheUserGave() async throws {
        let (c, id) = client("{}")
        try await c.answerFactoryRequest(id: "q1", choice: "Approve", answer: nil)
        #expect(try sent(id) == ("POST /api/sidecar/api/factory/requests/q1/answer", .object(["choice": .string("Approve")])))
        try await c.answerFactoryRequest(id: "q1", choice: nil, answer: "blue")
        #expect(try sent(id).1 == .object(["answer": .string("blue")]))
    }

    /// A client whose repo wants a signature or not, or whose repo list can't be read (nil).
    private func approver(signed: Bool?) -> (YarvisClient, String) {
        let (session, id) = StubProtocol.session { request, _ in
            guard request.url?.path.hasSuffix("/api/repos") == true else { return (200, json("{}")) }
            guard let signed else { return (500, json("{}")) }
            return (200, json("""
            [{"id":"r","name":"w","owner":"Acme","repo":"Widget","cloneUrl":"x","defaultBranch":"main",
            "provider":"github","createdAt":"","updatedAt":"","requireSignedApproval":\(signed)}]
            """))
        }
        return (YarvisClient(baseURL: base, token: "t", session: session), id)
    }

    private func posts(_ id: String) -> Int {
        StubProtocol.recorded(id).filter { $0.0.httpMethod == "POST" }.count
    }

    @Test func anApprovalThatNeedsAKeyIsNeverSent() async throws {
        let (signed, signedId) = approver(signed: true)
        #expect(try await signed.answer(request(.approvePr), choice: "Approve", text: nil) == .needsSignature)
        #expect(posts(signedId) == 0)
        // Its other options need no key.
        #expect(try await signed.answer(request(.approvePr), choice: "Fail the run", text: nil) == nil)
        #expect(posts(signedId) == 1)

        let (unknown, unknownId) = approver(signed: nil)
        await #expect(throws: (any Error).self) {
            try await unknown.answer(request(.approvePr), choice: "Approve", text: nil)
        }
        #expect(posts(unknownId) == 0)

        let (open, openId) = approver(signed: false)
        #expect(try await open.answer(request(.approvePr), choice: "Approve", text: "ok") == nil)
        #expect(try sent(openId) == ("POST /api/sidecar/api/factory/requests/q1/answer",
                                     .object(["choice": .string("Approve"), "answer": .string("ok")])))
    }

    @Test func changingTheTimeLimitKeepsAPauseMadeElsewhere() async throws {
        let (c, id) = client(#"{"paused":true,"buildTimeoutMinutes":60}"#)
        let saved = try await c.updateFactoryConfig { $0.buildTimeoutMinutes = 90 }
        // The stub answers with the same config whatever it's sent.
        #expect(saved.paused && saved.buildTimeoutMinutes == 60)
        #expect(StubProtocol.recorded(id).map { $0.0.httpMethod } == ["GET", "PUT"])
        #expect(try sent(id) == ("PUT /api/sidecar/api/factory/config",
                                 .object(["paused": .bool(true), "buildTimeoutMinutes": .number(90)])))
    }
}

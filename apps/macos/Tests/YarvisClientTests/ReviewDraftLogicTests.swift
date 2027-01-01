import Foundation
import Testing
@testable import YarvisClient

private let head = String(repeating: "h", count: 40)
private let sha = String(repeating: "a", count: 40)

private func draft(_ id: String, path: String = "src/a.ts", line: Int = 4, label: String = "Test quality",
                   headSha: String = head, edited: String? = nil, status: String = "open", outcome: String? = nil,
                   stale: Bool = false) -> ReviewDraft {
    ReviewDraft(id: id, source: "verification", label: label, path: path, line: line, headSha: headSha,
                title: "Untested branch", body: "body", editedBody: edited, status: status, outcome: outcome,
                stale: stale)
}

private func client(_ status: Int, _ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func last(_ id: String) throws -> (method: String?, path: String?, body: JSONValue?) {
    let (req, body) = try #require(StubProtocol.recorded(id).last)
    return (req.httpMethod, req.url?.path, bodyJSON(body))
}

private let draftJSON = #"""
{"id":"d1","refKey":"gh:o/r/7","source":"verification","sourceKey":"k","label":"Risk","path":"a.ts","line":4,
 "headSha":"h","title":"t","body":"b","editedBody":"mine","status":"accepted","outcome":"edited","stale":false,
 "postedAt":null,"createdAt":"c","updatedAt":"u"}
"""#

@Suite struct ReviewDraftLogicTests {
    @Test func onlyLiveDraftsAtTheHeadShowOnTheirLine() {
        let shown = inlineDrafts([
            draft("open"), draft("accepted", status: "accepted"), draft("dropped", status: "dropped"),
            draft("posted", status: "posted"), draft("stale", stale: true), draft("old", headSha: "other"),
            draft("elsewhere", path: "src/b.ts"),
        ], path: "src/a.ts", headSha: head)
        #expect(shown.map(\.id) == ["open", "accepted"])
        #expect(inlineDrafts([draft("open")], path: "src/a.ts", headSha: nil).isEmpty)
    }

    @Test func eachLineWithDraftsComesOnceInOrder() {
        #expect(draftLines([draft("a", line: 9), draft("b", line: 2), draft("c", line: 9)]) == [2, 9])
    }

    @Test func aDraftIsAsShownUntilItsPlaceCommitOrTextChanges() {
        let shown = draft("a")
        #expect(draft("a", label: "Risk", status: "accepted").isAsShown(shown))
        for changed in [draft("a", path: "src/b.ts"), draft("a", line: 5), draft("a", headSha: "other"),
                        draft("a", edited: "other text")] {
            #expect(!changed.isAsShown(shown))
        }
    }

    @Test func anOpenEditHoldsThePost() {
        let accepted = [draft("a"), draft("b", line: 1234)]
        #expect(draftPostBlock(accepted, edits: ["b": DraftEdit(refKey: "p", draft: accepted[1])])
            == "Save or cancel the edit on src/a.ts:1234 first.")
        #expect(draftPostBlock(accepted, edits: ["c": DraftEdit(refKey: "p", draft: draft("c"))]) == nil)
    }

    @Test func anEditStartsFromTheTextThatWouldPost() {
        #expect(DraftEdit(refKey: "p", draft: draft("a", edited: "mine")).text == "mine")
    }

    @Test func savingAnEditKeepsWhatWasTypedSince() {
        var edit = DraftEdit(refKey: "p", draft: draft("a"))
        edit.text = "sent"
        let saved = draft("a", edited: "sent")
        #expect(edit.afterSaving("sent", saved: saved) == nil)
        edit.text = "sent and more"
        let rest = edit.afterSaving("sent", saved: saved)
        #expect(rest?.text == "sent and more")
        #expect(rest?.shown == saved)
    }

    @Test func anEditWithNoCardLeftIsHomeless() {
        let ids = ["open", "accepted", "dropped", "posted", "stale", "old", "gone"]
        var edits = Dictionary(uniqueKeysWithValues: ids.map { ($0, DraftEdit(refKey: "p", draft: draft($0))) })
        edits["elsewhere"] = DraftEdit(refKey: "other", draft: draft("elsewhere"))
        let homeless = homelessEdits(edits, drafts: [
            draft("open"), draft("accepted", status: "accepted"), draft("dropped", status: "dropped"),
            draft("posted", status: "posted"), draft("stale", stale: true), draft("old", headSha: "other"),
        ], refKey: "p", headSha: head)
        #expect(homeless.map(\.shown.id) == ["dropped", "gone", "old", "posted", "stale"])
    }

    @Test func aFailedPostSaysWhenTheCommentsMayBeUp() {
        for error in [YarvisError.badResponse, .http(status: 504, error: "gateway timeout", detail: nil)] {
            #expect(draftPostFailure(error).hasPrefix("The comments may have been posted."))
        }
        #expect(draftPostFailure(URLError(.timedOut)).hasPrefix("The comments may have been posted."))
        let refused = YarvisError.http(status: 409, error: "The drafts changed.", detail: nil)
        #expect(draftPostFailure(refused) == refused.localizedDescription)
    }

    @Test func aFindingPostedAsADraftIsKnownByItsKey() {
        func check(_ findings: [VerificationFinding]) -> VerificationCheck { .init(status: "fail", findings: findings) }
        func finding(_ title: String, line: Int? = 3, severity: String = "high") -> VerificationFinding {
            VerificationFinding(title: title, detail: "d", severity: severity, path: "src/a.ts", line: line)
        }
        var folded = finding("Folded")
        folded.folded = true
        var foldedLater = finding("Folded later")
        foldedLater.folded = true
        var foldedGap = finding("Half done", line: 2)
        foldedGap.folded = true
        var foldedConcern = VerificationConcern(title: "Slow", detail: "d", path: "src/a.ts", line: 2)
        foldedConcern.folded = true
        let report = VerificationReport(
            claims: VerificationClaims(
                items: [VerificationClaim(claim: "Clears it", source: "s", status: "missing", evidence: "", path: "src/a.ts", line: 1)],
                gaps: [foldedGap, finding("Half done")]),
            risk: VerificationRisk(level: "low", clientImpact: "", mitigations: [],
                                   concerns: [foldedConcern, VerificationConcern(title: "Slow", detail: "d", path: "src/a.ts", line: 9)]),
            tests: check([finding("No  Test"), finding("no test", line: 8),
                          finding("Low", severity: "low"), finding("Low", line: 9),
                          finding("No line", line: nil), finding("No line", line: 10),
                          folded, finding("Folded", line: 11), foldedLater]))
        let comments = draftComments(report: report, evidence: nil, currentSections: [])
        func posted(_ key: String, status: String = "posted") -> [String] {
            var d = draft("d", headSha: "older", status: status)
            d.sourceKey = key
            let ids = postedAsDraft(comments, drafts: [d])
            return comments.filter { ids.contains($0.id) }.map(\.title)
        }
        var elsewhere = draft("d", status: "posted")
        elsewhere.source = "other"
        elsewhere.sourceKey = "tests:src/a.ts:no test"
        #expect(postedAsDraft(comments, drafts: [elsewhere]).isEmpty)
        // Only the first of two findings sharing a key had a draft.
        #expect(posted("tests:src/a.ts:no test") == ["No  Test"])
        #expect(posted("claim:src/a.ts:clears it") == ["Clears it"])
        #expect(posted("gap:src/a.ts:half done") == ["Half done"])
        #expect(posted("risk:src/a.ts:slow") == ["Slow"])
        #expect(posted("tests:src/b.ts:no test").isEmpty)
        // The low one had the draft, and it isn't offered here.
        #expect(posted("tests:src/a.ts:low").isEmpty)
        // One with no line has no draft, so the next has the key.
        #expect(comments.filter { $0.draftKey == "tests:src/a.ts:no line" }.map(\.id) == ["tests:src/a.ts:10:No line"])
        #expect(comments.filter { $0.draftKey == "tests:src/a.ts:folded" }.map(\.id) == ["tests:src/a.ts:11:Folded"])
        // Posted before it folded, so it still counts.
        #expect(posted("tests:src/a.ts:folded later") == ["Folded later"])
        #expect(posted("tests:src/a.ts:no test", status: "accepted").isEmpty)
    }

    @Test func theBarCountsEveryFileAndListsStaleOnes() {
        let summary = ReviewDraftSummary([
            draft("a"), draft("b", path: "src/b.ts", status: "accepted"), draft("c", status: "dropped"),
            draft("d", headSha: "other"), draft("e", headSha: "other", status: "accepted", stale: true),
            draft("f", status: "dropped", stale: true),
            draft("g", status: "accepted", stale: true), draft("h", stale: true),
        ], headSha: head)
        #expect(summary.open == 1)
        #expect(summary.accepted.map(\.id) == ["b"])
        #expect(summary.stale.map(\.id) == ["e", "g", "h"])
        #expect(!summary.isEmpty)
        #expect(ReviewDraftSummary([draft("c", status: "posted")], headSha: head).isEmpty)
    }

    @Test func theKeyFollowsTheHeadAndTheResults() throws {
        let checklist = try JSONDecoder().decode(VerificationChecklist.self, from: json(#"""
        {"headSha":"h","themes":[],"size":null,"namedTickets":[],"report":null,
         "items":[{"section":"risk","theme":"risk","label":"Risk","description":"d","latest":null,
                   "result":{"id":"r1","status":"succeeded","live":false,"headSha":"h","current":true,"error":null,
                             "costUsd":null,"startedAt":"s","finishedAt":"f"}},
                  {"section":"summary","theme":"understand","label":"Summary","description":"d","latest":null,"result":null}]}
        """#))
        #expect(draftsKey(headSha: "h", checklist: checklist) == "h:r1,")
        #expect(draftsKey(headSha: nil, checklist: nil) == ":")
    }

    @Test func labelsReadAsOnTheWeb() {
        #expect(draftCountLabel(1) == "Draft")
        #expect(draftCountLabel(3) == "3 drafts")
        #expect(draftLabels([draft("a", label: "Risk"), draft("b"), draft("c", label: "Risk")]) == "Risk, Test quality")
        #expect(acceptedDraftNote(draft("a", outcome: "accepted")) == "Accepted. Posts with the review.")
        #expect(acceptedDraftNote(draft("a", outcome: "edited")) == "Accepted, edited. Posts with the review.")
        #expect(postDraftsLabel(2, github: true) == "Post 2 as one review")
        #expect(postDraftsLabel(1, github: false) == "Post 1 comment")
        #expect(postDraftsLabel(2, github: false) == "Post 2 comments")
        #expect(partlyPostedMessage(1, error: "Azure said no") == "1 posted, then: Azure said no")
        #expect(postedDraftsNotice(1) == "Posted 1 comment.")
        #expect(draft("a", edited: "mine").text == "mine")
        #expect(draft("a").text == "body")
    }
}

@Suite struct ReviewDraftRequestTests {
    /// `draft("d1", edited: "mine")` as the server compares it.
    private let shownJSON = JSONValue.object([
        "id": .string("d1"), "path": .string("src/a.ts"), "line": .number(4), "headSha": .string(head),
        "text": .string("mine"),
    ])

    @Test func aRefusalReadsAsTheServersSentence() async throws {
        let (c, _) = client(409, #"{"error":"This draft changed since it was shown."}"#)
        await #expect(throws: YarvisError.http(status: 409, error: "This draft changed since it was shown.", detail: nil)) {
            try await c.answerReviewDraft(workspaceId: "w", prId: "p", draft: draft("d1"), .accept())
        }
    }

    @Test func listsDrafts() async throws {
        let (c, id) = client(200, #"{"headSha":"h","drafts":[\#(draftJSON)]}"#)
        let list = try await c.reviewDrafts(workspaceId: "w", prId: "p")
        #expect(list.headSha == "h")
        #expect(list.drafts.first?.text == "mine")
        #expect(list.drafts.first?.sourceKey == "k")
        #expect(try last(id).path == "/api/sidecar/api/review-workspaces/w/prs/p/drafts")
    }

    @Test func anAcceptCarriesTheDraftShownAndOnlyAnEditedBody() async throws {
        let cases: [(DraftAnswer, JSONValue)] = [
            (.accept(), .object(["action": .string("accept"), "shown": shownJSON])),
            (.accept(body: "new"), .object(["action": .string("accept"), "body": .string("new"), "shown": shownJSON])),
            (.drop, .object(["action": .string("drop")])),
            (.reopen, .object(["action": .string("reopen")])),
        ]
        for (answer, expected) in cases {
            let (c, id) = client(200, draftJSON)
            _ = try await c.answerReviewDraft(workspaceId: "w", prId: "p", draft: draft("d1", edited: "mine"), answer)
            let sent = try last(id)
            #expect(sent.method == "PATCH")
            #expect(sent.path == "/api/sidecar/api/review-workspaces/w/prs/p/drafts/d1")
            #expect(sent.body == expected)
        }
    }

    @Test func postingSendsWhatWasSeenAndLeavesOutABlankSummary() async throws {
        let (c, id) = client(201, #"{"posted":2}"#)
        let result = try await c.postReviewDrafts(workspaceId: "w", prId: "p", shown: [draft("d1", edited: "mine")],
                                                  summary: " \n", seen: SeenCommits(headSha: sha))
        #expect(result == PostedDrafts(posted: 2, error: nil))
        let sent = try last(id)
        #expect(sent.method == "POST")
        #expect(sent.path == "/api/sidecar/api/review-workspaces/w/prs/p/drafts/post")
        #expect(sent.body == .object(["headSha": .string(sha), "shown": .array([shownJSON])]))
        #expect(StubProtocol.recorded(id).last?.0.timeoutInterval == YarvisClient.postDraftsTimeout)
        _ = try await c.postReviewDrafts(workspaceId: "w", prId: "p", shown: [], summary: "Hi", seen: SeenCommits())
        #expect(try last(id).body == .object(["summary": .string("Hi"), "shown": .array([])]))
    }

    @Test func aReportCommentIsPreviewedThenPostedAsShown() async throws {
        let (c, id) = client(200, #"{"available":[{"part":"summary","label":"Summary"}],"body":"text","notice":"moved"}"#)
        let preview = try await c.previewReportComment(workspaceId: "w", prId: "p", parts: ["summary", "claims"])
        #expect(preview.available.map(\.label) == ["Summary"])
        #expect(preview.notice == "moved")
        #expect(preview.postable)
        #expect(StubProtocol.recorded(id).last?.0.url?.query == "parts=summary,claims")
        try await c.postReportComment(workspaceId: "w", prId: "p", parts: ["summary"], shown: preview.body)
        let sent = try last(id)
        #expect(sent.method == "POST")
        #expect(sent.path == "/api/sidecar/api/review-workspaces/w/prs/p/report-comment")
        #expect(sent.body == .object(["parts": .array([.string("summary")]), "shown": .string("text")]))
    }

    @Test func aReportCommentWithAProblemOrNoPartCantPost() {
        #expect(!ReportCommentPreview(available: [], body: "").postable)
        #expect(!ReportCommentPreview(available: [], body: "text", problem: "Too long.").postable)
    }

    @Test func onlyARefusedPostIsSurelyNotUp() {
        #expect(!failedPostMayBeUp(YarvisError.http(status: 409, error: "changed", detail: nil)))
        #expect(!failedPostMayBeUp(YarvisError.unauthorized))
        #expect(failedPostMayBeUp(YarvisError.http(status: 502, error: "timed out", detail: nil)))
        #expect(failedPostMayBeUp(URLError(.timedOut)))
    }

    @Test func aPartialPostSaysHowManyWentUp() async throws {
        let (c, _) = client(502, #"{"posted":1,"error":"Azure said no"}"#)
        let result = try await c.postReviewDrafts(workspaceId: "w", prId: "p", shown: [], summary: "", seen: SeenCommits())
        #expect(result == PostedDrafts(posted: 1, error: "Azure said no"))
        let (broken, _) = client(502, #"{"error":"bad gateway"}"#)
        await #expect(throws: YarvisError.http(status: 502, error: "bad gateway", detail: nil)) {
            try await broken.postReviewDrafts(workspaceId: "w", prId: "p", shown: [], summary: "", seen: SeenCommits())
        }
    }
}

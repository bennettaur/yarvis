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

    @Test func anAcceptCountsOnlyOnTheDraftShown() {
        let shown = draft("a")
        #expect(answeredAsShown(shown, draft("a", status: "accepted"), .accept()))
        for moved in [draft("a", path: "src/b.ts"), draft("a", line: 5), draft("a", headSha: "other")] {
            #expect(!answeredAsShown(shown, moved, .accept()))
            #expect(!answeredAsShown(shown, moved, .accept(body: "mine")))
            #expect(answeredAsShown(shown, moved, .drop))
        }
        let reworded = draft("a", edited: "other text")
        #expect(!answeredAsShown(shown, reworded, .accept()))
        #expect(answeredAsShown(shown, reworded, .accept(body: "other text")))
    }

    @Test func postingNeedsTheSameDraftsAsShown() {
        let shown = [draft("a"), draft("b", line: 9)]
        #expect(postsAsShown(shown, [draft("b", line: 9), draft("a")]))
        #expect(!postsAsShown(shown, [draft("a")]))
        #expect(!postsAsShown(shown, shown + [draft("c")]))
        #expect(!postsAsShown(shown, [draft("a", edited: "new"), draft("b", line: 9)]))
        #expect(!postsAsShown(shown, [draft("a", line: 5), draft("b", line: 9)]))
        #expect(!postsAsShown(shown, [draft("a", path: "src/b.ts"), draft("b", line: 9)]))
        #expect(!postsAsShown(shown, [draft("a", headSha: "other"), draft("b", line: 9)]))
    }

    @Test func anOpenEditOnAnAcceptedDraftIsFound() {
        let accepted = [draft("a"), draft("b")]
        #expect(acceptedDraftBeingEdited(accepted, edits: ["b": "text"])?.id == "b")
        #expect(acceptedDraftBeingEdited(accepted, edits: ["c": "text"]) == nil)
    }

    @Test func draftsAreReadAgainOnANewKeyOrAfterAFailure() {
        #expect(draftsNeedReading(key: "h:", lastKey: nil, failed: false))
        #expect(draftsNeedReading(key: "h:r1", lastKey: "h:", failed: false))
        #expect(draftsNeedReading(key: "h:", lastKey: "h:", failed: true))
        #expect(!draftsNeedReading(key: "h:", lastKey: "h:", failed: false))
    }

    @Test func theBarCountsEveryFileAndListsStaleOnes() {
        let summary = ReviewDraftSummary([
            draft("a"), draft("b", path: "src/b.ts", status: "accepted"), draft("c", status: "dropped"),
            draft("d", headSha: "other"), draft("e", headSha: "other", status: "accepted", stale: true),
            draft("f", status: "dropped", stale: true),
        ], headSha: head)
        #expect(summary.open == 1)
        #expect(summary.accepted.map(\.id) == ["b"])
        #expect(summary.stale.map(\.id) == ["e"])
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
        #expect(draftSourceLabels([draft("a", label: "Risk"), draft("b"), draft("c", label: "Risk")]) == "Risk, Test quality")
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
    @Test func listsDrafts() async throws {
        let (c, id) = client(200, #"{"headSha":"h","drafts":[\#(draftJSON)]}"#)
        let list = try await c.reviewDrafts(workspaceId: "w", prId: "p")
        #expect(list.drafts.first?.text == "mine")
        #expect(try last(id).path == "/api/sidecar/api/review-workspaces/w/prs/p/drafts")
    }

    @Test func answersCarryTheActionAndOnlyAnEditedBody() async throws {
        let cases: [(DraftAnswer, JSONValue)] = [
            (.accept(), .object(["action": .string("accept")])),
            (.accept(body: "new"), .object(["action": .string("accept"), "body": .string("new")])),
            (.drop, .object(["action": .string("drop")])),
            (.reopen, .object(["action": .string("reopen")])),
        ]
        for (answer, expected) in cases {
            let (c, id) = client(200, draftJSON)
            _ = try await c.answerReviewDraft(workspaceId: "w", prId: "p", draftId: "d1", answer)
            let sent = try last(id)
            #expect(sent.method == "PATCH")
            #expect(sent.path == "/api/sidecar/api/review-workspaces/w/prs/p/drafts/d1")
            #expect(sent.body == expected)
        }
    }

    @Test func postingSendsWhatWasSeenAndLeavesOutABlankSummary() async throws {
        let (c, id) = client(201, #"{"posted":2}"#)
        let result = try await c.postReviewDrafts(workspaceId: "w", prId: "p", summary: " \n", seen: SeenCommits(headSha: sha))
        #expect(result == PostedDrafts(posted: 2, error: nil))
        let sent = try last(id)
        #expect(sent.method == "POST")
        #expect(sent.path == "/api/sidecar/api/review-workspaces/w/prs/p/drafts/post")
        #expect(sent.body == .object(["headSha": .string(sha)]))
        _ = try await c.postReviewDrafts(workspaceId: "w", prId: "p", summary: "Hi", seen: SeenCommits())
        #expect(try last(id).body == .object(["summary": .string("Hi")]))
    }

    @Test func aPartialPostSaysHowManyWentUp() async throws {
        let (c, _) = client(502, #"{"posted":1,"error":"Azure said no"}"#)
        let result = try await c.postReviewDrafts(workspaceId: "w", prId: "p", summary: "", seen: SeenCommits())
        #expect(result == PostedDrafts(posted: 1, error: "Azure said no"))
        let (broken, _) = client(502, #"{"error":"bad gateway"}"#)
        await #expect(throws: YarvisError.http(status: 502, error: "bad gateway", detail: nil)) {
            try await broken.postReviewDrafts(workspaceId: "w", prId: "p", summary: "", seen: SeenCommits())
        }
    }
}

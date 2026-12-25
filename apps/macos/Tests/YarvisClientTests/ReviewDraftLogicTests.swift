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

    @Test func anOpenEditOrAnUnseenAcceptHoldsThePost() {
        let accepted = [draft("a"), draft("b", line: 1234)]
        #expect(draftPostBlock(accepted, edits: ["b": "text"], unseen: [])
            == "Save or cancel the edit on src/a.ts:1234 first.")
        #expect(draftPostBlock(accepted, edits: [:], unseen: ["b"])
            == "The draft on src/a.ts:1234 may have changed before it was accepted. Undo it and read it again first.")
        #expect(draftPostBlock(accepted, edits: ["c": "text"], unseen: ["d"]) == nil)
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
    @Test func listsDrafts() async throws {
        let (c, id) = client(200, #"{"headSha":"h","drafts":[\#(draftJSON)]}"#)
        let list = try await c.reviewDrafts(workspaceId: "w", prId: "p")
        #expect(list.headSha == "h")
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
        #expect(StubProtocol.recorded(id).last?.0.timeoutInterval == YarvisClient.postDraftsTimeout)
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

/// A server holding `drafts`, whose answers and posts reply as given.
private func flowClient(list: (Int, [ReviewDraft]) = (200, []), accept: ReviewDraft? = nil,
                        reopen: (Int, ReviewDraft)? = nil, post: (Int, String) = (201, #"{"posted":1}"#)) throws
    -> (YarvisClient, String) {
    let encoder = JSONEncoder()
    let listed = try encoder.encode(ReviewDrafts(headSha: head, drafts: list.1))
    let accepted = try encoder.encode(accept)
    let reopened = try encoder.encode(reopen?.1)
    let (listStatus, reopenStatus) = (list.0, reopen?.0 ?? 500)
    let (session, id) = StubProtocol.session { req, body in
        switch req.httpMethod {
        case "GET": (listStatus, listed)
        case "POST": (post.0, json(post.1))
        default: bodyJSON(body)?["action"] == .string("reopen") ? (reopenStatus, reopened) : (200, accepted)
        }
    }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func methods(_ id: String) -> [String?] { StubProtocol.recorded(id).map { $0.0.httpMethod } }

@Suite struct ReviewDraftFlowTests {
    private let shown = draft("a")

    private func accept(_ client: YarvisClient, _ answer: DraftAnswer = .accept()) async throws -> DraftAnswerOutcome {
        try await client.answerShownDraft(workspaceId: "w", prId: "p", shown: shown, answer)
    }

    private func post(_ client: YarvisClient) async throws -> DraftPostOutcome {
        try await client.postShownDrafts(workspaceId: "w", prId: "p", shown: [draft("a", status: "accepted")],
                                         summary: "", seen: SeenCommits(headSha: sha))
    }

    @Test func anAcceptOnTheDraftShownStands() async throws {
        let saved = draft("a", status: "accepted")
        let (c, id) = try flowClient(accept: saved)
        #expect(try await accept(c) == .saved(saved))
        #expect(methods(id) == ["PATCH"])
    }

    @Test func anAcceptOnAChangedDraftIsReopened() async throws {
        let reopened = draft("a", line: 9)
        let (c, id) = try flowClient(accept: draft("a", line: 9, status: "accepted"), reopen: (200, reopened))
        #expect(try await accept(c) == .reopened(reopened))
        #expect(methods(id) == ["PATCH", "PATCH"])
        #expect(try last(id).body == .object(["action": .string("reopen")]))
    }

    @Test func aFailedReopenSaysTheAcceptStands() async throws {
        let saved = draft("a", line: 9, status: "accepted")
        let (c, _) = try flowClient(accept: saved)
        guard case .undoFailed(let left, _) = try await accept(c) else {
            Issue.record("expected undoFailed")
            return
        }
        #expect(left == saved)
    }

    @Test func theReviewersOwnTextAndADropStandOnARewordedDraft() async throws {
        let edited = draft("a", edited: "mine", status: "accepted", outcome: "edited")
        let (c, id) = try flowClient(accept: edited)
        #expect(try await accept(c, .accept(body: "mine")) == .saved(edited))
        let dropped = draft("a", line: 9, status: "dropped")
        let (d, dropId) = try flowClient(accept: dropped)
        #expect(try await accept(d, .drop) == .saved(dropped))
        #expect(methods(id) == ["PATCH"])
        #expect(methods(dropId) == ["PATCH"])
    }

    @Test func aLostAnswerIsUnconfirmedButARefusalIsNot() async throws {
        // No draft in the answer, so it can't be read.
        let (c, _) = try flowClient(list: (200, [draft("a", status: "accepted")]), post: (201, "oops"))
        guard case .unconfirmed = try await accept(c), case .unconfirmed = try await post(c) else {
            Issue.record("expected unconfirmed")
            return
        }
        await #expect(throws: YarvisError.badResponse) { try await accept(c, .drop) }
        let (gateway, _) = client(504, #"{"error":"gateway timeout"}"#)
        #expect(try await accept(gateway) == .unconfirmed(error: "gateway timeout"))
        let (failing, _) = try flowClient(list: (200, [draft("a", status: "accepted")]), post: (500, #"{"error":"db"}"#))
        #expect(try await post(failing) == .unconfirmed(error: "db"))
        let (refusing, _) = client(409, #"{"error":"draft already posted"}"#)
        await #expect(throws: YarvisError.http(status: 409, error: "draft already posted", detail: nil)) {
            try await accept(refusing)
        }
    }

    @Test func anUnseenAcceptHoldsThePostUntilAnsweredAgain() {
        let d = draft("a", status: "accepted")
        for outcome in [DraftAnswerOutcome.undoFailed(d, error: "x"), .unconfirmed(error: "x")] {
            let unseen = unseenAccepts([], id: "a", after: outcome)
            #expect(draftPostBlock([d], edits: [:], unseen: unseen) != nil)
            for answer in [DraftAnswerOutcome.saved(d), .reopened(d)] {
                #expect(unseenAccepts(unseen, id: "b", after: answer) == ["a"])
                #expect(unseenAccepts(unseen, id: "a", after: answer).isEmpty)
            }
        }
    }

    @Test func postingReadsTheDraftsThenSendsTheCommitsSeen() async throws {
        let (c, id) = try flowClient(list: (200, [draft("a", status: "accepted"), draft("b")]))
        #expect(try await post(c) == .posted(PostedDrafts(posted: 1, error: nil)))
        #expect(methods(id) == ["GET", "POST"])
        #expect(try last(id).body == .object(["headSha": .string(sha)]))
    }

    @Test func nothingPostsWhenTheAcceptedDraftsChanged() async throws {
        for now in [[draft("a", line: 9, status: "accepted")], [draft("a")],
                    [draft("a", status: "accepted"), draft("b", status: "accepted")]] {
            let (c, id) = try flowClient(list: (200, now))
            #expect(try await post(c) == .changed(ReviewDrafts(headSha: head, drafts: now)))
            #expect(methods(id) == ["GET"])
        }
    }

    @Test func nothingPostsWhenTheDraftsCannotBeRead() async throws {
        let (c, id) = try flowClient(list: (500, []))
        guard case .readFailed = try await post(c) else {
            Issue.record("expected readFailed")
            return
        }
        #expect(!methods(id).contains("POST"))
    }

    @Test func aPartialPostKeepsItsError() async throws {
        let (c, _) = try flowClient(list: (200, [draft("a", status: "accepted")]),
                                    post: (502, #"{"posted":1,"error":"Azure said no"}"#))
        #expect(try await post(c) == .posted(PostedDrafts(posted: 1, error: "Azure said no")))
    }
}

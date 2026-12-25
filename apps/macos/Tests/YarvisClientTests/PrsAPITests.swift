import Foundation
import Testing
@testable import YarvisClient

private let prsBase = URL(string: "https://yarvis.test")!
private let gh = PrRef.github(owner: "o", repo: "api", number: 12)
private let az = PrRef.azure(org: "acme", project: "Proj X", repo: "web", prId: 7)

/// Counts calls to the client's sign-out hook.
private final class SignOuts: @unchecked Sendable {
    private let lock = NSLock()
    private var n = 0
    func hit() { lock.withLock { n += 1 } }
    var count: Int { lock.withLock { n } }
}

private func client(_ status: Int = 200, _ body: String = "{}", signOuts: SignOuts = SignOuts()) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: prsBase, token: "tok", session: session, onUnauthorized: { signOuts.hit() }), id)
}

private func last(_ id: String) throws -> (URLRequest, JSONValue?) {
    let (req, body) = try #require(StubProtocol.recorded(id).last)
    return (req, bodyJSON(body))
}

private func path(_ req: URLRequest) -> String {
    String((req.url?.absoluteString ?? "").dropFirst(prsBase.absoluteString.count))
}

private let ghSummaryJSON = #"""
{"number":12,"title":"Add thing","url":"https://github.com/o/api/pull/12","owner":"o","repo":"api",
 "author":"sam","draft":false,"state":"open","createdAt":"2026-11-01T00:00:00Z",
 "updatedAt":"2026-11-02T00:00:00Z","baseRef":"main","headRef":"feat"}
"""#

@Suite struct PrsProbeTests {
    @Test func aWorkingTokenProbesAsWorking() async throws {
        let (c, id) = client(200, #"{"login":"sam"}"#)
        #expect(try await c.githubProbe() == .working)
        #expect(path(try last(id).0) == "/api/sidecar/api/github/viewer")
    }

    @Test func noSavedTokenIsAnAnswerNotAnError() async throws {
        let (c, _) = client(400, #"{"error":"github token not configured","reason":"missing_token"}"#)
        #expect(try await c.githubProbe() == .noToken)
    }

    /// The server sends GitHub rejecting its token as a 502 with the reason.
    /// An older server sent it as a 401, which must not sign this device out.
    @Test func gitHubRefusingTheTokenKeepsItsReasonAndTheDevice() async throws {
        for status in [502, 401] {
            let signOuts = SignOuts()
            let (c, _) = client(status, #"{"error":"Sign in again.","reason":"unauthorized"}"#, signOuts: signOuts)
            #expect(try await c.githubProbe() == .refused("Sign in again."))
            #expect(signOuts.count == 0)
        }
    }

    @Test func aRateLimitOrOutageSaysNothingAboutTheToken() async {
        for (status, reason) in [(429, "rate_limited"), (502, "upstream_error")] {
            let (c, _) = client(status, #"{"error":"x","reason":"\#(reason)"}"#)
            await #expect(throws: YarvisError.self) { try await c.githubProbe() }
        }
    }

    @Test func theServerRefusingThisDeviceStillSignsOut() async {
        let signOuts = SignOuts()
        let (c, _) = client(401, #"{"error":"unauthorized"}"#, signOuts: signOuts)
        await #expect(throws: YarvisError.unauthorized) { try await c.githubProbe() }
        #expect(signOuts.count == 1)
    }

    @Test func azureKeepsTheServersReason() async throws {
        let (c, _) = client(400, #"{"error":"azure devops not configured","reason":"missing_org_url"}"#)
        #expect(try await c.azureProbe() == .unavailable(reason: "missing_org_url"))
        let (unexplained, _) = client(403, "{}")
        #expect(try await unexplained.azureProbe() == .unavailable(reason: "unknown"))
        let (rejected, _) = client(502, #"{"error":"azure devops rejected the token","reason":"unauthorized"}"#)
        #expect(try await rejected.azureProbe() == .unavailable(reason: "unauthorized"))
        let (down, _) = client(502, #"{"error":"x","reason":"upstream_error"}"#)
        await #expect(throws: YarvisError.self) { try await down.azureProbe() }
    }
}

@Suite struct PrsListAPITests {
    @Test func aGitHubSearchEncodesTheQueryAndReadsInlineIdentity() async throws {
        let (c, id) = client(200, "[\(ghSummaryJSON)]")
        let prs = try await c.githubSearch(githubMyPrsQuery)
        #expect(path(try last(id).0) == "/api/sidecar/api/github/search?q=is%3Aopen%20is%3Apr%20author%3A%40me")
        #expect(prs.first?.ref == gh)
        #expect(prs.first?.headRef == "feat")
    }

    @Test func reviewingReadsBothHalves() async throws {
        let (c, _) = client(200, #"""
        {"inProgress":[{"summary":\#(ghSummaryJSON),"merged":false,"myReviewStates":["commented"]}],"complete":[]}
        """#)
        let list = try await c.githubReviewing()
        #expect(list.inProgress.first?.summary.ref == gh)
        #expect(list.inProgress.first?.myReviewStates == [.commented])
        #expect(list.complete.isEmpty)
    }

    @Test func anAzureSearchSendsScopeAndProjectAndUsesCreatedForUpdated() async throws {
        let (c, id) = client(200, #"""
        [{"prId":7,"title":"T","url":"https://dev.azure.com/acme/Proj%20X/_git/web/pullrequest/7","org":"acme",
          "project":"Proj X","repo":"web","author":"kim","draft":true,"status":"active","createdAt":"2026-11-01T00:00:00Z"}]
        """#)
        let prs = try await c.azureSearch(scope: .review, project: "Proj X")
        #expect(path(try last(id).0) == "/api/sidecar/api/azure/search?scope=review&project=Proj%20X")
        #expect(prs.first?.ref == az)
        #expect(prs.first?.updatedAt == "2026-11-01T00:00:00Z")
    }

    @Test func filtersAreCreatedAndDeletedByTheirRoutes() async throws {
        let (c, id) = client(200, #"{"id":"f1","name":"Mine","scope":"mine","project":null,"createdAt":"c"}"#)
        let azure = try await c.createAzureFilter(name: "Mine", scope: .mine, project: nil)
        #expect(azure == AzureFilter(id: "f1", name: "Mine", scope: .mine, project: nil, createdAt: "c"))
        let (gh, ghId) = client(200, #"{"id":"f2","name":"Bugs","query":"is:pr label:bug","createdAt":"c"}"#)
        let github = try await gh.createGithubFilter(name: "Bugs", query: "is:pr label:bug")
        #expect(github.id == "f2")
        #expect(github.query == "is:pr label:bug")
        let (ghReq, ghBody) = try last(ghId)
        #expect(path(ghReq) == "/api/sidecar/api/github/filters")
        #expect(ghBody == .object(["name": .string("Bugs"), "query": .string("is:pr label:bug")]))
        let (req, body) = try last(id)
        #expect(path(req) == "/api/sidecar/api/azure/filters")
        #expect(body == .object(["name": .string("Mine"), "scope": .string("mine"), "project": .null]))
        try await c.deleteGithubFilter(id: "f/1")
        #expect(try last(id).0.httpMethod == "DELETE")
        #expect(path(try last(id).0) == "/api/sidecar/api/github/filters/f%2F1")
    }

    @Test func starsMapToRefsAndAzureSegmentsAreEncoded() async throws {
        let (c, id) = client(200, #"[{"org":"acme","project":"Proj X","repo":"web","prId":7,"title":null,"url":null}]"#)
        #expect(try await c.prStars(.azure).first?.ref == az)
        try await c.removePrStar(az)
        #expect(path(try last(id).0) == "/api/sidecar/api/azure/stars/acme/Proj%20X/web/7")
        try await c.addPrStar(gh, title: "T", url: nil)
        let (req, body) = try last(id)
        #expect(path(req) == "/api/sidecar/api/github/stars")
        #expect(body == .object(["owner": .string("o"), "repo": .string("api"), "number": .number(12),
                                 "title": .string("T"), "url": .null]))
    }
}

@Suite struct PrsFilesAPITests {
    @Test func gitHubFilesComeAsASetWithTheirHead() async throws {
        let (c, id) = client(200, #"""
        {"headSha":"abc","files":[{"filename":"a.ts","status":"modified","additions":1,"deletions":0,"patch":"@@"}],
         "incomplete":true}
        """#)
        let set = try await c.prFiles(gh)
        #expect(path(try last(id).0) == "/api/sidecar/api/github/pr/o/api/12/files")
        #expect(set.headSha == "abc")
        #expect(set.incomplete)
        // GitHub's list already carries the patch, so a diff asks nothing.
        let before = StubProtocol.recorded(id).count
        #expect(try await c.prFileDiff(gh, file: set.files[0], sha: set.headSha) == set.files[0])
        #expect(StubProtocol.recorded(id).count == before)
    }

    @Test func azureFilesNameTheirHeadAndEachPatchIsAskedForAtIt() async throws {
        let file = #"{"filename":"src/a b.ts","status":"edit","additions":0,"deletions":0,"patch":null}"#
        let (c, id) = client(200, #"{"headSha":"abc","files":[\#(file)],"incomplete":true}"#)
        let set = try await c.prFiles(az)
        #expect(set.headSha == "abc")
        #expect(set.incomplete)
        #expect(path(try last(id).0) == "/api/sidecar/api/azure/pr/Proj%20X/web/7/files?withHead=true")
        _ = try? await c.prFileDiff(az, file: set.files[0], sha: set.headSha)
        #expect(path(try last(id).0) == "/api/sidecar/api/azure/pr/Proj%20X/web/7/file?path=src%2Fa%20b%2Ets&ref=abc")

        // A server that doesn't know `withHead` yet.
        let (older, _) = client(200, "[\(file)]")
        let bare = try await older.prFiles(az)
        #expect(bare.headSha == nil)
        #expect(bare.outdatedServer == true)
        #expect(set.outdatedServer == nil)
        #expect(bare.files == set.files)
    }

    @Test func aFileIsReadWholeAtACommit() async throws {
        let (c, id) = client(200, #"{"content":"a\nb\n"}"#)
        #expect(try await c.prFileContent(gh, path: "src/a b.ts", sha: "abc") == "a\nb\n")
        #expect(path(try last(id).0) == "/api/sidecar/api/github/pr/o/api/12/content?path=src%2Fa%20b%2Ets&ref=abc")
        _ = try await c.prFileContent(az, path: "x.ts", sha: "def")
        #expect(path(try last(id).0) == "/api/sidecar/api/azure/pr/Proj%20X/web/7/content?path=x%2Ets&ref=def")
    }

    @Test func theReviewMarkNamesTheHeadOnScreen() async throws {
        let (c, id) = client(200, #"""
        {"mark":{"headSha":"h","baseSha":null,"mergeBaseSha":null,"source":"provider","createdAt":"c"},
         "headSha":"n","since":{"exists":true,"commits":2,"rewritten":false}}
        """#)
        let answer = try await c.providerReviewMark(gh, head: "n")
        #expect(path(try last(id).0)
            == "/api/sidecar/api/pr/review-mark?provider=github&owner=o&repo=api&number=12&head=n")
        #expect(answer.since?.commits == 2)
    }

    @Test func aCheckLogNamesTheRunAndReadsTheFirstEntry() async throws {
        let (c, id) = client(200, #"""
        {"logs":[{"checkRunId":7,"name":"test","url":null,"step":"Run tests","log":"FAILED",
                  "truncated":true,"unavailable":null}],"omitted":0}
        """#)
        let log = try await c.checkLog(gh, checkRunId: 7)
        #expect(path(try last(id).0)
            == "/api/sidecar/api/pr/check-log?provider=github&owner=o&repo=api&number=12&checkRunId=7")
        #expect(log.step == "Run tests")
        #expect(log.log == "FAILED")
        #expect(log.truncated)
    }

    @Test func aViewIsLoggedWithItsRef() async throws {
        let (c, id) = client()
        let pr = PrSummary(ref: gh, title: "T", url: "https://github.com/o/api/pull/12", author: "sam", draft: false,
                           state: "open", createdAt: "", updatedAt: "")
        try await c.recordPrViewed(pr)
        let (req, body) = try last(id)
        #expect(path(req) == "/api/sidecar/api/events")
        #expect(body == .object(["type": .string("pr.viewed"), "source": .string("github"), "payload": .object([
            "ref": gh.json, "title": .string("T"), "url": .string("https://github.com/o/api/pull/12"),
        ])]))
    }
}

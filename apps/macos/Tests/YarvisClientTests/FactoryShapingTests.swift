import Foundation
import Testing
@testable import YarvisClient

@Suite struct HiddenTextTests {
    @Test func ordinaryMarkdownHidesNothing() {
        #expect(hiddenParts("# Refunds\n\nSee [the ticket](https://a.test/1) and [a.test/x](https://a.test/x). Done ✔️") == [])
    }

    @Test func namesCommentsCollapsedSectionsAndInvisibleCharacters() {
        #expect(hiddenParts("a\u{200B}b\u{202E} <!-- psst --> <details>x</details>") == [
            "2 invisible or direction-changing character(s)", "1 HTML comment(s)", "1 collapsed section(s)",
        ])
        // The joiner makes one `Character` with the bracket before it.
        #expect(hiddenParts("<\u{200D}!-- a") == ["1 invisible or direction-changing character(s)"])
        #expect(hiddenParts("<!--\u{0301} a -->") == ["1 HTML comment(s)"])
    }

    @Test func aLoginInFrontOfTheHostDoesNotFoolIt() {
        #expect(hiddenParts("[bank.test](https://bank.test:x@evil.test/)").count == 1)
        // A browser reads the backslash as a slash, so this opens evil.test.
        #expect(hiddenParts(#"[bank.test](https://evil.test\@bank.test/)"#).count == 1)
    }

    @Test func namesALinkWhoseTextClaimsAnotherHost() {
        #expect(hiddenParts("[https://bank.test/login](https://evil.test/login)")
            == [#"a link that reads "https://bank.test/login" but goes to https://evil.test/login"#])
    }

    @Test func writesOutCharactersHiddenInTheLinkItNames() {
        #expect(hiddenParts("[bank.test/\u{202E}a](https://evil.test/\u{202E}b)").last
            == #"a link that reads "bank.test/⟦U+202E⟧a" but goes to https://evil.test/⟦U+202E⟧b"#)
    }

    @Test func writesInvisibleCharactersOut() {
        #expect(showInvisible("a\u{200B}b\u{E0041}") == "a⟦U+200B⟧b⟦U+E0041⟧")
        #expect(showInvisible("one\r\n\ttwo ✔️") == "one\r\n\ttwo ✔️")
    }
}

private let planJSON = #"""
{"hash":"h1","doc":"# Refunds","title":"Refunds","problem":null,
"repos":[
{"cloneUrl":"git@github.com:acme/api.git","criteria":["one"," ","two"],"buildAndTest":"b","tooling":"t","registered":"acme/api"},
{"cloneUrl":"git@github.com:acme/new.git","criteria":["three"],"buildAndTest":"make","tooling":"","registered":null}],
"lines":[{"id":"api","name":"API","repos":["acme/api"]},{"id":"any","name":"Built in","repos":null}]}
"""#

@Suite struct PlanDraftTests {
    private func draft() throws -> PlanDraft {
        PlanDraft(try JSONDecoder().decode(PlanReview.self, from: json(planJSON)))
    }

    @Test func offersOnlyLinesThatBuildInEveryRepo() throws {
        var d = try draft()
        #expect(d.lines.map(\.id) == ["any"] && d.lineId == "api" && d.effectiveLineId == "any")
        d.repos.removeLast()
        #expect(d.lines.map(\.id) == ["api", "any"] && d.effectiveLineId == "api")
    }

    @Test func sendsWhatThePageShowed() async throws {
        let (session, id) = StubProtocol.session { _, _ in (200, json("{}")) }
        let c = YarvisClient(baseURL: base, token: "t", session: session)
        var d = try draft()
        d.repos[0].criteria += "\n\n three "
        try await c.acceptShapingPlan(id: "s1", d)
        let (request, body) = try #require(StubProtocol.recorded(id).first)
        #expect(request.url?.path == "/api/sidecar/api/factory/shaping/s1/accept")
        #expect(bodyJSON(body) == .object([
            "hash": .string("h1"), "title": .string("Refunds"), "lineId": .string("any"),
            "repos": .array([
                .object(["cloneUrl": .string("git@github.com:acme/api.git"),
                         "criteria": .array([.string("one"), .string("two"), .string(" three ")]),
                         "buildAndTest": .string(""), "tooling": .string("")]),
                .object(["cloneUrl": .string("git@github.com:acme/new.git"), "criteria": .array([.string("three")]),
                         "buildAndTest": .string("make"), "tooling": .string("")]),
            ]),
        ]))
    }

    @Test func sendsTheUsersEditsAndTheLinePicked() throws {
        var d = try draft()
        d.title = "Mine"
        d.repos[1].cloneUrl = "git@github.com:acme/other.git"
        d.repos[1].buildAndTest = "bun test"
        d.repos[1].tooling = "bun"
        guard case .object(let body)? = d.body, case .array(let repos)? = body["repos"] else {
            Issue.record("nothing sent")
            return
        }
        #expect(body["title"] == .string("Mine"))
        #expect(repos.last == .object([
            "cloneUrl": .string("git@github.com:acme/other.git"), "criteria": .array([.string("three")]),
            "buildAndTest": .string("bun test"), "tooling": .string("bun"),
        ]))
        d.drop(d.repos[1])
        d.lineId = "any"
        guard case .object(let picked)? = d.body else { Issue.record("nothing sent"); return }
        #expect(picked["lineId"] == .string("any"))
    }

    @Test func aCriterionIsALineTheEditorDraws() throws {
        var d = try draft()
        d.repos.removeLast()
        d.repos[0].criteria = "one\r\ntwo\rthree\n\nfour\u{2028}five"
        guard case .object(let body)? = d.body, case .array(let repos)? = body["repos"],
              case .object(let repo)? = repos.first else { Issue.record("no repo sent"); return }
        #expect(repo["criteria"] == .array(["one", "two", "three", "four", "five"].map(JSONValue.string)))
    }

    @Test func anEditCannotBringBackADroppedRepo() throws {
        var d = try draft()
        var (api, new) = (d.repos[0], d.repos[1])
        d.drop(new)
        new.criteria = "late"
        d.update(new)
        #expect(d.repos == [api])
        api.criteria = "changed"
        d.update(api)
        #expect(d.repos == [api])
    }

    @Test func acceptWaitsAgainWhenWhatItStartsOrSitsUnderChanges() throws {
        let d = try draft()
        let shown = PlanShown(d, above: [nil])
        var typed = d
        typed.title = "Other"
        typed.repos[0].criteria = "typed"
        #expect(PlanShown(typed, above: [nil]) == shown)
        var review = d.review
        review.hash = "h2"
        var dropped = d
        dropped.drop(d.repos[1])
        #expect(PlanShown(PlanDraft(review), above: [nil]) != shown)
        #expect(PlanShown(dropped, above: [nil]) != shown)
        #expect(PlanShown(d, above: ["acme/api: queued"]) != shown)
        var kept = dropped
        kept.lineId = "any"
        #expect(PlanShown(kept, above: [nil]) != PlanShown(dropped, above: [nil]))
    }

    @Test func anyChangeByTheUserCountsAsAnEdit() throws {
        let loaded = try draft()
        #expect(!loaded.isEdited)
        var titled = loaded, dropped = loaded, typed = loaded
        titled.title += "!"
        dropped.repos.removeLast()
        typed.repos[0].criteria += "\nmore"
        #expect(titled.isEdited && dropped.isEdited && typed.isEdited)
    }

    @Test func nothingToAcceptWithoutADocOrARepo() throws {
        var d = try draft()
        d.repos = []
        #expect(!d.canAccept && d.body == nil)
        var review = try draft().review
        review.hash = nil
        #expect(!PlanDraft(review).canAccept)
    }
}

@Suite struct ShapingRequestTests {
    private func client(_ body: String) -> (YarvisClient, String) {
        let (session, id) = StubProtocol.session { _, _ in (200, json(body)) }
        return (YarvisClient(baseURL: base, token: "t", session: session), id)
    }

    private func sent(_ id: String) throws -> (String, JSONValue?) {
        let (r, body) = try #require(StubProtocol.recorded(id).last)
        return ("\(r.httpMethod ?? "") \(r.url?.path ?? "")", bodyJSON(body))
    }

    private let path = "/api/sidecar/api/factory/shaping"
    private let runJSON = #"""
    {"id":"s1","kind":"feature","title":"T","pitch":"P","status":"active","workspaceId":null,"workspaceStatus":null,
    "workspaceError":null,"createdAt":"2026-12-13T10:00:00Z","finishedAt":null}
    """#

    @Test func startsARun() async throws {
        let (c, id) = client(#"{"run":\#(runJSON)}"#)
        var form = ShapingForm()
        form.kind = .feature
        form.title = " T "
        form.pitch = "P\n"
        let run = try await c.startShapingRun(form)
        #expect(run.id == "s1" && run.isActive && run.workspaceId == nil)
        #expect(try sent(id) == ("POST \(path)", .object(["kind": .string("feature"), "title": .string("T"),
                                                          "pitch": .string("P")])))
    }

    @Test func listsRuns() async throws {
        let (c, id) = client(#"{"runs":[\#(runJSON)]}"#)
        #expect(try await c.shapingRuns().map(\.id) == ["s1"])
        #expect(try sent(id).0 == "GET \(path)")
    }

    @Test func loadsThePlan() async throws {
        let (c, id) = client(planJSON)
        #expect(try await c.shapingPlan(id: "s1").hash == "h1")
        #expect(try sent(id).0 == "GET \(path)/s1/plan")
    }

    @Test func loadsARunsPage() async throws {
        let (c, id) = client(#"""
        {"run":\#(runJSON),"doc":{"content":"# T","hash":"h1","problem":null},
        "builds":[{"id":"f1","repo":"acme/api","status":"building"},{"id":"f1","repo":"acme/web","status":"queued"}]}
        """#)
        let detail = try await c.shapingRun(id: "s1")
        #expect(detail.doc == ShapingDoc(content: "# T", hash: "h1"))
        // One run builds both repos, so its id alone doesn't tell them apart.
        #expect(detail.builds.map(\.runId) == ["f1", "f1"] && Set(detail.builds.map(\.id)).count == 2)
        #expect(try sent(id).0 == "GET \(path)/s1")
    }

    @Test func savesTheDocUnderTheVersionEdited() async throws {
        let (c, id) = client(#"{"hash":"h2"}"#)
        var edit = try #require(ShapingDocEdit(ShapingDoc(content: "old", hash: "h1")))
        edit.text = "new"
        try await c.saveShapingDoc(id: "s1", edit)
        #expect(try sent(id) == ("PUT \(path)/s1/doc", .object(["content": .string("new"), "hash": .string("h1")])))
    }

    @Test func finishesARun() async throws {
        let (c, id) = client(#"{"ok":true}"#)
        try await c.finishShapingRun(id: "s1")
        #expect(try sent(id).0 == "POST \(path)/s1/finish")
    }
}

@Suite struct ShapingFormTests {
    @Test func startsOnlyWithATitleAndAPitch() {
        var form = ShapingForm()
        form.title = "T"
        form.pitch = " \n"
        #expect(!form.isReady)
        form.pitch = "P"
        #expect(form.isReady)
        form.title = " "
        #expect(!form.isReady)
        form.kind = .feature
        form.clear()
        #expect(form.title.isEmpty && form.pitch.isEmpty && form.kind == .feature)
    }

    @Test func countsLengthAsTheServerDoes() {
        var form = ShapingForm()
        // Two scalars each.
        form.title = String(repeating: "e\u{301}", count: 150)
        form.pitch = String(repeating: "e\u{301}", count: 15_000)
        #expect(form.title.unicodeScalars.count == 200 && form.pitch.unicodeScalars.count == 20_000)
    }
}

@Suite struct ShapingRunTests {
    private func run(_ status: String, workspace: String?) -> ShapingRun {
        ShapingRun(id: "s", title: "T", pitch: "P", status: status, workspaceStatus: workspace, createdAt: "")
    }

    @Test func saysWhyThereIsNoSession() {
        #expect(run("active", workspace: "active").noSessionText == "No session is running. Open the workspace to start one.")
        #expect(run("active", workspace: "creating").noSessionText == "Starting the session…")
        #expect(run("active", workspace: nil).noSessionText == "The session isn't running.")
    }

    @Test func aFailedRemovalCanBeFinishedAgain() {
        var r = run("active", workspace: "archiving")
        #expect(r.isFinishing)
        r.workspaceError = "busy"
        #expect(r.isEnding && !r.isFinishing)
    }

    @Test func anEditGoesStaleWhenTheSessionWrites() throws {
        let doc = ShapingDoc(content: "a", hash: "1")
        let edit = try #require(ShapingDocEdit(doc))
        #expect(!edit.isStale(doc) && edit.isStale(ShapingDoc(content: "b", hash: "2")))
        #expect(!edit.isStale(ShapingDoc()))
        // A finished run's doc has no hash and can't be edited.
        #expect(ShapingDocEdit(ShapingDoc(content: "a")) == nil)
        #expect(ShapingDoc().emptyText(run("done", workspace: nil)) == "The run finished without a requirements doc.")
        #expect(ShapingDoc().emptyText(run("active", workspace: nil)) == "The session writes the requirements here as you talk.")
        #expect(ShapingDoc(problem: "too big").emptyText(run("active", workspace: nil)) == "too big")
    }

    @Test func aBuildReadsItsRunsId() throws {
        let build = try JSONDecoder().decode(PlanBuild.self, from: json(#"{"id":"f1","repo":"acme/api","status":"pr_open"}"#))
        #expect(build.runId == "f1" && build.label == "acme/api: pr open")
    }
}

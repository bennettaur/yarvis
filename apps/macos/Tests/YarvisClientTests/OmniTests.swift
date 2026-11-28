import Foundation
import Testing
@testable import YarvisClient

private func patch(_ s: String) -> JSONValue { parseOmniPatchLine(s)! }

private func spec(_ s: String) -> JSONValue {
    try! JSONDecoder().decode(JSONValue.self, from: Data(s.utf8))
}

@Suite struct OmniPatchTests {
    @Test func addBuildsALayoutFromNothing() throws {
        var s = JSONValue.emptyOmniSpec
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/root","value":"main"}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/elements/main","value":{"type":"Row","props":{},"children":["t"]}}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/elements/t","value":{"type":"Tasks","props":{"height":300},"children":[]}}"#))
        #expect(s.isOmniSpecWithContent)
        #expect(s.omniRoot == "main")
        #expect(s.omniElement("main") == OmniElement(type: "Row", children: ["t"]))
        #expect(s.omniElement("t")?.fixedHeight == 300)
    }

    @Test func addMakesMissingParentsArraysOrObjectsByTheNextSegment() throws {
        var s = JSONValue.object([:])
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/state/items/0","value":"a"}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/state/user/name","value":"b"}"#))
        #expect(s == spec(#"{"state":{"items":["a"],"user":{"name":"b"}}}"#))
    }

    @Test func addSplicesIntoArraysAndReplaceOverwrites() throws {
        var s = spec(#"{"elements":{"r":{"children":["a","c"]}}}"#)
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/elements/r/children/1","value":"b"}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/elements/r/children/-","value":"d"}"#))
        #expect(s.value(at: "/elements/r/children") == spec(#"["a","b","c","d"]"#))
        try s.applyOmniPatch(patch(#"{"op":"replace","path":"/elements/r/children/0","value":"z"}"#))
        #expect(s.value(at: "/elements/r/children") == spec(#"["z","b","c","d"]"#))
    }

    @Test func removeMoveAndCopy() throws {
        var s = spec(#"{"elements":{"a":{"type":"Text"},"b":{"type":"Divider"}},"list":[1,2,3]}"#)
        try s.applyOmniPatch(patch(#"{"op":"remove","path":"/elements/b"}"#))
        try s.applyOmniPatch(patch(#"{"op":"remove","path":"/list/1"}"#))
        try s.applyOmniPatch(patch(#"{"op":"remove","path":"/nothing/here"}"#))
        try s.applyOmniPatch(patch(#"{"op":"copy","from":"/elements/a","path":"/elements/c"}"#))
        try s.applyOmniPatch(patch(#"{"op":"move","from":"/elements/a","path":"/elements/d"}"#))
        #expect(s == spec(#"{"elements":{"c":{"type":"Text"},"d":{"type":"Text"}},"list":[1,3]}"#))
    }

    @Test func escapedPointerSegments() throws {
        var s = JSONValue.object([:])
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/a~1b/c~0d","value":true}"#))
        #expect(s == spec(#"{"a/b":{"c~d":true}}"#))
    }

    @Test func aValueInTheWayIsReplacedButATestThatDoesntMatchFails() throws {
        var s = spec(#"{"root":"main"}"#)
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/root/x","value":1}"#))
        #expect(s == spec(#"{"root":{"x":1}}"#))
        var scalar = JSONValue.string("main")
        #expect(throws: OmniPatchError.notAContainer("/x")) {
            try scalar.applyOmniPatch(patch(#"{"op":"add","path":"/x","value":1}"#))
        }
        #expect(throws: OmniPatchError.testFailed("/root")) {
            try s.applyOmniPatch(patch(#"{"op":"test","path":"/root","value":"other"}"#))
        }
    }

    @Test func onlyObjectsWithAnOpAndAPathArePatchLines() {
        #expect(parseOmniPatchLine(#"  {"op":"remove","path":"/a"}  "#) != nil)
        #expect(parseOmniPatchLine(#"{"op":"","path":"/a"}"#) == nil)
        #expect(parseOmniPatchLine(#"{"path":"/a"}"#) == nil)
        #expect(parseOmniPatchLine(#"{"op":"add"}"#) == nil)
        #expect(parseOmniPatchLine("{not json") == nil)
        #expect(parseOmniPatchLine("Here's your layout.") == nil)
    }
}

@Suite struct OmniStreamParserTests {
    @Test func splitsProseFromFencedAndBarePatchesAcrossChunks() {
        var parser = OmniStreamParser()
        var pieces: [OmniStreamParser.Piece] = []
        for chunk in ["Here is a ", "layout.\n```spec\n{\"op\":\"add\",\"path\":\"/root\",", "\"value\":\"m\"}\n",
                      "not a patch\n```\n", "Done.\r\n", "{\"op\":\"remove\",\"path\":\"/x\"}"] {
            pieces += parser.push(chunk)
        }
        pieces += parser.flush()
        #expect(pieces == [
            .text("Here is a layout."),
            .patch(patch(#"{"op":"add","path":"/root","value":"m"}"#)),
            .text("Done.\r"),
            .patch(patch(#"{"op":"remove","path":"/x"}"#)),
        ])
    }

    @Test func blankLinesAreDropped() {
        var parser = OmniStreamParser()
        let pushed = parser.push("one\n\n   \ntwo\n")
        #expect(pushed == [.text("one"), .text("two")])
        let rest = parser.flush()
        #expect(rest.isEmpty)
    }
}

@Suite struct OmniPromptTests {
    @Test func aFirstRequestAsksForRootFirst() {
        let prompt = omniUserPrompt("my tasks", currentSpec: nil)
        #expect(prompt.hasPrefix("my tasks\n\nRemember: Output /root first,"))
        #expect(omniUserPrompt("x", currentSpec: .emptyOmniSpec) == omniUserPrompt("x", currentSpec: nil))
    }

    @Test func aFollowUpCarriesTheLayoutLikeJSONStringify() {
        let current = spec(#"{"root":"m","elements":{"m":{"type":"Grid","props":{"columns":2,"gap":4.5},"children":[]}}}"#)
        #expect(omniUserPrompt("add chat", currentSpec: current) == """
            CURRENT UI STATE (already loaded, DO NOT recreate existing elements):
            ```
            {
              "elements": {
                "m": {
                  "children": [],
                  "props": {
                    "columns": 2,
                    "gap": 4.5
                  },
                  "type": "Grid"
                }
              },
              "root": "m"
            }
            ```

            USER REQUEST: add chat

            Output ONLY the JSON Patch lines needed for the change.
            """)
    }

    @Test func stringsAreEscapedAsJavaScriptDoes() {
        #expect(JSONValue.string("a\"b\\c\nd\u{01}/é").jsonStringified(indent: 2) == #""a\"b\\c\nd\u0001/é""#)
    }

    @Test func historyIsCappedAndTheNewTurnGoesLast() {
        let history = (0..<20).map { OmniMessage(role: $0 % 2 == 0 ? "user" : "assistant", content: "\($0)") }
        let messages = omniRequestMessages(history: history, prompt: "next", currentSpec: nil)
        #expect(messages.count == omniMaxHistoryMessages + 1)
        #expect(messages.first?.content == "8")
        #expect(messages.last?.role == "user")
        #expect(messages.last?.content.hasPrefix("next") == true)
    }
}

@Suite struct OmniBuildTests {
    @Test func aBuildPatchesTheCurrentLayoutAndKeepsTheProse() {
        let current = spec(#"{"root":"m","elements":{"m":{"type":"Row","props":{},"children":["a"]},"a":{"type":"Tasks","props":{},"children":[]}}}"#)
        var build = OmniBuild(current: current)
        let proseChanged = build.handle(OmniEvent(type: "delta", text: "Adding a chat.\n"))
        #expect(!proseChanged)
        let patchChanged = build.handle(OmniEvent(
            type: "delta", text: #"{"op":"add","path":"/elements/c","value":{"type":"Chat","props":{},"children":[]}}"# + "\n"))
        #expect(patchChanged)
        // The last line has no break, so it only applies once the stream ends.
        build.handle(OmniEvent(type: "delta", text: #"{"op":"add","path":"/elements/m/children/-","value":"c"}"#))
        let flushChanged = build.finish()
        #expect(flushChanged)
        #expect(build.spec.omniElement("m")?.children == ["a", "c"])
        #expect(build.reply == "Adding a chat.")
        #expect(build.error == nil)
        #expect(build.appliedCount == 2)
    }

    @Test func aPatchThatCantApplyIsSkipped() {
        var build = OmniBuild(current: nil)
        build.handle(OmniEvent(type: "delta", text: #"{"op":"add","path":"/root","value":"m"}"# + "\n"))
        build.handle(OmniEvent(type: "delta", text: #"{"op":"test","path":"/root","value":"other"}"# + "\n"))
        build.finish()
        #expect(build.appliedCount == 1)
        #expect(build.spec.omniRoot == "m")
    }

    @Test func nothingUsableSaysSo() {
        var build = OmniBuild(current: nil)
        build.handle(OmniEvent(type: "delta", text: "\n\n"))
        build.finish()
        #expect(build.error == OmniBuild.noOutputMessage)
    }

    @Test func anErrorEventOrAThrownStreamIsTheError() {
        var build = OmniBuild(current: nil)
        build.handle(OmniEvent(type: "error", message: "rate limited"))
        build.finish()
        #expect(build.error == "rate limited")
        var bare = OmniBuild(current: nil)
        bare.handle(OmniEvent(type: "error"))
        #expect(bare.error == "generation error")
        var thrown = OmniBuild(current: nil)
        thrown.finish(thrown: YarvisError.badResponse)
        #expect(thrown.error == YarvisError.badResponse.localizedDescription)
    }
}

@Suite struct OmniWidgetTextTests {
    @Test func titlesFallBackToTheWebDefaults() {
        #expect(omniWidgetTitle(OmniElement(type: "PullRequests")) == "Pull Requests")
        #expect(omniWidgetTitle(OmniElement(type: "PrChecks", props: ["number": .number(351)])) == "Checks #351")
        #expect(omniWidgetTitle(OmniElement(type: "Chat", props: ["title": .string("Ask")])) == "Ask")
        #expect(omniWidgetTitle(OmniElement(type: "Row")) == nil)
        #expect(omniWidgetBadge(OmniElement(type: "Terminal")) == nil)
        #expect(omniWidgetBadge(OmniElement(type: "Tasks")) == "Tasks")
    }

    @Test func workspaceRepoPrLines() throws {
        func repo(_ pr: String?, prs: Int = 1, polled: Bool = true) throws -> WorkspaceRepoDetail {
            let prJSON = pr ?? "null"
            let list = Array(repeating: prJSON, count: pr == nil ? 0 : prs).joined(separator: ",")
            return try JSONDecoder().decode(WorkspaceRepoDetail.self, from: Data("""
                {"id":"r","workspaceId":"w","repoId":"x","status":"ready","branch":"b","worktreePath":"/w",
                 "repo":{"id":"x","name":"yarvis","owner":"o","repo":"yarvis","cloneUrl":"u"},"pr":\(prJSON),"prs":[\(list)],
                 "prsPolledAt":\(polled ? "\"2026-11-27T00:00:00Z\"" : "null")}
                """.utf8))
        }
        #expect(omniWorkspaceRepoPrSummary(try repo(nil)) == "no PR")
        #expect(omniWorkspaceRepoPrSummary(try repo(nil, polled: false)) == "not polled")
        #expect(omniWorkspaceRepoPrSummary(try repo(#"{"prNumber":7,"lastPolledAt":null}"#, prs: 3))
            == "#7 · not polled yet · +2 more")
        #expect(omniWorkspaceRepoPrSummary(try repo(#"{"prNumber":7,"prState":"merged","checkRollup":"failure","lastPolledAt":"t"}"#))
            == "#7 · merged · ✗ checks failing")
    }
}

@Suite struct OmniAPITests {
    @Test func generateSendsTheTurnAndStreamsEvents() async throws {
        let sse = "data: {\"type\":\"delta\",\"text\":\"Hi\"}\n\ndata: {\"type\":\"done\"}\n\n"
        let (session, id) = StubProtocol.session { _, _ in (200, json(sse)) }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        var events: [OmniEvent] = []
        for try await e in try client.generateOmni(messages: [OmniMessage(role: "user", content: "x")],
                                                   provider: "p", model: "m") {
            events.append(e)
        }
        #expect(events.map(\.type) == ["delta", "done"])
        #expect(events.first?.text == "Hi")
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.httpMethod == "POST")
        #expect(req.url?.path == "/api/sidecar/api/omni/generate")
        // Only these three keys: the sidecar's schema is strict and builds the system prompt itself.
        #expect(bodyJSON(body) == .object([
            "messages": .array([.object(["role": .string("user"), "content": .string("x")])]),
            "provider": .string("p"), "model": .string("m"),
        ]))
    }

    @Test func layoutsListSaveLoadAndDelete() async throws {
        let (session, id) = StubProtocol.session { req, _ in
            switch (req.httpMethod, req.url?.path) {
            case ("GET", "/api/sidecar/api/omni/layouts"):
                return (200, json(#"[{"id":"l1","name":"Desk","createdAt":"a","updatedAt":"b"}]"#))
            case ("POST", "/api/sidecar/api/omni/layouts"):
                return (201, json(#"{"id":"l2","name":"Review","spec":{"root":"m","elements":{}},"createdAt":"a","updatedAt":"b"}"#))
            case ("GET", "/api/sidecar/api/omni/layouts/l1"):
                return (200, json(#"{"id":"l1","name":"Desk","spec":{"root":"m","elements":{"m":{"type":"Tasks"}}}}"#))
            case ("DELETE", "/api/sidecar/api/omni/layouts/l1"):
                return (200, json(#"{"ok":true}"#))
            default:
                return (404, json("{}"))
            }
        }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        #expect(try await client.omniLayouts().map(\.name) == ["Desk"])
        let saved = try await client.saveOmniLayout(name: "Review", spec: spec(#"{"root":"m","elements":{}}"#))
        #expect(saved.id == "l2")
        let loaded = try await client.omniLayout(id: "l1")
        #expect(loaded.spec.omniElement("m")?.type == "Tasks")
        try await client.deleteOmniLayout(id: "l1")
        let save = StubProtocol.recorded(id)[1]
        #expect(bodyJSON(save.1) == .object(["name": .string("Review"), "spec": spec(#"{"root":"m","elements":{}}"#)]))
    }

    @Test func withoutADatabaseTheListFails() async {
        let (session, _) = StubProtocol.session { _, _ in (503, json(#"{"error":"database not configured"}"#)) }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        await #expect(throws: YarvisError.http(status: 503, error: "database not configured", detail: nil)) {
            try await client.omniLayouts()
        }
    }
}

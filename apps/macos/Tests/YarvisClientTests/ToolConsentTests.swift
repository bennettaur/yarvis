import Foundation
import Testing
@testable import YarvisClient

private func tool(_ name: String, server: String = "s", suggested: ToolRisk? = .write, confirmed: ToolRisk? = nil,
                  hash: String = "v1") -> RegistryTool {
    RegistryTool(id: "mcp:\(server):\(name)", serverId: server, name: name, suggestedRisk: suggested,
                 confirmedRisk: confirmed, contentHash: hash)
}

@Suite struct ToolRiskTests {
    @Test func theUsersRatingWinsAndAWorseSuggestionStillShows() {
        #expect(tool("a", suggested: .high).effectiveRisk == .high)
        #expect(tool("a", suggested: .high, confirmed: .read).effectiveRisk == .read)
        #expect(tool("a", suggested: .high, confirmed: .read).riskierSuggestion == .high)
        #expect(tool("a", suggested: .read, confirmed: .write).riskierSuggestion == nil)
        #expect(tool("a", suggested: .high).riskierSuggestion == nil)
    }

    @Test func onlyAConfirmedReadOnATrustedServerRunsByRating() {
        let trusted = McpServer(id: "s", name: "S", trusted: true)
        #expect(tool("a", confirmed: .read).runsByRating(on: trusted))
        #expect(!tool("a", suggested: .read).runsByRating(on: trusted))
        #expect(!tool("a", confirmed: .write).runsByRating(on: trusted))
        #expect(!tool("a", confirmed: .read).runsByRating(on: McpServer(id: "s", name: "S")))
        #expect(!tool("a", confirmed: .read).runsByRating(on: nil))
    }

    @Test func aServerFromBeforeRatingsAllowsNothing() throws {
        let old = try JSONDecoder().decode(ToolWithServer.self, from: json(#"""
            {"id":"mcp:s:t","source":"mcp","serverId":"s","name":"t","description":"","policy":"always","approval":"ask",
             "server":{"id":"s","name":"S","transport":"http","url":"https://x","oauth":false,"enabled":true}}
            """#))
        #expect(!old.tool.headsDown && !old.tool.resetChat && old.tool.contentHash.isEmpty)
        #expect(old.server?.trusted == false)
        #expect(!PromptToolState(promptHash: "", listed: .found(old)).isCurrent)
    }
}

@Suite struct PromptToolStateTests {
    private func state(_ tool: RegistryTool, trusted: Bool = false, hash: String? = "v1") -> PromptToolState {
        PromptToolState(promptHash: hash, listed: .found(ToolWithServer(
            tool: tool, server: McpServer(id: "s", name: "S", trusted: trusted, endpointHash: "e1"))))
    }

    @Test func aToolThatChangedOffersNothing() {
        let changed = state(tool("a", hash: "v2"))
        #expect(!changed.isCurrent && !changed.canAllowInChat && !changed.canAllowInHeadsDown)
        #expect(changed.rating(.read) == nil && changed.effectLine == nil)
        #expect(changed.warning?.hasPrefix("This tool may have changed") == true)
        #expect(!state(tool("a"), hash: nil).canAllowInChat)
        let gone = PromptToolState(promptHash: "v1", listed: .gone)
        #expect(!gone.canAllowInChat && gone.warning == "Its server no longer lists this tool.")
    }

    @Test func aHighRiskToolIsNotOfferedForHeadsDown() {
        let high = state(tool("a", suggested: .high))
        #expect(high.canAllowInChat && !high.canAllowInHeadsDown)
        #expect(high.effectLine?.hasPrefix("High risk") == true)
        #expect(state(tool("a", suggested: .high, confirmed: .write)).canAllowInHeadsDown)
    }

    @Test func aToolStillLoadingCanBeAllowedButNotRated() {
        let loading = PromptToolState(promptHash: "v1")
        #expect(loading.canAllowInChat && loading.canAllowInHeadsDown)
        #expect(loading.rating(.read) == nil && loading.warning == nil)
    }

    @Test func aRatingNamesThePromptsDefinitionAndTheShownSuggestion() {
        #expect(state(tool("a", suggested: .high)).rating(.read)
            == ToolRating(tool: ShownTool(id: "mcp:s:a", contentHash: "v1"), suggestedRisk: .high, risk: .read))
    }

    @Test func saysWhatLaterCallsWillDo() {
        #expect(state(tool("a", confirmed: .read), trusted: true).effectLine
            == "Later calls run without asking. This one still needs your answer.")
        #expect(state(tool("a", confirmed: .read)).effectLine?.hasPrefix("Asks each time") == true)
    }

    @Test func whatIsShownChangesWithTheRatingAndTheTrust() {
        let before = state(tool("a")).shownDetail
        #expect(before == state(tool("a")).shownDetail)
        #expect(before != state(tool("a", confirmed: .write)).shownDetail)
        #expect(before != state(tool("a"), trusted: true).shownDetail)
        #expect(before != PromptToolState(promptHash: "v1").shownDetail)

        func detail(error: String? = nil, _ change: (inout RegistryTool, inout McpServer) -> Void = { _, _ in }) -> String {
            var tool = tool("a"), server = McpServer(id: "s", name: "S", endpointHash: "e1")
            change(&tool, &server)
            return PromptToolState(promptHash: "v1", listed: .found(ToolWithServer(tool: tool, server: server)), error: error).shownDetail
        }
        let details = [
            detail(), detail(error: "nope"), detail { t, _ in t.name = "b" }, detail { t, _ in t.description = "d" },
            detail { t, _ in t.suggestedRisk = .read }, detail { t, _ in t.contentHash = "v2" },
            detail { _, s in s.name = "T" }, detail { _, s in s.endpointHash = "e2" }, detail { _, s in s.trusted = true },
        ]
        #expect(Set(details).count == details.count)
    }
}

@Suite struct ToolManagerRulesTests {
    @Test func filtersByWordsServerAndRisk() {
        var mail = tool("send_mail", server: "m", suggested: .high)
        mail.description = "Writes to PEOPLE"
        let tools = [mail, tool("list", confirmed: .read), RegistryTool(id: "note", source: "builtin", name: "note")]
        func names(_ filter: ToolsRules.ToolFilter) -> [String] {
            ToolsRules.groups(tools, servers: [], filter: filter).flatMap(\.tools).map(\.name)
        }
        #expect(names(.init()) == ["note", "send_mail", "list"])
        #expect(names(.init(search: " people ")) == ["send_mail"])
        #expect(names(.init(serverId: "s")) == ["list"])
        #expect(names(.init(risk: .risk(.read))) == ["list"])
        #expect(names(.init(risk: .unconfirmed)) == ["send_mail"])
        #expect(!ToolsRules.ToolFilter(search: "  ").isOn && ToolsRules.ToolFilter(risk: .unconfirmed).isOn)
        #expect(ToolsRules.RiskFilter.all.map(\.label) == ["Any risk", "Read", "Write", "High risk", "Not confirmed"])
    }

    @Test func aTickedToolThatChangesDropsOut() {
        var selection = ToolsRules.ToolSelection()
        selection.set([tool("a"), tool("b")], true)
        let now = ToolsRules.groups([tool("a", hash: "v2"), tool("b"), tool("c")], servers: [])
        #expect(selection.picked(in: now).map(\.name) == ["b"])
        // A ticked tool the filter hides isn't acted on.
        let hidden = ToolsRules.groups([tool("b")], servers: [], filter: .init(search: "zzz"))
        #expect(selection.picked(in: hidden).isEmpty)
        selection.set([tool("b")], false)
        #expect(selection.picked(in: now).isEmpty)
    }

    @Test func aResetIsSettledOnlyWhereItWasAllowed() {
        var chat = tool("a"), both = tool("b")
        chat.resetChat = true
        both.resetChat = true
        both.resetHeadsDown = true
        let reset = ToolsRules.resetTools([chat, both, tool("c")])
        #expect(reset.map(ToolsRules.wasAllowedIn) == ["chat", "chat and heads-down"])
        #expect(ToolsRules.resetDecision(reset, allow: true)
            == [.consent([chat, both], ToolConsent(chat: "auto")), .consent([both], ToolConsent(headsDown: true))])
        #expect(ToolsRules.resetDecision(reset, allow: false)
            == [.consent([chat, both], ToolConsent(chat: "ask")), .consent([both], ToolConsent(headsDown: false))])
        #expect(ToolsRules.resetDecision([chat], allow: false) == [.consent([chat], ToolConsent(chat: "ask"))])
        #expect(ToolsRules.resetTitle(1).hasPrefix("1 tool asks again") && ToolsRules.resetTitle(2).hasPrefix("2 tools ask again"))
    }

    @Test func eachBulkActionSetsWhatItSays() {
        #expect(ToolsRules.bulkActions.map(\.label) == ["Allow in chat", "Allow in heads-down", "Allow in both", "Ask everywhere"])
        #expect(ToolsRules.bulkActions.map(\.consent) == [
            ToolConsent(chat: "auto"), ToolConsent(headsDown: true), ToolConsent(chat: "auto", headsDown: true),
            ToolConsent(chat: "ask", headsDown: false),
        ])
    }

    @Test func hintsFollowTheRatingBeforeTheSetting() {
        let trusted = McpServer(id: "s", name: "S", trusted: true)
        var read = tool("a", confirmed: .read)
        #expect(ToolsRules.chatHint(read, server: trusted).hasPrefix("Runs without asking"))
        #expect(ToolsRules.headsDownHint(read, server: trusted).hasPrefix("Runs without asking"))
        #expect(ToolsRules.chatHint(read, server: nil) == "Chat asks you before every call to this tool.")
        read.approval = "auto"
        #expect(ToolsRules.chatHint(read, server: trusted).hasPrefix("Chat runs it without asking"))
        var high = tool("b", suggested: .high)
        high.headsDown = true
        #expect(ToolsRules.headsDownHint(high, server: trusted).hasPrefix("Heads-down mode always asks"))
    }

    @Test func aSkippedToolsNameShowsItsHiddenCharacters() {
        #expect(ToolsRules.skippedLine([]) == nil)
        #expect(ToolsRules.skippedLine(["a\u{200B}b", "c"])?.contains("a⟦U+200B⟧b, c") == true)
    }
}

@Suite struct ToolConsentRequestTests {
    private func client(_ answers: @escaping @Sendable (URLRequest) -> (Int, String)) -> (YarvisClient, String) {
        let (session, id) = StubProtocol.session { request, _ in
            let (status, body) = answers(request)
            return (status, json(body))
        }
        return (YarvisClient(baseURL: base, token: "tok", session: session), id)
    }

    private func approval(hash: String?) throws -> ToolApprovalRequest {
        let field = hash.map { #","contentHash":"\#($0)""# } ?? ""
        return try JSONDecoder().decode(ToolApprovalRequest.self, from: json(
            #"{"id":"call","toolId":"mcp:gh:merge","name":"merge","server":"GitHub"\#(field)}"#))
    }

    @Test func alwaysAllowNamesTheDefinitionThePromptShowed() async throws {
        let (c, id) = client { _ in (200, #"{"updated":["mcp:gh:merge"],"changed":[],"missing":[]}"#) }
        #expect(try await c.alwaysAllow(approval(hash: "v1"), headsDownToo: false) == nil)
        #expect(try await c.alwaysAllow(approval(hash: "v1"), headsDownToo: true) == nil)
        let tools = JSONValue.array([.object(["id": .string("mcp:gh:merge"), "contentHash": .string("v1")])])
        let sent = StubProtocol.recorded(id)
        #expect(sent[0].0.httpMethod == "PUT" && sent[0].0.url?.path == "/api/sidecar/api/mcp/tools/consent")
        #expect(bodyJSON(sent[0].1) == .object(["tools": tools, "chat": .string("auto")]))
        #expect(bodyJSON(sent[1].1) == .object(["tools": tools, "chat": .string("auto"), "headsDown": .bool(true)]))
    }

    @Test func aToolThatChangedKeepsTheCallWaiting() async throws {
        let (c, id) = client { _ in (200, #"{"updated":[],"changed":["mcp:gh:merge"],"missing":[]}"#) }
        #expect(try await c.alwaysAllow(approval(hash: nil), headsDownToo: false) == toolChangedMessage("merge"))
        #expect(bodyJSON(StubProtocol.recorded(id)[0].1)?["tools"]
            == .array([.object(["id": .string("mcp:gh:merge"), "contentHash": .string("")])]))
    }

    @Test func ratesAndTrustsByWhatWasShown() async throws {
        let (c, id) = client { _ in (200, #"{"updated":["x"],"changed":[],"missing":[]}"#) }
        _ = try await c.setToolsRisk([ToolRating(tool: ShownTool(id: "mcp:s:a", contentHash: "v1"), suggestedRisk: .high, risk: .read)])
        try await c.setServerTrust(McpServer(id: "s", name: "S", endpointHash: "e1"), true)
        let sent = StubProtocol.recorded(id)
        #expect(sent[0].0.url?.path == "/api/sidecar/api/mcp/tools/risk")
        #expect(bodyJSON(sent[0].1) == .object(["tools": .array([.object([
            "id": .string("mcp:s:a"), "contentHash": .string("v1"), "suggestedRisk": .string("high"), "risk": .string("read"),
        ])])]))
        #expect(sent[1].0.url?.path == "/api/sidecar/api/mcp/servers/s/trust")
        #expect(bodyJSON(sent[1].1) == .object(["trusted": .bool(true), "endpointHash": .string("e1")]))
    }

    @Test func aToolNoLongerListedReadsAsNone() async throws {
        let (gone, id) = client { _ in (404, #"{"error":"tool not found"}"#) }
        #expect(try await gone.agentTool(id: "mcp:s/1:a") == nil)
        #expect(StubProtocol.recorded(id).first?.0.url?.path(percentEncoded: true) == "/api/sidecar/api/mcp/tools/mcp:s%2F1:a")
        let (broken, _) = client { _ in (500, #"{"error":"nope"}"#) }
        await #expect(throws: YarvisError.self) { try await broken.agentTool(id: "mcp:s:a") }
    }

    @Test func readsEveryConsentField() async throws {
        let full = #"""
            {"id":"mcp:s:a","source":"mcp","serverId":"s","name":"a","description":"d","inputSchema":{"type":"object"},
             "policy":"search","approval":"auto","headsDown":true,"resetChat":false,"resetHeadsDown":true,
             "suggestedRisk":"high","confirmedRisk":"read","contentHash":"v1"
            """#
        let expected = RegistryTool(id: "mcp:s:a", serverId: "s", name: "a", description: "d",
                                    inputSchema: .object(["type": .string("object")]), policy: "search", approval: "auto",
                                    headsDown: true, resetHeadsDown: true, suggestedRisk: .high, confirmedRisk: .read, contentHash: "v1")
        let (list, id) = client { _ in (200, "[\(full)}]") }
        #expect(try await list.agentTools() == [expected])
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/sidecar/api/mcp/tools")

        let server = #","server":{"id":"s","name":"S","transport":"http","oauth":false,"enabled":true,"trusted":true,"endpointHash":"e1"}}"#
        let (one, _) = client { _ in (200, full + server) }
        let found = try await one.agentTool(id: "mcp:s:a")
        #expect(found?.tool == expected)
        #expect(found?.server?.trusted == true && found?.server?.endpointHash == "e1")
    }

    @Test func aBulkChangeNamesEachToolAsItWasShown() async {
        let (c, id) = client { _ in (200, #"{"updated":[],"changed":[],"missing":[]}"#) }
        let tools = [tool("a", suggested: .read, hash: "v1"), tool("b", suggested: nil, hash: "v2")]
        _ = await c.saveToolChanges([
            .consent(tools, ToolConsent(chat: "auto", headsDown: true)), .consent(tools, ToolConsent(chat: "ask", headsDown: false)),
            .rate(tools, .high),
        ])
        let shown = [("mcp:s:a", "v1"), ("mcp:s:b", "v2")].map { ["id": JSONValue.string($0.0), "contentHash": .string($0.1)] }
        let sent = StubProtocol.recorded(id).map { bodyJSON($0.1) }
        #expect(sent[0] == .object(["tools": .array(shown.map(JSONValue.object)), "chat": .string("auto"), "headsDown": .bool(true)]))
        #expect(sent[1] == .object(["tools": .array(shown.map(JSONValue.object)), "chat": .string("ask"), "headsDown": .bool(false)]))
        let rated = zip(shown, [JSONValue.string("read"), .null]).map { tool, suggested in
            JSONValue.object(tool.merging(["suggestedRisk": suggested, "risk": .string("high")]) { a, _ in a })
        }
        #expect(sent[2] == .object(["tools": .array(rated)]))
    }

    @Test func savingSaysWhichToolsWereLeftAlone() async {
        let (c, id) = client { request in
            request.url?.path.hasSuffix("/risk") == true ? (500, #"{"error":"nope"}"#)
                : (200, #"{"updated":[],"changed":["mcp:s:a"],"missing":["mcp:s:b"]}"#)
        }
        let tools = [tool("a"), tool("b"), tool("c")]
        let (skipped, failure) = await c.saveToolChanges([
            .consent(tools, ToolConsent(chat: "auto")), .consent(tools, ToolConsent(headsDown: true)),
            .rate(tools, nil), .consent(tools, ToolConsent(chat: "ask")),
        ])
        #expect(skipped == ["a", "b"])
        #expect(failure?.localizedDescription == "nope")
        // Nothing is sent after the one that failed.
        #expect(StubProtocol.recorded(id).count == 3)
    }

    @Test func confirmingSuggestionsSendsEachToolsOwn() async {
        let (c, id) = client { _ in (200, #"{"updated":[],"changed":[],"missing":[]}"#) }
        _ = await c.saveToolChanges([.rate([tool("a", suggested: .read), tool("b", suggested: .high), tool("c", suggested: nil)], nil)])
        guard case .array(let sent)? = bodyJSON(StubProtocol.recorded(id)[0].1)?["tools"] else {
            Issue.record("no tools sent")
            return
        }
        #expect(sent.map { $0["risk"] } == [.string("read"), .string("high")])
    }
}

import Foundation
import Testing
@testable import YarvisClient

@Suite struct TokenUsageTests {
    private let usage = TokenUsage(inputTokens: 1_200_000, outputTokens: 34_000, cacheReadTokens: 900_000, costUsd: 0.843,
                                   models: ["a", "b"], steps: 12, firstTokenMs: 1234, toolsOffered: 40)

    @Test func summarizesTokensAndCost() {
        #expect(usage.summary == "1.2M tokens · ~$0.84")
        var cheap = usage
        cheap.inputTokens = 900
        cheap.outputTokens = 50
        cheap.costUsd = 0.004
        #expect(cheap.summary == "950 tokens · under $0.01")
        cheap.costUsd = nil
        #expect(cheap.summary == "950 tokens")
    }

    @Test func theTooltipSplitsIt() {
        #expect(usage.detail == "1.2M in (900K from cache), 34K out\na, b: 12 steps, up to 40 tools offered, first token within 1.2s")
        var one = usage
        one.steps = 1
        one.firstTokenMs = nil
        #expect(one.detail.hasSuffix("a, b: 1 step, up to 40 tools offered"))
    }

    @Test func theHeaderShowsTodaysUsageWhenTheServerSendsIt() throws {
        let used = #","usageToday":{"inputTokens":1000,"outputTokens":500,"cacheReadTokens":0,"costUsd":null,"models":["a"],"steps":1,"firstTokenMs":null,"toolsOffered":3}"#
        func state(_ rest: String) throws -> HeadsDownState {
            try JSONDecoder().decode(HeadsDownState.self, from: json(
                #"{"run":null,"openQuestionCount":0,"passesToday":2,"maxPassesPerDay":10\#(rest)}"#))
        }
        #expect(try state(used).passesTodayLine == "Passes today: 2 of 10 · 1.5K tokens")
        #expect(try state("").passesTodayLine == "Passes today: 2 of 10")
    }
}

@Suite struct HeadsDownScorecardTests {
    private let body = #"""
        {"weeks":[
          {"start":"2026-12-21","passes":0,"failedPasses":0,"idlePasses":0,"calls":0,"invalidCalls":0,"questions":0,
           "repeatQuestions":0,"answers":0,"medianAnswerSeconds":null,"modelApproved":0,"modelAsked":0,
           "modelApprovedAnswered":0,"modelApprovedDenied":0,"streamsClosed":1,"tokens":null},
          {"start":"2026-12-28","passes":12,"failedPasses":3,"idlePasses":1,"calls":40,"invalidCalls":2,"questions":8,
           "repeatQuestions":1,"answers":5,"medianAnswerSeconds":7500.4,"modelApproved":3,"modelAsked":1,
           "modelApprovedAnswered":2,"modelApprovedDenied":1,"streamsClosed":3,"tokens":2000000}],
         "tools":[{"tool":"mcp:gh:issues:close","weeks":[{"answered":0,"denied":0},{"answered":4,"denied":3}]}]}
        """#

    @Test func readsAsTheWebsTables() async throws {
        let (session, id) = StubProtocol.session { [body] _, _ in (200, json(body)) }
        let card = try await YarvisClient(baseURL: base, token: "tok", session: session).headsDownScorecard()
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/sidecar/api/heads-down/scorecard")
        var calendar = Calendar(identifier: .gregorian)
        calendar.locale = Locale(identifier: "en_US")
        #expect(card.headings(calendar: calendar) == ["Dec 21", "This week"])
        #expect(card.rows.map { [$0.label] + $0.values } == [
            ["Passes", "0", "12"],
            ["Failed", "–", "3 of 12 (25%)"],
            ["Changed nothing", "–", "1 of 12 (8%)"],
            ["Invalid tool calls", "–", "2 of 40 (5%)"],
            ["Asked you again", "–", "1 of 8 (13%)"],
            ["Your usual time to answer", "–", "2h 5m (5 answered)"],
            ["Decision model approved", "–", "3 of 4 (75%)"],
            ["You denied those", "–", "1 of 2 (50%)"],
            ["Work streams done", "1", "3 (1.5 per 1M tokens)"],
        ])
        #expect(card.toolRows == [.init(id: "mcp:gh:issues:close", label: "issues:close", hint: "mcp:gh:issues:close",
                                        values: ["–", "3 of 4 (75%)"])])
    }

    @Test func durationsStayShort() {
        #expect([42, 59.6, 420, 7500].map(HeadsDownScorecard.duration) == ["42s", "1m", "7m", "2h 5m"])
    }
}

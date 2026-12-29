import Foundation
import Testing
@testable import YarvisClient

private func client(_ handler: @escaping StubProtocol.Handler) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session(handler)
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func detail(_ extraChecks: String = "", extra: String = "", suggestions: String = """
    {"state":"tooFewAnswers","error":null,"leftOut":{"named":0,"repeated":0,"unsupported":0,"overLimit":0},
     "costUsd":null,"items":[]}
    """) throws -> VerificationReportDetail {
    try JSONDecoder().decode(VerificationReportDetail.self, from: json("""
    {"id":"r1","summary":"2 PRs","prs":[{"label":"a/b#1","target":{"type":"pr","owner":"a","repo":"b","number":1}}],
     "checks":[{"section":"security","label":"Security","real":1,"rejected":1,"ignored":0,"notOpened":0,"unknown":0}
               \(extraChecks)],
     "silentChecks":["Tests"],"failedChecks":[],
     "items":[
       {"section":"security","title":"Noise","path":null,"line":null,"pr":"a/b#1","outcome":"rejected"},
       {"section":"tests","title":"Other","path":"t.rs","line":2,"pr":"a/b#1","outcome":"real"},
       {"section":"security","title":"Leak","path":"a.rs","line":4,"pr":"a/b#1","outcome":"real"}],
     "agreement":[{"label":"Risk","answered":12,"agreed":9,"percent":75,"tooHigh":2,"tooLow":1}],
     "reasons":[{"check":"Security","pr":"a/b#1","title":"Noise","reason":"Test only"}],
     "missed":[{"pr":"a/b#1","path":"c.rs","line":null,"comment":"Why?"}],\(extra)
     "commentsUnread":[],"accountsUnread":[],"suggestions":\(suggestions)}
    """))
}

@Suite struct ReflectReportTests {
    @Test func aCheckListsItsProblemsInColumnOrder() throws {
        let report = try detail()
        #expect(report.items(of: report.checks[0]).map(\.title) == ["Leak", "Noise"])
        #expect(prRef(navTarget: report.prs[0].target) == .github(owner: "a", repo: "b", number: 1))
    }

    @Test func readsWhatReviewersFoundOnTheUsersOwnPRs() throws {
        let report = try detail(extra: """
        "ownPrs":[{"label":"a/api#9","target":{"type":"pr","owner":"a","repo":"api","number":9}}],
        "reviewersFound":[{"pr":"a/api#9","author":"octocat","path":"q.ts","line":12,"comment":"Drops the last page"}],
        """)
        #expect(report.reviewersFound?.map(\.author) == ["octocat"])
        #expect(report.linkedPrs.map(\.label) == ["a/b#1", "a/api#9"])
        #expect(try detail().reviewersFound == nil)
    }

    @Test func theLastTwoColumnsShowOnlyWithSomethingInThem() throws {
        #expect(try detail().shownOutcomes == [.real, .rejected, .ignored])
        let more = try detail("""
        ,{"section":"tests","label":"Tests","real":0,"rejected":0,"ignored":0,"notOpened":3,"unknown":0}
        """)
        #expect(more.shownOutcomes == [.real, .rejected, .ignored, .notOpened])
        #expect(more.checks[1][.notOpened] == 3)
    }

    @Test func anAnswerRowSaysWhichWayTheChecksWereOff() throws {
        let row = try detail().agreement[0]
        #expect(row.text == "agreed with 9 of 12 (75%), 2 too harsh, 1 too lenient")
        var few = row
        (few.answered, few.agreed, few.percent, few.tooHigh, few.tooLow) = (2, 2, nil, 0, 0)
        #expect(few.text == "agreed with 2 of 2")
    }

    @Test func suggestionsSayWhatWasLeftOutAndWhatAskingCost() throws {
        let read = try detail(suggestions: """
        {"state":"done","error":null,"leftOut":{"named":1,"repeated":2,"unsupported":3,"overLimit":4},"costUsd":0.126,
         "items":[
          {"id":"s1","title":"A","change":"b","evidence":"3 rejected","started":false,"workspaceId":null},
          {"id":"s2","title":"C","change":"d","evidence":null,"started":true,"workspaceId":"w"}]}
        """).suggestions
        #expect(read.about == "1 left out: they named something from your PRs. "
            + "2 left out: they were suggested before. 3 left out: nothing in the report supports them. "
            + "4 left out: a report shows at most 10. Asking cost $0.13.")
        // One started or dismissed since it was ticked isn't sent.
        #expect(read.picked(["s1", "s2", "gone"]) == ["s1"])
        #expect(try detail().suggestions.about == "")
    }
}

@Suite struct ReportPeriodTests {
    private var toronto: Calendar {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = TimeZone(identifier: "America/Toronto")!
        return c
    }

    private func label(start: String?, end: String?) -> String {
        ReportEntry(id: "r", periodStart: "2026-11-02T05:00:00.000Z", periodEnd: "2026-11-16T20:30:00.000Z",
                    startDate: start, endDate: end, openedAt: nil)
            .periodLabel(calendar: toronto, locale: Locale(identifier: "en_US"))
    }

    @Test func aScheduledOneEndsTheDayBeforeItsEndDate() {
        #expect(label(start: "2026-11-02", end: "2026-11-16") == "Nov 2 to Nov 15")
    }

    @Test func oneMadeByHandSaysWhen() {
        let made = label(start: nil, end: nil).replacingOccurrences(of: "\u{202f}", with: " ")
        #expect(made == "Nov 2 to Nov 16, 3:30 PM")
    }
}

@Suite struct ReflectRequestTests {
    @Test func readsAndActsOnReports() async throws {
        let (c, id) = client { req, _ in
            switch (req.httpMethod ?? "", req.url?.lastPathComponent ?? "") {
            case ("GET", "verification-reports"):
                return (200, json("""
                {"reports":[{"id":"r1","periodStart":"a","periodEnd":"b","startDate":null,"endDate":null,"openedAt":null}]}
                """))
            case ("POST", "verification-reports"): return (200, json(#"{"id":"r2"}"#))
            case ("POST", "session"): return (200, json(#"{"workspaceId":"w1"}"#))
            case (_, "settings"): return (200, json(#"{"schedule":"weekly"}"#))
            default: return (200, json(#"{"ok":true}"#))
            }
        }
        #expect(try await c.verificationReports().map(\.id) == ["r1"])
        #expect(try await c.makeVerificationReport() == "r2")
        try await c.markVerificationReportOpened(id: "r1")
        try await c.readReportCommentsAgain(id: "r1")
        try await c.retryReportSuggestions(id: "r1")
        #expect(try await c.startReportSession(id: "r1", suggestionIds: ["s1"]) == "w1")
        #expect(try await c.reportSchedule() == .weekly)
        #expect(try await c.saveReportSchedule(.weekly) == .weekly)
        // Only the path matters here, and the stub's answer isn't a whole report.
        _ = try? await c.verificationReport(id: "r1")

        let sent = StubProtocol.recorded(id)
        let base = "/api/sidecar/api/verification-reports"
        #expect(sent.map { "\($0.0.httpMethod ?? "") \($0.0.url?.path ?? "")" } == [
            "GET \(base)", "POST \(base)", "POST \(base)/r1/opened", "POST \(base)/r1/comments",
            "POST \(base)/r1/suggestions", "POST \(base)/r1/session", "GET \(base)/settings", "PUT \(base)/settings",
            "GET \(base)/r1",
        ])
        #expect(bodyJSON(sent[5].1) == .object(["suggestionIds": .array([.string("s1")])]))
        #expect(bodyJSON(sent[7].1) == .object(["schedule": .string("weekly")]))
    }

    @Test func recordsTheVerificationResultsSeen() async throws {
        let (c, id) = client { _, _ in (200, json(#"{"ok":true}"#)) }
        try await c.markVerificationViewed(workspaceId: "w", prId: "p", runIds: ["r1", "r2"])
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.url?.path == "/api/sidecar/api/review-workspaces/w/prs/p/verification/viewed")
        #expect(bodyJSON(body) == .object(["runIds": .array([.string("r1"), .string("r2")])]))
    }

    @Test func aRunIsRecordedOnceAndTheDiagramsOnItsOwnTab() throws {
        func item(_ section: String, _ run: String?) throws -> ChecklistItem {
            let result = run.map { #"{"id":"\#($0)","status":"succeeded","headSha":"h","current":true,"live":false,"startedAt":"t"}"# } ?? "null"
            return try JSONDecoder().decode(ChecklistItem.self, from: json("""
            {"section":"\(section)","theme":"risk","label":"l","description":"d","latest":null,"result":\(result)}
            """))
        }
        let items = try [item("security", "r1"), item("tests", "r1"), item("flow", "r3"), item("risk", nil), item("map", "r2")]
        #expect(shownVerificationRuns(items) == ["r1", "r2"])
    }
}

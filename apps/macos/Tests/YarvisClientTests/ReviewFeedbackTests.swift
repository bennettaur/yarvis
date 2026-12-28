import Foundation
import Testing
@testable import YarvisClient

/// Expected keys are what `JSON.stringify` gives for the same item.
@Suite struct ReviewFeedbackTests {
    private func key(_ title: String, path: String? = nil, line: Int? = nil) -> String {
        feedbackItemKey(.finding, FeedbackItem(title: title, detail: "d", path: path, line: line))
    }

    @Test func keysMatchTheWebs() {
        #expect(key("Leak", path: "src/a.ts", line: 3) == #"["finding","Leak","src/a.ts",3]"#)
        #expect(key("Leak") == #"["finding","Leak","",""]"#)
        #expect(key("Say \"no\" \\ é 🎉") == #"["finding","Say \"no\" \\ é 🎉","",""]"#)
        #expect(key("a\nb\t\u{8}\u{C}\r\u{1}\u{7F}\u{2028}") == "[\"finding\",\"a\\nb\\t\\b\\f\\r\\u0001\u{7F}\u{2028}\",\"\",\"\"]")
    }

    @Test func aLongTitleIsCutInUTF16UnitsEvenInsideACharacter() {
        let long = String(repeating: "a", count: 599)
        #expect(key(long + "🎉") == "[\"finding\",\"\(long)\\ud83c\",\"\",\"\"]")
        #expect(key(long + "bc") == "[\"finding\",\"\(long)b\",\"\",\"\"]")
    }

    @Test func savesAVerdictAndTakesItBack() async throws {
        let row = #"{"id":"f1","runId":"r","section":"bugs","kind":"finding","itemKey":"k","verdict":"rejected","rating":null,"reason":"No","actions":["posted-pr"],"updatedAt":"t"}"#
        let (session, id) = StubProtocol.session { _, _ in (200, json(row)) }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        let item = FeedbackItem(title: "Leak", detail: "d", path: "a.ts", line: 3)
        let saved = try await client.saveVerificationFeedback(workspaceId: "w", prId: "p", FeedbackInput(
            runId: "r", section: "bugs", kind: .finding, item: item, change: .verdict(.rejected, reason: "No")))
        #expect(saved.verdict == "rejected" && saved.reason == "No")
        _ = try await client.saveVerificationFeedback(workspaceId: "w", prId: "p", FeedbackInput(
            runId: "r", section: "bugs", kind: .finding, item: item, change: .clearVerdict))
        let sent = StubProtocol.recorded(id)
        #expect(sent.map { $0.0.httpMethod } == ["PUT", "PUT"])
        let first = bodyJSON(sent[0].1)
        #expect(first?["verdict"]?.stringValue == "rejected")
        #expect(first?["reason"]?.stringValue == "No")
        #expect(first?["itemKey"]?.stringValue == #"["finding","Leak","a.ts",3]"#)
        #expect(sent.allSatisfy { $0.0.url?.path().hasSuffix("/review-workspaces/w/prs/p/verification/feedback") == true })
        // Null clears it; leaving the key out would change nothing.
        #expect(bodyJSON(sent[1].1)?["verdict"] == .null)
    }

    @Test func anActionLeavesTheVerdictAloneAndARerateCarriesItsRating() {
        func body(_ change: FeedbackChange) -> JSONValue {
            FeedbackInput(runId: "r", section: "bugs", kind: .finding, item: FeedbackItem(title: "t", detail: ""), change: change).body
        }
        #expect(body(.action(.asked))["action"] == .string("asked"))
        #expect(body(.action(.asked))["verdict"] == nil)
        #expect(body(.verdict(.rerated, rating: .low, reason: ""))["rating"] == .string("low"))
        #expect(body(.verdict(.rerated, rating: .low))["verdict"] == .string("rerated"))
    }

    @Test func readsWhatWasSaid() async throws {
        let list = #"{"feedback":[{"id":"f1","runId":"r","section":"bugs","kind":"finding","itemKey":"k","verdict":null,"rating":null,"reason":null,"actions":["asked"],"updatedAt":"t"}]}"#
        let (session, _) = StubProtocol.session { _, _ in (200, json(list)) }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        let rows = try await client.verificationFeedback(workspaceId: "w", prId: "p")
        #expect(rows.map(\.id) == ["f1"])
    }

    @Test func clearingAnEarlierAnswerUsesTheKeyItWasSavedUnder() {
        let answer = RejectedBefore.Answer(runId: "old", section: "bugs", kind: "finding", itemKey: "saved-key",
                                           item: FeedbackItem(title: "Leak", detail: "d"))
        let input = FeedbackInput(clearing: answer)
        #expect(input?.itemKey == "saved-key")
        #expect(input?.body["itemKey"] == .string("saved-key"))
        #expect(input?.runId == "old")
        #expect(input?.change == .clearVerdict)
        var unknown = answer
        unknown.kind = "something-new"
        #expect(FeedbackInput(clearing: unknown) == nil)
    }

    @Test func anItemIsRejectedOnlyOnTheRunItsResultIsFrom() {
        func run(_ id: String) -> ChecklistRun {
            ChecklistRun(id: id, status: "succeeded", live: false, current: true, startedAt: "")
        }
        let items = [ChecklistItem(section: "tests", theme: "t", label: "Tests", description: "", latest: run("newer"),
                                   result: run("shown"))]
        var target = ItemTarget(section: "tests", sectionLabel: "Tests", kind: .finding, item: FeedbackItem(title: "t", detail: ""),
                                canPost: true)
        func rejected(_ runId: String, _ verdict: String = "rejected") -> Bool {
            let row = ReportFeedback(id: "f", runId: runId, section: "tests", kind: "finding",
                                     itemKey: feedbackItemKey(.finding, target.item), verdict: verdict)
            return isRejected(target, feedback: [row], items: items)
        }
        #expect(rejected("shown") && !rejected("newer") && !rejected("shown", "accepted"))
        target.runId = "its-own"
        #expect(rejected("its-own") && !rejected("shown"))
    }

    @Test func undoClearsEveryEarlierRejectionAndItsOwnOnce() {
        let item = FeedbackItem(title: "Leak", detail: "d")
        let own = FeedbackInput(runId: "now", section: "bugs", kind: .finding, item: item, change: .clearVerdict)
        func answer(_ runId: String) -> RejectedBefore.Answer {
            .init(runId: runId, section: "bugs", kind: "finding", itemKey: own.itemKey, item: item)
        }
        #expect(undoInputs([answer("old"), answer("now")], own: own).map(\.runId) == ["old", "now"])
        #expect(undoInputs([answer("old")], own: own).map(\.runId) == ["old", "now"])
        #expect(undoInputs([answer("old")], own: nil).map(\.runId) == ["old"])
        var other = answer("now")
        other.itemKey = "another item"
        #expect(undoInputs([other], own: own).map(\.itemKey) == ["another item", own.itemKey])
        #expect(undoInputs([answer("old")], own: own).allSatisfy { $0.change == .clearVerdict })
    }

    @Test func onlyAVerdictOrAPostChangesWhatFolds() {
        func folds(_ change: FeedbackChange) -> Bool {
            FeedbackInput(runId: "r", section: "bugs", kind: .finding, item: FeedbackItem(title: "t", detail: ""), change: change)
                .changesWhatFolds
        }
        #expect(folds(.verdict(.accepted)) && folds(.clearVerdict) && folds(.action(.postedPr)))
        #expect(!folds(.action(.asked)) && !folds(.action(.addedWorkspace)))
    }

    @Test func findsWhatWasSaidAboutAnItemOnlyInItsOwnRun() {
        let item = FeedbackItem(title: "Leak", detail: "d")
        let row = ReportFeedback(id: "f", runId: "r", section: "bugs", kind: "finding", itemKey: feedbackItemKey(.finding, item),
                                 verdict: "accepted")
        #expect(feedback([row], runId: "r", section: "bugs", kind: .finding, item: item) == row)
        #expect(feedback([row], runId: "other", section: "bugs", kind: .finding, item: item) == nil)
        #expect(feedback([row], runId: nil, section: "bugs", kind: .finding, item: item) == nil)
    }

    @Test func aReportDecodesWithMitigationsInEitherShape() throws {
        let body = #"{"mustRead":[],"risk":{"level":"low","clientImpact":"","concerns":[],"mitigations":["Behind a flag",{"text":"Rate limit","addresses":"Bulk delete","path":"a.ts","line":4}]},"bugs":{"status":"issues","findings":[{"title":"Leak","detail":"d","severity":"high"}]},"improvements":{"status":"pass","findings":[]},"playbookVerify":{"status":"pass","findings":[],"skipped":[]}}"#
        let report = try JSONDecoder().decode(VerificationReport.self, from: Data(body.utf8))
        #expect(report.risk?.mitigations == [
            VerificationMitigation(text: "Behind a flag", addresses: ""),
            VerificationMitigation(text: "Rate limit", addresses: "Bulk delete", path: "a.ts", line: 4),
        ])
        #expect(report.bugs?.findings.first?.title == "Leak")
        #expect(report.improvements != nil && report.playbookVerify != nil)
    }
}

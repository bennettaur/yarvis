import Foundation
import Testing
@testable import YarvisClient

@Suite struct DecisionChecksTests {
    @Test func readsTheChecksAndTheirAnswers() throws {
        let body = """
        {"modelReady": true, "resultHeadSha": "h", "resultMergeBaseSha": "b", "resultModel": "judge-1",
         "run": {"id": "r1", "status": "succeeded", "error": null, "live": false},
         "checks": [
           {"name": "Logs", "question": "Any?",
            "result": {"status": "failed", "passedFiles": 1, "skippedBinary": 0, "skippedLockfiles": 3, "files": [
              {"path": "src/a.ts", "status": "failed", "probability": 0.9, "note": null},
              {"path": "vendor/lib", "status": "notJudged", "probability": null, "note": "a submodule"}]}},
           {"name": "New", "question": "Any?", "result": null}]}
        """
        let state = try JSONDecoder().decode(DecisionChecksState.self, from: Data(body.utf8))
        #expect(state.checks[0].result?.files.first?.probability == 0.9)
        #expect(state.checks[0].result?.files.last?.note == "a submodule")
        #expect(state.checks[0].result?.skippedLockfiles == 3)
        #expect(state.checks[1].result == nil && state.run?.live == false)
        #expect(state.resultHeadSha == "h" && state.resultMergeBaseSha == "b")
    }

    @Test func readsAnswersAboutClaims() throws {
        let body = """
        {"modelReady": true, "checks": [
          {"name": "Claims match the code", "question": "Any?", "asksAbout": "claims",
           "result": {"status": "failed", "passedFiles": 2, "skippedBinary": 0, "skippedLockfiles": 0, "files": [
             {"path": "src/a.ts", "line": 4, "claim": "Retries", "status": "failed", "probability": null, "note": "No."},
             {"path": "", "claim": "Logs", "status": "notJudged", "probability": null, "note": "no line"}]}}]}
        """
        let check = try JSONDecoder().decode(DecisionChecksState.self, from: Data(body.utf8)).checks[0]
        let result = try #require(check.result)
        #expect(result.files[0].claim == "Retries" && result.files[0].line == 4)
        #expect(result.files[1].path.isEmpty && result.files[1].line == nil)
        #expect(decisionCheckCoverage(result, asksAbout: check.asksAbout) == "Claims: 2 passed.")
        let nothing = DecisionChecksState.Result(status: "notJudged", files: [], passedFiles: 0, skippedBinary: 0)
        #expect(decisionCheckCoverage(nothing, asksAbout: "claims") == "")
    }

    @Test func aNewClaimLedgerChangesWhatTheChecksAreReadFor() throws {
        func key(_ section: String, id: String, current: Bool) throws -> String {
            let body = """
            {"headSha":"h","themes":[],"size":null,"namedTickets":[],"report":null,
             "items":[{"section":"\(section)","theme":"t","label":"l","description":"d","latest":null,
                       "result":{"id":"\(id)","status":"succeeded","live":false,"headSha":"h","current":\(current),
                                 "error":null,"costUsd":null,"startedAt":"s","finishedAt":"f"}}]}
            """
            return claimsResultKey(try JSONDecoder().decode(VerificationChecklist.self, from: Data(body.utf8)))
        }
        let first = try key("claims", id: "r1", current: true)
        #expect(try key("claims", id: "r2", current: true) != first)
        #expect(try key("claims", id: "r1", current: false) != first)
        #expect(try key("risk", id: "r1", current: true) == claimsResultKey(nil))
    }

    @Test func aPercentageSaysWhatItIsAbout() {
        #expect(decisionCheckProbabilityHelp(asksAbout: "claims").contains("support this claim"))
        #expect(decisionCheckProbabilityHelp(asksAbout: nil).contains("breaks the rule"))
    }

    @Test func marksAnswersThatArentForThePrAsItIsNow() {
        func older(head: String?, base: String?) -> String? {
            let state = DecisionChecksState(modelReady: true, checks: [], resultHeadSha: head, resultMergeBaseSha: base)
            return decisionChecksOlder(state, headSha: "h", mergeBaseSha: "b")
        }
        #expect(older(head: "h", base: "b") == nil)
        #expect(older(head: "0123456789", base: "b") == "older head (0123456)")
        #expect(older(head: "h", base: "other") == "older base")
        #expect(older(head: nil, base: nil) == nil)
    }

    @Test func onlyAPassReadsAsGood() {
        #expect(decisionCheckChip("passed") == ReportChip("Passed", .good))
        #expect(decisionCheckChip("failed") == ReportChip("Failed", .bad))
        #expect(decisionCheckChip("unsure") == ReportChip("Unsure", .warn))
        #expect(decisionCheckChip("notJudged") == ReportChip("Not judged", .warn))
        #expect(decisionCheckChip("something new").tone == .warn)
    }

    @Test func saysWhichFilesAnAnswerCovers() {
        func covers(passed: Int, binary: Int, locks: Int? = nil) -> String {
            decisionCheckCoverage(.init(status: "passed", files: [], passedFiles: passed, skippedBinary: binary,
                                        skippedLockfiles: locks))
        }
        #expect(covers(passed: 2, binary: 1, locks: 2) == "Files: 2 passed, 1 binary skipped, 2 lockfiles skipped.")
        #expect(covers(passed: 0, binary: 0, locks: 1) == "Files: 1 lockfile skipped, so nothing was judged.")
        #expect(covers(passed: 2, binary: 1) == "Files: 2 passed, 1 binary skipped.")
        #expect(covers(passed: 0, binary: 1) == "Files: 1 binary skipped, so nothing was judged.")
        #expect(covers(passed: 0, binary: 0) == "No changed file was judged.")
    }

    @Test func savesTheChecksOnlyWhenTheyChanged() throws {
        var repo = Repo(id: "r", name: "n", owner: "o", repo: "r", cloneUrl: "u")
        repo.decisionChecks = [DecisionCheck(name: "Logs", question: "Any?")]
        var d = ReposRules.Draft(repo)
        #expect(try ReposRules.update(d, latest: repo).get().json["decisionChecks"] == nil)
        d.decisionChecks[0].question = "Any at all?"
        #expect(try ReposRules.update(d, latest: repo).get().json["decisionChecks"] == .array([.object([
            "name": .string("Logs"), "question": .string("Any at all?"),
        ])]))
    }

    private let lowValue = BuiltInDecisionCheck(id: "low-value-tests", name: "Low-value tests", description: "d",
                                                definition: .init(label: "What counts", text: "Yarvis's."))

    private func repo(_ checks: [DecisionCheck]) -> Repo {
        var repo = Repo(id: "r", name: "n", owner: "o", repo: "r", cloneUrl: "u")
        repo.decisionChecks = checks
        return repo
    }

    private func saved(_ draft: ReposRules.Draft, _ repo: Repo) throws -> JSONValue? {
        try ReposRules.update(draft, latest: repo).get().json["decisionChecks"]
    }

    @Test func aSaveKeepsABuiltInsOwnFields() throws {
        let body = """
        {"name": "Low-value tests", "question": "Q?", "paths": ["e2e/**"],
         "builtin": "low-value-tests", "definition": "Mine."}
        """
        let check = try JSONDecoder().decode(DecisionCheck.self, from: Data(body.utf8))
        let repo = repo([check])
        var d = ReposRules.Draft(repo)
        #expect(try saved(d, repo) == nil)
        d.decisionChecks.append(DecisionCheckDraft(DecisionCheck(name: "Logs", question: "Any?")))
        #expect(try saved(d, repo) == .array([
            .object(["name": .string("Low-value tests"), "question": .string("Q?"),
                     "builtin": .string("low-value-tests"), "definition": .string("Mine.")]),
            .object(["name": .string("Logs"), "question": .string("Any?")]),
        ]))
    }

    @Test func aBuiltInIsSwitchedOnWithNoCopyOfItsText() throws {
        let repo = repo([])
        var d = ReposRules.Draft(repo)
        #expect(d.decisionChecks.switchedOn(lowValue.id) == nil)
        d.decisionChecks.toggle(lowValue)
        #expect(d.decisionChecks.switchedOn(lowValue.id) != nil)
        #expect(try saved(d, repo) == .array([.object([
            "name": .string("Low-value tests"), "question": .string(""),
            "builtin": .string("low-value-tests"),
        ])]))
    }

    @Test func aBuiltInsEditsSurviveTheSwitchAndGoBackToYarviss() throws {
        let own = DecisionCheck(name: "Logs", question: "Any?")
        let repo = repo([own, DecisionCheck(name: "Low-value tests", question: "Q?", builtin: lowValue.id)])
        var d = ReposRules.Draft(repo)
        d.decisionChecks.edit(lowValue.id) { $0.definition = "Mine." }
        #expect(d.decisionChecks.last?.hasEdits == true)
        #expect(d.decisionChecks.first == DecisionCheckDraft(own))
        d.decisionChecks.toggle(lowValue)
        #expect(d.decisionChecks.switchedOn(lowValue.id) == nil)
        guard case .array(let kept)? = try saved(d, repo) else {
            Issue.record("switching a built-in off wasn't saved")
            return
        }
        #expect(kept.map { $0["name"] } == [.string("Logs")])
        d.decisionChecks.toggle(lowValue)
        let edited = try #require(d.decisionChecks.switchedOn(lowValue.id))
        #expect(edited.definition == "Mine.")

        d.decisionChecks.edit(lowValue.id) { $0.definition = nil }
        // The same as it was opened, so there is nothing to send.
        #expect(try saved(d, repo) == nil)
    }

    @Test func aBuiltInFromANewerVersionIsShownAsOne() {
        let later = DecisionCheck(name: "Claims", question: "Any?", builtin: "later")
        let own = DecisionCheck(name: "Logs", question: "Any?")
        let on = DecisionCheck(name: lowValue.name, question: "Q?", builtin: lowValue.id)
        let drafts = [later, own, on].map(DecisionCheckDraft.init)
        #expect(drafts.unknown(to: [lowValue]).map(\.name) == ["Claims"])
    }

    @Test func aNewerVersionsBuiltInSwitchedOffStaysListedUntilSaved() throws {
        let repo = repo([DecisionCheck(name: "Claims", question: "Any?", builtin: "later")])
        var d = ReposRules.Draft(repo)
        d.decisionChecks.toggle(id: "later")
        #expect(d.decisionChecks.unknown(to: [lowValue]).map(\.off) == [true])
        #expect(try saved(d, repo) == .array([]))
    }
}

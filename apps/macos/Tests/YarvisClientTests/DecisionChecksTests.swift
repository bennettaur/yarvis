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
        #expect(covers(passed: 0, binary: 0) == "No changed file matches its paths.")
    }

    @Test func savesTheChecksOnlyWhenTheyChanged() throws {
        var repo = Repo(id: "r", name: "n", owner: "o", repo: "r", cloneUrl: "u")
        repo.decisionChecks = [DecisionCheck(name: "Logs", question: "Any?", paths: ["src/**", "docs/**"])]
        var d = ReposRules.Draft(repo)
        #expect(d.decisionChecks[0].paths == "src/**\ndocs/**")
        #expect(try ReposRules.update(d, latest: repo).get().json["decisionChecks"] == nil)
        d.decisionChecks[0].paths = "src/**\n"
        #expect(try ReposRules.update(d, latest: repo).get().json["decisionChecks"] == .array([.object([
            "name": .string("Logs"), "question": .string("Any?"), "paths": .array([.string("src/**")]),
        ])]))
    }
}

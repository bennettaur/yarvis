import Testing
@testable import YarvisClient

private func draft(_ id: String, _ path: String, _ line: Int = 1, headSha: String = "h") -> ReviewDraft {
    ReviewDraft(id: id, source: "verification", label: "Risk", path: path, line: line, headSha: headSha,
                title: id, body: "b", editedBody: nil, status: "open", outcome: nil, stale: false)
}

@Suite struct ReviewItemStepsTests {
    private let paths = ["a", "b", "c"]
    private let drafts = [draft("a1", "a"), draft("b1", "b"), draft("b2", "b", 5), draft("c1", "c")]

    private func step(_ cursor: String?, order: [String]? = nil, path: String? = nil, forward: Bool = true) -> String? {
        let cursor = cursor.map { DraftCursor(id: $0, path: "b", order: order ?? drafts.map(\.id)) }
        return stepDraft(drafts, cursor: cursor, paths: paths, path: path, forward: forward)?.id
    }

    @Test func draftsGoInFileOrderThenByLine() {
        let mixed = [draft("c1", "c"), draft("b2", "b", 5), draft("old", "a", headSha: "x"), draft("b1", "b"),
                     draft("gone", "z")]
        #expect(draftsInFileOrder(mixed, paths: paths, headSha: "h").map(\.id) == ["b1", "b2", "c1"])
    }

    @Test func stepsFromTheCursorAndWraps() {
        #expect(step("b1") == "b2")
        #expect(step("b1", forward: false) == "a1")
        #expect(step("c1") == "a1")
        #expect(step("a1", forward: false) == "c1")
    }

    @Test func goesOnFromADroppedDraftsPlace() {
        #expect(step("x", order: ["a1", "b1", "x", "b2", "c1"]) == "b2")
        #expect(step("x", order: ["a1", "b1", "x", "b2", "c1"], forward: false) == "b1")
        #expect(step("x", order: ["x"]) == "a1")
    }

    @Test func withNoCursorStartsAtTheFileOnScreen() {
        #expect(step(nil) == "a1")
        #expect(step(nil, forward: false) == "c1")
        #expect(step(nil, path: "b") == "b1")
        #expect(step(nil, path: "b", forward: false) == "b2")
        #expect(step(nil, path: "unlisted") == "a1")
        #expect(stepDraft([drafts[0]], cursor: nil, paths: paths, path: "c", forward: true)?.id == "a1")
        #expect(stepDraft([], cursor: nil, paths: paths, path: "c", forward: true) == nil)
    }

    private func take(_ steps: [Bool], cursor: String? = nil, focused: String? = nil, path: String? = nil) -> String? {
        let cursor = cursor.map { id in
            DraftCursor(id: id, path: drafts.first { $0.id == id }?.path ?? "a", order: drafts.map(\.id))
        }
        return takeDraftSteps(steps, drafts: drafts, cursor: cursor, focused: focused, paths: paths, path: path)?.id
    }

    @Test func pressesGoOnFromTheOutlinedDraftOrTheLastPlace() {
        #expect(take([true, true], focused: "a1") == "b2")
        #expect(take([true, false], focused: "b1") == "b1")
        #expect(take([true], cursor: "a1", focused: "b2", path: "b") == "c1")
        #expect(take([true], cursor: "b1", path: "b") == "b2")
        #expect(take([true], cursor: "b1") == "b2")
    }

    @Test func openingAnotherFileByHandStartsThere() {
        #expect(take([true], cursor: "a1", path: "c") == "c1")
        #expect(takeDraftSteps([true], drafts: [], cursor: nil, focused: nil, paths: paths, path: nil) == nil)
    }

    @Test func findingsWrapAndGoOnFromWhereOneFoldedAway() {
        let shown = ["a", "b", "c"]
        #expect(stepFinding(shown, from: nil, place: nil, forward: true) == "a")
        #expect(stepFinding(shown, from: nil, place: nil, forward: false) == "c")
        #expect(stepFinding(shown, from: "c", place: 0, forward: true) == "a")
        #expect(stepFinding(shown, from: "a", place: nil, forward: false) == "c")
        #expect(stepFinding(shown, from: "gone", place: 1, forward: true) == "b")
        #expect(stepFinding(shown, from: "gone", place: 1, forward: false) == "a")
        #expect(stepFinding(shown, from: "gone", place: 3, forward: true) == "a")
        #expect(stepFinding(shown, from: "gone", place: 0, forward: false) == "c")
        #expect(stepFinding([String](), from: "a", place: 0, forward: true) == nil)
    }
}

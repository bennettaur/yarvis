import Foundation
import Testing
@testable import YarvisClient

private let head1 = String(repeating: "1", count: 40)
private let head2 = String(repeating: "2", count: 40)

private func ref(_ n: Int) -> PrRef { .github(owner: "o", repo: "r", number: n) }

private func entry(_ n: Int, _ head: String, ready: Bool = true, method: MergeMethod = .squash) -> MergeQueueEntry {
    MergeQueueEntry(summary: PrSummary(ref: ref(n), title: "pr \(n)", url: "https://github.com/o/r/pull/\(n)", author: "me",
                                       draft: false, state: "open", createdAt: "", updatedAt: ""),
                    headSha: head, mergeMethod: method, ready: ready,
                    blockers: ready ? [] : [MergeBlocker(kind: "draft", label: "Draft")])
}

private func queue(_ entries: MergeQueueEntry...) -> MergeQueue { MergeQueue(entries: entries, truncated: false) }

private func begin(_ state: inout MergeQueueState) throws -> Int {
    let run = state.startLoad(at: 0)
    return try #require(run)
}

private func loadedState(_ queue: MergeQueue) throws -> MergeQueueState {
    var state = MergeQueueState()
    let run = try begin(&state)
    state.loaded(run, queue)
    return state
}

private func client(_ body: String, status: Int = 200) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: URL(string: "https://yarvis.test")!, token: "tok", session: session), id)
}

@Suite struct MergeQueueAPITests {
    @Test func theQueueReadsEachPrBesideItsVerdict() async throws {
        let pr = #""title":"t","url":"u","owner":"o","repo":"r","author":"me","draft":false,"state":"open","createdAt":"c","updatedAt":"d","baseRef":"main""#
        let (c, id) = client(#"""
        {"truncated":true,"entries":[
          {"number":1,\#(pr),"headSha":"\#(head1)","mergeMethod":"SQUASH","ready":true,"blockers":[]},
          {"number":3,\#(pr),"headSha":"\#(head2)","mergeMethod":null,"ready":false,"stackedOn":1,
           "blockers":[{"kind":"a_kind_from_a_newer_server","label":"Stacked on #1, which hasn't merged"}]}]}
        """#)
        let queue = try await c.mergeQueue()
        let (req, _) = try #require(StubProtocol.recorded(id).last)
        #expect(req.httpMethod == "GET")
        #expect(req.url?.path == "/api/sidecar/api/github/merge-queue")
        #expect(queue.truncated)
        #expect(queue.ready.map(\.summary.ref) == [ref(1)])
        #expect(queue.ready.first?.headSha == head1)
        #expect(queue.ready.first?.mergeMethod == .squash)
        #expect(queue.blocked.map(\.summary.ref) == [ref(3)])
        #expect(queue.blocked.first?.mergeMethod == nil)
        #expect(queue.blocked.first?.blockers.map(\.label) == ["Stacked on #1, which hasn't merged"])
    }

    @Test func aMergeSendsThePrsInOrderPinnedToTheirHeads() async throws {
        let (c, id) = client(#"""
        {"merged":[{"owner":"o","repo":"r","number":2}],
         "stopped":{"owner":"o","repo":"r","number":1,"reason":"Checks failing"}}
        """#)
        let result = try await c.mergeQueued([entry(2, head2), entry(1, head1)])
        let sent = StubProtocol.recorded(id)
        #expect(sent.count == 1)
        let (req, body) = try #require(sent.last)
        #expect(req.httpMethod == "POST")
        #expect(req.url?.path == "/api/sidecar/api/github/merge-queue/merge")
        #expect(req.timeoutInterval >= 15 * 60)
        #expect(bodyJSON(body) == .object(["prs": .array([
            .object(["owner": .string("o"), "repo": .string("r"), "number": .number(2), "headSha": .string(head2)]),
            .object(["owner": .string("o"), "repo": .string("r"), "number": .number(1), "headSha": .string(head1)]),
        ])]))
        #expect(result == QueueMergeResult(merged: [ref(2)], stopped: .init(ref: ref(1), reason: "Checks failing")))
    }

    @Test func aRefusedMergeKeepsTheServersReason() async {
        let (c, _) = client(#"{"error":"expected a commit sha"}"#, status: 400)
        do {
            _ = try await c.mergeQueued([entry(1, head1)])
            Issue.record("expected the merge to be refused")
        } catch {
            #expect(queueMergeFailure(error) == "expected a commit sha")
        }
    }

    @Test func aMergeSignsOutOnA401() async throws {
        let (session, _) = StubProtocol.session { _, _ in (401, json(#"{"error":"sign in first"}"#)) }
        let lost = Counter()
        let c = YarvisClient(baseURL: URL(string: "https://yarvis.test")!, token: "t", session: session,
                             onUnauthorized: { lost.bump() })
        await #expect(throws: YarvisError.unauthorized) { _ = try await c.mergeQueued([entry(1, head1)]) }
        #expect(lost.value == 1)
    }

    @Test func aRunThatMergedEverythingHasNoStop() async throws {
        let (c, _) = client(#"{"merged":[{"owner":"o","repo":"r","number":1}],"stopped":null}"#)
        #expect(try await c.mergeQueued([entry(1, head1)]) == QueueMergeResult(merged: [ref(1)], stopped: nil))
    }
}

@Suite struct MergeQueueLogicTests {
    @Test func theResultSaysWhatMergedAndWhereItStopped() {
        let stopped = QueueMergeResult.Stopped(ref: ref(3), reason: "Checks failing")
        #expect(QueueMergeResult(merged: [ref(1), ref(2)], stopped: nil).message == "Merged #1, #2.")
        #expect(QueueMergeResult(merged: [ref(1)], stopped: stopped).message == "Merged #1. Stopped at #3: Checks failing")
        #expect(QueueMergeResult(merged: [], stopped: stopped).message == "Nothing merged. Stopped at #3: Checks failing")
    }

    @Test func theButtonAndConfirmCountThePrs() {
        #expect(mergeQueueButtonLabel(ready: 1, merging: false) == "Merge")
        #expect(mergeQueueButtonLabel(ready: 3, merging: false) == "Merge all 3")
        #expect(mergeQueueButtonLabel(ready: 3, merging: true) == "Merging…")
        #expect([MergeMethod.merge, .squash, .rebase].map(\.queueLabel) == ["merge commit", "squash", "rebase"])
        #expect(mergeQueueConfirmation(ready: 1) == "Merge this PR?")
        #expect(mergeQueueConfirmation(ready: 3) == "Merge these 3 PRs, in order?")
    }

    @Test func nothingMergesUntilConfirmedAndOnlyOnce() throws {
        var state = try loadedState(queue(entry(2, head2), entry(1, head1), entry(3, head1, ready: false)))
        let unasked = state.startMerge(at: 20, doubleClick: 0.5)
        #expect(unasked == nil)
        state.askToMerge(at: 10)
        state.cancelMerge(at: 20, doubleClick: 0.5)
        let cancelled = state.startMerge(at: 20, doubleClick: 0.5)
        #expect(cancelled == nil)
        state.askToMerge(at: 10)
        let confirmed = state.startMerge(at: 20, doubleClick: 0.5)
        #expect(confirmed == [entry(2, head2), entry(1, head1)])
        #expect(state.merging)
        state.askToMerge(at: 10)
        let second = state.startMerge(at: 20, doubleClick: 0.5)
        #expect(second == nil)
    }

    @Test func thereIsNothingToConfirmWithNoReadyPr() throws {
        var state = try loadedState(queue(entry(3, head1, ready: false)))
        state.askToMerge(at: 10)
        #expect(!state.confirming)
    }

    @Test func aReloadThatChangesTheReadyPrsWithdrawsTheConfirm() throws {
        var state = try loadedState(queue(entry(1, head1)))
        state.askToMerge(at: 10)
        var run = try begin(&state)
        state.loaded(run, queue(entry(1, head1), entry(3, head1, ready: false)))
        #expect(state.confirming)
        run = try begin(&state)
        state.loaded(run, queue(entry(1, head2)))
        #expect(!state.confirming)
    }

    @Test func aLoadFromBeforeTheMergeIsDropped() throws {
        var state = try loadedState(queue(entry(1, head1)))
        let stale = try begin(&state)
        state.askToMerge(at: 10)
        _ = state.startMerge(at: 20, doubleClick: 0.5)
        let whileMerging = state.startLoad(at: 0)
        #expect(whileMerging == nil)
        state.merged(QueueMergeResult(merged: [ref(1)], stopped: nil))
        let fresh = try begin(&state)
        state.loaded(fresh, queue())
        state.loaded(stale, queue(entry(1, head1)))
        #expect(state.queue == queue())
        #expect(state.message == "Merged #1.")
    }

    @Test func leavingDismissesAResultButNotARunStillGoing() throws {
        var state = try loadedState(queue(entry(1, head1)))
        state.askToMerge(at: 10)
        _ = state.startMerge(at: 20, doubleClick: 0.5)
        state.wentOffScreen()
        #expect(state.merging)
        state.mergeFailed("Timed out")
        #expect(state.mergeError == "Timed out")
        #expect(!state.merging)
        state.wentOffScreen()
        #expect(state.mergeError == nil)
    }

    @Test func aDoubleClickOnMergeAllDoesNotConfirm() throws {
        var state = try loadedState(queue(entry(1, head1)))
        state.askToMerge(at: 10)
        let doubleClick = state.startMerge(at: 10.3, doubleClick: 0.5)
        #expect(doubleClick == nil)
        #expect(state.confirming)
        #expect(!state.merging)
        let answer = state.startMerge(at: 10.6, doubleClick: 0.5)
        #expect(answer == [entry(1, head1)])
    }

    @Test func aDoubleClickOnMergeAllDoesNotCancelEither() throws {
        var state = try loadedState(queue(entry(1, head1)))
        state.askToMerge(at: 10)
        state.cancelMerge(at: 10.3, doubleClick: 0.5)
        #expect(state.confirming)
        state.cancelMerge(at: 10.6, doubleClick: 0.5)
        #expect(!state.confirming)
    }

    @Test func aReloadThatAddsRemovesOrReordersReadyPrsWithdrawsTheConfirm() throws {
        for changed in [queue(entry(1, head1), entry(2, head2), entry(3, head1)),
                        queue(entry(1, head1)),
                        queue(entry(2, head2), entry(1, head1))] {
            var state = try loadedState(queue(entry(1, head1), entry(2, head2)))
            state.askToMerge(at: 10)
            let run = try begin(&state)
            state.loaded(run, changed)
            #expect(!state.confirming)
        }
    }

    @Test func aNewRunClearsTheLastResult() throws {
        var state = try loadedState(queue(entry(1, head1)))
        state.askToMerge(at: 10)
        _ = state.startMerge(at: 20, doubleClick: 0.5)
        state.mergeFailed("Timed out")
        state.askToMerge(at: 30)
        _ = state.startMerge(at: 40, doubleClick: 0.5)
        #expect(state.mergeError == nil)
        state.merged(QueueMergeResult(merged: [ref(1)], stopped: nil))
        state.askToMerge(at: 50)
        _ = state.startMerge(at: 60, doubleClick: 0.5)
        #expect(state.message == nil)
    }

    @Test func comingOnScreenReadsOnlyAnOldQueueAgain() throws {
        var state = MergeQueueState()
        let first = state.cameOnScreen(at: 100)
        let whileLoading = state.cameOnScreen(at: 101)
        #expect(whileLoading == nil)
        state.loaded(try #require(first), queue(entry(1, head1)))
        let fresh = state.cameOnScreen(at: 159)
        #expect(fresh == nil)
        let old = state.cameOnScreen(at: 160)
        state.loadFailed(try #require(old), "Offline")
        let afterFailure = state.cameOnScreen(at: 161)
        state.loaded(try #require(afterFailure), queue(entry(1, head1)))

        state.askToMerge(at: 162)
        _ = state.startMerge(at: 163, doubleClick: 0.5)
        state.merged(QueueMergeResult(merged: [ref(1)], stopped: nil))
        let afterMerge = state.cameOnScreen(at: 164)
        #expect(afterMerge != nil)
    }

    @Test func onlyTheLastSectionToLeaveDismissesTheConfirmAndResult() throws {
        var state = try loadedState(queue(entry(1, head1)))
        _ = state.cameOnScreen(at: 1)
        _ = state.cameOnScreen(at: 1)
        state.askToMerge(at: 10)
        state.wentOffScreen()
        #expect(state.confirming)
        _ = state.startMerge(at: 20, doubleClick: 0.5)
        state.mergeFailed("Timed out")
        _ = state.cameOnScreen(at: 21)
        state.wentOffScreen()
        #expect(state.mergeError == "Timed out")
        state.wentOffScreen()
        #expect(state.mergeError == nil)
    }

    @Test func aMergeErrorSurvivesTheReloadThatFollows() throws {
        var state = try loadedState(queue(entry(1, head1)))
        state.askToMerge(at: 10)
        _ = state.startMerge(at: 20, doubleClick: 0.5)
        state.mergeFailed("Timed out")
        let run = try begin(&state)
        state.loaded(run, queue())
        #expect(state.mergeError == "Timed out")
    }

    @Test func theListsReloadWhenARunMergedSomethingOrMayHave() {
        var state = MergeQueueState()
        state.merged(QueueMergeResult(merged: [], stopped: .init(ref: ref(1), reason: "Checks failing")))
        #expect(state.listReloads == 0)
        state.merged(QueueMergeResult(merged: [ref(1)], stopped: nil))
        #expect(state.listReloads == 1)
        state.mergeFailed("Timed out")
        #expect(state.listReloads == 2)
    }

    @Test func aResyncLoadsNowOrWhenASectionComesOnScreen() throws {
        var state = try loadedState(queue(entry(1, head1)))
        let offScreen = state.resync(at: 1)
        #expect(offScreen == nil)
        let shown = state.cameOnScreen(at: 2)
        state.loaded(try #require(shown), queue(entry(1, head1)))
        let onScreen = state.resync(at: 3)
        #expect(onScreen != nil)
    }

    @Test func aReloadThatChangesTheMergeMethodWithdrawsTheConfirm() throws {
        var state = try loadedState(queue(entry(1, head1)))
        state.askToMerge(at: 10)
        let run = try begin(&state)
        state.loaded(run, queue(entry(1, head1, method: .merge)))
        #expect(!state.confirming)
    }

    @Test func goingOffScreenWithdrawsAnOpenConfirm() throws {
        var state = try loadedState(queue(entry(1, head1)))
        state.askToMerge(at: 10)
        state.wentOffScreen()
        #expect(!state.confirming)
        let run = state.startMerge(at: 20, doubleClick: 0.5)
        #expect(run == nil)
    }

    @Test func aStaleLoadLandingDuringAMergeChangesNothing() throws {
        var state = try loadedState(queue(entry(1, head1)))
        let stale = try begin(&state)
        state.askToMerge(at: 10)
        _ = state.startMerge(at: 20, doubleClick: 0.5)
        let before = state
        state.loaded(stale, queue(entry(2, head2)))
        #expect(state == before)
        state.loadFailed(stale, "late")
        #expect(state == before)
    }

    @Test func aFailedReloadKeepsTheQueueUntilOneWorks() throws {
        var state = try loadedState(queue(entry(1, head1)))
        let failed = try begin(&state)
        state.loadFailed(failed, "Offline")
        #expect(state.queue == queue(entry(1, head1)))
        #expect(state.loadError == "Offline")
        let worked = try begin(&state)
        state.loaded(worked, queue())
        #expect(state.loadError == nil)
    }

    @Test func aLostMergeRequestSaysSomeMayHaveMerged() {
        let maybe = "Some PRs may have merged."
        #expect(queueMergeFailure(URLError(.timedOut)).hasSuffix(maybe))
        #expect(queueMergeFailure(URLError(.networkConnectionLost)).hasSuffix(maybe))
        #expect(queueMergeFailure(YarvisError.badResponse).hasSuffix(maybe))
        #expect(queueMergeFailure(YarvisError.http(status: 502, error: "Bad gateway", detail: nil)) == "Bad gateway. \(maybe)")
        #expect(queueMergeFailure(YarvisError.http(status: 502, error: "Bad gateway.", detail: nil)) == "Bad gateway. \(maybe)")
        #expect(queueMergeFailure(YarvisError.http(status: 400, error: "Bad body", detail: nil)) == "Bad body")
        for error in [YarvisError.unauthorized, .reauthRequired, .invalidURL] {
            #expect(!queueMergeFailure(error).hasSuffix(maybe))
        }
    }
}

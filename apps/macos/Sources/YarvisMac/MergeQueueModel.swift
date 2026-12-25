import AppKit
import Observation
import YarvisClient

/// Loads and merges the My PRs tab's Ready to merge queue. The PRs page and the
/// Omni PullRequests widgets share one, so a run started in either blocks a
/// second from the other, and still shows once a widget is closed and reopened.
@MainActor @Observable
final class MergeQueueModel {
    private let client: YarvisClient
    private(set) var state = MergeQueueState()

    init(client: YarvisClient) { self.client = client }

    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }

    func load() { load(state.startLoad(at: now)) }
    func resync() { load(state.resync(at: now)) }
    func cameOnScreen() { load(state.cameOnScreen(at: now)) }
    func wentOffScreen() { state.wentOffScreen() }

    private func load(_ run: Int?) {
        guard let run else { return }
        Task { [client] in
            do {
                state.loaded(run, try await client.mergeQueue())
            } catch {
                state.loadFailed(run, error.localizedDescription)
            }
        }
    }

    func askToMerge() { state.askToMerge(at: now) }
    func cancelMerge() { state.cancelMerge(at: now, doubleClick: NSEvent.doubleClickInterval) }

    func mergeAll() {
        guard let entries = state.startMerge(at: now, doubleClick: NSEvent.doubleClickInterval) else { return }
        Task { [client] in
            do {
                state.merged(try await client.mergeQueued(entries))
            } catch {
                state.mergeFailed(queueMergeFailure(error))
            }
            load()
        }
    }
}

import AppKit
import Observation
import YarvisClient

/// Loads and merges the My PRs tab's Ready to merge queue.
@MainActor @Observable
final class MergeQueueModel {
    private let client: YarvisClient
    private(set) var state = MergeQueueState()

    init(client: YarvisClient) { self.client = client }

    func load() {
        guard let run = state.startLoad() else { return }
        Task { [client] in
            do {
                state.loaded(run, try await client.mergeQueue())
            } catch {
                state.loadFailed(run, error.localizedDescription)
            }
        }
    }

    func askToMerge() { state.askToMerge(at: ProcessInfo.processInfo.systemUptime) }
    func cancelMerge() { state.cancelMerge() }
    func wentOffScreen() { state.wentOffScreen() }

    /// `reloadLists` runs after a run that merged something, or may have.
    func mergeAll(reloadLists: @escaping @MainActor () -> Void) {
        guard let entries = state.startMerge(at: ProcessInfo.processInfo.systemUptime,
                                             doubleClick: NSEvent.doubleClickInterval) else { return }
        Task { [client] in
            do {
                let result = try await client.mergeQueued(entries)
                state.merged(result)
                if !result.merged.isEmpty { reloadLists() }
            } catch {
                state.mergeFailed(queueMergeFailure(error))
                reloadLists()
            }
            load()
        }
    }
}

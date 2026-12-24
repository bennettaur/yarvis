import Foundation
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

    func askToMerge() { state.askToMerge() }
    func cancelMerge() { state.cancelMerge() }
    func left() { state.left() }

    /// `onMerged` runs after a run that merged something, so the lists can reload.
    func mergeAll(onMerged: @escaping @MainActor () -> Void) {
        guard let entries = state.startMerge() else { return }
        Task { [client] in
            do {
                let result = try await client.mergeQueued(entries)
                state.merged(result)
                if !result.merged.isEmpty { onMerged() }
            } catch {
                state.mergeFailed(error.localizedDescription)
            }
            load()
        }
    }
}

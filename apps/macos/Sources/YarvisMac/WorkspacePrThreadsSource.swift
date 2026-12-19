import Foundation
import Observation
import YarvisClient

/// One of a workspace's pull requests, read from its provider so the
/// Comments tab can list its review threads. Only the detail is read: the
/// threads live there, and `PrThreadView` replies and resolves through it.
@MainActor @Observable
final class WorkspacePrThreadsSource: PrProviderSource {
    let client: YarvisClient
    let ref: PrRef
    /// How the PR is named in the heading and the copied text, e.g. `web #12`.
    let label: String
    private(set) var detail = Loaded<PrDetail>()

    init(client: YarvisClient, ref: PrRef, label: String) {
        self.client = client
        self.ref = ref
        self.label = label
    }

    var seen: SeenCommits { SeenCommits(headSha: detail.value?.headSha) }
    var mergePin: (head: String?, refusal: String?) { (nil, "Merging isn't offered from a workspace's comments.") }

    func loadDetail(force: Bool = false) {
        let ref = ref
        loadInto(self, \.detail, force: force, client: client) { try await $0.prDetail(ref) }
    }

    // Only thread replies and resolves run against this source; they read the detail alone.
    func loadStack(force: Bool) {}
    func invalidateLastReview() {}
    func refreshProvider() { loadDetail(force: true) }
}

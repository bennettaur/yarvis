import Foundation
import YarvisClient

/// One pull request read from its provider, as both a review workspace's
/// PR and the PRs page's detail hold it. The action bar, the conflict
/// banner and the thread views work on either through this.
@MainActor
protocol PrProviderSource: AnyObject {
    var client: YarvisClient { get }
    var ref: PrRef { get }
    var detail: Loaded<PrDetail> { get }
    /// The commits on screen, recorded with a review or comment as where the user reviewed.
    var seen: SeenCommits { get }
    /// The commit a merge is pinned to, so a push since can't merge unseen,
    /// or why there is none to pin to.
    var mergePin: (head: String?, refusal: String?) { get }
    /// Why a review or comment can't be sent now, or nil.
    var reviewRefusal: String? { get }
    /// Whether the provider has commits newer than the ones on screen.
    var hasNewerCommits: Bool { get }
    func loadDetail(force: Bool)
    func loadStack(force: Bool)
    /// A review or comment moved the last-review mark.
    func invalidateLastReview()
    /// The "↻" button: everything read from the provider again.
    func refreshProvider()
}

extension PrProviderSource {
    var reviewRefusal: String? { nil }
    var hasNewerCommits: Bool { false }
}

extension ReviewPrModel: PrProviderSource {
    var seen: SeenCommits { pr.seen }
    /// The commits the report's line numbers count in. After a refresh the old
    /// report stays on screen until the new one is read.
    var reportSeen: SeenCommits { pr.seen.at(head: checklist.value?.headSha) }
    var reviewRefusal: String? { pr.reviewRefusal }
    var hasNewerCommits: Bool {
        hasNewCommits(pr, providerHead: status.value?.headSha ?? detail.value?.headSha)
    }
    var mergePin: (head: String?, refusal: String?) { (pr.seen.headSha, nil) }
}

import Foundation
import Testing
@testable import YarvisClient

private func pr(_ n: Int, repo: String = "api", created: String = "2026-11-01T00:00:00Z",
                base: String? = nil, head: String? = nil, state: String = "open") -> PrSummary {
    PrSummary(ref: .github(owner: "o", repo: repo, number: n), title: "PR \(n)",
              url: "https://github.com/o/\(repo)/pull/\(n)", author: "sam", draft: false, state: state,
              createdAt: created, updatedAt: created, baseRef: base, headRef: head)
}

private func check(_ status: String, _ conclusion: String?) -> PrCheck {
    PrCheck(name: "c", status: status, conclusion: conclusion, url: nil)
}

@Suite struct PrsListLogicTests {
    @Test func reviewingIsGitHubOnly() {
        #expect(prsTabs(for: .github) == [.mine, .review, .reviewing, .filters])
        #expect(prsTabs(for: .azure) == [.mine, .review, .filters])
        #expect(mergeQueueShows(on: .mine, provider: .github, available: [.github, .azure]))
        #expect(!mergeQueueShows(on: .mine, provider: .azure, available: [.github, .azure]))
        #expect(!mergeQueueShows(on: .review, provider: .github, available: [.github]))
        #expect(!mergeQueueShows(on: .mine, provider: .github, available: []))
    }

    @Test func groupsAreNewestFirstWithinAndAcross() {
        let groups = groupPrsByRepo([
            pr(1, repo: "a", created: "2026-11-01T00:00:00Z"),
            pr(2, repo: "b", created: "2026-11-03T00:00:00Z"),
            pr(3, repo: "a", created: "2026-11-02T00:00:00Z"),
        ])
        #expect(groups.map(\.repo) == ["o/b", "o/a"])
        #expect(groups[1].prs.map(\.ref.number) == [3, 1])
    }

    @Test func anUnparsableDateSortsLastAndTiesKeepListOrder() {
        let groups = groupPrsByRepo([
            pr(1, repo: "a", created: "not a date"),
            pr(2, repo: "a", created: "2026-11-01T00:00:00Z"),
            pr(3, repo: "b", created: "2026-11-01T00:00:00Z"),
            pr(4, repo: "a", created: "2026-11-01T00:00:00Z"),
        ])
        #expect(groups.map(\.repo) == ["o/a", "o/b"])
        #expect(groups[0].prs.map(\.ref.number) == [2, 4, 1])
    }

    @Test func aStackNestsUnderItsBottomInStackingOrder() {
        let bottom = pr(1, created: "2026-11-01T00:00:00Z", base: "main", head: "one")
        let middle = pr(2, created: "2026-11-02T00:00:00Z", base: "one", head: "two")
        let top = pr(3, created: "2026-11-03T00:00:00Z", base: "two", head: "three")
        let alone = pr(4, base: "main", head: "other")
        let items = nestStacks([top, alone, bottom, middle])
        #expect(items.map(\.pr.ref.number) == [1, 4])
        #expect(items[0].layers.map(\.ref.number) == [2, 3])
        #expect(items[1].layers.isEmpty)
    }

    @Test func aLoopIsCutAtItsFirstListedPr() {
        let a = pr(1, base: "b", head: "a")
        let b = pr(2, base: "a", head: "b")
        let items = nestStacks([a, b])
        #expect(items.count == 1)
        #expect(items[0].pr.ref.number == 1)
        #expect(items[0].layers.map(\.ref.number) == [2])
    }

    @Test func aRowBadgeSaysTheMostPressingThing() {
        func status(_ failure: Int, _ pending: Int, _ total: Int, mergeable: Bool? = true) -> PrStatus {
            PrStatus(mergeable: mergeable, mergeableState: nil, headSha: nil,
                     checks: PrCheckCounts(total: total, success: total - failure - pending, failure: failure, pending: pending))
        }
        #expect(prRowBadge(nil) == nil)
        #expect(prRowBadge(status(1, 1, 3))?.text == "CI failing")
        #expect(prRowBadge(status(0, 1, 3))?.text == "CI running")
        #expect(prRowBadge(status(0, 0, 3, mergeable: false))?.text == "conflicts")
        #expect(prRowBadge(status(0, 0, 3))?.text == "CI passing")
        #expect(prRowBadge(status(0, 0, 0)) == nil)
        #expect(prRowBadge(status(0, 0, 0, mergeable: false))?.text == "conflicts")
        #expect(prRowBadge(status(0, 0, 3, mergeable: nil))?.text == "CI passing")
        #expect(prRowBadge(status(1, 0, 3, mergeable: false))?.tone == .failing)
    }

    @Test func aReviewingNoteSaysWhyItIsDoneOrWhatYouSaid() {
        #expect(involvementNote(PrInvolvement(summary: pr(1), merged: true, myReviewStates: [.approved])) == "merged")
        #expect(involvementNote(PrInvolvement(summary: pr(1, state: "closed"), merged: false, myReviewStates: [])) == "closed")
        #expect(involvementNote(PrInvolvement(summary: pr(1), merged: false, myReviewStates: [.approved, .changesRequested]))
            == "you requested changes")
        #expect(involvementNote(PrInvolvement(summary: pr(1), merged: false, myReviewStates: [])) == nil)
    }

    @Test func azureProblemsNameTheSecretToFixAndAMissingTokenSaysNothing() {
        #expect(azureSetupMessage(.unavailable(reason: "missing_token")) == nil)
        #expect(azureSetupMessage(.working) == nil)
        #expect(azureSetupMessage(.unavailable(reason: "missing_org_url"))?.contains("no organization URL") == true)
        #expect(githubProblemMessage(.refused("Bad token")) == "GitHub: Bad token")
        #expect(githubProblemMessage(.noToken) == nil)
    }

    @Test func aProviderThatDoesntWorkFallsBackToGitHubFirst() {
        #expect(fallbackProvider(current: .github, available: [.github]) == nil)
        #expect(fallbackProvider(current: .azure, available: [.github]) == .github)
        #expect(fallbackProvider(current: .github, available: [.azure]) == .azure)
        #expect(fallbackProvider(current: .github, available: []) == nil)
    }
}

@Suite struct PrsDetailLogicTests {
    @Test func checksCountALegacyPendingAsPending() {
        let checks = [check("COMPLETED", "SUCCESS"), check("COMPLETED", "SKIPPED"), check("COMPLETED", "FAILURE"),
                      check("IN_PROGRESS", nil), check("COMPLETED", "PENDING")]
        #expect(checksSummary(checks) == "2 passing · 1 failing · 2 pending")
        #expect(checksSummary([]) == "")
    }

    @Test func reviewersSummaryLeavesOutDismissed() {
        let reviewers = [PrReviewer(login: "a", state: .approved, isRequested: false),
                         PrReviewer(login: "b", state: .pending, isRequested: true),
                         PrReviewer(login: "c", state: .dismissed, isRequested: false)]
        #expect(reviewersSummary(reviewers) == "1 approved · 1 pending")
    }

    private func entry(_ n: Int, needsUpdate: Bool = false) -> StackEntry {
        StackEntry(ref: .github(owner: "o", repo: "api", number: n), number: n, title: "L\(n)", url: "", baseRef: "",
                   headRef: "b\(n)", state: n == 0 ? "none" : "open", merged: false, draft: false, queued: false,
                   checks: PrCheckCounts(total: 0, success: 0, failure: 0, pending: 0), reviewDecision: nil,
                   isCurrent: nil, needsUpdate: needsUpdate, statusKnown: true)
    }

    @Test func aStackSummaryPlacesTheLayerByRef() {
        let stack = PrStack(trunk: "main", entries: [entry(1), entry(2, needsUpdate: true), entry(3)], stackNumber: nil,
                            truncated: false)
        #expect(isStacked(stack))
        #expect(stackSummary(stack, current: .github(owner: "o", repo: "api", number: 2))
            == "3 PRs · you are 2 of 3 from the trunk · 1 needs restack")
        #expect(!isStacked(PrStack(trunk: "main", entries: [entry(1)], stackNumber: nil, truncated: false)))
    }

    @Test func aLayerWithNoPrOrNoStatusSaysSo() {
        #expect(stackEntryGlance(entry(0)) == .noPr)
        var unknown = entry(1)
        unknown.statusKnown = false
        #expect(stackEntryGlance(unknown) == .unknown)
        var queued = entry(1)
        queued.queued = true
        #expect(stackEntryGlance(queued) == .queued)
        #expect(stackEntryGlance(entry(1)) == .open)
    }

    @Test func theSinceReviewNoteNeedsAMarkAndMovement() {
        let mark = ReviewMark(headSha: "h", baseSha: nil, mergeBaseSha: nil, source: "review", createdAt: "c")
        func answer(_ since: ProviderReviewMark.Since?) -> ProviderReviewMark {
            ProviderReviewMark(mark: mark, headSha: "n", since: since)
        }
        #expect(sinceReviewNoteText(nil) == nil)
        #expect(sinceReviewNoteText(ProviderReviewMark(mark: nil, headSha: "n", since: .init(exists: true, commits: 3, rewritten: false))) == nil)
        #expect(sinceReviewNoteText(answer(.init(exists: true, commits: 0, rewritten: false))) == nil)
        #expect(sinceReviewNoteText(answer(.init(exists: true, commits: 1, rewritten: false))) == "1 new commit since your review.")
        #expect(sinceReviewNoteText(answer(.init(exists: true, commits: nil, rewritten: false)))
            == "New commits since your last review.")
        #expect(sinceReviewNoteText(answer(.init(exists: true, commits: 2, rewritten: true))) == "Force-pushed since your last review.")
        #expect(sinceReviewNoteText(answer(.init(exists: false, commits: nil, rewritten: true)))
            == "Rewritten since your last review — the commit you reviewed is gone.")
    }

    @Test func fileCountsSkipThreadsWithNoLine() {
        let threads = [
            PrThread(id: "1", path: "a.ts", line: 3, comments: [PrComment(id: "c", author: "x", body: "", createdAt: ""),
                                                                 PrComment(id: "d", author: "x", body: "", createdAt: "")]),
            PrThread(id: "2", path: "a.ts", line: nil, comments: [PrComment(id: "e", author: "x", body: "", createdAt: "")]),
        ]
        #expect(prFileCommentCounts(threads) == ["a.ts": 2])
    }

    @Test func filesFollowTheTreesOrder() {
        let files = ["z.ts", "src/b.ts", "src/a.ts"].map { PrFile(filename: $0, status: "modified", additions: 0, deletions: 0) }
        #expect(prFileOrder(files) == ["src/a.ts", "src/b.ts", "z.ts"])
    }

    @Test func fileStatusLettersFallBackToADot() {
        #expect(["added", "removed", "modified", "renamed", "copied", ""].map(prFileStatusLetter)
            == ["A", "D", "M", "R", "•", "•"])
    }

    @Test func aMergePinsTheDiffsHeadOnlyWhenEveryFileIsListed() throws {
        func files(_ incomplete: Bool) throws -> PrFileSet {
            try JSONDecoder().decode(PrFileSet.self, from: Data(#"{"headSha":"abc","files":[],"incomplete":\#(incomplete)}"#.utf8))
        }
        let whole = prsMergePin(try files(false), provider: .github)
        #expect(whole.head == "abc" && whole.refusal == nil)
        let partial = prsMergePin(try files(true), provider: .github)
        #expect(partial.head == nil && partial.refusal == tooManyFilesToMerge)
        let none = prsMergePin(nil, provider: .github)
        #expect(none.head == nil && none.refusal == nil)
    }

    private func diff(at head: String?) -> PrDiffCommit {
        var diff = PrDiffCommit()
        diff.loaded(PrFileSet(headSha: head, files: [], incomplete: false))
        return diff
    }

    @Test func aPushLeavesTheDiffsCommitUntilTheNewOnesAreLoaded() {
        var diff = diff(at: "old")
        let current = diff.admits(polled: "old", shown: "old")
        #expect(current)
        #expect(diff.newCommitsText(shown: "old", provider: .github) == nil)

        let pushed = diff.admits(polled: "new", shown: "old")
        #expect(!pushed)
        #expect(diff.head == "old")
        #expect(diff.hasNewCommits(shown: "old"))
        let text = diff.newCommitsText(shown: "old", provider: .github)
        #expect(text?.contains("stays at old until") == true)
        #expect(text?.contains("checks") == false)

        diff.loaded(PrFileSet(headSha: "new", files: [], incomplete: false))
        #expect(diff.head == "new")
        #expect(diff.newCommitsText(shown: "new", provider: .github) == nil)
    }

    @Test func aDetailReadAfterAReviewIsLabelledAsNewer() {
        var diff = diff(at: "old")
        #expect(diff.differs(from: "new"))
        #expect(diff.newCommitsText(shown: "new", provider: .github)?
            .contains("checks and reviews shown are for the new commits") == true)
        // Polls go on updating a detail that is already for the new commit.
        let sameAsShown = diff.admits(polled: "new", shown: "new")
        #expect(sameAsShown)
        let newerStill = diff.admits(polled: "newer", shown: "new")
        #expect(!newerStill)
        #expect(diff.head == "old")
    }

    @Test func anAzureVoteIsSaidToCoverTheNewCommits() {
        let text = diff(at: "old").newCommitsText(shown: "new", provider: .azure)
        #expect(text?.contains("diff stays at old") == true)
        #expect(text?.contains("vote covers the whole PR, so load them") == true)
        #expect(text?.contains("anything you approve") == false)
        #expect(diff(at: "old").hasNewCommits(shown: "new"))
        #expect(!diff(at: "old").hasNewCommits(shown: "old"))
    }

    @Test func aDiffWithNoCommitCantBeReviewed() {
        #expect(diff(at: "old").reviewRefusal == nil)
        let unknown = diff(at: nil)
        #expect(unknown.reviewRefusal != nil)
        for provider in [PrProvider.github, .azure] {
            #expect(unknown.newCommitsText(shown: "new", provider: provider)?.contains("Reload it") == true)
        }
        // Still loading: nothing to reload yet, and nothing to review.
        #expect(PrDiffCommit().reviewRefusal != nil)
        #expect(PrDiffCommit().newCommitsText(shown: "new", provider: .github) == nil)
    }

    @Test func aServerThatCantNameTheCommitIsToBeUpdatedNotReloaded() {
        var old = PrDiffCommit()
        old.loaded(PrFileSet(headSha: nil, files: [], incomplete: false, outdatedServer: true))
        #expect(old.reviewRefusal == outdatedServerRefusal)
        #expect(old.newCommitsText(shown: "new", provider: .azure) == outdatedServerRefusal)
        #expect(old.loadLabel == nil)
        #expect(diff(at: nil).loadLabel == "Reload the diff")
        #expect(diff(at: "old").loadLabel == "Load new commits")
    }

    @Test func aPushUndoneByAForcePushClearsTheLine() {
        var diff = diff(at: "old")
        let pushed = diff.admits(polled: "new", shown: "old")
        #expect(!pushed)
        let undone = diff.admits(polled: "old", shown: "old")
        #expect(undone)
        #expect(diff.newCommitsText(shown: "old", provider: .github) == nil)
    }

    @Test func azureNeverHasACommitToMerge() {
        let files = PrFileSet(headSha: "abc", files: [], incomplete: false)
        #expect(prsMergePin(files, provider: .github).head == "abc")
        #expect(prsMergePin(files, provider: .azure).head == nil)
    }

    @Test func fileLinksComeFromThePrsOwnLink() {
        #expect(prFileURL(prUrl: "https://github.com/o/api/pull/12/files", provider: .github, headSha: "abc",
                          path: "src/a b.ts") == "https://github.com/o/api/blob/abc/src/a%20b.ts")
        #expect(prFileURL(prUrl: "https://dev.azure.com/acme/P/_git/web/pullrequest/7", provider: .azure, headSha: "abc",
                          path: "src/a.ts") == "https://dev.azure.com/acme/P/_git/web?path=%2Fsrc%2Fa.ts&version=GCabc")
        #expect(prFileURL(prUrl: "https://github.com/o/api/pull/12", provider: .github, headSha: "", path: "a") == nil)
        #expect(prFileURL(prUrl: "https://github.com/o/api", provider: .github, headSha: "abc", path: "a") == nil)
        #expect(prFileURL(prUrl: "https://github.com/o/api/pull/12", provider: .github, headSha: "abc", path: "../a") == nil)
    }
}

@Suite struct PrsPlaceTests {
    @Test func aPlaceRoundTrips() throws {
        let place = PrsPlace(provider: .github, tab: .reviewing, selected: pr(1))
        #expect(PrsPlace.restored(from: try JSONEncoder().encode(place)) == place)
    }

    @Test func nothingOrJunkRestoresTheDefault() {
        #expect(PrsPlace.restored(from: nil) == PrsPlace())
        #expect(PrsPlace.restored(from: Data("nope".utf8)) == PrsPlace())
    }

    @Test func aPrTheSavedProviderCantReadIsDropped() throws {
        let other = PrsPlace(provider: .azure, tab: .mine, selected: pr(1))
        #expect(PrsPlace.restored(from: try JSONEncoder().encode(other)).selected == nil)
        var bad = pr(1)
        bad.url = "javascript:alert(1)"
        let unsafe = PrsPlace(provider: .github, tab: .mine, selected: bad)
        #expect(PrsPlace.restored(from: try JSONEncoder().encode(unsafe)).selected == nil)
    }
}

@Suite struct PrsKeyboardLogicTests {
    @Test func filterMatchesTitleRepoAuthorAndNumberIgnoringCase() {
        var a = pr(12, repo: "api")
        a.title = "Fix Login redirect"
        var b = pr(7, repo: "web")
        b.author = "robin"
        let prs = [a, b]
        #expect(filterPrs(prs, query: "login").map(\.ref.number) == [12])
        #expect(filterPrs(prs, query: "o/WEB").map(\.ref.number) == [7])
        #expect(filterPrs(prs, query: "robin").map(\.ref.number) == [7])
        #expect(filterPrs(prs, query: "#12").map(\.ref.number) == [12])
    }

    @Test func everyWordHasToMatchAndABlankQueryKeepsAll() {
        var a = pr(1)
        a.title = "Add retry"
        var b = pr(2)
        b.title = "Add cache"
        #expect(filterPrs([a, b], query: "add retry").map(\.ref.number) == [1])
        #expect(filterPrs([a, b], query: "  ").map(\.ref.number) == [1, 2])
    }

    @Test func visibleOrderSkipsFoldedReposAndPutsLayersAfterTheirBottom() {
        let prs = [
            pr(1, repo: "a", created: "2026-11-01T00:00:00Z", base: "main", head: "one"),
            pr(2, repo: "a", created: "2026-11-02T00:00:00Z", base: "one", head: "two"),
            pr(3, repo: "b", created: "2026-11-03T00:00:00Z"),
        ]
        #expect(visiblePrOrder(prs, collapsed: []).map(\.ref.number) == [3, 1, 2])
        #expect(visiblePrOrder(prs, collapsed: ["o/b"]).map(\.ref.number) == [1, 2])
    }

    @Test func stepSelectionHoldsAtTheEnds() {
        let items = ["a", "b", "c"]
        #expect(stepSelection(items, from: "b", by: 1) == "c")
        #expect(stepSelection(items, from: "c", by: 1) == "c")
        #expect(stepSelection(items, from: "a", by: -1) == "a")
    }

    @Test func stepSelectionStartsAtAnEndWithNothingPicked() {
        let items = ["a", "b", "c"]
        #expect(stepSelection(items, from: nil, by: 1) == "a")
        #expect(stepSelection(items, from: nil, by: -1) == "c")
        #expect(stepSelection(items, from: "gone", by: 1) == "a")
        #expect(stepSelection([], from: "a", by: 1) == nil)
    }

    @Test func nextUnviewedLooksAfterThePickThenWraps() {
        let order = ["a", "b", "c", "d"]
        #expect(nextUnviewedFile(order, viewed: ["c"], after: "b") == "d")
        #expect(nextUnviewedFile(order, viewed: ["d"], after: "c") == "a")
        #expect(nextUnviewedFile(order, viewed: [], after: nil) == "a")
        #expect(nextUnviewedFile(order, viewed: ["a"], after: "gone") == "b")
    }

    @Test func nextUnviewedComesBackToThePickAndIsNilWhenAllViewed() {
        let order = ["a", "b"]
        #expect(nextUnviewedFile(order, viewed: ["b"], after: "a") == "a")
        #expect(nextUnviewedFile(order, viewed: ["a", "b"], after: "a") == nil)
        #expect(nextUnviewedFile([], viewed: [], after: nil) == nil)
    }
}

@Suite struct RecentPrsTests {
    private func viewed(_ number: Int, title: String) -> String {
        #"{"id":"e","type":"pr.viewed","occurredAt":"2026-12-01T00:00:00Z","payload":{"ref":{"provider":"github","owner":"o","repo":"api","number":\#(number)},"title":"\#(title)","url":"https://github.com/o/api/pull/\#(number)"}}"#
    }

    private func events(_ rows: [String]) throws -> [EventRecord] {
        try JSONDecoder().decode([EventRecord].self, from: Data("[\(rows.joined(separator: ","))]".utf8))
    }

    @Test func listsEachPrOnceAtItsNewestView() throws {
        let rows = [viewed(2, title: "Renamed"), viewed(1, title: "One"), viewed(2, title: "Old")]
        #expect(try recentPrs(from: events(rows)).map(\.title) == ["Renamed", "One"])
    }

    @Test func takesTheTitleFromAnOlderViewWhenTheNewestHasNone() throws {
        let rows = [viewed(1, title: ""), viewed(2, title: ""), viewed(1, title: "Loaded")]
        #expect(try recentPrs(from: events(rows)).map(\.title) == ["Loaded", "PR #2"])
    }

    @Test func readsAnAzureRef() throws {
        let row = #"{"id":"a","type":"pr.viewed","occurredAt":"2026-12-01T00:00:00Z","payload":{"ref":{"provider":"azure","org":"acme","project":"Shop","repo":"web","prId":42},"title":"Cart"}}"#
        let ref = PrRef.azure(org: "acme", project: "Shop", repo: "web", prId: 42)
        #expect(try recentPrs(from: events([row])) == [RecentPr(ref: ref, title: "Cart")])
    }

    @Test func keepsTheNewestFewAndSkipsUnreadableEvents() throws {
        let bad = #"{"id":"b","type":"pr.viewed","occurredAt":"2026-12-01T00:00:00Z","payload":{"title":"no ref"}}"#
        let rows = [bad] + (1...15).map { viewed($0, title: "PR \($0)") }
        let prs = try recentPrs(from: events(rows))
        #expect(prs.count == recentPrsLimit)
        #expect(prs.first?.title == "PR 1")
    }
}

@Suite struct PrFilterSearchTests {
    @Test func eachStateSaysWhatIsShowing() {
        var search = PrFilterSearch()
        #expect(search.message == "Pick a filter to list its PRs.")
        let run = search.start("a")
        #expect(search.activeId == "a")
        #expect(search.message == "Searching…")
        search.finish(run, [])
        #expect(search.message == "No PRs match this filter.")
        #expect(search.results == nil)
        search.finish(search.start("a"), [pr(1)])
        #expect(search.message == nil)
        #expect(search.results == [pr(1)])
    }

    @Test func anotherFiltersResultsAreHiddenWhileSearching() {
        var search = PrFilterSearch()
        search.finish(search.start("a"), [pr(1)])
        _ = search.start("b")
        #expect(search.results == nil)
        #expect(search.message == "Searching…")
    }

    @Test func aSlowEarlierSearchCannotReplaceANewerOne() {
        var search = PrFilterSearch()
        let slow = search.start("a")
        let quick = search.start("b")
        search.finish(slow, [pr(1)])
        #expect(search.isSearching)
        search.finish(quick, [pr(2)])
        search.finish(slow, [pr(1)])
        search.fail(slow, "late")
        #expect(search.activeId == "b")
        #expect(search.results == [pr(2)])
        #expect(search.error == nil)
    }

    @Test func clearingDropsTheSearchInFlight() {
        var search = PrFilterSearch()
        let run = search.start("a")
        search.clear()
        search.finish(run, [pr(1)])
        #expect(search.activeId == nil)
        #expect(search.message == "Pick a filter to list its PRs.")
    }

    @Test func onlyDeletingTheShownFilterClearsIt() {
        var search = PrFilterSearch()
        let run = search.start("a")
        search.deleted("b")
        #expect(search.activeId == "a")
        search.deleted("a")
        search.finish(run, [pr(1)])
        #expect(search.activeId == nil)
        #expect(search.results == nil)
    }

    @Test func aFailureShowsInPlaceOfResultsUntilTheNextSearch() {
        var search = PrFilterSearch()
        search.finish(search.start("a"), [pr(1)])
        search.fail(search.start("b"), "Bad query")
        #expect(search.error == "Bad query")
        #expect(search.message == nil)
        #expect(search.results == nil)
        search.finish(search.start("a"), [pr(1)])
        #expect(search.error == nil)
        #expect(search.results == [pr(1)])
    }

    @Test func anAddedFilterIsSearchedFor() throws {
        var search = PrFilterSearch()
        search.finish(search.start("a"), [pr(1)])
        let adding = search.startAdd()
        let started = search.added("new", since: adding)
        let run = try #require(started)
        #expect(search.activeId == "new")
        #expect(search.message == "Searching…")
        search.finish(run, [pr(2)])
        #expect(search.results == [pr(2)])
    }

    @Test func anAddedFilterIsNotSearchedForOnceTheUserMovedOn() {
        var picked = PrFilterSearch()
        var adding = picked.startAdd()
        let run = picked.start("b")
        var started = picked.added("new", since: adding)
        #expect(started == nil)
        picked.finish(run, [pr(1)])
        #expect(picked.activeId == "b")
        #expect(picked.results == [pr(1)])

        var switched = PrFilterSearch()
        adding = switched.startAdd()
        switched.clear()
        started = switched.added("new", since: adding)
        #expect(started == nil)
        #expect(switched.activeId == nil)
    }

    @Test func aFailedAddLeavesTheResultsUp() {
        var search = PrFilterSearch()
        let run = search.start("a")
        let adding = search.startAdd()
        search.failToAdd("Name taken", since: adding)
        search.finish(run, [pr(1)])
        #expect(search.addError == "Name taken")
        #expect(search.error == nil)
        #expect(search.results == [pr(1)])
        _ = search.startAdd()
        #expect(search.addError == nil)
    }

    @Test func aFailedAddShowsAfterPickingOrDeletingAnotherFilter() {
        var search = PrFilterSearch()
        let adding = search.startAdd()
        search.finish(search.start("b"), [pr(1)])
        search.failToAdd("Name taken", since: adding)
        #expect(search.addError == "Name taken")
        #expect(search.results == [pr(1)])

        let again = search.startAdd()
        search.deleted("b")
        search.failToAdd("Name taken", since: again)
        #expect(search.addError == "Name taken")
    }

    @Test func aFailedAddIsDroppedOnceTheProviderChanged() {
        var search = PrFilterSearch()
        let adding = search.startAdd()
        search.clear()
        search.failToAdd("Name taken", since: adding)
        #expect(search.addError == nil)

        let again = search.startAdd()
        search.failToAdd("Name taken", since: again)
        #expect(search.addError == "Name taken")
        _ = search.start("b")
        #expect(search.addError == nil)
    }
}

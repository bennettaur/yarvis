import Foundation
import Testing
@testable import YarvisClient

private func workspace(_ id: String, _ name: String, repos: [String] = ["yarvis"], status: String = "active",
                       prs: [WorkspaceSummaryPr] = []) -> WorkspaceSummary {
    WorkspaceSummary(id: id, name: name, status: status, rootPath: "/ws/\(id)", repoNames: repos,
                     slug: name.lowercased().replacingOccurrences(of: " ", with: "-"), prs: prs)
}

private func review(_ id: String, _ name: String, _ prTitles: [String], status: String = "active") -> ReviewWorkspace {
    ReviewWorkspace(id: id, name: name, status: status, prs: prTitles.enumerated().map { i, title in
        ReviewWorkspacePr(id: "\(id)-pr\(i)", workspaceId: id,
                          ref: .github(owner: "acme", repo: "api", number: i + 10), title: title, author: "octo")
    })
}

private let workspaces = [
    workspace("w1", "Auth token refresh"),
    workspace("w2", "Calendar sync fix", repos: ["yarvis", "infra"],
              prs: [WorkspaceSummaryPr(repoName: "yarvis", prNumber: 812, prState: "open")]),
    workspace("w3", "Old work", status: "archived"),
]
private let reviews = [review("r1", "Friday reviews", ["Speed up the PR poller", "Fix login redirect"])]
private let pages = [(id: "chat", title: "Chat"), (id: "calendar", title: "Calendar"),
                     (id: "settings", title: "Settings")]
private let items = workspaceSwitchItems(workspaces) + reviewSwitchItems(reviews) + tabSwitchItems(pages)

private func rank(_ query: String, recent: [RecentPlace] = [], onScreen: RecentPlace? = nil) -> [SwitchItem] {
    rankSwitchItems(items, query: query, recent: recent, onScreen: onScreen)
}

@Suite struct SwitchItemsTests {
    @Test func leavesArchivedWorkspacesOutAndListsReposAndPrs() {
        let rows = workspaceSwitchItems(workspaces + [workspace("w4", "Going", status: "archiving")])
        #expect(rows.map(\.title) == ["Auth token refresh", "Calendar sync fix"])
        #expect(rows[1].subtitle == "yarvis · infra · PR yarvis#812")
        #expect(rows[1].keywords == ["calendar-sync-fix", "yarvis", "infra", "yarvis#812"])
    }

    @Test func givesAReviewWorkspaceAndEachOfItsPrsARow() {
        let rows = reviewSwitchItems(reviews + [review("r2", "Done", ["Old PR"], status: "archived")])
        #expect(rows.map(\.label) == ["Review", "PR", "PR"])
        #expect(rows[1].target == .review(id: "r1", prId: "r1-pr0"))
        #expect(rows[1].subtitle == "acme/api#10 · in Friday reviews")
    }
}

@Suite struct SwitchMatchScoreTests {
    private let item = workspaceSwitchItems(workspaces)[1]

    @Test func addsUpTheScoreOfEachWord() {
        #expect(switchMatchScore(item, tokens: ["calendar", "sync"]) == 7)
    }

    @Test func ignoresCaseInKeywords() {
        #expect(switchMatchScore(workspaceSwitchItems([workspace("a", "Fix", repos: ["Infra"])])[0], tokens: ["infra"]) == 1)
    }

    @Test func needsEveryTypedWordToAppearSomewhere() {
        #expect(switchMatchScore(item, tokens: ["calendar", "fix"]) != nil)
        #expect(switchMatchScore(item, tokens: ["calendar", "auth"]) == nil)
    }

    @Test func ranksPrefixOverWordStartOverSubstringOverKeyword() {
        #expect(switchMatchScore(item, tokens: ["cal"]) == 4)
        #expect(switchMatchScore(item, tokens: ["sync"]) == 3)
        #expect(switchMatchScore(item, tokens: ["ync"]) == 2)
        #expect(switchMatchScore(item, tokens: ["infra"]) == 1)
    }

    @Test(arguments: ["fix-login", "fix_login", "fix/login", "fix#login", "fix:login", "fix.login"])
    func startsAWordAfterPunctuation(title: String) {
        #expect(switchMatchScore(workspaceSwitchItems([workspace("a", title)])[0], tokens: ["login"]) == 3)
    }
}

@Suite struct RankSwitchItemsTests {
    @Test func findsAReviewPrByWordsFromItsTitle() {
        #expect(rank("poller").first?.title == "Speed up the PR poller")
        #expect(rank("poller").first?.target == .review(id: "r1", prId: "r1-pr0"))
    }

    @Test(arguments: ["hubot", "retry-backoff"])
    func findsAReviewPrByAuthorAndBranch(query: String) {
        let pr = ReviewWorkspacePr(id: "p", workspaceId: "r", ref: .github(owner: "acme", repo: "api", number: 7),
                                   title: "Slow down", author: "hubot", headRef: "retry-backoff")
        let rows = rankSwitchItems(reviewSwitchItems([ReviewWorkspace(id: "r", name: "Friday", prs: [pr])]),
                                   query: query, recent: [], onScreen: nil)
        #expect(rows.map(\.target) == [.review(id: "r", prId: "p")])
    }

    @Test func findsAWorkspaceByItsPrNumber() {
        #expect(rank("812").map(\.title) == ["Calendar sync fix"])
    }

    @Test func findsAReviewWorkspaceAndItsPrByTheRef() {
        #expect(rank("acme/api#10").map(\.title) == ["Friday reviews", "Speed up the PR poller"])
    }

    @Test func matchesViewsByName() {
        #expect(rank("Settings").first?.target == .tab("settings"))
    }

    @Test func putsThePreviousPlaceFirstAndTheOneOnScreenAfterTheOtherRecents() {
        let recent = [RecentPlace(.workspace, id: "w2"), RecentPlace(.review, id: "r1"), RecentPlace(.workspace, id: "w1")]
        let rows = rank("", recent: recent, onScreen: RecentPlace(.workspace, id: "w2"))
        #expect(rows.prefix(3).map(\.title) == ["Friday reviews", "Auth token refresh", "Calendar sync fix"])
    }

    @Test func leadsWithTheLastPlaceVisitedWhenNothingIsOnScreen() {
        #expect(rank("", recent: [RecentPlace(.workspace, id: "w2")]).first?.title == "Calendar sync fix")
    }

    @Test func keepsReviewPrsOutUntilSomethingIsTyped() {
        #expect(!rank("").contains { $0.label == "PR" })
    }

    @Test func breaksAScoreTieByRecency() {
        let rows = rankSwitchItems(workspaceSwitchItems([workspace("a", "Fix one"), workspace("b", "Fix two")]),
                                   query: "fix", recent: [RecentPlace(.workspace, id: "b")], onScreen: nil)
        #expect(rows.map(\.title) == ["Fix two", "Fix one"])
    }

    @Test func putsABetterMatchAboveAMoreRecentPlace() {
        let rows = rankSwitchItems(workspaceSwitchItems([workspace("a", "Big fix"), workspace("b", "Fix one")]),
                                   query: "fix", recent: [RecentPlace(.workspace, id: "a")], onScreen: nil)
        #expect(rows.map(\.title) == ["Fix one", "Big fix"])
    }

    @Test func skipsARecentPlaceThatNoLongerExists() {
        let rows = rank("", recent: [RecentPlace(.workspace, id: "w3"), RecentPlace(.workspace, id: "w2")])
        #expect(rows.first?.title == "Calendar sync fix")
        #expect(!rows.contains { $0.title == "Old work" })
    }

    @Test func treatsAQueryOfOnlySpacesAsEmpty() {
        #expect(rank("   ") == rank(""))
    }

    @Test func capsTheList() {
        let many = workspaceSwitchItems((0..<maxSwitchRows + 10).map { workspace("m\($0)", "Work \($0)") })
        #expect(rankSwitchItems(many, query: "work", recent: [], onScreen: nil).count == maxSwitchRows)
    }
}

@Suite struct QuickSwitchStateTests {
    private struct ReadFailed: LocalizedError { var errorDescription: String? { "No connection" } }

    private func state(recent: [RecentPlace] = [], onScreen: RecentPlace? = nil, loaded: Bool = true) -> QuickSwitchState {
        QuickSwitchState(pages: pages, recent: recent, onScreen: onScreen,
                         workspaces: loaded ? workspaces : nil, reviews: loaded ? reviews : nil)
    }

    @Test func showsRowsAtOnceWhenBothListsAreCached() {
        let state = state()
        #expect(!state.loading)
        #expect(state.rows.first?.title == "Auth token refresh")
    }

    @Test func waitsForTheOtherListWhenOnlyOneIsCached() {
        var state = QuickSwitchState(pages: pages, recent: [RecentPlace(.review, id: "r1")], onScreen: nil,
                                     workspaces: workspaces)
        #expect(state.loading)
        #expect(state.rows.isEmpty)
        state.query = "auth"
        #expect(state.activeRow?.target == .workspace(id: "w1"))
        state.query = ""
        state.finishLoading(workspaces: .success(workspaces), reviews: .success(reviews))
        #expect(!state.loading)
        #expect(state.error == nil)
        #expect(state.activeRow?.target == .review(id: "r1", prId: nil))
    }

    @Test func waitsForWorkspacesWhenOnlyReviewsAreCached() {
        let state = QuickSwitchState(pages: pages, recent: [RecentPlace(.workspace, id: "w1")], onScreen: nil,
                                     reviews: reviews)
        #expect(state.loading)
        #expect(state.activeRow == nil)
    }

    @Test func doesNotWaitForAListAlreadyReadAsEmpty() {
        let state = QuickSwitchState(pages: pages, recent: [], onScreen: nil, workspaces: workspaces, reviews: [])
        #expect(!state.loading)
        #expect(state.rows.first?.title == "Auth token refresh")
    }

    @Test func showsTheOtherListWhenOneFails() {
        var failedReviews = state(loaded: false)
        failedReviews.finishLoading(workspaces: .success(workspaces), reviews: .failure(ReadFailed()))
        #expect(!failedReviews.loading)
        #expect(failedReviews.error == "No connection")
        #expect(failedReviews.rows.first?.title == "Auth token refresh")

        var failedWorkspaces = state(loaded: false)
        failedWorkspaces.finishLoading(workspaces: .failure(ReadFailed()), reviews: .success(reviews))
        #expect(failedWorkspaces.error == "No connection")
        #expect(failedWorkspaces.rows.first?.title == "Friday reviews")
    }

    @Test func keepsCachedRowsWhenTheirReadFails() {
        var state = state()
        state.finishLoading(workspaces: .failure(ReadFailed()), reviews: .success([]))
        #expect(state.rows.first?.title == "Auth token refresh")
        #expect(state.reviews.isEmpty)
    }

    @Test func arrowsCarryOnFromAPickedRow() {
        var state = state()
        state.select(2)
        state.move(by: 1)
        #expect(state.activeRow == state.rows[3])
    }

    @Test func opensOnThePreviousWorkspace() {
        let recent = [RecentPlace(.workspace, id: "w2"), RecentPlace(.workspace, id: "w1")]
        #expect(state(recent: recent, onScreen: recent[0]).activeRow?.target == .workspace(id: "w1"))
    }

    @Test func hasNothingToOpenWhileThePreviousPlaceIsLoading() {
        var state = state(recent: [RecentPlace(.workspace, id: "w1")], loaded: false)
        #expect(state.activeRow == nil)
        state.query = "  "
        #expect(state.activeRow == nil)
        state.query = "settings"
        #expect(state.activeRow?.target == .tab("settings"))
    }

    @Test func movesTheSelectionAndWrapsAround() {
        var state = state()
        let rows = state.rows
        state.move(by: 1)
        #expect(state.activeRow == rows[1])
        state.move(by: -1)
        state.move(by: -1)
        #expect(state.activeRow == rows.last)
        state.move(by: 1)
        #expect(state.activeRow == rows.first)
    }

    @Test func typingSelectsTheFirstRowAgain() {
        var state = state()
        state.move(by: 2)
        state.query = "fix"
        #expect(state.activeRow == state.rows.first)
    }

    @Test func keepsTheSelectionInsideAListThatShrank() {
        var state = state()
        state.move(by: -1)
        state.finishLoading(workspaces: .success([]), reviews: .success(reviews))
        #expect(state.activeRow == state.rows.last)
    }

    @Test func hasNoRowWhenNothingMatches() {
        var state = state()
        state.query = "zzzz nothing"
        state.move(by: 1)
        #expect(state.rows.isEmpty)
        #expect(state.activeRow == nil)
    }
}

@Suite struct RecentPlacesTests {
    @Test func keepsTheMostRecentVisitFirstWithoutDuplicates() {
        var recent = RecentPlaces()
        recent.visit(RecentPlace(.workspace, id: "a"))
        recent.visit(RecentPlace(.review, id: "r"))
        recent.visit(RecentPlace(.workspace, id: "a"))
        #expect(recent.places == [RecentPlace(.workspace, id: "a"), RecentPlace(.review, id: "r")])
    }

    @Test func tellsAWorkspaceAndAReviewWithTheSameIdApart() {
        var recent = RecentPlaces()
        recent.visit(RecentPlace(.workspace, id: "x"))
        recent.visit(RecentPlace(.review, id: "x"))
        #expect(recent.places.count == 2)
    }

    @Test func stopsAtTheCap() {
        var recent = RecentPlaces()
        for i in 0..<maxRecentPlaces + 5 { recent.visit(RecentPlace(.workspace, id: "\(i)")) }
        #expect(recent.places.count == maxRecentPlaces)
        #expect(recent.places.first == RecentPlace(.workspace, id: "\(maxRecentPlaces + 4)"))
    }

    @Test func forgetsAPlaceThatIsGone() {
        var recent = RecentPlaces()
        recent.visit(RecentPlace(.workspace, id: "a"))
        recent.visit(RecentPlace(.review, id: "r"))
        recent.forget(RecentPlace(.review, id: "r"))
        #expect(recent.places == [RecentPlace(.workspace, id: "a")])
    }

    @Test func readsBackWhatItSaved() {
        var recent = RecentPlaces()
        recent.visit(RecentPlace(.workspace, id: "a"))
        recent.visit(RecentPlace(.review, id: "r"))
        #expect(RecentPlaces(data: recent.data) == recent)
    }

    @Test func ignoresStoredJunkRatherThanFailing() {
        let mixed = Data(#"[{"kind":"nope"},{"kind":"review","id":"r"}]"#.utf8)
        #expect(RecentPlaces(data: mixed).places == [RecentPlace(.review, id: "r")])
        #expect(RecentPlaces(data: Data("not json".utf8)).places.isEmpty)
        #expect(RecentPlaces(data: nil).places.isEmpty)
    }
}

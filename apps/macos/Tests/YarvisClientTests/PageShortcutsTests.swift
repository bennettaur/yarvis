import Testing
@testable import YarvisClient

@Suite struct PageShortcutsTests {
    @Test func reviewTakesNoDigit() {
        #expect(digitShortcutPageIds(["chat", "tasks", "review", "calendar"]) == ["chat", "tasks", "calendar"])
    }

    @Test func onlyTheFirstNineGetOne() {
        let ids = (1...11).map { "page\($0)" }
        #expect(digitShortcutPageIds(ids) == Array(ids.prefix(9)))
        #expect(digitShortcutPageIds(["review"] + ids).count == 9)
    }
}

@Suite struct SavedSignInTests {
    @Test func restoresTheSavedServerAndToken() throws {
        let restored = try #require(savedSignInToRestore(connected: false, savedServer: "http://localhost:8787") { _ in "tok" })
        #expect(restored.server.host == "localhost")
        #expect(restored.token == "tok")
    }

    @Test func aSecondRestoreLeavesTheConnectionAlone() {
        var tokenReads = 0
        let restored = savedSignInToRestore(connected: true, savedServer: "http://localhost:8787") { _ in
            tokenReads += 1
            return "tok"
        }
        #expect(restored == nil)
        #expect(tokenReads == 0)
    }

    @Test func nothingToRestoreWithoutAServerOrToken() {
        #expect(savedSignInToRestore(connected: false, savedServer: nil) { _ in "tok" } == nil)
        #expect(savedSignInToRestore(connected: false, savedServer: "http://localhost:8787") { _ in nil } == nil)
    }
}

@Suite struct MacShortcutGroupsTests {
    @Test func noChordIsListedTwiceInAGroup() {
        for group in macShortcutGroups {
            let keys = group.shortcuts.map(\.keys)
            #expect(Set(keys).count == keys.count, "\(group.title) lists a chord twice")
        }
    }
}

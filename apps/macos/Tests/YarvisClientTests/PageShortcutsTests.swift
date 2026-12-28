import Testing
@testable import YarvisClient

@Suite struct PageShortcutsTests {
    @Test func reviewReflectAndFactoryTakeNoDigit() {
        #expect(digitShortcutPageIds(["chat", "tasks", "review", "reflect", "factory", "calendar"]) == ["chat", "tasks", "calendar"])
    }

    @Test func onlyTheFirstNineGetOne() {
        let ids = (1...11).map { "page\($0)" }
        #expect(digitShortcutPageIds(ids) == Array(ids.prefix(9)))
        #expect(digitShortcutPageIds(["review"] + ids).count == 9)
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

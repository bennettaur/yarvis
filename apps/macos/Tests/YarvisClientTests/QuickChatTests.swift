import Testing
@testable import YarvisClient

@Suite struct HotKeyTests {
    @Test func omniChatsShortcutIsControlShiftSpace() throws {
        let combo = try #require(parseHotKey(omniChatHotKey))
        #expect(combo.keyCode == 0x31)
        #expect(combo.modifiers == HotKeyCombo.control | HotKeyCombo.shift)
        #expect(combo.display == "⌃⇧Space")
    }

    @Test func modifiersTakeEitherNameInAnyCaseAndShowInMenuOrder() throws {
        let combo = try #require(parseHotKey("cmd + ALT+ctrl+K"))
        #expect(combo.keyCode == 0x28)
        #expect(combo.modifiers == HotKeyCombo.command | HotKeyCombo.option | HotKeyCombo.control)
        #expect(combo.display == "⌃⌥⌘K")
    }

    @Test func refusesWhatCarbonCouldNotRegisterOrWouldBeAmbiguous() {
        #expect(parseHotKey("Space") == nil)
        #expect(parseHotKey("Control+Shift") == nil)
        #expect(parseHotKey("Control+A+B") == nil)
        #expect(parseHotKey("Control+Control+A") == nil)
        #expect(parseHotKey("Control+F13") == nil)
        #expect(parseHotKey("Hyper+A") == nil)
        #expect(parseHotKey("Control++A") == nil)
        #expect(parseHotKey("") == nil)
    }
}

@Suite struct OmniChatContextTests {
    @Test func namesThePageAsTheWebsTabContextDoes() {
        #expect(omniChatTabContext(pageTitle: "PRs") == "[tab] Viewing the PRs tab")
    }

    @Test func cutsALongContextAndSendsNoneForAnEmptyOne() throws {
        #expect(formatOmniChatContext("") == nil)
        let exact = String(repeating: "x", count: omniChatContextLimit)
        #expect(formatOmniChatContext(exact) == exact)
        let cut = try #require(formatOmniChatContext(exact + "yz"))
        #expect(cut == exact + "\n…[context truncated]")
    }
}

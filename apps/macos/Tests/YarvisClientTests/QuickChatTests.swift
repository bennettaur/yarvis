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

    @Test(arguments: [("Cmd+1", UInt32(0x12), "⌘1"), ("Cmd+5", 0x17, "⌘5"), ("Cmd+6", 0x16, "⌘6"),
                      ("Ctrl+Return", 0x24, "⌃Return"), ("ctrl+enter", 0x24, "⌃Enter"), ("Alt+Tab", 0x30, "⌥Tab")])
    func digitsAndNamedKeysUseCarbonsCodes(accelerator: String, keyCode: UInt32, display: String) throws {
        let combo = try #require(parseHotKey(accelerator))
        #expect(combo.keyCode == keyCode)
        #expect(combo.display == display)
    }

    @Test func refusesWhatCarbonCouldNotRegisterOrWouldBeAmbiguous() {
        #expect(parseHotKey("Space") == nil)
        #expect(parseHotKey("Control+Shift") == nil)
        #expect(parseHotKey("Control+A+B") == nil)
        #expect(parseHotKey("Control+Control+A") == nil)
        #expect(parseHotKey("Control+F13") == nil)
        #expect(parseHotKey("Hyper+A") == nil)
        #expect(parseHotKey("Control++A") == nil)
        #expect(parseHotKey("Control+ +A") == nil)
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

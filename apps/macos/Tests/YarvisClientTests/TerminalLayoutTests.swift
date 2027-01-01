import Foundation
import Testing
@testable import YarvisClient

/// A minter at a fixed time, so ids are predictable: `<kind>1<counter>`.
private func minter() -> TerminalUidMinter {
    TerminalUidMinter(now: { Date(timeIntervalSince1970: 0.001) })
}

@Suite struct PaneTreeTests {
    let tree: TerminalPane = .split(.vertical, first: .leaf("a"),
                                    second: .split(.horizontal, first: .leaf("b"), second: .leaf("c"), ratio: 0.3),
                                    ratio: nil)

    @Test func listsLeavesInOrder() {
        #expect(tree.leafIds == ["a", "b", "c"])
        #expect(tree.firstLeafId == "a")
        #expect(tree.contains("c"))
        #expect(!tree.contains("d"))
    }

    @Test func splitPutsTheNewPaneAfterTheTarget() {
        let split = TerminalPane.leaf("a").splitting("a", .vertical, newId: "b")
        #expect(split == .split(.vertical, first: .leaf("a"), second: .leaf("b"), ratio: nil))
        #expect(tree.splitting("b", .vertical, newId: "x").leafIds == ["a", "b", "x", "c"])
        #expect(tree.splitting("missing", .vertical, newId: "x") == tree)
    }

    @Test func removingAPaneCollapsesItsSplit() {
        #expect(tree.removing("b") == .split(.vertical, first: .leaf("a"), second: .leaf("c"), ratio: nil))
        #expect(tree.removing("a") == .split(.horizontal, first: .leaf("b"), second: .leaf("c"), ratio: 0.3))
        #expect(TerminalPane.leaf("a").removing("a") == nil)
        #expect(tree.removing("missing") == tree)
    }

    @Test func setsTheRatioOfTheSplitAtAPath() {
        let changed = tree.settingRatio(at: [.second], 0.7)
        #expect(changed == .split(.vertical, first: .leaf("a"),
                                  second: .split(.horizontal, first: .leaf("b"), second: .leaf("c"), ratio: 0.7),
                                  ratio: nil))
        #expect(tree.settingRatio(at: [.first], 0.7) == tree)
        if case .split(_, _, _, let ratio) = tree.settingRatio(at: [], 5) { #expect(ratio == 0.9) }
    }

    @Test func encodesInTheWebShape() throws {
        let data = try JSONEncoder().encode(TerminalPane.split(.vertical, first: .leaf("a"), second: .leaf("b"), ratio: nil))
        let v = try JSONDecoder().decode(JSONValue.self, from: data)
        #expect(v == .object([
            "kind": .string("split"), "direction": .string("vertical"),
            "first": .object(["kind": .string("leaf"), "id": .string("a")]),
            "second": .object(["kind": .string("leaf"), "id": .string("b")]),
        ]))
    }
}

@Suite struct TerminalIdTests {
    @Test func mintsDistinctIdsInTheSameMillisecond() {
        let mint = minter()
        #expect(mint.tab() == "t10")
        #expect(mint.pane() == "p11")
        #expect(mint.tab() == "t12")
    }

    @Test func paneSessionIdsRoundTrip() {
        let id = terminalPaneSessionId(surface: "ws:abc", tab: "t1", pane: "p2")
        #expect(id == "ws:abc/t1/p2")
        let ref = parseTerminalPaneSessionId(id)
        #expect(ref?.surface == "ws:abc" && ref?.tab == "t1" && ref?.pane == "p2")
        for bad in ["ws-claude:abc", "tab:terminal/t1", "tab:terminal//p1", "a/b/c/d"] {
            #expect(parseTerminalPaneSessionId(bad) == nil)
        }
    }

    @Test func serverStartedSessionsAreGuarded() {
        #expect(isServerStartedSession("ws-claude:w1"))
        #expect(isServerStartedSession("review-claude:r1"))
        #expect(isServerStartedSession("review-shell:p1"))
        #expect(!isServerStartedSession("tab:terminal/t1/p1"))
    }
}

@Suite struct TerminalSurfaceStateTests {
    @Test func startsWithOneShellOrNothing() {
        let fresh = TerminalSurfaceState.initial(opensShellTab: true, minter())
        #expect(fresh.tabs.map(\.title) == ["Terminal"])
        #expect(fresh.activeTabId == fresh.tabs[0].id)
        #expect(fresh.focused[fresh.tabs[0].id] == fresh.tabs[0].root.firstLeafId)
        #expect(TerminalSurfaceState.initial(opensShellTab: false) == .empty)
    }

    @Test func roundTripsThroughStorage() {
        let mint = minter()
        var state = TerminalSurfaceState.fresh(mint)
        state.openTab(mint)
        state.split(state.activeTabId, .horizontal, mint)
        let loaded = TerminalSurfaceState.load(state.encoded(), opensShellTab: true, mint)
        #expect(loaded == state)
    }

    @Test func loadsTheWebsJSONAndDropsOtherTabKinds() {
        let raw = json("""
        {"tabs":[{"id":"t1","title":"Terminal","kind":"terminal","root":{"kind":"split","direction":"horizontal",
          "first":{"kind":"leaf","id":"p1"},"second":{"kind":"leaf","id":"p2"},"ratio":0.4}},
          {"id":"t2","title":"a.ts","kind":"diff","repoId":"r","path":"a.ts"}],
         "activeTabId":"t1","focused":{"t1":"p2","t2":"gone"}}
        """)
        let state = TerminalSurfaceState.load(raw, opensShellTab: true)
        #expect(state.tabs.map(\.id) == ["t1"])
        #expect(state.tabs[0].root == .split(.horizontal, first: .leaf("p1"), second: .leaf("p2"), ratio: 0.4))
        #expect(state.focused == ["t1": "p2"])
    }

    @Test func unusableStorageFallsBackToTheInitialState() {
        #expect(TerminalSurfaceState.load(json("not json"), opensShellTab: false) == .empty)
        #expect(TerminalSurfaceState.load(json(#"{"tabs":[],"activeTabId":"","focused":{}}"#), opensShellTab: true).tabs.count == 1)
        #expect(TerminalSurfaceState.load(nil, opensShellTab: false) == .empty)
    }

    @Test func numbersNewTabs() {
        let mint = minter()
        var state = TerminalSurfaceState.fresh(mint)
        let id = state.openTab(mint)
        #expect(state.tabs.map(\.title) == ["Terminal", "Terminal 2"])
        #expect(state.activeTabId == id)
        var empty = TerminalSurfaceState.empty
        empty.openTab(mint)
        #expect(empty.tabs.map(\.title) == ["Terminal 1"])
    }

    @Test func closingATabSelectsTheFirstLeft() {
        let mint = minter()
        var state = TerminalSurfaceState.fresh(mint)
        let first = state.activeTabId
        let second = state.openTab(mint)
        state.closeTab(second, opensShellTab: true, fallbackPinnedKey: nil, mint)
        #expect(state.tabs.map(\.id) == [first])
        #expect(state.activeTabId == first)
        #expect(state.focused[second] == nil)
    }

    @Test func closingTheLastTabFollowsTheSurfaceKind() {
        let mint = minter()
        var shells = TerminalSurfaceState.fresh(mint)
        let only = shells.activeTabId
        shells.closeTab(only, opensShellTab: true, fallbackPinnedKey: nil, mint)
        #expect(shells.tabs.count == 1)
        #expect(shells.tabs[0].id != only)

        var workspace = TerminalSurfaceState.fresh(mint)
        workspace.closeTab(workspace.activeTabId, opensShellTab: false, fallbackPinnedKey: "agent", mint)
        #expect(workspace.tabs.isEmpty)
        #expect(workspace.activePinnedKey == "agent")

        var bare = TerminalSurfaceState.fresh(mint)
        bare.closeTab(bare.activeTabId, opensShellTab: false, fallbackPinnedKey: nil, mint)
        #expect(bare == .empty)
    }

    @Test func splitsAndClosesPanes() {
        let mint = minter()
        var state = TerminalSurfaceState.fresh(mint)
        let tab = state.activeTabId
        let original = state.focusedPane(in: tab)!
        let added = state.split(tab, .vertical, mint)!
        #expect(state.focusedPane(in: tab) == added)
        #expect(state.tab(tab)?.root.leafIds == [original, added])

        let closed = state.closePane(added, in: tab)
        #expect(closed)
        #expect(state.tab(tab)?.root == .leaf(original))
        #expect(state.focusedPane(in: tab) == original)
        // The last pane is the caller's to close, along with its tab.
        let closedLast = state.closePane(original, in: tab)
        #expect(!closedLast)
        #expect(state.tab(tab)?.root == .leaf(original))
    }

    @Test func aStaleFocusFallsBackToTheFirstPane() {
        var state = TerminalSurfaceState(tabs: [TerminalTab(id: "t", title: "T", root: .leaf("p"))],
                                         activeTabId: "t", focused: ["t": "gone"])
        #expect(state.focusedPane(in: "t") == "p")
        state.focus("other", in: "t")
        #expect(state.focused["t"] == "gone")
    }

    @Test func reordersTabs() {
        var s = strip(["a", "b", "c"])
        s.moveTab("a", nextTo: "c", after: true, pinnedKeys: [])
        #expect(s.tabs.map(\.id) == ["b", "c", "a"])
        s.moveTab("a", nextTo: "b", after: false, pinnedKeys: [])
        #expect(s.tabs.map(\.id) == ["a", "b", "c"])
        s.moveTab("a", nextTo: "missing", after: true, pinnedKeys: [])
        #expect(s.tabs.map(\.id) == ["a", "b", "c"])
    }

    private func strip(_ ids: [String], order: [String]? = nil) -> TerminalSurfaceState {
        TerminalSurfaceState(tabs: ids.map { TerminalTab(id: $0, title: $0, root: .leaf("p\($0)")) },
                             activeTabId: ids[0], focused: [:], order: order)
    }

    @Test func pinnedTabsLeadWithNoSavedOrder() {
        #expect(strip(["a", "b"]).stripIds(pinnedKeys: ["agent"]) == ["pinned:agent", "a", "b"])
        #expect(strip(["a"], order: []).stripIds(pinnedKeys: ["agent"]) == ["pinned:agent", "a"])
    }

    @Test func theStripFollowsTheSavedOrder() {
        let saved = strip(["a", "b", "c"], order: ["b", "gone", "pinned:agent", "a"])
        #expect(saved.stripIds(pinnedKeys: ["agent"]) == ["b", "pinned:agent", "a", "c"])
        #expect(saved.stripIds(pinnedKeys: ["agent", "new"]) == ["pinned:new", "b", "pinned:agent", "a", "c"])
    }

    @Test func dragsPinnedAndOwnTabsPastEachOther() {
        var s = strip(["a", "b"])
        s.dropTab("pinned:agent", onto: "a", pinnedKeys: ["agent"])
        #expect(s.stripIds(pinnedKeys: ["agent"]) == ["a", "pinned:agent", "b"])
        s.dropTab("b", onto: "a", pinnedKeys: ["agent"])
        #expect(s.stripIds(pinnedKeys: ["agent"]) == ["b", "a", "pinned:agent"])
        #expect(s.tabs.map(\.id) == ["b", "a"])
    }

    @Test func aDropThatChangesNothingSavesNoOrder() {
        var s = strip(["a", "b"])
        s.moveTab("pinned:agent", nextTo: "a", after: false, pinnedKeys: ["agent"])
        s.dropTab("pinned:other", onto: "a", pinnedKeys: ["agent"])
        #expect(s == strip(["a", "b"]))
    }

    @Test func aPinnedTabComesBackWhereItWasLeft() {
        var s = strip(["a", "b", "c"], order: ["a", "pinned:agent", "b", "c", "gone"])
        s.dropTab("c", onto: "b", pinnedKeys: [])
        #expect(s.order == ["a", "pinned:agent", "c", "b"])
        #expect(s.stripIds(pinnedKeys: ["agent"]) == ["a", "pinned:agent", "c", "b"])
    }

    @Test func aHiddenPinnedTabStaysAfterTheTabsThatCameBeforeIt() {
        var s = strip(["a", "b", "c"], order: ["a", "b", "pinned:agent", "c"])
        s.dropTab("a", onto: "b", pinnedKeys: [])
        #expect(s.order == ["b", "a", "pinned:agent", "c"])
    }

    @Test func aHiddenPinnedTabThatLedStillLeads() {
        var s = strip(["a", "b"], order: ["pinned:agent", "a", "b"])
        s.dropTab("a", onto: "b", pinnedKeys: [])
        #expect(s.order == ["pinned:agent", "b", "a"])
    }

    @Test func neighbouringHiddenPinnedTabsKeepTheirOrder() {
        var s = strip(["a", "b", "c"], order: ["a", "pinned:x", "pinned:y", "b", "c"])
        s.dropTab("c", onto: "b", pinnedKeys: [])
        #expect(s.order == ["a", "pinned:x", "pinned:y", "c", "b"])
    }

    @Test func theOrderOutlastsOpeningAndClosingATab() {
        var s = strip(["a", "b"], order: ["a", "pinned:agent", "b"])
        let new = s.openTab(minter())
        #expect(s.stripIds(pinnedKeys: ["agent"]) == ["a", "pinned:agent", "b", new])
        s.closeTab(new, opensShellTab: false, fallbackPinnedKey: "agent")
        #expect(s.stripIds(pinnedKeys: ["agent"]) == ["a", "pinned:agent", "b"])
    }

    @Test func savesTheOrderWithTheLayout() {
        var s = strip(["a", "b"])
        s.dropTab("pinned:agent", onto: "b", pinnedKeys: ["agent"])
        let loaded = TerminalSurfaceState.load(s.encoded(), opensShellTab: false)
        #expect(loaded.stripIds(pinnedKeys: ["agent"]) == ["a", "b", "pinned:agent"])
    }

    @Test(arguments: ["", #","order":null"#, #","order":"a""#, #","order":["a",1]"#])
    func aLayoutWithNoUsableOrderStillLoads(order: String) {
        let raw = json("""
        {"tabs":[{"id":"a","title":"A","kind":"terminal","root":{"kind":"leaf","id":"p"}}],
         "activeTabId":"a","focused":{"a":"p"}\(order)}
        """)
        let state = TerminalSurfaceState.load(raw, opensShellTab: false)
        #expect(state.tabs.map(\.id) == ["a"])
        #expect(state.order == nil)
    }

    @Test func followsThePinnedTabs() {
        var state = TerminalSurfaceState(tabs: [TerminalTab(id: "t", title: "T", root: .leaf("p"))],
                                         activeTabId: "t", focused: [:])
        state.reconcilePinned(keys: ["agent"], previous: [])
        #expect(state.activePinnedKey == "agent")
        state.reconcilePinned(keys: [], previous: ["agent"])
        #expect(state.activeTabId == "t")
    }

    @Test func flagsTabsWhosePanesWantTheUser() {
        let state = TerminalSurfaceState(tabs: [
            TerminalTab(id: "t1", title: "A", root: .leaf("p1")),
            TerminalTab(id: "t2", title: "B", root: .split(.vertical, first: .leaf("p2"), second: .leaf("p3"), ratio: nil)),
        ], activeTabId: "t1", focused: [:])
        #expect(state.sessionIds(of: "t2", surface: "tab:terminal") == ["tab:terminal/t2/p2", "tab:terminal/t2/p3"])
        #expect(state.tabIds(withSessionsIn: ["tab:terminal/t2/p3", "ws:x/t1/p1"], surface: "tab:terminal") == ["t2"])
    }
}

@Suite struct TerminalTitleTests {
    @Test func aRenameSurvivesSavingAndLoading() {
        var state = TerminalSurfaceState.fresh()
        let id = state.activeTabId
        state.renameTab(id, to: "  build  ")
        let loaded = TerminalSurfaceState.load(state.encoded(), opensShellTab: true)
        #expect(loaded.tab(id)?.customTitle == "build")
        #expect(loaded.tab(id)?.displayTitle(nil) == "build")
    }

    @Test func aBlankNameGoesBackToTheAutomaticTitle() {
        var state = TerminalSurfaceState.fresh()
        let id = state.activeTabId
        state.renameTab(id, to: "build")
        state.renameTab(id, to: "   ")
        #expect(state.tab(id)?.customTitle == nil)
        #expect(state.tab(id)?.displayTitle(nil) == "Terminal")
    }

    @Test func theUsersNameBeatsTheProgramsWhichBeatsTheFolder() {
        var tab = TerminalTab(id: "t", title: "Terminal 2", root: .leaf("p"))
        var shell = TerminalShellTitle()
        #expect(tab.displayTitle(shell) == "Terminal 2")
        shell.setDirectory("file://mac.local/Users/me/My%20Code")
        #expect(tab.displayTitle(shell) == "My Code")
        shell.setTitle("vim")
        #expect(tab.displayTitle(shell) == "vim")
        tab.customTitle = "editor"
        #expect(tab.displayTitle(shell) == "editor")
        tab.customTitle = nil
        // A program clearing its title leaves the folder.
        shell.setTitle("")
        #expect(tab.displayTitle(shell) == "My Code")
    }

    @Test func readsFoldersFromURLsAndPaths() {
        func folder(_ raw: String?) -> String? {
            var shell = TerminalShellTitle()
            shell.setDirectory(raw)
            return shell.directory
        }
        #expect(folder("file:///") == "/")
        #expect(folder("/srv/app/") == "app")
        #expect(folder("https://example.com/x") == nil)
        #expect(folder("") == nil)
        #expect(folder(nil) == nil)
    }

    @Test func titlesLoseControlAndReorderingCharacters() {
        #expect(sanitizedTerminalTitle("a\u{1b}b\nc\u{202E}d") == "abcd")
        #expect(sanitizedTerminalTitle(String(repeating: "x", count: 200))?.count == 80)
        #expect(sanitizedTerminalTitle("\u{7}") == nil)
        #expect(sanitizedTerminalTitle("\u{200B}\u{2028}") == nil)
        #expect(sanitizedTerminalTitle("e" + String(repeating: "\u{301}", count: 500))?.unicodeScalars.count == 80)
    }

    @Test func aSplitTabIsNamedByItsFocusedPane() {
        var state = TerminalSurfaceState(tabs: [TerminalTab(id: "t", title: "Terminal", root:
            .split(.vertical, first: .leaf("a"), second: .leaf("b"), ratio: nil))], activeTabId: "t", focused: ["t": "a"])
        var first = TerminalShellTitle()
        first.setTitle("vim")
        var second = TerminalShellTitle()
        second.setTitle("top")
        let titles = ["s/t/a": first, "s/t/b": second]
        #expect(state.title(of: "t", surface: "s", shellTitles: titles) == "vim")
        state.focus("b", in: "t")
        #expect(state.title(of: "t", surface: "s", shellTitles: titles) == "top")
        state.renameTab("t", to: "mine")
        #expect(state.title(of: "t", surface: "s", shellTitles: titles) == "mine")
    }
}

@Suite struct DroppedFileTests {
    /// What a shell makes of the quoted text, which is what has to be right.
    private func shellReads(_ quoted: String) throws -> String {
        let shell = Process()
        let out = Pipe()
        shell.executableURL = URL(fileURLWithPath: "/bin/bash")
        shell.arguments = ["--norc", "--noprofile", "-c", "printf '%s' \(quoted)"]
        shell.standardOutput = out
        try shell.run()
        let data = out.fileHandleForReading.readDataToEndOfFile()
        shell.waitUntilExit()
        return String(decoding: data, as: UTF8.self)
    }

    @Test(arguments: [
        "/tmp/plain.txt",
        "/tmp/with space/and 'quote'.txt",
        "/tmp/$(echo no) `echo no`; & | * ~ \\ \"q\"",
        "/tmp/new\nline\ttab\u{1b}[201~ it's \\ here",
        "/tmp/ünï/日本.txt",
        "/tmp/ends with a backslash\\",
    ])
    func quotedPathsReadBackExactly(path: String) throws {
        #expect(try shellReads(shellQuotedPath(path)) == path)
    }

    @Test func noControlCharacterIsTyped() {
        let text = droppedFilesText(["/a\nb\u{1b}c\u{85}d"])
        #expect(!text.unicodeScalars.contains { $0.properties.generalCategory == .control })
    }

    @Test func severalFilesAreSeparateWords() {
        #expect(droppedFilesText(["/a", "/b c"]) == "'/a' '/b c' ")
    }
}

@Suite struct SessionCheckTests {
    private actor Calls {
        var checks = 0
        var failures: [String] = []
        func check() -> Int {
            checks += 1
            return checks
        }
        func failed(_ message: String) { failures.append(message) }
    }

    private struct Unreachable: LocalizedError {
        var errorDescription: String? { "unreachable" }
    }

    @Test func aFailedCheckIsReportedOnceAndAskedAgain() async {
        let calls = Calls()
        let running = await checkSessionStillRuns(
            exists: {
                if await calls.check() < 3 { throw Unreachable() }
                return true
            },
            onFailure: { await calls.failed($0) },
            sleep: { _ in })
        #expect(running)
        #expect(await calls.checks == 3)
        #expect(await calls.failures == ["unreachable"])
    }

    @Test func aCancelledCheckAllowsNothing() async {
        let running = await checkSessionStillRuns(exists: { throw Unreachable() }, onFailure: { _ in },
                                                  sleep: { _ in throw CancellationError() })
        #expect(!running)
    }

    @Test func anEndedSessionIsNotAttachedAgain() async {
        let running = await checkSessionStillRuns(exists: { false }, onFailure: { _ in }, sleep: { _ in })
        #expect(!running)
    }
}

@Suite struct TerminalAPITests {
    @Test func clampsTheFontSize() {
        #expect(TerminalFontSize.from(nil) == 16)
        #expect(TerminalFontSize.from(0) == 16)
        #expect(TerminalFontSize.from(.nan) == 16)
        #expect(TerminalFontSize.from(4) == 10)
        #expect(TerminalFontSize.from(99) == 32)
        #expect(TerminalFontSize.from(13.6) == 14)
        #expect(TerminalFontSize.stored(16) == nil)
        #expect(TerminalFontSize.stored(18) == 18)
    }

    @Test func readsAndSavesTheFontSize() async throws {
        let (session, id) = StubProtocol.session { req, _ in
            req.url!.path.hasSuffix("get_settings") ? (200, json(#"{"terminalFontSize":40,"colorTheme":"palenight","other":1}"#)) : (200, json("{}"))
        }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        let saved = try await client.terminalAppearance()
        #expect(saved.fontSize == 32)
        #expect(saved.theme == .palenight)
        try await client.setTerminalFontSize(nil)
        try await client.setTerminalFontSize(12)
        let saves = StubProtocol.recorded(id).filter { $0.0.url!.path == "/api/core/set_terminal_font_size" }
        #expect(saves.map { bodyJSON($0.1) } == [.object(["value": .null]), .object(["value": .number(12)])])
    }

    @Test func aMissingFontSizeOrThemeIsTheDefault() async throws {
        let (session, _) = StubProtocol.session { _, _ in (200, json(#"{"terminalFontSize":null,"colorTheme":"neon"}"#)) }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        let saved = try await client.terminalAppearance()
        #expect(saved.fontSize == 16)
        #expect(saved.theme == .standard)
    }

    @Test func themeColoursParse() throws {
        for theme in [TerminalTheme.standard, .palenight] {
            #expect(theme.ansi.count == 16)
            for hex in [theme.background, theme.foreground, theme.cursor, theme.selection] + theme.ansi {
                #expect(parseHexColor(hex) != nil, "\(hex)")
            }
        }
        let c = try #require(parseHexColor("#717cb450"))
        #expect(c.red == 0x71 / 255.0 && c.alpha == 0x50 / 255.0)
        #expect(parseHexColor("#ffffff")?.alpha == 1)
        #expect(parseHexColor("ffffff") == nil)
        #expect(parseHexColor("#fff") == nil)
    }

    @Test func busyErrorsCountAsIdle() async {
        let (busySession, id) = StubProtocol.session { _, _ in (200, json("true")) }
        let busy = YarvisClient(baseURL: base, token: "t", session: busySession)
        #expect(await busy.ptyIsBusy("tab:terminal/t/p"))
        #expect(bodyJSON(StubProtocol.recorded(id).first?.1) == .object(["id": .string("tab:terminal/t/p")]))

        let (failing, _) = StubProtocol.session { _, _ in (400, json(#"{"error":"no such session"}"#)) }
        #expect(await !YarvisClient(baseURL: base, token: "t", session: failing).ptyIsBusy("x"))
    }

    @Test func decodesTheAgentConfig() async throws {
        let (session, _) = StubProtocol.session { _, _ in
            (200, json(#"{"name":"Claude","command":"claude","harnesses":[{"id":"h1","name":"Default","kind":"claude-code","command":"claude"}],"defaultHarness":"h1"}"#))
        }
        let config = try await YarvisClient(baseURL: base, token: "t", session: session).agentConfig()
        #expect(config.harnesses.map(\.id) == ["h1"])
        #expect(config.defaultHarness == "h1")
    }
}

@Suite struct TerminalDragTests {
    func state(_ ids: [String]) -> TerminalSurfaceState {
        TerminalSurfaceState(tabs: ids.map { TerminalTab(id: $0, title: $0, root: .leaf("p\($0)")) },
                             activeTabId: ids[0], focused: [:])
    }

    @Test func draggingForwardLandsAfterTheTarget() {
        var s = state(["a", "b", "c", "d"])
        s.dropTab("a", onto: "c", pinnedKeys: [])
        #expect(s.tabs.map(\.id) == ["b", "c", "a", "d"])
    }

    @Test func draggingBackLandsBeforeTheTarget() {
        var s = state(["a", "b", "c", "d"])
        s.dropTab("d", onto: "b", pinnedKeys: [])
        #expect(s.tabs.map(\.id) == ["a", "d", "b", "c"])
    }

    @Test func droppingOnItselfOrAnUnknownTabChangesNothing() {
        var s = state(["a", "b"])
        s.dropTab("a", onto: "a", pinnedKeys: [])
        s.dropTab("a", onto: "missing", pinnedKeys: [])
        s.dropTab("missing", onto: "a", pinnedKeys: [])
        #expect(s.tabs.map(\.id) == ["a", "b"])
    }

    @Test func theRatioClampIsTheDividerRange() {
        let tree = TerminalPane.split(.vertical, first: .leaf("a"), second: .leaf("b"), ratio: nil)
        #expect(tree.settingRatio(at: [], 0) == .split(.vertical, first: .leaf("a"), second: .leaf("b"),
                                                       ratio: TerminalPane.ratioRange.lowerBound))
        #expect(tree.settingRatio(at: [], 1) == .split(.vertical, first: .leaf("a"), second: .leaf("b"),
                                                       ratio: TerminalPane.ratioRange.upperBound))
    }
}

@Suite struct TerminalKeyTests {
    func action(_ modifiers: TerminalKeyModifiers, _ chars: String?, key keyCode: UInt16 = 0,
                pinned: Bool = false) -> TerminalKeyAction? {
        terminalKeyAction(keyCode: keyCode, modifiers: modifiers, characters: chars, pinnedActive: pinned)
    }

    @Test func shiftReturnSendsEscapeReturn() {
        #expect(action(.shift, "\r", key: 36) == .send("\u{1b}\r"))
        #expect(action(.shift, "\u{3}", key: 76) == .send("\u{1b}\r"))
        #expect(action([], "\r", key: 36) == nil)
        #expect(action([.shift, .option], "\r", key: 36) == nil)
    }

    @Test func commandChordsRunSurfaceActions() {
        #expect(action(.command, "t") == .newTab)
        #expect(action(.command, "w") == .closeTab)
        #expect(action(.command, "d") == .split(.vertical))
        #expect(action([.command, .shift], "D") == .split(.horizontal))
        #expect(action(.command, "=") == .fontSize(step: 1))
        #expect(action([.command, .shift], "+") == .fontSize(step: 1))
        #expect(action(.command, "-") == .fontSize(step: -1))
        #expect(action(.command, "0") == .fontSize(step: nil))
    }

    @Test func otherKeysReachTheShell() {
        #expect(action(.control, "d") == nil)
        #expect(action(.control, "w") == nil)
        #expect(action([.command, .control], "t") == nil)
        #expect(action([.command, .option], "d") == nil)
        #expect(action([.command, .shift], "T") == nil)
        #expect(action(.command, "k") == nil)
        #expect(action([], "d") == nil)
    }

    @Test func aPinnedTabIgnoresCloseAndSplit() {
        #expect(action(.command, "w", pinned: true) == .ignore)
        #expect(action(.command, "d", pinned: true) == .ignore)
        #expect(action(.command, "t", pinned: true) == .newTab)
    }
}

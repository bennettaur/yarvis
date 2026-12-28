import Foundation

// The tabs and split panes of a terminal surface, as the web's
// `terminalTabs/paneTree.ts` and `surfaceState.ts` keep them. The JSON shape
// is the web's, so both clients describe a layout the same way.

/// `vertical` puts panes side by side; `horizontal` stacks them.
public enum SplitDirection: String, Codable, Sendable {
    case vertical, horizontal
}

/// One step from a split to one of its sides. A path of steps names a split,
/// since splits carry no id.
public enum PaneStep: Sendable, Equatable {
    case first, second
}

/// A tab's pane tree: one terminal, or two panes split along a direction.
public indirect enum TerminalPane: Equatable, Sendable {
    case leaf(String)
    /// `ratio` is the share of the split's axis `first` gets; nil is an even split.
    case split(SplitDirection, first: TerminalPane, second: TerminalPane, ratio: Double?)

    /// Every leaf id, left to right and top to bottom.
    public var leafIds: [String] {
        switch self {
        case .leaf(let id): return [id]
        case .split(_, let first, let second, _): return first.leafIds + second.leafIds
        }
    }

    public var firstLeafId: String {
        switch self {
        case .leaf(let id): return id
        case .split(_, let first, _, _): return first.firstLeafId
        }
    }

    public func contains(_ id: String) -> Bool {
        leafIds.contains(id)
    }

    /// Splits leaf `target`, putting leaf `newId` to its right or below it.
    /// Unchanged when `target` isn't in the tree.
    public func splitting(_ target: String, _ direction: SplitDirection, newId: String) -> TerminalPane {
        switch self {
        case .leaf(let id):
            return id == target ? .split(direction, first: self, second: .leaf(newId), ratio: nil) : self
        case .split(let d, let first, let second, let ratio):
            return .split(d, first: first.splitting(target, direction, newId: newId),
                          second: second.splitting(target, direction, newId: newId), ratio: ratio)
        }
    }

    /// The tree without leaf `target`; the other side of its split takes the
    /// split's place. Nil when `target` was the only leaf.
    public func removing(_ target: String) -> TerminalPane? {
        switch self {
        case .leaf(let id):
            return id == target ? nil : self
        case .split(let d, let first, let second, let ratio):
            guard let keptFirst = first.removing(target) else { return second }
            guard let keptSecond = second.removing(target) else { return first }
            return .split(d, first: keptFirst, second: keptSecond, ratio: ratio)
        }
    }

    /// The shares a split's first pane may take, so neither pane can be
    /// dragged too small to grab the divider again.
    public static let ratioRange = 0.1...0.9

    /// Sets the ratio of the split at `path`. Unchanged when the path doesn't
    /// end on a split, such as a stale one after the layout changed.
    public func settingRatio(at path: [PaneStep], _ ratio: Double) -> TerminalPane {
        guard case .split(let d, let first, let second, let old) = self else { return self }
        guard let step = path.first else {
            let clamped = min(max(ratio, Self.ratioRange.lowerBound), Self.ratioRange.upperBound)
            return .split(d, first: first, second: second, ratio: clamped)
        }
        let rest = Array(path.dropFirst())
        switch step {
        case .first: return .split(d, first: first.settingRatio(at: rest, ratio), second: second, ratio: old)
        case .second: return .split(d, first: first, second: second.settingRatio(at: rest, ratio), ratio: old)
        }
    }
}

extension TerminalPane: Codable {
    private enum Keys: String, CodingKey {
        case kind, id, direction, first, second, ratio
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        switch try c.decode(String.self, forKey: .kind) {
        case "leaf":
            self = .leaf(try c.decode(String.self, forKey: .id))
        case "split":
            self = .split(try c.decode(SplitDirection.self, forKey: .direction),
                          first: try c.decode(TerminalPane.self, forKey: .first),
                          second: try c.decode(TerminalPane.self, forKey: .second),
                          ratio: try c.decodeIfPresent(Double.self, forKey: .ratio))
        case let kind:
            throw DecodingError.dataCorruptedError(forKey: .kind, in: c, debugDescription: "unknown pane kind \(kind)")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: Keys.self)
        switch self {
        case .leaf(let id):
            try c.encode("leaf", forKey: .kind)
            try c.encode(id, forKey: .id)
        case .split(let d, let first, let second, let ratio):
            try c.encode("split", forKey: .kind)
            try c.encode(d, forKey: .direction)
            try c.encode(first, forKey: .first)
            try c.encode(second, forKey: .second)
            try c.encodeIfPresent(ratio, forKey: .ratio)
        }
    }
}

/// A surface's own tab: a tree of terminal panes.
public struct TerminalTab: Codable, Equatable, Sendable, Identifiable {
    public var id: String
    public var title: String
    /// Always `terminal`; kept so the JSON matches the web's.
    public var kind: String = "terminal"
    public var root: TerminalPane
    /// The name the user gave the tab. Kept apart from `title`, so clearing it
    /// goes back to the automatic one.
    public var customTitle: String?

    public init(id: String, title: String, root: TerminalPane) {
        self.id = id
        self.title = title
        self.root = root
    }

    /// What the tab is called: the user's name for it, else what the program
    /// in it set, else its folder, else the numbered default.
    public func displayTitle(_ shell: TerminalShellTitle?) -> String {
        customTitle ?? shell?.title ?? shell?.directory ?? title
    }
}

/// Makes tab and pane uids: `t` or `p`, the time in base 36,
/// then a counter in base 36, so two minted in the same millisecond differ.
public final class TerminalUidMinter: @unchecked Sendable {
    public static let shared = TerminalUidMinter()
    private let lock = NSLock()
    private var counter = 0
    private let now: @Sendable () -> Date

    public init(now: @escaping @Sendable () -> Date = Date.init) {
        self.now = now
    }

    public func tab() -> String { next("t") }
    public func pane() -> String { next("p") }

    private func next(_ kind: String) -> String {
        let count = lock.withLock { () -> Int in
            defer { counter += 1 }
            return counter
        }
        let ms = Int(now().timeIntervalSince1970 * 1000)
        return kind + String(ms, radix: 36) + String(count, radix: 36)
    }
}

/// A pane's PTY id, `<surfaceKey>/<tabId>/<paneId>`. Attention items name
/// panes by it, so it must stay in this shape.
public func terminalPaneSessionId(surface: String, tab: String, pane: String) -> String {
    "\(surface)/\(tab)/\(pane)"
}

/// The parts of a pane's PTY id; nil for any other id, such as `ws-claude:…`.
public func parseTerminalPaneSessionId(_ id: String) -> (surface: String, tab: String, pane: String)? {
    let parts = id.split(separator: "/", omittingEmptySubsequences: false).map(String.init)
    guard parts.count == 3, parts.allSatisfy({ !$0.isEmpty }) else { return nil }
    return (parts[0], parts[1], parts[2])
}

/// What one terminal surface keeps between launches: its tabs, which one is
/// selected, the last focused pane of each tab, and the order of the strip.
public struct TerminalSurfaceState: Codable, Equatable, Sendable {
    public var tabs: [TerminalTab]
    /// A tab id, `pinned:<key>` for a pinned tab, or empty.
    public var activeTabId: String
    public var focused: [String: String]
    /// Left-to-right order of the strip as of the user's last drag, pinned ids
    /// included. Nil until then, and again once the last of the surface's own
    /// tabs closes, which means pinned tabs first and the surface's own in
    /// `tabs` order. It can name tabs that aren't shown and miss newer ones, so
    /// read the strip through `stripIds(pinnedKeys:)`.
    public var order: [String]?

    public init(tabs: [TerminalTab], activeTabId: String, focused: [String: String], order: [String]? = nil) {
        self.tabs = tabs
        self.activeTabId = activeTabId
        self.focused = focused
        self.order = order
    }

    public static let empty = TerminalSurfaceState(tabs: [], activeTabId: "", focused: [:])

    /// One shell tab named "Terminal".
    public static func fresh(_ mint: TerminalUidMinter = .shared) -> TerminalSurfaceState {
        let tab = mint.tab()
        let pane = mint.pane()
        return TerminalSurfaceState(tabs: [TerminalTab(id: tab, title: "Terminal", root: .leaf(pane))],
                                    activeTabId: tab, focused: [tab: pane])
    }

    /// What a surface holds with no tabs of its own: one shell when it opens
    /// a shell tab, otherwise nothing, so the owner's pinned tab is all it shows.
    public static func initial(opensShellTab: Bool, _ mint: TerminalUidMinter = .shared) -> TerminalSurfaceState {
        opensShellTab ? fresh(mint) : empty
    }

    /// The saved state, or the initial one when nothing usable is saved.
    /// Tabs of kinds this client doesn't show (the web's diff and editor
    /// tabs) are dropped.
    public static func load(_ data: Data?, opensShellTab: Bool, _ mint: TerminalUidMinter = .shared) -> TerminalSurfaceState {
        struct Loose: Decodable {
            var tabs: [Lossy]?
            var activeTabId: String?
            var focused: [String: String]?
            var order: LossyOrder?
        }
        struct LossyOrder: Decodable {
            var ids: [String]?
            init(from decoder: Decoder) throws { ids = try? [String](from: decoder) }
        }
        struct Lossy: Decodable {
            var tab: TerminalTab?
            init(from decoder: Decoder) throws { tab = try? TerminalTab(from: decoder) }
        }
        guard let data, let loose = try? JSONDecoder().decode(Loose.self, from: data) else {
            return initial(opensShellTab: opensShellTab, mint)
        }
        let tabs = (loose.tabs ?? []).compactMap(\.tab).filter { $0.kind == "terminal" }
        guard !tabs.isEmpty else { return initial(opensShellTab: opensShellTab, mint) }
        var state = TerminalSurfaceState(tabs: tabs, activeTabId: loose.activeTabId ?? "",
                                         focused: loose.focused ?? [:], order: loose.order?.ids)
        state.focused = state.focused.filter { id, pane in tabs.first { $0.id == id }?.root.contains(pane) == true }
        return state
    }

    public func encoded() -> Data {
        (try? JSONEncoder().encode(self)) ?? Data()
    }

    public static func pinnedTabId(_ key: String) -> String { "pinned:\(key)" }

    /// The key of a pinned tab's id; nil for one of the surface's own.
    public static func pinnedKey(_ id: String) -> String? {
        id.hasPrefix("pinned:") ? String(id.dropFirst("pinned:".count)) : nil
    }

    /// The pinned key `activeTabId` selects, if it selects one.
    public var activePinnedKey: String? { Self.pinnedKey(activeTabId) }

    public func tab(_ id: String) -> TerminalTab? {
        tabs.first { $0.id == id }
    }

    /// What tab `tabId` is called, following its focused pane. `shellTitles` is
    /// keyed by PTY id.
    public func title(of tabId: String, surface: String, shellTitles: [String: TerminalShellTitle]) -> String? {
        let shell = focusedPane(in: tabId).flatMap {
            shellTitles[terminalPaneSessionId(surface: surface, tab: tabId, pane: $0)]
        }
        return tab(tabId)?.displayTitle(shell)
    }

    /// The focused pane of a tab: the one saved, or the first when that's gone.
    public func focusedPane(in tabId: String) -> String? {
        guard let tab = tab(tabId) else { return nil }
        if let pane = focused[tabId], tab.root.contains(pane) { return pane }
        return tab.root.firstLeafId
    }

    public func sessionIds(of tabId: String, surface: String) -> [String] {
        (tab(tabId)?.root.leafIds ?? []).map { terminalPaneSessionId(surface: surface, tab: tabId, pane: $0) }
    }

    /// Tabs with a pane whose PTY id is in `sessionKeys`, such as the
    /// sessions with a pending attention item.
    public func tabIds(withSessionsIn sessionKeys: Set<String>, surface: String) -> Set<String> {
        Set(tabs.filter { tab in sessionIds(of: tab.id, surface: surface).contains { sessionKeys.contains($0) } }.map(\.id))
    }

    /// Adds a tab named "Terminal N" and selects it. Returns the new tab's id.
    @discardableResult
    public mutating func openTab(_ mint: TerminalUidMinter = .shared) -> String {
        let tab = mint.tab()
        let pane = mint.pane()
        tabs.append(TerminalTab(id: tab, title: "Terminal \(tabs.count + 1)", root: .leaf(pane)))
        activeTabId = tab
        focused[tab] = pane
        return tab
    }

    /// Names a tab, or with a blank name goes back to its automatic title.
    public mutating func renameTab(_ id: String, to name: String) {
        guard let index = tabs.firstIndex(where: { $0.id == id }) else { return }
        tabs[index].customTitle = sanitizedTerminalTitle(name)
    }

    /// Removes a tab. Its sessions are the caller's to kill. Closing the last
    /// tab opens a fresh one when the surface opens a shell tab; otherwise the
    /// surface selects `fallbackPinnedKey`, or nothing.
    public mutating func closeTab(_ id: String, opensShellTab: Bool, fallbackPinnedKey: String?,
                                  _ mint: TerminalUidMinter = .shared) {
        let remaining = tabs.filter { $0.id != id }
        if remaining.isEmpty {
            if opensShellTab {
                self = .fresh(mint)
            } else {
                self = TerminalSurfaceState(tabs: [], activeTabId: fallbackPinnedKey.map(Self.pinnedTabId) ?? "",
                                            focused: [:])
            }
            return
        }
        tabs = remaining
        focused[id] = nil
        if activeTabId == id { activeTabId = remaining[0].id }
    }

    /// Splits the tab's focused pane and focuses the new one. Returns the new
    /// pane's id, or nil for an unknown tab.
    @discardableResult
    public mutating func split(_ tabId: String, _ direction: SplitDirection, _ mint: TerminalUidMinter = .shared) -> String? {
        guard let index = tabs.firstIndex(where: { $0.id == tabId }), let target = focusedPane(in: tabId) else { return nil }
        let pane = mint.pane()
        tabs[index].root = tabs[index].root.splitting(target, direction, newId: pane)
        focused[tabId] = pane
        return pane
    }

    /// Removes a pane and focuses the first one left. False when it's the
    /// tab's last pane: closing that closes the tab, which is the caller's call.
    public mutating func closePane(_ paneId: String, in tabId: String) -> Bool {
        guard let index = tabs.firstIndex(where: { $0.id == tabId }),
              let root = tabs[index].root.removing(paneId) else { return false }
        tabs[index].root = root
        focused[tabId] = root.firstLeafId
        return true
    }

    public mutating func setRatio(_ ratio: Double, at path: [PaneStep], in tabId: String) {
        guard let index = tabs.firstIndex(where: { $0.id == tabId }) else { return }
        tabs[index].root = tabs[index].root.settingRatio(at: path, ratio)
    }

    public mutating func focus(_ paneId: String, in tabId: String) {
        guard tab(tabId)?.root.contains(paneId) == true else { return }
        focused[tabId] = paneId
    }

    /// The ids of every tab in the strip, left to right, given the pinned tabs
    /// it has right now. Tabs the saved order doesn't know: a pinned one leads
    /// the strip, one of the surface's own goes last.
    public func stripIds(pinnedKeys: [String]) -> [String] {
        let pinnedIds = pinnedKeys.map(Self.pinnedTabId)
        let tabIds = tabs.map(\.id)
        let live = Set(pinnedIds + tabIds)
        let saved = (order ?? []).filter(live.contains)
        let known = Set(saved)
        return pinnedIds.filter { !known.contains($0) } + saved + tabIds.filter { !known.contains($0) }
    }

    /// Moves tab `dragId` next to tab `targetId`. Either can be a pinned tab's id.
    public mutating func moveTab(_ dragId: String, nextTo targetId: String, after: Bool, pinnedKeys: [String]) {
        let ids = stripIds(pinnedKeys: pinnedKeys)
        guard dragId != targetId, let from = ids.firstIndex(of: dragId),
              let target = ids.firstIndex(of: targetId) else { return }
        var next = ids
        next.remove(at: from)
        let anchor = from < target ? target - 1 : target
        next.insert(dragId, at: after ? anchor + 1 : anchor)
        guard next != ids else { return }
        // `tabs` follows the strip, so falling back to the first tab picks the leftmost one.
        tabs = next.compactMap(tab)
        order = orderToSave(afterDrag: next)
    }

    /// The order to save after a drag left the strip as `next`. A pinned tab
    /// that isn't shown right now goes after the rightmost of the tabs that
    /// came before it, so it comes back where the user left it. Closed tabs
    /// drop out.
    private func orderToSave(afterDrag next: [String]) -> [String] {
        let shown = Set(next)
        var result = next
        var insertAt = 0
        for id in order ?? [] {
            if shown.contains(id) {
                insertAt = max(insertAt, (result.firstIndex(of: id) ?? 0) + 1)
            } else if Self.pinnedKey(id) != nil {
                result.insert(id, at: insertAt)
                insertAt += 1
            }
        }
        return result
    }

    /// Drops tab `dragId` on tab `targetId`. It takes the target's place:
    /// after it when dragged forward, before it when dragged back.
    public mutating func dropTab(_ dragId: String, onto targetId: String, pinnedKeys: [String]) {
        let ids = stripIds(pinnedKeys: pinnedKeys)
        guard let from = ids.firstIndex(of: dragId), let to = ids.firstIndex(of: targetId) else { return }
        moveTab(dragId, nextTo: targetId, after: from < to, pinnedKeys: pinnedKeys)
    }

    /// Follows the owner's pinned tabs: selects one that just appeared, and
    /// moves off a selected one that went away.
    public mutating func reconcilePinned(keys: [String], previous: [String]) {
        if let active = activePinnedKey, !keys.contains(active) {
            activeTabId = tabs.first?.id ?? ""
        }
        if let appeared = keys.first(where: { !previous.contains($0) }) {
            activeTabId = Self.pinnedTabId(appeared)
        }
    }
}

// MARK: - Titles

/// What the program in one pane has said about itself.
public struct TerminalShellTitle: Equatable, Sendable {
    /// Set with OSC 0 or 2.
    public private(set) var title: String?
    /// The last component of the folder reported with OSC 7.
    public private(set) var directory: String?

    public init() {}

    public mutating func setTitle(_ raw: String) {
        title = sanitizedTerminalTitle(raw)
    }

    /// `raw` is OSC 7's payload, a `file://host/path` URL; a bare path is
    /// taken too.
    public mutating func setDirectory(_ raw: String?) {
        directory = raw.flatMap(terminalDirectoryName)
    }
}

private func terminalDirectoryName(_ raw: String) -> String? {
    let path: String
    if raw.hasPrefix("/") {
        path = raw
    } else if let url = URLComponents(string: raw), url.scheme == "file" {
        path = url.path
    } else {
        return nil
    }
    return sanitizedTerminalTitle((path as NSString).lastPathComponent)
}

/// A title is text any program can set, so control characters and the marks
/// that reorder the text around them are dropped, and its length is capped.
/// Nil when nothing is left to show.
public func sanitizedTerminalTitle(_ raw: String) -> String? {
    let kept = raw.unicodeScalars.filter { scalar in
        switch scalar.properties.generalCategory {
        case .control, .lineSeparator, .paragraphSeparator: false
        default: !scalar.properties.isBidiControl
        }
    }
    // Capped by scalar: one character can carry any number of combining marks.
    let title = String(String.UnicodeScalarView(kept.prefix(80))).trimmingCharacters(in: .whitespaces)
    // Format characters alone would leave a tab that looks unnamed.
    return title.unicodeScalars.allSatisfy { $0.properties.generalCategory == .format } ? nil : title
}

// MARK: - Dropped files

/// `path` as one shell word. A path holding control characters is written with
/// `$'…'` escapes, so no raw newline or escape byte is ever typed.
public func shellQuotedPath(_ path: String) -> String {
    let isControl = { (s: Unicode.Scalar) in s.properties.generalCategory == .control }
    guard path.unicodeScalars.contains(where: isControl) else {
        // Quotes and backslashes go outside the quotes: fish reads `\` as an
        // escape inside them, where bash and zsh don't.
        var quoted = "'"
        for char in path.unicodeScalars {
            if char == "'" || char == "\\" {
                quoted += "'\\\(char)'"
            } else {
                quoted.unicodeScalars.append(char)
            }
        }
        return quoted + "'"
    }
    var out = "$'"
    for scalar in path.unicodeScalars {
        if isControl(scalar) {
            for byte in String(scalar).utf8 { out += String(format: #"\x%02x"#, byte) }
        } else {
            if scalar == "'" || scalar == "\\" { out += "\\" }
            out.unicodeScalars.append(scalar)
        }
    }
    return out + "'"
}

/// What dropping files onto a pane types: each path quoted, then a space, ready
/// for the next word.
public func droppedFilesText(_ paths: [String]) -> String {
    paths.map { shellQuotedPath($0) + " " }.joined()
}

// MARK: - Reconnecting

/// Whether a server-started session may be attached to again. A failed check
/// is neither yes nor no, since attaching to an ended session would start a
/// plain shell under its id, so it is reported once and asked again.
/// False when cancelled.
public func checkSessionStillRuns(exists: @Sendable () async throws -> Bool,
                                  onFailure: @Sendable (String) async -> Void,
                                  sleep: Sleeper = realSleep) async -> Bool {
    var reported = false
    while !Task.isCancelled {
        do {
            return try await exists()
        } catch {
            if !reported { await onFailure(error.localizedDescription) }
            reported = true
        }
        do { try await sleep(.seconds(1)) } catch { return false }
    }
    return false
}

// MARK: - Keys

/// The modifier keys a terminal shortcut depends on.
public struct TerminalKeyModifiers: OptionSet, Sendable {
    public let rawValue: Int
    public init(rawValue: Int) { self.rawValue = rawValue }

    public static let shift = TerminalKeyModifiers(rawValue: 1)
    public static let control = TerminalKeyModifiers(rawValue: 2)
    public static let option = TerminalKeyModifiers(rawValue: 4)
    public static let command = TerminalKeyModifiers(rawValue: 8)
}

/// What a key press in a focused terminal does instead of reaching the shell.
public enum TerminalKeyAction: Equatable, Sendable {
    /// Bytes for the PTY that skip the terminal's own key encoding.
    case send(String)
    case newTab
    case closeTab
    case split(SplitDirection)
    /// Steps the font size; nil goes back to the default.
    case fontSize(step: Int?)
    /// A surface shortcut that does nothing here, kept from the app menu
    /// so Cmd+W on a pinned tab doesn't close the window.
    case ignore
}

/// Return and the keypad's Enter.
private let returnKeyCodes: Set<UInt16> = [36, 76]

/// The surface shortcut for a key press, or nil when the key belongs to the
/// shell. `characters` is the key without modifiers, as AppKit reports it.
public func terminalKeyAction(keyCode: UInt16, modifiers: TerminalKeyModifiers, characters: String?,
                              pinnedActive: Bool) -> TerminalKeyAction? {
    if modifiers == .shift, returnKeyCodes.contains(keyCode) {
        // What Claude Code reads as a newline rather than submit.
        return .send("\u{1b}\r")
    }
    // Command only: Ctrl+D, T and W belong to the shell.
    guard modifiers.contains(.command), !modifiers.contains(.control), !modifiers.contains(.option) else { return nil }
    let shift = modifiers.contains(.shift)
    switch characters?.lowercased() {
    case "t" where !shift: return .newTab
    // A pinned tab's owner decides what closing it does, so the shortcut leaves it alone.
    case "w" where !shift: return pinnedActive ? .ignore : .closeTab
    // A pinned tab is a single session, with no panes to split.
    case "d": return pinnedActive ? .ignore : .split(shift ? .horizontal : .vertical)
    case "=", "+": return .fontSize(step: 1)
    case "-": return .fontSize(step: -1)
    case "0": return .fontSize(step: nil)
    default: return nil
    }
}

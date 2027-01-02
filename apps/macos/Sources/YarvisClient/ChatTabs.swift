import Foundation

// The Chat page's rules apart from any UI. They match the web client's
// (`chatTabs.ts`, `chat.ts`, `useChatThread.ts`, `TurnActivity.tsx`) so a
// chat behaves the same whichever client the user picks up.

// MARK: - Tabs

/// The open chat tabs and which one is in front. Saved between launches.
public struct ChatTabsState: Codable, Equatable, Sendable {
    public struct Tab: Codable, Equatable, Sendable, Identifiable {
        public var id: String
        /// Nil for a new chat whose session is created on its first send.
        public var sessionId: String?

        public init(id: String, sessionId: String? = nil) {
            self.id = id
            self.sessionId = sessionId
        }
    }

    public private(set) var tabs: [Tab]
    public private(set) var activeId: String

    public init(tabs: [Tab], activeId: String) {
        self.tabs = tabs
        self.activeId = activeId
    }

    public static func single(_ tabId: String) -> ChatTabsState {
        ChatTabsState(tabs: [Tab(id: tabId)], activeId: tabId)
    }

    /// Reads a saved state, or nil when it's empty or broken. A saved active
    /// id that no tab has falls back to the first tab.
    public static func restore(_ data: Data?) -> ChatTabsState? {
        guard let data, var state = try? JSONDecoder().decode(ChatTabsState.self, from: data),
              let first = state.tabs.first else { return nil }
        if !state.tabs.contains(where: { $0.id == state.activeId }) { state.activeId = first.id }
        return state
    }

    public var active: Tab? { tabs.first { $0.id == activeId } }

    public mutating func add(_ tabId: String) {
        tabs.append(Tab(id: tabId))
        activeId = tabId
    }

    public mutating func select(_ tabId: String) {
        if tabs.contains(where: { $0.id == tabId }) { activeId = tabId }
    }

    /// Brings a chat on screen. A tab that already has it is focused, so one
    /// chat never runs in two tabs at once. Otherwise the active tab takes it
    /// if it's empty and `activeTabIdle`, and failing that it opens in a new
    /// tab with `newTabId`. Returns the tab that shows it.
    @discardableResult
    public mutating func open(sessionId: String, newTabId: String, activeTabIdle: Bool) -> String {
        if let existing = tabs.first(where: { $0.sessionId == sessionId }) {
            activeId = existing.id
            return existing.id
        }
        if let active, active.sessionId == nil, activeTabIdle {
            setSession(active.id, sessionId)
            return active.id
        }
        tabs.append(Tab(id: newTabId, sessionId: sessionId))
        activeId = newTabId
        return newTabId
    }

    /// Closes a tab and focuses its neighbour. Closing the last tab leaves an
    /// empty one with `newTabId`, so the page always has a composer.
    public mutating func close(_ tabId: String, newTabId: String) {
        guard let at = tabs.firstIndex(where: { $0.id == tabId }) else { return }
        tabs.remove(at: at)
        if tabs.isEmpty {
            self = .single(newTabId)
        } else if activeId == tabId {
            activeId = tabs[min(at, tabs.count - 1)].id
        }
    }

    /// Closes every tab but `tabId` and brings it to the front. Returns the
    /// closed tabs' ids so their turns can be stopped.
    @discardableResult
    public mutating func closeOthers(_ tabId: String) -> [String] {
        guard let kept = tabs.first(where: { $0.id == tabId }) else { return [] }
        let closed = tabs.map(\.id).filter { $0 != tabId }
        tabs = [kept]
        activeId = tabId
        return closed
    }

    /// Moves a dragged tab next to `target`, before it or `after` it.
    public mutating func move(_ tabId: String, onto target: String, after: Bool) {
        guard tabId != target, tabs.contains(where: { $0.id == target }),
              let from = tabs.firstIndex(where: { $0.id == tabId }) else { return }
        let tab = tabs.remove(at: from)
        let at = tabs.firstIndex { $0.id == target } ?? tabs.count
        tabs.insert(tab, at: after ? at + 1 : at)
    }

    /// Focuses the tab `offset` places from the active one, wrapping around
    /// the ends, for Ctrl-Tab and Ctrl-Shift-Tab.
    public mutating func cycle(by offset: Int) {
        guard let at = tabs.firstIndex(where: { $0.id == activeId }) else { return }
        let count = tabs.count
        activeId = tabs[((at + offset) % count + count) % count].id
    }

    public mutating func setSession(_ tabId: String, _ sessionId: String?) {
        guard let i = tabs.firstIndex(where: { $0.id == tabId }) else { return }
        tabs[i].sessionId = sessionId
    }
}

/// A tab's name: the session's title, "Untitled chat" for a session with
/// none, or "New chat" before it has a session.
public func chatTabLabel(sessionId: String?, sessions: [ChatSession]) -> String {
    guard let sessionId else { return "New chat" }
    return sessions.first { $0.id == sessionId }?.title ?? "Untitled chat"
}

/// The Chats sidebar's search: sessions whose title holds every word of
/// `query`, ignoring case. A blank query keeps them all.
public func filterChatSessions(_ sessions: [ChatSession], query: String) -> [ChatSession] {
    let words = query.lowercased().split(whereSeparator: \.isWhitespace)
    guard !words.isEmpty else { return sessions }
    return sessions.filter { s in
        let title = (s.title ?? "Untitled chat").lowercased()
        return words.allSatisfy { title.contains($0) }
    }
}

/// Splits the chat history into recent chats and ones with no activity for
/// two weeks, which the sidebar folds under "Older". Each part keeps its order.
public func splitChatSessionsByAge(_ sessions: [ChatSession],
                                   now: Date = Date()) -> (recent: [ChatSession], older: [ChatSession]) {
    let cutoff = now.addingTimeInterval(-14 * 86_400)
    var recent: [ChatSession] = []
    var older: [ChatSession] = []
    for s in sessions {
        if let at = parseISODate(s.updatedAt), at <= cutoff { older.append(s) } else { recent.append(s) }
    }
    return (recent, older)
}

// MARK: - Effort

/// How hard a model thinks before answering. Mirrors the web's `effort.ts`
/// and the server's `ReasoningEffort`; callers use nil for the provider's default.
public enum ReasoningEffort: String, CaseIterable, Sendable {
    case minimal, low, medium, high, xhigh

    public var label: String {
        switch self {
        case .minimal: "Minimal"
        case .low: "Low"
        case .medium: "Medium"
        case .high: "High"
        case .xhigh: "Extra high"
        }
    }

    /// Tooltip for every effort picker.
    public static let hint = "How hard the model thinks before it answers. Higher is slower and uses more tokens. "
        + "Default leaves it to the provider."
}

/// Whether the catalogue tags this model `reasoning`, which is what offers an
/// effort picker. The server ignores effort for any other model.
public func modelTakesEffort(_ providers: [ProviderInfo], provider: String?, model: String?) -> Bool {
    providers.first { $0.id == provider }?.models.first { $0.id == model }?
        .capabilities.contains("reasoning") ?? false
}

// MARK: - Messages

/// Where a message came from, when not typed in a chat tab.
public struct ChatMessageMetadata: Codable, Sendable, Equatable {
    /// `telegram`, `voice`, `browser`, `meeting` or `scheduled-task`.
    public var source: String?
    public var telegramUserId: Double?
    public var telegramUsername: String?
    public var telegramFirstName: String?

    public init(source: String? = nil, telegramUserId: Double? = nil, telegramUsername: String? = nil,
                telegramFirstName: String? = nil) {
        self.source = source
        self.telegramUserId = telegramUserId
        self.telegramUsername = telegramUsername
        self.telegramFirstName = telegramFirstName
    }

    /// The assistant's own note to itself, though its role is the user's.
    public var isScheduledTask: Bool { source == "scheduled-task" }
}

/// The label above a message. Messages from another surface say so, and a
/// Telegram one names its sender, so they read apart from ones typed here.
public func chatMessageLabel(role: String, metadata: ChatMessageMetadata?) -> String {
    switch metadata?.source {
    // Spoken turns are transcribed, so a word that looks wrong was probably misheard.
    case "voice": return "\(role) · spoken"
    case "browser": return "\(role) · Chrome"
    // Captured from a tab: anyone in the meeting may have said it.
    case "meeting": return "Meeting"
    // Stored with the user role, but the assistant wrote it for itself.
    case "scheduled-task": return "Yarvis · scheduled task"
    case "telegram":
        let who = metadata?.telegramUsername.flatMap { $0.isEmpty ? nil : "@\($0)" }
            ?? metadata?.telegramFirstName.flatMap { $0.isEmpty ? nil : $0 }
            ?? metadata?.telegramUserId.map { String(Int64($0)) }
        return who.map { "Telegram · \($0)" } ?? "Telegram"
    default: return role
    }
}

/// The thread as it should look the moment a turn is sent. A rewind drops
/// the chosen message and everything after it, as the server does. A resend,
/// or the same text as the last user message, adds no second bubble, since
/// the server counts it as the same turn.
public func messagesForTurn(_ messages: [ChatMessage], text: String, sessionId: String,
                            rewindTo: String? = nil, resend: Bool = false, now: Date = Date()) -> [ChatMessage] {
    var bubble = ChatMessage(id: "local-\(UUID().uuidString)", sessionId: sessionId, role: "user", content: text,
                             createdAt: ISO8601DateFormatter().string(from: now))
    if let rewindTo {
        guard let at = messages.firstIndex(where: { $0.id == rewindTo }) else { return messages + [bubble] }
        // The server keeps a scheduled task's marker on a resend, so its prompt never reads as typed.
        if let original = messages[at].metadata, original.isScheduledTask { bubble.metadata = original }
        return messages[..<at] + [bubble]
    }
    if resend { return messages }
    if let last = messages.last, last.role == "user", last.content == text { return messages }
    return messages + [bubble]
}

/// True for a message the server saved, as opposed to one shown locally
/// while its turn runs. Only saved messages can be rewound to.
public func isSavedMessage(_ m: ChatMessage) -> Bool { !m.id.hasPrefix("local-") }

// MARK: - Tool activity

/// The one line a finished turn's tool calls fold under.
public func toolActivitySummary(_ tools: [ToolActivity], thought: Bool) -> String {
    if tools.isEmpty { return "Thought about it" }
    let count = "\(tools.count) tool call\(tools.count == 1 ? "" : "s")"
    let failed = tools.filter { $0.status == "error" || $0.status == "denied" }.count
    let flagged = tools.filter { pageFlag($0) != nil }.count
    return (thought ? "Thought, " : "Used ") + count + (failed > 0 ? " · \(failed) failed" : "")
        + (flagged > 0 ? " · \(flagged) page\(flagged == 1 ? "" : "s") flagged" : "")
}

/// What the decision model flagged on a page this call read, or nil. The
/// server writes the verdict first, so it survives the cut a stored result
/// gets. An MCP server's tool may share the name, so only the built-in one counts.
public func pageFlag(_ tool: ToolActivity) -> String? {
    guard tool.name == "read_web_page", (tool.server ?? "").isEmpty, tool.status == "ok",
          let result = tool.result else { return nil }
    if result.hasPrefix(#"{"check":"injection""#) { return "Possible prompt injection" }
    if result.hasPrefix(#"{"check":"malicious""#) { return "Possibly malicious page" }
    return nil
}

/// A tool call's duration: whole milliseconds under a second, else tenths of a second.
public func formatToolDuration(_ ms: Double) -> String {
    ms < 1000 ? "\(Int(ms.rounded())) ms" : String(format: "%.1f s", ms / 1000)
}

// MARK: - Queue

/// Messages typed while a turn runs, sent one per turn once it finishes.
/// After a failed or stopped turn the queue is held until the user sends
/// from it, so a bad turn doesn't fire everything typed behind it.
public struct MessageQueue: Equatable, Sendable {
    public private(set) var items: [String] = []
    public private(set) var held = false

    public init() {}

    /// False for blank text, which isn't queued.
    @discardableResult
    public mutating func enqueue(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        items.append(trimmed)
        return true
    }

    public mutating func remove(at index: Int) {
        if items.indices.contains(index) { items.remove(at: index) }
    }

    /// The message to send on its own once a turn has finished cleanly.
    public mutating func drain() -> String? {
        guard !held, !items.isEmpty else { return nil }
        return items.removeFirst()
    }

    /// The front message, for the user's "Send next" while the queue is held.
    public mutating func takeNext() -> String? {
        items.isEmpty ? nil : items.removeFirst()
    }

    public mutating func turnStarted() { held = false }

    public mutating func turnEnded(failed: Bool) {
        if failed { held = true }
    }

    /// Puts back a message whose send was refused, and holds the queue so it
    /// isn't picked straight back up.
    public mutating func sendRefused(_ text: String) {
        items.insert(text, at: 0)
        held = true
    }

    public mutating func clear() {
        items = []
        held = false
    }
}

// MARK: - Workspace mentions

/// Rewrites workspace ids in model text as `yarvis://workspace/` links named
/// after the workspace, so a reply that names one by id can open it. Only
/// known ids are linked, and never one inside a URL, a path or inline code.
public func linkWorkspaceMentions(_ text: String, names: [String: String]) -> String {
    guard !names.isEmpty else { return text }
    // Split on backticks so inline code spans (the odd segments) are left alone.
    let parts = text.components(separatedBy: "`")
    return parts.enumerated().map { i, part in
        i % 2 == 1 ? part : linkMentions(in: part, names: names)
    }.joined(separator: "`")
}

/// Names each workspace link after its workspace, whatever label the text gave
/// it, and unlinks one whose name isn't known, so a made-up label never opens
/// anything. Works on parsed markdown, so it covers a reference-style link as
/// well as an inline one.
public func nameWorkspaceLinks(_ text: AttributedString, names: [String: String]) -> AttributedString {
    let lowered = Dictionary(names.map { ($0.key.lowercased(), $0.value) }, uniquingKeysWith: { a, _ in a })
    var out = AttributedString()
    for (link, range) in text.runs[\.link] {
        guard let link, case .workspace(let id)? = YarvisPlace(link) else {
            out += AttributedString(text[range])
            continue
        }
        if let name = lowered[id], let attributes = text[range].runs.first?.attributes {
            out += AttributedString(name, attributes: attributes)
        } else {
            var label = AttributedString(text[range])
            label.link = nil
            out += label
        }
    }
    return out
}

/// A known workspace id found standing alone in text.
public struct WorkspaceMention: Equatable, Sendable {
    public var range: NSRange
    /// Lowercased.
    public var id: String
    public var name: String
}

/// Finds the ids of known workspaces in text. An id next to a word
/// character, `/` or `-` is part of a path, URL or longer token, not a mention.
public struct WorkspaceMentionMatcher: Sendable {
    private let pattern: NSRegularExpression

    /// `alsoBefore` and `alsoAfter` are more characters that rule an id out
    /// when they touch it, as regex class members.
    public init(alsoBefore: String = "", alsoAfter: String = "") {
        let id = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
        pattern = try! NSRegularExpression(
            pattern: #"(?<![\w/\-"# + alsoBefore + "])" + id + #"(?![\w/\-"# + alsoAfter + "])",
            options: [.caseInsensitive])
    }

    /// For plain text.
    public static let plain = WorkspaceMentionMatcher()
    /// For markdown, where an id already inside `[…]` is a link's text.
    public static let markdown = WorkspaceMentionMatcher(alsoBefore: #"\["#, alsoAfter: #"\]"#)

    /// `names` is keyed by id in any case.
    public func mentions(in text: String, names: [String: String]) -> [WorkspaceMention] {
        guard !names.isEmpty else { return [] }
        let lowered = Dictionary(names.map { ($0.key.lowercased(), $0.value) }, uniquingKeysWith: { a, _ in a })
        let ns = text as NSString
        return pattern.matches(in: text, range: NSRange(location: 0, length: ns.length)).compactMap { match in
            let id = ns.substring(with: match.range).lowercased()
            return lowered[id].map { WorkspaceMention(range: match.range, id: id, name: $0) }
        }
    }
}

private func linkMentions(in text: String, names: [String: String]) -> String {
    let ns = text as NSString
    var out = ""
    var last = 0
    for mention in WorkspaceMentionMatcher.markdown.mentions(in: text, names: names) {
        out += ns.substring(with: NSRange(location: last, length: mention.range.location - last))
        let label = mention.name.replacingOccurrences(of: "[", with: "\\[").replacingOccurrences(of: "]", with: "\\]")
        out += "[\(label)](yarvis://workspace/\(mention.id))"
        last = mention.range.location + mention.range.length
    }
    out += ns.substring(from: last)
    return out
}

// MARK: - Links

/// What following a link in a reply or an artifact does.
public enum ChatLinkAction: Equatable, Sendable {
    case openInBrowser(URL)
    case openArtifact(id: String)
    /// A `yarvis://` place the app's router opens.
    case openPlace(URL)
    case ignore
}

/// Only http(s) leaves the app, since another scheme could launch something.
/// In-app links from an untrusted artifact are ignored: its content came from
/// outside the chat, so it doesn't get to move the app around.
public func chatLinkAction(_ url: URL, fromUntrusted: Bool = false) -> ChatLinkAction {
    switch url.scheme?.lowercased() {
    case "http", "https":
        return .openInBrowser(url)
    case "yarvis":
        guard !fromUntrusted, let place = YarvisPlace(url) else { return .ignore }
        if case .artifact(let id) = place { return .openArtifact(id: id) }
        return .openPlace(url)
    default:
        return .ignore
    }
}

import Foundation
import Observation
import YarvisClient

/// The Chat page: its tabs, each with its own thread so background tabs keep
/// streaming, the shared session list and model choices, and the artifact pane.
@MainActor @Observable
final class ChatModel {
    unowned let app: AppModel
    let client: YarvisClient

    var sessions: [ChatSession] = []
    var sessionsError: String?
    @ObservationIgnored private var sessionsLoad: Task<Void, Never>?
    /// Why the last chat couldn't be deleted.
    var deleteError: String?
    /// Why the provider list couldn't be read, shown by the model picker.
    var providersError: String?
    private(set) var providers: [ProviderInfo] = []
    private(set) var tabs: ChatTabsState {
        didSet { serverDefaults.set(try? JSONEncoder().encode(tabs), Self.tabsKey) }
    }
    private(set) var threads: [String: ChatThread] = [:]
    /// Omni Chat widgets' threads. Made while a view renders, so not observed.
    @ObservationIgnored private var detachedThreads: [String: ChatThread] = [:]
    var historyOpen: Bool {
        didSet { UserDefaults.standard.set(historyOpen, forKey: Self.historyKey) }
    }
    /// The Thinking checkbox, shared by every tab.
    var reasoningOn: Bool {
        didSet { UserDefaults.standard.set(reasoningOn, forKey: Self.reasoningKey) }
    }
    /// The effort picker, shared by every tab as on the web. Nil is the
    /// provider's default.
    var effort: ReasoningEffort? {
        didSet { UserDefaults.standard.set(effort?.rawValue, forKey: Self.effortKey) }
    }
    /// Bumped to ask the front tab's composer to take the keyboard focus.
    private(set) var composerFocusRequest = 0
    /// The artifact open in the side pane.
    private(set) var artifact: ChatArtifactModel?
    let mcp: McpConnectionModel

    private let serverDefaults: ServerDefaults
    private static let tabsKey = "yarvis.chat.tabs"
    private static let historyKey = "yarvis.chat.historyOpen"
    private static let reasoningKey = "yarvis.chat.reasoning"
    private static let effortKey = "yarvis.chat.effort"
    /// Omni's builder shares the Chat tab's model pick, as on the web.
    static let providerKey = "chat.provider"
    static let modelKey = "chat.model"

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
        serverDefaults = ServerDefaults(server: client.baseURL)
        let defaults = UserDefaults.standard
        tabs = ChatTabsState.restore(serverDefaults.data(Self.tabsKey)) ?? .single(UUID().uuidString)
        historyOpen = defaults.object(forKey: Self.historyKey) as? Bool ?? true
        reasoningOn = defaults.bool(forKey: Self.reasoningKey)
        effort = defaults.string(forKey: Self.effortKey).flatMap(ReasoningEffort.init(rawValue:))
        mcp = McpConnectionModel(client: client)
        for tab in tabs.tabs {
            threads[tab.id] = ChatThread(id: tab.id, sessionId: tab.sessionId, chat: self, client: client)
        }
        reloadSessions()
        reloadProviders()
    }

    var activeThread: ChatThread? { threads[tabs.activeId] }

    func thread(_ tabId: String) -> ChatThread? { threads[tabId] }

    func label(_ tab: ChatTabsState.Tab) -> String {
        chatTabLabel(sessionId: threads[tab.id]?.sessionId ?? tab.sessionId, sessions: sessions)
    }

    /// The tab showing this chat, if one is.
    func tabId(showing sessionId: String) -> String? {
        tabs.tabs.first { threads[$0.id]?.sessionId == sessionId }?.id
    }

    // MARK: Interface for AppModel

    func resync() {
        reloadSessions()
        reloadProviders()
        for thread in threads.values { thread.reload() }
        for thread in detachedThreads.values { thread.reload() }
    }

    /// Opens a thread asked for from another page, such as an attention item.
    func openSession(_ id: String) {
        let newTab = UUID().uuidString
        let shownIn = tabs.open(sessionId: id, newTabId: newTab,
                                activeTabIdle: !(activeThread?.busy ?? false))
        if let thread = threads[shownIn] {
            if thread.sessionId != id { thread.load(id) }
        } else {
            threads[shownIn] = makeThread(shownIn, sessionId: id)
        }
    }

    func stop() {
        for thread in threads.values { thread.stop() }
        for thread in detachedThreads.values { thread.stop() }
        artifact?.stop()
        mcp.stopPolling()
    }

    // MARK: Tabs

    func newTab() {
        let id = UUID().uuidString
        tabs.add(id)
        threads[id] = makeThread(id, sessionId: nil)
        focusComposer()
    }

    func focusComposer() {
        composerFocusRequest += 1
    }

    /// A new, empty thread outside the tabs, for an Omni Chat widget. It is
    /// reloaded and given a model like a tab's until `releaseDetached`.
    func detachedThread() -> ChatThread {
        let thread = makeThread(UUID().uuidString, sessionId: nil)
        detachedThreads[thread.id] = thread
        return thread
    }

    /// Stops a thread from `detachedThread` and forgets it.
    func releaseDetached(_ thread: ChatThread) {
        thread.stop()
        detachedThreads[thread.id] = nil
    }

    private func makeThread(_ tabId: String, sessionId: String?) -> ChatThread {
        let thread = ChatThread(id: tabId, sessionId: sessionId, chat: self, client: client)
        thread.adoptDefaultModel(defaultPick)
        return thread
    }

    func select(_ tabId: String) {
        tabs.select(tabId)
    }

    /// Closes a tab, stopping its turn if one is running.
    func close(_ tabId: String) {
        threads[tabId]?.stop()
        threads[tabId] = nil
        let replacement = UUID().uuidString
        tabs.close(tabId, newTabId: replacement)
        if threads[replacement] == nil, tabs.tabs.contains(where: { $0.id == replacement }) {
            threads[replacement] = makeThread(replacement, sessionId: nil)
        }
    }

    /// Closes every tab but this one, stopping their turns.
    func closeOthers(_ tabId: String) {
        for closed in tabs.closeOthers(tabId) {
            threads[closed]?.stop()
            threads[closed] = nil
        }
    }

    func move(_ tabId: String, onto target: String, after: Bool) {
        tabs.move(tabId, onto: target, after: after)
    }

    /// Ctrl-Tab and Ctrl-Shift-Tab.
    func cycleTab(by offset: Int) {
        tabs.cycle(by: offset)
    }

    // MARK: Sessions

    /// The newest call wins, so a slow older read can't replace what it got.
    func reloadSessions() {
        sessionsLoad?.cancel()
        sessionsLoad = Task {
            do {
                let listed = try await client.chatSessions()
                guard !Task.isCancelled else { return }
                sessions = listed
                sessionsError = nil
            } catch {
                guard !Task.isCancelled else { return }
                sessionsError = error.localizedDescription
            }
        }
    }

    func sessionCreated(_ session: ChatSession, inTab tabId: String) {
        tabs.setSession(tabId, session.id)
        if !sessions.contains(where: { $0.id == session.id }) { sessions.insert(session, at: 0) }
    }

    /// Deletes a chat for good, once the user has confirmed. Its tab closes,
    /// and an Omni Chat widget showing it starts afresh.
    func delete(_ session: ChatSession) {
        Task {
            do {
                try await client.deleteChatSession(id: session.id)
            } catch {
                deleteError = error.localizedDescription
                return
            }
            sessions.removeAll { $0.id == session.id }
            if let tab = tabId(showing: session.id) { close(tab) }
            for thread in detachedThreads.values where thread.sessionId == session.id { thread.load(nil) }
            // A list read that began before the delete could bring it back.
            reloadSessions()
        }
    }

    /// The server names a thread after its first turn, so the list is read
    /// again while this one has no title.
    func turnFinished(sessionId: String) {
        if sessions.first(where: { $0.id == sessionId })?.title == nil { reloadSessions() }
    }

    // MARK: Providers

    func reloadProviders() {
        Task {
            do {
                providers = try await client.chatProviders()
                providersError = nil
                for thread in threads.values { thread.adoptDefaultModel(defaultPick) }
                for thread in detachedThreads.values { thread.adoptDefaultModel(defaultPick) }
            } catch {
                providersError = error.localizedDescription
            }
        }
    }

    private var defaultPick: (provider: String, model: String)? {
        defaultChatModel(providers, savedProvider: serverDefaults.string(Self.providerKey),
                         savedModel: serverDefaults.string(Self.modelKey))
    }

    /// Each tab keeps its own model, and a new tab starts from the last pick.
    func remember(provider: String, model: String) {
        serverDefaults.set(provider, Self.providerKey)
        serverDefaults.set(model, Self.modelKey)
    }

    /// The last model picked in any tab, as saved; the Memory page's recap uses it.
    var savedPick: (provider: String?, model: String?) {
        (serverDefaults.string(Self.providerKey), serverDefaults.string(Self.modelKey))
    }

    /// The page came back into view or the window regained focus.
    func becameVisible() {
        reloadSessions()
        reloadProviders()
        mcp.recheck()
    }

    // MARK: Links and artifacts

    /// Follows a link in a reply or an artifact, by the rule in `chatLinkAction`.
    func follow(_ url: URL, fromUntrusted: Bool = false) {
        switch chatLinkAction(url, fromUntrusted: fromUntrusted) {
        case .openInBrowser(let url): openWebLink(url)
        case .openArtifact(let id): openArtifact(id)
        case .openPlace(let url): app.open(link: url)
        case .ignore: break
        }
    }

    func openArtifact(_ id: String) {
        if artifact?.id == id { return }
        artifact?.stop()
        let pane = ChatArtifactModel(id: id, client: client)
        artifact = pane
        pane.start()
    }

    func closeArtifact() {
        artifact?.stop()
        artifact = nil
    }

    var workspaceNames: [String: String] {
        Dictionary((app.workspaces?.workspaces ?? []).map { ($0.id, $0.name) }, uniquingKeysWith: { a, _ in a })
    }
}

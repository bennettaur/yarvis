import AppKit
import Foundation
import Observation
import YarvisClient

/// The pages in the sidebar, in the web UI's nav order. Dashboard and
/// Settings sit in their own group at the bottom, as in the web UI's rail.
enum Section: String, Hashable, CaseIterable {
    // Declaration order is the Cmd-Shift-] / Cmd-Shift-[ cycle order.
    case chat, omni, terminal, workspaces, tasks, prs, review, reflect, issues, memory, calendar, alarms, jobs, sessions
    case headsDown = "heads-down"
    case factory, voice, field, dashboard, settings

    static let top: [Section] = [
        .chat,
        .omni,
        .terminal,
        .workspaces,
        .tasks,
        .prs,
        .review,
        .reflect,
        .issues,
        .memory,
        .calendar,
        .alarms,
        .jobs,
        .sessions,
        .headsDown,
        .factory,
        .voice,
        .field,
    ]

    /// Below `top` in the sidebar, as the web UI pins them to the rail's foot.
    static let pinned: [Section] = [.dashboard, .settings]

    /// The pages Cmd-1 to Cmd-9 open, in order.
    static let digitPages: [Section] = digitShortcutPageIds(top.map(\.rawValue)).compactMap(Section.init(rawValue:))

    var title: String {
        switch self {
        case .chat: return "Chat"
        case .omni: return "Omni"
        case .terminal: return "Terminal"
        case .workspaces: return "Workspaces"
        case .tasks: return "Tasks"
        case .prs: return "PRs"
        case .review: return "Review"
        case .reflect: return "Reflect"
        case .issues: return "Issues"
        case .memory: return "Memory"
        case .calendar: return "Calendar"
        case .alarms: return "Alarms"
        case .sessions: return "Sessions"
        case .jobs: return "Automations"
        case .headsDown: return "Heads down"
        case .factory: return "Factory"
        case .dashboard: return "Dashboard"
        case .field: return "Agent Field"
        case .voice: return "Voice"
        case .settings: return "Settings"
        }
    }

    var symbol: String {
        switch self {
        case .chat: return "bubble.left.and.bubble.right"
        case .omni: return "rectangle.3.group"
        case .terminal: return "terminal"
        case .workspaces: return "square.stack.3d.up"
        case .tasks: return "checkmark.circle"
        case .prs: return "arrow.triangle.pull"
        case .review: return "checklist"
        case .reflect: return "chart.bar.xaxis"
        case .issues: return "smallcircle.filled.circle"
        case .memory: return "brain"
        case .calendar: return "calendar"
        case .alarms: return "alarm"
        case .sessions: return "clock.arrow.circlepath"
        case .jobs: return "timer"
        case .headsDown: return "scope"
        case .factory: return "hammer"
        case .dashboard: return "gauge.with.dots.needle.50percent"
        case .field: return "sparkles"
        case .voice: return "waveform"
        case .settings: return "gearshape"
        }
    }
}

/// The signed-in connection and everything that hangs off it.
@MainActor @Observable
final class AppModel {
    private(set) var server: URL?
    private(set) var client: YarvisClient?
    private(set) var device: Device?
    /// Why the app last signed out on its own, shown on the sign-in screen.
    var signOutReason: String?
    var section: Section = Section(rawValue: UserDefaults.standard.string(forKey: "section") ?? "") ?? .chat {
        didSet { UserDefaults.standard.set(section.rawValue, forKey: "section") }
    }
    /// The attention bar beside the page, open until the user collapses it, as on the web.
    var attentionOpen = UserDefaults.standard.bool(forKey: "attention.barOpen") {
        didSet {
            UserDefaults.standard.set(attentionOpen, forKey: "attention.barOpen")
            if attentionOpen { attention?.clearToasts() }
        }
    }
    /// A code prompt is up while this is set; the sheet resumes it.
    var codeRequest: CheckedContinuation<String?, Never>?

    private(set) var chat: ChatModel?
    private(set) var omni: OmniModel?
    private(set) var attention: AttentionModel?
    private(set) var terminals: TerminalsModel?
    private(set) var workspaces: WorkspacesModel?
    private(set) var review: ReviewModel?
    private(set) var reflect: ReflectModel?
    private(set) var issues: IssuesModel?
    private(set) var prs: PrsModel?
    private(set) var mergeQueue: MergeQueueModel?
    private(set) var settings: SettingsModel?
    private(set) var memory: MemoryModel?
    private(set) var calendar: CalendarModel?
    private(set) var alarms: AlarmsModel?
    private(set) var automations: AutomationsModel?
    private(set) var headsDown: HeadsDownModel?
    private(set) var factory: FactoryModel?
    private(set) var tasks: TasksModel?
    private(set) var sessions: SessionsModel?
    private(set) var field: AgentFieldModel?
    private(set) var voice: VoiceModel?
    /// The open quick switcher; nil while it's closed.
    private(set) var quickSwitch: QuickSwitchModel?
    /// What the quick switcher last read; nil for a list it hasn't. A page
    /// holds its list only once it has been shown.
    @ObservationIgnored private(set) var quickSwitchLists: QuickSwitchLists = (nil, nil)
    typealias QuickSwitchLists = (workspaces: [WorkspaceSummary]?, reviews: [ReviewWorkspace]?)
    /// Kept per server, since the ids are that server's.
    private(set) var recentPlaces = RecentPlaces()
    private static let recentPlacesKey = "recentPlaces"
    private var events: EventStream?
    private var eventsTask: Task<Void, Never>?
    /// Changes on every connect and sign-out, so a 401 or 4401 that an older
    /// connection reports late can't sign out the current one.
    private var connection = UUID()

    @ObservationIgnored private let takeoverPanels = AlarmTakeoverPanels()

    private static let serverKey = "serverURL"
    private static let revokedMessage = "This device was signed out by the server."

    init() {
        followTakeover()
        followDockBadge()
    }

    var lastServer: String { UserDefaults.standard.string(forKey: Self.serverKey) ?? "" }

    /// Signs back in with the token saved for the last server, if any, unless
    /// already signed in.
    func restore() {
        guard let saved = savedSignInToRestore(connected: client != nil,
                                               savedServer: UserDefaults.standard.string(forKey: Self.serverKey),
                                               token: TokenStore.load(server:))
        else { return }
        connect(server: saved.server, token: saved.token, device: nil)
    }

    func signIn(serverInput: String, _ request: SignInRequest) async throws {
        let url = try parseServerURL(serverInput)
        let signedIn = try await YarvisClient.signIn(baseURL: url, request)
        try TokenStore.save(signedIn.token, server: url)
        UserDefaults.standard.set(url.absoluteString, forKey: Self.serverKey)
        signOutReason = nil
        connect(server: url, token: signedIn.token, device: signedIn.device)
    }

    private func connect(server: URL, token: String, device: Device?) {
        // The models about to be replaced would otherwise keep their sockets
        // and polling tasks running beside the new ones.
        if client != nil { stopConnections() }
        let connection = UUID()
        self.connection = connection
        let client = YarvisClient(baseURL: server, token: token) { [weak self] in
            Task { @MainActor in self?.serverSignedOut(connection: connection) }
        }
        self.server = server
        self.client = client
        self.device = device
        quickSwitch = nil
        quickSwitchLists = (nil, nil)
        recentPlaces = RecentPlaces(data: ServerDefaults(server: server).data(Self.recentPlacesKey))
        chat = ChatModel(app: self, client: client)
        omni = OmniModel(app: self, client: client)
        attention = AttentionModel(app: self, client: client)
        terminals = TerminalsModel(app: self, client: client)
        workspaces = WorkspacesModel(app: self, client: client)
        review = ReviewModel(app: self, client: client)
        reflect = ReflectModel(app: self, client: client)
        issues = IssuesModel(app: self, client: client)
        let mergeQueue = MergeQueueModel(client: client)
        self.mergeQueue = mergeQueue
        prs = PrsModel(app: self, client: client, mergeQueue: mergeQueue)
        settings = SettingsModel(app: self, client: client)
        memory = MemoryModel(app: self, client: client)
        calendar = CalendarModel(app: self, client: client)
        alarms = AlarmsModel(app: self, client: client)
        automations = AutomationsModel(app: self, client: client)
        headsDown = HeadsDownModel(app: self, client: client)
        factory = FactoryModel(app: self, client: client)
        tasks = TasksModel(app: self, client: client)
        sessions = SessionsModel(app: self, client: client)
        field = AgentFieldModel(client: client)
        voice = VoiceModel(app: self, client: client)
        attention?.start()
        alarms?.start()
        startEvents(server: server, token: token, connection: connection)
        Task { await loadDevice() }
    }

    /// Reads this device unless it is already known. The read at launch fails
    /// while the server is down, so what needs its scopes asks again.
    func loadDevice() async {
        guard device == nil, let client else { return }
        guard let read = try? await client.me(), self.client === client else { return }
        device = read
    }

    private func startEvents(server: URL, token: String, connection: UUID) {
        let events = EventStream(baseURL: server, token: token)
        self.events = events
        eventsTask = Task { [weak self] in
            await events.start()
            for await update in events.updates {
                guard let self else { return }
                switch update {
                case .event(let e): self.handle(e)
                case .lagged, .reconnected: self.resync()
                case .signedOut: self.serverSignedOut(connection: connection)
                case .refused, .disconnected: break
                }
            }
        }
    }

    private func handle(_ event: ServerEvent) {
        switch event.kind {
        case "approval.requested", "approval.answered":
            attention?.reloadApprovals()
        default:
            break
        }
        terminals?.handle(event)
        workspaces?.handle(event)
        review?.handle(event)
        settings?.handle(event)
        alarms?.handle(event)
    }

    /// Events were missed (`lagged`), or the socket came back after a drop
    /// that may have been a server restart, so every page reads its data again.
    private func resync() {
        attention?.reloadApprovals()
        attention?.reload()
        chat?.resync()
        omni?.resync()
        terminals?.resync()
        workspaces?.resync()
        review?.resync()
        reflect?.resync()
        issues?.resync()
        prs?.resync()
        mergeQueue?.resync()
        settings?.resync()
        memory?.resync()
        calendar?.resync()
        alarms?.resync()
        automations?.resync()
        headsDown?.resync()
        factory?.resync()
        tasks?.resync()
        sessions?.resync()
    }

    /// True from the user pressing Sign Out until the app has forgotten the token.
    private(set) var signingOut = false

    /// The user's Sign Out: revokes this device on the server, and forgets
    /// the token here even if the revoke fails.
    func signOut() async {
        guard let client, let server, !signingOut else { return }
        signingOut = true
        defer { signingOut = false }
        // Sockets close first, so the 4401 the revoke sends them isn't taken
        // for the server signing this device out.
        stopConnections()
        // The Keychain copy goes before the request, so quitting mid-revoke
        // can't leave it behind.
        TokenStore.delete(server: server)
        var reason: String?
        do {
            try await client.revokeThisDevice()
        } catch {
            reason = "Signed out on this Mac, but the server may not have heard (\(error.localizedDescription)). "
                + "This device may still be listed under Settings → Devices in the web UI; revoke it there."
        }
        forget(reason: reason)
    }

    /// The server refused this device's token (a 401 or a 4401 close).
    private func serverSignedOut(connection: UUID) {
        guard connection == self.connection, !signingOut else { return }
        forget(reason: Self.revokedMessage)
    }

    /// A terminal's socket was closed with 4401.
    func serverSignedOut(client: YarvisClient) {
        guard client === self.client else { return }
        serverSignedOut(connection: connection)
    }

    private func stopConnections() {
        eventsTask?.cancel()
        if let events { Task { await events.stop() } }
        attention?.stop()
        chat?.stop()
        omni?.stop()
        terminals?.stop()
        workspaces?.stop()
        review?.stop()
        reflect?.stop()
        issues?.stop()
        prs?.stop()
        settings?.stop()
        memory?.stop()
        calendar?.stop()
        alarms?.stop()
        automations?.stop()
        headsDown?.stop()
        factory?.stop()
        tasks?.stop()
        sessions?.stop()
        field?.close()
        voice?.stop()
    }

    /// Drops the token and everything signed in with it, and shows sign-in.
    private func forget(reason: String?) {
        guard let server else { return }
        TokenStore.delete(server: server)
        // Safe to repeat after Sign Out already stopped them.
        stopConnections()
        connection = UUID()
        events = nil
        client = nil
        device = nil
        chat = nil
        omni = nil
        attention = nil
        terminals = nil
        workspaces = nil
        review = nil
        reflect = nil
        ReviewDraftEdits.shared.byId = [:]
        issues = nil
        prs = nil
        mergeQueue = nil
        settings = nil
        memory = nil
        calendar = nil
        alarms = nil
        automations = nil
        headsDown = nil
        factory = nil
        tasks = nil
        sessions = nil
        field = nil
        voice = nil
        quickSwitch = nil
        quickSwitchLists = (nil, nil)
        self.server = nil
        signOutReason = reason
        codeRequest?.resume(returning: nil)
        codeRequest = nil
    }

    /// A ringing alarm covers every screen. Sheets wait until it's answered,
    /// so one isn't left open behind it. Behind a locked vault there is no
    /// main window, and a banner shows the alarm instead.
    var alarmTakeoverShowing: Bool {
        !(alarms?.takeoverQueue.isEmpty ?? true) && settings?.vaultNeedsUnlock != true
    }

    /// Shows or hides the takeover panels each time `alarmTakeoverShowing` changes.
    private func followTakeover() {
        let showing = withObservationTracking { alarmTakeoverShowing } onChange: { [weak self] in
            Task { @MainActor in self?.followTakeover() }
        }
        if showing, let alarms {
            takeoverPanels.show(model: alarms)
        } else {
            takeoverPanels.hide()
        }
    }

    /// What the toolbar bell and the Dock icon count: attention items plus
    /// ringing alarms.
    var waitingCount: Int {
        (attention?.count ?? 0) + (alarms?.ringing.count ?? 0)
    }

    /// Keeps the Dock icon's badge on `waitingCount`, blank at zero.
    private func followDockBadge() {
        let count = withObservationTracking { waitingCount } onChange: { [weak self] in
            Task { @MainActor in self?.followDockBadge() }
        }
        NSApplication.shared.dockTile.badgeLabel = count > 0 ? "\(count)" : nil
    }

    /// Why the last code was refused, shown in the prompt.
    var codeRefusal: String?

    /// Asks for an authenticator code; nil when the user cancels.
    func askForCode(refusal: String?) async -> String? {
        codeRequest?.resume(returning: nil)
        codeRefusal = refusal
        return await withCheckedContinuation { codeRequest = $0 }
    }

    func answerCode(_ code: String?) {
        codeRequest?.resume(returning: code)
        codeRequest = nil
    }

    /// Runs an action, asking for a code and retrying once if the server
    /// wants a fresh check.
    func withFreshCode<T: Sendable>(_ action: @Sendable () async throws -> T) async throws -> T {
        guard let client else { throw YarvisError.unauthorized }
        return try await client.withFreshCode({ await self.askForCode(refusal: $0) }, action)
    }

    /// Bumped to ask the main window to open the web UI window, which only a
    /// view can do.
    var webUIRequests = 0

    func showWebUI() {
        webUIRequests += 1
    }

    // MARK: The quick switcher

    /// Opens the quick switcher, or closes it when the user is already looking
    /// at it (`inFront`). It stays shut under a sheet or a ringing alarm,
    /// which would cover it.
    func toggleQuickSwitch(inFront: Bool) {
        let window = mainWindow()
        if quickSwitch != nil {
            if inFront { quickSwitch = nil }
        } else if let client, !alarmTakeoverShowing, window?.attachedSheet == nil {
            quickSwitch = QuickSwitchModel(app: self, client: client, window: window)
        }
    }

    /// Closes `model`, unless a later summon has already replaced it.
    func closeQuickSwitch(_ model: QuickSwitchModel) {
        if quickSwitch === model { quickSwitch = nil }
    }

    /// Keeps the lists a switcher read, so the next one shows them at once. A
    /// failed read (nil) keeps the older list, and one from a server the app
    /// has since left is dropped.
    func keepQuickSwitchLists(workspaces: [WorkspaceSummary]?, reviews: [ReviewWorkspace]?, from client: YarvisClient) {
        guard client === self.client else { return }
        quickSwitchLists = (workspaces ?? quickSwitchLists.workspaces, reviews ?? quickSwitchLists.reviews)
    }

    /// The workspace or review workspace the page is showing, if any.
    var placeOnScreen: RecentPlace? {
        switch section {
        case .workspaces:
            guard let workspaces, workspaces.newWorkspace == nil else { return nil }
            return workspaces.selectedId.map { RecentPlace(.workspace, id: $0) }
        case .review: return review?.workspace.map { RecentPlace(.review, id: $0.id) }
        default: return nil
        }
    }

    func visit(_ place: RecentPlace) {
        recentPlaces.visit(place)
        saveRecentPlaces()
    }

    func forget(_ place: RecentPlace) {
        recentPlaces.forget(place)
        saveRecentPlaces()
    }

    private func saveRecentPlaces() {
        guard let server else { return }
        ServerDefaults(server: server).set(recentPlaces.data, Self.recentPlacesKey)
    }

    // MARK: Moving between pages

    /// Steps through every page, Settings included, wrapping around.
    func cycleSection(by step: Int) {
        let all = Section.allCases
        let index = all.firstIndex(of: section) ?? 0
        section = all[(index + step + all.count) % all.count]
    }

    func openChat(sessionId: String) {
        section = .chat
        chat?.openSession(sessionId)
    }

    /// Shows the workspace, and brings `focusSessionKey` (one of its terminal
    /// panes, or its agent) into view when given.
    func openWorkspace(id: String, focusSessionKey: String? = nil) {
        section = .workspaces
        workspaces?.open(id: id, focusSessionKey: focusSessionKey)
    }

    func openFactory(runId: String) {
        section = .factory
        factory?.openShapingId = nil
        factory?.openRunId = runId
    }

    /// Opens the page that owns a PTY session, as the web's
    /// `attentionSurfaceOf` routes it: a workspace's agent or panes go to the
    /// Workspaces page, `tab:terminal/…` panes to the Terminal page. False for
    /// an id neither owns.
    @discardableResult
    func openTerminalSession(_ key: String) -> Bool {
        if key.hasPrefix(agentSessionPrefix) {
            openWorkspace(id: String(key.dropFirst(agentSessionPrefix.count)), focusSessionKey: key)
            return true
        }
        let surface = key.split(separator: "/", maxSplits: 1).first.map(String.init) ?? ""
        if surface.hasPrefix("ws:") {
            openWorkspace(id: String(surface.dropFirst(3)), focusSessionKey: key)
            return true
        }
        if surface == "tab:terminal", terminals?.focus(sessionKey: key) == true {
            section = .terminal
            return true
        }
        return false
    }

    /// Shows a review workspace with one of its PRs brought forward. Links,
    /// attention items and the Workspaces page's PR rows all land here, so
    /// each opens the same tab the same way.
    func openReview(_ request: OpenReviewRequest) {
        section = .review
        review?.open(request)
    }

    func openReflect(reportId: String) {
        section = .reflect
        reflect?.open(reportId)
    }

    func openSettings(tab: String? = nil) {
        section = .settings
        if let tab { settings?.open(tab: tab) }
    }

    /// Follows an in-app `yarvis://` link from a reply or an artifact. False
    /// when the link isn't one this app knows, so the caller can leave it inert.
    @discardableResult
    func open(link: URL) -> Bool {
        guard link.scheme == "yarvis", let place = YarvisPlace(link) else { return false }
        switch place {
        case .workspace(let id): openWorkspace(id: id)
        case .tab(let name):
            if let page = Section(rawValue: name) {
                section = page
            } else {
                showWebUI()
            }
        case .settings(let tab): openSettings(tab: tab)
        case .artifact, .setup, .tour: return false
        }
        return true
    }

    func openInBrowser() {
        if let server { NSWorkspace.shared.open(server) }
    }
}

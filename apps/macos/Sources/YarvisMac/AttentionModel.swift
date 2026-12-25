import AppKit
import Foundation
import Observation
import UserNotifications
import YarvisClient

/// The bell: pending attention items, plus the server's own
/// approvals (git signatures), which answer in the same place.
@MainActor @Observable
final class AttentionModel {
    private unowned let app: AppModel
    private let client: YarvisClient

    private(set) var inbox = AttentionInbox() {
        // A notification for something no longer waiting, answered here or
        // elsewhere, is taken back.
        didSet {
            Notifier.remove(ids: oldValue.pendingIds.subtracting(inbox.pendingIds))
            toasts.keep(ids: inbox.pendingIds)
        }
    }
    /// What has just come in, shown over the page while the bar is collapsed.
    private(set) var toasts = AttentionToasts()
    /// The Agent Field shows some items to be answered on the page, so they get no toast there.
    var visibleToasts: [AttentionToast] {
        guard app.section == .field else { return toasts.shown }
        return toasts.shown.filter {
            if case .item(let item) = $0.subject { return !item.isFieldPrompt }
            return true
        }
    }
    var items: [AttentionItem] { inbox.items }
    var groups: [AttentionGroup] { groupAttention(inbox.items) }
    var approvals: [Approval] { inbox.approvals }
    /// One per row, as the panel shows them.
    var count: Int { inbox.rowCount }
    var error: String?

    /// The In progress list, read when the bar opens and every few minutes while it stays open, as on the web.
    private(set) var wip: [WipItem] = []
    private(set) var wipLoading = false
    private var wipLoadedAt = ContinuousClock.now
    private(set) var wipError: String?
    /// The item whose answer sheet is open.
    var answering: AttentionItem?

    private var streamTask: Task<Void, Never>?
    private var pollTask: Task<Void, Never>?
    private var telegramTask: Task<Void, Never>?
    /// Notification clicks waiting for the list they need, such as the click
    /// that launched the app, which comes before the first load.
    private var pendingTaps: [NotificationTap] = []
    private var activationObserver: NSObjectProtocol?
    private var stopped = false

    /// A backstop for a change the stream missed, such as the items an
    /// archive resolves after the archive request has returned.
    private static let pollInterval: Duration = .seconds(30)
    /// How often Telegram unlock attempts are checked, as on the web.
    private static let telegramPollInterval: Duration = .seconds(15)

    /// The In progress list searches GitHub, so it isn't reloaded too often.
    private static let wipRefreshInterval: Duration = .seconds(300)

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
    }

    func start() {
        reloadApprovals()
        streamTask = Task { await runStream() }
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: Self.pollInterval)
                guard let self else { return }
                await self.reloadItems()
            }
        }
        telegramTask = Task { [weak self] in await self?.watchTelegramSecurity() }
        NotificationClicks.shared.handler = { [weak self] in self?.handle($0) }
        activationObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didBecomeActiveNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.markViewedWorkspaceRead() }
        }
        followViewedWorkspace()
    }

    func stop() {
        stopped = true
        streamTask?.cancel()
        pollTask?.cancel()
        telegramTask?.cancel()
        pendingTaps = []
        NotificationClicks.shared.reset()
        Notifier.removeAll()
        if let activationObserver { NotificationCenter.default.removeObserver(activationObserver) }
        activationObserver = nil
    }

    /// The workspace selected on the Workspaces page, when that page shows.
    private var viewedWorkspaceId: String? {
        guard app.section == .workspaces else { return nil }
        return app.workspaces?.selectedId
    }

    /// Re-runs `markViewedWorkspaceRead` whenever the items or the workspace on screen change.
    private func followViewedWorkspace() {
        guard !stopped else { return }
        withObservationTracking {
            _ = viewedWorkspaceId
            _ = inbox
        } onChange: { [weak self] in
            Task { @MainActor in self?.followViewedWorkspace() }
        }
        markViewedWorkspaceRead()
    }

    /// Opening the workspace that raised an item counts as seeing it, so it
    /// doesn't need dismissing by hand, as in the web UI.
    private func markViewedWorkspaceRead() {
        guard !stopped, NSApp.isActive, let workspaceId = viewedWorkspaceId else { return }
        let seen = attentionSeenByViewing(workspaceId: workspaceId, in: inbox.items)
        guard !seen.isEmpty else { return }
        inbox.remove(itemIds: Set(seen.map(\.id)))
        // Per item rather than a workspace clear: the server's `read` clear
        // spares questions but not permission prompts, which have to stay
        // until they're answered. Failures stay quiet, since the user didn't
        // ask for this; the item comes back on the next reload and is retried.
        Task { [client] in
            for item in seen { try? await client.setAttentionStatus(id: item.id, "read") }
        }
    }

    /// The stream replays nothing, so each connection starts with a fresh list.
    private func runStream() async {
        while !Task.isCancelled {
            await reloadItems()
            do {
                for try await event in try client.attentionStream() {
                    if case .item(let item) = event { apply(item) }
                }
            } catch YarvisError.unauthorized {
                return
            } catch {
                // Dropped, or the server isn't up yet: retry below.
            }
            // The web waits the same 2 seconds before reconnecting.
            try? await Task.sleep(for: .seconds(2))
        }
    }

    func reload() {
        Task { await reloadItems() }
    }

    private func reloadItems() async {
        do {
            for item in inbox.loadItems(try await client.attentionItems()) { announce(item) }
            error = nil
            replayPendingTaps()
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func apply(_ item: AttentionItem) {
        if let news = inbox.apply(item) { announce(news) }
    }

    private func announce(_ item: AttentionItem) {
        if wantsAttentionToast(item, viewedWorkspaceId: NSApp.isActive ? viewedWorkspaceId : nil) {
            showToastIfCollapsed(AttentionToast(item))
        }
        Notifier.post(id: item.id, title: item.title, body: item.body ?? "", subject: .item,
                      thread: attentionNotificationThread(item))
    }

    private func showToastIfCollapsed(_ toast: AttentionToast) {
        guard !app.attentionOpen else { return }
        toasts.show(toast)
    }

    func hideToast(id: String) { toasts.hide(id: id) }
    func clearToasts() { toasts.clear() }

    /// An item opens as its row would. An approval is answered in the bar,
    /// which shows all of what it covers.
    func open(_ toast: AttentionToast) {
        toasts.hide(id: toast.id)
        switch toast.subject {
        case .item(let item): open(item)
        case .approval: app.attentionOpen = true
        }
    }

    func reloadApprovals() {
        Task { await loadApprovals() }
    }

    private func loadApprovals() async {
        do {
            for a in inbox.loadApprovals(try await client.approvals()) {
                showToastIfCollapsed(AttentionToast(a))
                // The kind in the title, so Approve is never pressed blind.
                Notifier.post(id: a.id, title: "Approval needed: \(a.kind)", body: a.summary, subject: .approval,
                              thread: "approvals", category: Notifier.approvalCategory)
            }
            replayPendingTaps()
        } catch {
            self.error = error.localizedDescription
        }
    }

    /// Reads the items and approvals again after a failure.
    func retry() {
        error = nil
        Task {
            await reloadItems()
            await loadApprovals()
        }
    }

    func answer(_ approval: Approval, approve: Bool, allowForSecs: Int? = nil) {
        answerApproval(id: approval.id, approve: approve, allowForSecs: allowForSecs)
    }

    private func answerApproval(id: String, approve: Bool, allowForSecs: Int? = nil) {
        inbox.remove(approvalId: id)
        perform { [client] in
            try await client.answerApproval(id: id, approve: approve, allowForSecs: allowForSecs)
        }
    }

    // MARK: Notifications

    /// A click on a notification: an item opens as it would from the panel,
    /// and a still-pending approval is answered from its buttons.
    private func handle(_ tap: NotificationTap) {
        NSApp.activate(ignoringOtherApps: true)
        switch routeNotificationTap(tap, in: inbox) {
        case .wait:
            pendingTaps.append(tap)
        case .answerApproval(let id, let approve):
            answerApproval(id: id, approve: approve)
        case .showPanel:
            app.attentionOpen = true
        case .open(let item):
            open(item)
        }
    }

    private func replayPendingTaps() {
        let taps = pendingTaps
        pendingTaps = []
        taps.forEach(handle)
    }

    /// Notifies of Telegram unlocks, failed codes and lockouts, as the web's
    /// `useTelegramSecurityAlerts`, so remote-access attempts the user didn't
    /// make don't go unseen.
    private func watchTelegramSecurity() async {
        var cursor = TelegramAlertCursor()
        while !Task.isCancelled {
            do {
                let events = try await client.telegramSecurityEvents(since: cursor.since)
                for event in cursor.take(events, nowMs: Int64(Date().timeIntervalSince1970 * 1000)) {
                    guard let message = describeSecurityEvent(event) else { continue }
                    Notifier.post(id: "telegram-security-\(event.seq)", title: message.title, body: message.body,
                                  thread: "telegram-security")
                }
            } catch YarvisError.unauthorized {
                return
            } catch {
                // The server isn't up, or Telegram isn't set up: try again next
                // time, from the start in case the server restarted.
                cursor.lostServer()
            }
            try? await Task.sleep(for: Self.telegramPollInterval)
        }
    }

    // MARK: In progress

    func reloadWipIfStale() {
        if ContinuousClock.now - wipLoadedAt >= Self.wipRefreshInterval { reloadWip() }
    }

    func reloadWip() {
        wipLoadedAt = .now
        wipLoading = true
        Task {
            defer { wipLoading = false }
            do {
                wip = try await client.wip()
                wipError = nil
            } catch {
                wipError = error.localizedDescription
            }
        }
    }

    func open(_ item: WipItem) {
        navigate(item.navTarget, title: item.title)
    }

    /// Clears a note, which is read rather than dismissed, as on the web.
    func markRead(_ item: AttentionItem) {
        inbox.remove(itemId: item.id)
        perform { [client] in try await client.setAttentionStatus(id: item.id, "read") }
    }

    func dismiss(_ item: AttentionItem) {
        inbox.remove(itemId: item.id)
        perform { [client] in try await client.setAttentionStatus(id: item.id, "dismissed") }
    }

    /// Dismisses the group's items one by one rather than its whole scope, so
    /// a prompt that arrived after the row was drawn isn't dismissed unseen.
    func dismiss(_ group: AttentionGroup) {
        let items = group.items
        inbox.remove(itemIds: Set(items.map(\.id)))
        perform { [client] in
            for item in items { try await client.setAttentionStatus(id: item.id, "dismissed") }
        }
    }

    /// Opens an item: an answer sheet for questions and permission prompts,
    /// otherwise wherever it points, natively or in the web UI.
    func open(_ item: AttentionItem) {
        if item.kind == "question" || item.isHookPermission {
            answering = item
            return
        }
        if item.isHeadsDown, let headsDown = app.headsDown {
            headsDown.openQuestions(from: item)
            return
        }
        inbox.remove(itemId: item.id)
        perform { [client] in try await client.setAttentionStatus(id: item.id, "read") }
        navigate(item.navTarget, title: item.title)
    }

    /// Closes the answer sheet and jumps to the session that asked, without
    /// answering. A permission prompt is marked read on the way, as on the web.
    func goToSession(_ item: AttentionItem) {
        closeSheet(for: item)
        if item.isHookPermission {
            inbox.remove(itemId: item.id)
            perform { [client] in try await client.setAttentionStatus(id: item.id, "read") }
        }
        navigate(item.navTarget)
    }

    /// Goes where a nav target points. `title` seeds a PR's or an issue's
    /// header until its detail loads.
    private func navigate(_ target: JSONValue?, title: String = "") {
        switch target?["type"]?.stringValue {
        case "chat":
            if let id = target?["sessionId"]?.stringValue { app.openChat(sessionId: id) } else { app.section = .chat }
        case "workspace-claude", "workspace":
            guard let ws = target?["workspaceId"]?.stringValue else {
                app.section = .workspaces
                break
            }
            // An item from the workspace's agent opens on the agent's tab.
            let agent = target?["type"]?.stringValue == "workspace-claude"
            app.openWorkspace(id: ws, focusSessionKey: agent ? WorkspaceSummary.agentSessionId(workspaceId: ws) : nil)
        case "review-workspace":
            guard let ws = target?["workspaceId"]?.stringValue else {
                app.section = .review
                break
            }
            let tab = target?["tab"]?.stringValue.flatMap(ReviewTabSpec.Kind.init(rawValue:))
            app.openReview(OpenReviewRequest(workspaceId: ws, prId: target?["prId"]?.stringValue, tab: tab))
        case "terminal":
            let key = target?["sessionKey"]?.stringValue
            if let key, app.openTerminalSession(key) { break }
            // A session no page owns lands on its workspace, which is at least nearby.
            if let ws = target?["workspaceId"]?.stringValue {
                app.openWorkspace(id: ws, focusSessionKey: key)
            } else {
                app.showWebUI()
            }
        case "heads-down":
            app.section = .headsDown
        case "factory":
            if let id = target?["runId"]?.stringValue { app.openFactory(runId: id) } else { app.section = .factory }
        case "pr", "azure-pr":
            guard let ref = prRef(navTarget: target), let prs = app.prs else {
                app.showWebUI()
                break
            }
            app.section = .prs
            prs.open(PrSummary(ref: ref, title: title, url: "", author: "", draft: false, state: "open",
                               createdAt: "", updatedAt: ""))
        case "issue":
            guard let seed = issueSeed(navTarget: target, title: title), let issues = app.issues else {
                app.showWebUI()
                break
            }
            app.section = .issues
            issues.provider = seed.provider
            switch seed.provider {
            case .github: issues.github.open(seed)
            case .jira: issues.jira.open(seed)
            case .azure: issues.azure.open(seed)
            }
        case "task":
            app.section = .tasks
        default:
            app.showWebUI()
        }
    }

    /// Called after a question or prompt is answered elsewhere in the app.
    func markAnswered(_ item: AttentionItem) {
        inbox.remove(itemId: item.id)
        closeSheet(for: item)
    }

    /// Leaves a sheet for another item open: an Agent Field card can finish behind it.
    private func closeSheet(for item: AttentionItem) {
        if answering?.id == item.id { answering = nil }
    }

    func perform(_ action: @escaping @Sendable () async throws -> Void) {
        Task {
            do {
                try await app.withFreshCode(action)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

/// macOS notifications. They need a bundle identifier, so they work from the
/// `Yarvis.app` wrapper and are skipped under `swift run`.
enum Notifier {
    static var available: Bool { Bundle.main.bundleIdentifier != nil }

    static let approvalCategory = "approval"

    /// Asks to post, and takes the clicks. Run at launch, so a click that
    /// launched the app isn't lost.
    @MainActor static func start() {
        guard available else { return }
        let center = UNUserNotificationCenter.current()
        center.delegate = NotificationClicks.shared
        // Both answers open the app, since answering can need a fresh code.
        // Approve also needs the Mac unlocked, so it can't be given from the
        // lock screen.
        center.setNotificationCategories([
            UNNotificationCategory(identifier: approvalCategory, actions: [
                UNNotificationAction(identifier: NotificationTap.Action.approve.rawValue, title: "Approve",
                                     options: [.foreground, .authenticationRequired]),
                UNNotificationAction(identifier: NotificationTap.Action.deny.rawValue, title: "Deny",
                                     options: [.foreground, .destructive]),
            ], intentIdentifiers: []),
        ])
        center.requestAuthorization(options: [.alert, .sound]) { _, _ in }
    }

    /// Posts under `id`, so posting the same id again replaces the one shown.
    /// A click on one with no `subject` only brings the app forward.
    static func post(id: String, title: String, body: String, subject: NotificationTap.Subject? = nil,
                     thread: String? = nil, category: String? = nil) {
        guard available else { return }
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.sound = .default
        if let subject { content.userInfo = ["subject": subject.rawValue, "id": id] }
        if let thread { content.threadIdentifier = thread }
        if let category { content.categoryIdentifier = category }
        UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: id, content: content, trigger: nil))
    }

    /// Takes back what was posted for items answered or cleared elsewhere.
    static func remove(ids: Set<String>) {
        guard available, !ids.isEmpty else { return }
        UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: Array(ids))
        UNUserNotificationCenter.current().removePendingNotificationRequests(withIdentifiers: Array(ids))
    }

    /// Takes back everything shown, on sign-out, so nothing from the old
    /// session can still be clicked.
    static func removeAll() {
        guard available else { return }
        UNUserNotificationCenter.current().removeAllDeliveredNotifications()
        UNUserNotificationCenter.current().removeAllPendingNotificationRequests()
    }
}

/// Hands notification clicks to whoever handles them, holding any that come
/// before a handler is set, such as the click that launched the app.
@MainActor
final class NotificationClicks: NSObject, UNUserNotificationCenterDelegate {
    static let shared = NotificationClicks()

    private var pending: [NotificationTap] = []

    /// Forgets the handler and any held clicks, on sign-out.
    func reset() {
        handler = nil
        pending = []
    }
    var handler: ((NotificationTap) -> Void)? {
        didSet {
            guard let handler else { return }
            let taps = pending
            pending = []
            taps.forEach(handler)
        }
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                            didReceive response: UNNotificationResponse,
                                            withCompletionHandler completionHandler: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        let action = response.actionIdentifier
        let tap = (info["subject"] as? String).flatMap(NotificationTap.Subject.init(rawValue:)).map {
            NotificationTap(subject: $0, id: info["id"] as? String ?? response.notification.request.identifier,
                            action: NotificationTap.Action(rawValue: action))
        }
        completionHandler()
        guard let tap, action != UNNotificationDismissActionIdentifier else { return }
        Task { @MainActor in NotificationClicks.shared.deliver(tap) }
    }

    private func deliver(_ tap: NotificationTap) {
        if let handler { handler(tap) } else { pending.append(tap) }
    }
}

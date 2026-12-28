import Foundation

/// One origin's pending items, so a workspace that asks three times reads as
/// one thing wanting the user rather than three. Mirrors the web UI's
/// `attentionGroups.ts`.
public struct AttentionGroup: Sendable, Equatable, Identifiable {
    public var id: String
    /// Newest first.
    public var items: [AttentionItem]
    /// The item the row speaks for: the most urgent, then the newest.
    public var lead: AttentionItem
}

/// Lower is more urgent: blocked beats broken, which beats finished work.
private let kindRank: [String: Int] = [
    "permission": 0, "question": 1, "idle": 2, "error": 3,
    "action": 4, "info": 5, "completed": 6, "message": 7,
]

private func moreUrgent(_ a: AttentionItem, than b: AttentionItem) -> Bool {
    // A kind this client doesn't know yet sorts after every known one.
    let rankA = kindRank[a.kind] ?? kindRank.count
    let rankB = kindRank[b.kind] ?? kindRank.count
    return rankA != rankB ? rankA < rankB : a.seq > b.seq
}

/// Groups items by workspace when they have one, by session otherwise. Groups
/// and their items keep the newest-first order of `items`.
public func groupAttention(_ items: [AttentionItem]) -> [AttentionGroup] {
    var order: [String] = []
    var groups: [String: AttentionGroup] = [:]
    for item in items {
        // An item with neither a workspace nor a session is a group of one.
        let key = item.workspaceId.map { "workspace:\($0)" }
            ?? item.sessionKey.map { "session:\($0)" }
            ?? "item:\(item.id)"
        if var group = groups[key] {
            group.items.append(item)
            if moreUrgent(item, than: group.lead) { group.lead = item }
            groups[key] = group
        } else {
            order.append(key)
            groups[key] = AttentionGroup(id: key, items: [item], lead: item)
        }
    }
    return order.compactMap { groups[$0] }
}

/// The items that viewing `workspaceId` counts as having seen. Questions and
/// permission prompts stay until they're answered, since looking at the
/// workspace doesn't answer them.
public func attentionSeenByViewing(workspaceId: String, in items: [AttentionItem]) -> [AttentionItem] {
    items.filter { $0.workspaceId == workspaceId && $0.kind != "question" && $0.kind != "permission" }
}

// MARK: Categories, the filter and risk

/// The kind of work an item is about, in the order the panel lists them:
/// review work first. Mirrors the web's `ATTENTION_CATEGORIES`.
public enum AttentionCategory: String, CaseIterable, Sendable, Identifiable {
    case review, build, slack, general

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .review: return "Review"
        case .build: return "Build"
        case .slack: return "Slack"
        case .general: return "General"
        }
    }
}

/// A verification report's risk level, mirroring the server's `RiskLevel`.
public enum RiskLevel: String, Sendable {
    case high, medium, low

    public var label: String {
        switch self {
        case .high: return "High risk"
        case .medium: return "Medium risk"
        case .low: return "Low risk"
        }
    }

    fileprivate var rank: Int {
        switch self {
        case .high: return 0
        case .medium: return 1
        case .low: return 2
        }
    }
}

extension AttentionItem {
    /// An item from a server that doesn't send a category, or sends one this
    /// client doesn't know, counts as general.
    public var attentionCategory: AttentionCategory {
        category.flatMap(AttentionCategory.init(rawValue:)) ?? .general
    }

    public var riskLevel: RiskLevel? { risk.flatMap(RiskLevel.init(rawValue:)) }
}

extension AttentionGroup {
    /// A lone note is shown whole and needs no answer, so its row offers Mark
    /// read rather than a dismiss. A note grouped with other items from the
    /// same origin is dismissed with them.
    public var marksRead: Bool { items.count == 1 && lead.kind == "message" }
}

/// What the kind dot's colour means, as the web's `KIND_HINT`.
public func attentionKindHint(_ kind: String) -> String? {
    switch kind {
    case "permission": return "Needs permission to continue"
    case "idle": return "Waiting for your input"
    case "error": return "Hit an error"
    case "completed": return "Finished and ready for you"
    case "info": return "Wants your attention"
    case "question": return "Has a question for you"
    case "action": return "Something for you to do"
    case "message": return "A note for you to read"
    default: return nil
    }
}

/// How many groups each category holds, for the filter's counts. A group
/// belongs to its lead's category.
public func countByCategory(_ groups: [AttentionGroup]) -> [AttentionCategory: Int] {
    var counts = Dictionary(uniqueKeysWithValues: AttentionCategory.allCases.map { ($0, 0) })
    for group in groups { counts[group.lead.attentionCategory, default: 0] += 1 }
    return counts
}

/// One block of the panel: a category's groups, or every group when not grouping.
public struct AttentionSection: Sendable, Equatable, Identifiable {
    /// Nil for the single section of an ungrouped view.
    public var category: AttentionCategory?
    public var groups: [AttentionGroup]

    public var id: String { category?.rawValue ?? "all" }
}

/// High-risk PRs first, so they can be gone to first. The sort is stable, so
/// each rank stays newest-first.
private func byRisk(_ groups: [AttentionGroup]) -> [AttentionGroup] {
    let rank = { (g: AttentionGroup) in g.lead.riskLevel?.rank ?? 3 }
    return groups.enumerated()
        .sorted { rank($0.element) != rank($1.element) ? rank($0.element) < rank($1.element) : $0.offset < $1.offset }
        .map(\.element)
}

private func ordered(_ category: AttentionCategory?, _ groups: [AttentionGroup]) -> [AttentionGroup] {
    category == .review ? byRisk(groups) : groups
}

/// Lays the groups out for the panel, as the web's `arrangeAttention`.
/// Grouped, categories come in `AttentionCategory` order and empty ones are
/// left out; ungrouped, the groups stay newest-first. Review groups are
/// ordered by risk wherever they stand on their own.
public func arrangeAttention(_ groups: [AttentionGroup], groupByCategory: Bool,
                             filter: AttentionCategory?) -> [AttentionSection] {
    let shown = filter.map { f in groups.filter { $0.lead.attentionCategory == f } } ?? groups
    if !groupByCategory {
        return shown.isEmpty ? [] : [AttentionSection(category: nil, groups: ordered(filter, shown))]
    }
    return AttentionCategory.allCases
        .map { c in AttentionSection(category: c, groups: ordered(c, shown.filter { $0.lead.attentionCategory == c })) }
        .filter { !$0.groups.isEmpty }
}

/// The panel's empty state, naming the category when the list is narrowed.
public func attentionEmptyText(filter: AttentionCategory?) -> String {
    filter.map { "Nothing in \($0.label) needs you right now." } ?? "Nothing needs you right now."
}

/// "5 minutes ago", as the web's `formatRelativeTime`; empty for a time that
/// doesn't parse, so the row can leave it out.
public func attentionAgo(_ iso: String, now: Date = Date(), locale: Locale = .current) -> String {
    guard let date = parseISODate(iso) else { return "" }
    let formatter = RelativeDateTimeFormatter()
    formatter.locale = locale
    formatter.dateTimeStyle = .named
    formatter.unitsStyle = .full
    return formatter.localizedString(for: date, relativeTo: now)
}

// MARK: Notifications

/// The thread a notification joins in Notification Centre: one per workspace,
/// or per session outside one, matching how the panel groups rows.
public func attentionNotificationThread(_ item: AttentionItem) -> String? {
    item.workspaceId.map { "workspace:\($0)" } ?? item.sessionKey.map { "session:\($0)" }
}

/// Something new, shown over the page for a short time while the attention bar
/// is collapsed. Its `id` is the item's or approval's.
public struct AttentionToast: Sendable, Equatable, Identifiable {
    public enum Subject: Sendable, Equatable {
        case item(AttentionItem)
        case approval
    }

    public var id: String
    public var title: String
    public var body: String?
    public var subject: Subject

    public init(_ item: AttentionItem) {
        id = item.id
        title = item.title
        body = item.body
        subject = .item(item)
    }

    public init(_ approval: Approval) {
        id = approval.id
        title = "Approval needed: \(approval.kind)"
        body = approval.summary
        subject = .approval
    }
}

/// The toasts on screen, oldest first.
public struct AttentionToasts: Sendable, Equatable {
    /// More than this would cover the page; the rest wait in the attention bar.
    static let limit = 3

    public private(set) var shown: [AttentionToast] = []

    public init() {}

    public mutating func show(_ toast: AttentionToast) {
        shown = (shown.filter { $0.id != toast.id } + [toast]).suffix(Self.limit)
    }

    public mutating func hide(id: String) { shown.removeAll { $0.id == id } }

    /// Drops the toasts whose item or approval is no longer pending.
    public mutating func keep(ids: Set<String>) { shown.removeAll { !ids.contains($0.id) } }

    public mutating func clear() { shown = [] }
}

/// Whether a new item gets a toast. Heads-down merges have their own pop-ups,
/// and an item from the workspace on screen is about to be marked read. Unlike
/// the web's `wantsToast`, heads-down approvals get one, since this app has no
/// other pop-up for them.
public func wantsAttentionToast(_ item: AttentionItem, viewedWorkspaceId: String?) -> Bool {
    if mergeAnnouncement(of: item) != nil || mergeReview(of: item) != nil { return false }
    guard let viewedWorkspaceId else { return true }
    return attentionSeenByViewing(workspaceId: viewedWorkspaceId, in: [item]).isEmpty
}

/// A click on one of the app's notifications, or on one of its buttons.
public struct NotificationTap: Sendable, Equatable {
    public enum Subject: String, Sendable {
        case item, approval
    }

    public enum Action: String, Sendable {
        case approve, deny
    }

    public var subject: Subject
    public var id: String
    /// Nil for a click on the notification itself.
    public var action: Action?

    public init(subject: Subject, id: String, action: Action? = nil) {
        self.subject = subject
        self.id = id
        self.action = action
    }
}

/// What a notification click does.
public enum NotificationRoute: Equatable, Sendable {
    /// The list it needs hasn't loaded yet (a click that launched the app):
    /// try again once it has.
    case wait
    /// Open the item as its row would.
    case open(AttentionItem)
    case answerApproval(id: String, approve: Bool)
    /// It's gone, answered or cleared since: show what's left.
    case showPanel
}

/// Routes a notification click against what's pending. An approval is
/// answered from its buttons only while it's still pending, so a stale
/// notification can't answer anything.
public func routeNotificationTap(_ tap: NotificationTap, in inbox: AttentionInbox) -> NotificationRoute {
    switch tap.subject {
    case .approval:
        guard let action = tap.action else { return .showPanel }
        guard inbox.approvalsLoaded else { return .wait }
        guard inbox.approvals.contains(where: { $0.id == tap.id }) else { return .showPanel }
        return .answerApproval(id: tap.id, approve: action == .approve)
    case .item:
        guard inbox.itemsLoaded else { return .wait }
        return inbox.items.first(where: { $0.id == tap.id }).map(NotificationRoute.open) ?? .showPanel
    }
}

// MARK: Opening a place natively

private func wholeNumber(_ value: JSONValue?) -> Int? {
    guard case .number(let n)? = value, n == n.rounded() else { return nil }
    return Int(exactly: n)
}

/// The PR a `pr` or `azure-pr` nav target names.
public func prRef(navTarget: JSONValue?) -> PrRef? {
    guard let t = navTarget else { return nil }
    switch t["type"]?.stringValue {
    case "pr":
        guard let owner = t["owner"]?.stringValue, let repo = t["repo"]?.stringValue,
              let number = wholeNumber(t["number"]) else { return nil }
        return .github(owner: owner, repo: repo, number: number)
    case "azure-pr":
        guard let org = t["org"]?.stringValue, let project = t["project"]?.stringValue,
              let repo = t["repo"]?.stringValue, let prId = wholeNumber(t["prId"]) else { return nil }
        return .azure(org: org, project: project, repo: repo, prId: prId)
    default:
        return nil
    }
}

/// A seed for the issue an `issue` nav target names, as the web builds one:
/// enough for the detail view to fetch the rest. An unknown provider is GitHub.
public func issueSeed(navTarget: JSONValue?, title: String) -> IssueSummary? {
    guard let t = navTarget, t["type"]?.stringValue == "issue",
          let sourceKey = t["sourceKey"]?.stringValue, let externalId = t["externalId"]?.stringValue
    else { return nil }
    let provider = t["provider"]?.stringValue.flatMap(IssueProvider.init(rawValue:)) ?? .github
    return IssueSummary(provider: provider, sourceKey: sourceKey, sourceLabel: sourceKey, externalId: externalId,
                        displayId: "#\(externalId)", title: title,
                        url: provider == .github ? "https://github.com/\(sourceKey)/issues/\(externalId)" : "")
}

/// How many pending items open each page, by the page's sidebar id, for the
/// sidebar's dots. A page with none is left out. As the web's `waitingByTab`:
/// opening the page settles nothing, so only the item going takes a dot away.
public func attentionWaitingByPage(_ items: [AttentionItem]) -> [String: Int] {
    let pages = ["heads-down": "heads-down", "verification-report": "reflect"]
    return items.reduce(into: [:]) { counts, item in
        if let type = item.navTarget?["type"]?.stringValue, let page = pages[type] { counts[page, default: 0] += 1 }
    }
}

/// What a dot says aloud, worded as the web's `waitingHint`.
public func attentionWaitingHint(_ count: Int) -> String {
    count == 1 ? "1 item needs your attention" : "\(count) items need your attention"
}

import Foundation

// The Issues page's rules, from the web's `GithubIssuesView.tsx`,
// `StatusGroupedIssueList.tsx`, `JiraIssuesView.tsx`,
// `AzureBoardsIssuesView.tsx`, `JiraRepoPickerModal.tsx` and the detail views.

/// Issues under one repo header.
public struct IssueSourceGroup: Sendable, Equatable {
    public var label: String
    public var issues: [IssueSummary]
}

/// Groups GitHub issues by repo, newest first within and across groups.
public func groupIssuesBySource(_ issues: [IssueSummary]) -> [IssueSourceGroup] {
    var order: [String] = []
    var byLabel: [String: [IssueSummary]] = [:]
    for issue in issues {
        if byLabel[issue.sourceLabel] == nil { order.append(issue.sourceLabel) }
        byLabel[issue.sourceLabel, default: []].append(issue)
    }
    let groups = order.map { label in
        IssueSourceGroup(label: label, issues: byLabel[label]!.sorted { createdMs($0) > createdMs($1) })
    }
    return groups.sorted { createdMs($0.issues[0]) > createdMs($1.issues[0]) }
}

private func createdMs(_ issue: IssueSummary) -> Double {
    parseISODate(issue.createdAt)?.timeIntervalSince1970 ?? 0
}

public struct IssueStatusGroup: Sendable, Equatable {
    public var status: String
    public var category: String?
    public var issues: [IssueSummary]
}

public struct IssueProjectGroup: Sendable, Equatable {
    public var project: String
    public var issues: [IssueSummary]
    public var statuses: [IssueStatusGroup]
}

/// Ranks status categories so sections read to-do, in progress, done.
public func statusCategoryRank(_ category: String?) -> Int {
    switch category {
    case "in_progress": return 1
    case "done": return 2
    default: return 0
    }
}

/// Groups JIRA and Azure Boards rows by project, then by status within each.
public func groupIssuesByProjectAndStatus(_ issues: [IssueSummary]) -> [IssueProjectGroup] {
    var order: [String] = []
    var byProject: [String: [IssueSummary]] = [:]
    for issue in issues {
        if byProject[issue.sourceLabel] == nil { order.append(issue.sourceLabel) }
        byProject[issue.sourceLabel, default: []].append(issue)
    }
    let projects = order.map { project -> IssueProjectGroup in
        let rows = byProject[project]!
        var statusOrder: [String] = []
        var byStatus: [String: IssueStatusGroup] = [:]
        for issue in rows {
            let name = issue.statusName ?? "No status"
            if byStatus[name] == nil {
                statusOrder.append(name)
                byStatus[name] = IssueStatusGroup(status: name, category: issue.statusCategory, issues: [])
            }
            byStatus[name]!.issues.append(issue)
        }
        let statuses = statusOrder.map { byStatus[$0]! }.sorted {
            let a = statusCategoryRank($0.category), b = statusCategoryRank($1.category)
            return a != b ? a < b : $0.status.localizedCompare($1.status) == .orderedAscending
        }
        return IssueProjectGroup(project: project, issues: rows, statuses: statuses)
    }
    return projects.sorted { $0.project.localizedCompare($1.project) == .orderedAscending }
}

/// The transition the Start work dialog picks first: one named "In
/// Progress", then any in-progress status. JIRA's in-progress category also
/// holds statuses like "Blocked", which is why the name comes first.
public func defaultTransition(_ transitions: [JiraTransition]) -> JiraTransition? {
    let inProgress = transitions.filter { $0.toStatusCategory == "in_progress" }
    let named = inProgress.first {
        $0.toStatusName.range(of: #"in[\s-]?progress"#, options: [.regularExpression, .caseInsensitive]) != nil
    }
    return named ?? inProgress.first
}

/// The states a work item can move to, shaped as transitions. Azure sets a
/// state directly, so each state other than the current one is offered,
/// keyed by its name.
public func statesAsTransitions(_ detail: BoardsWorkItemDetail) -> [JiraTransition] {
    detail.states.filter { $0.name != detail.summary.statusName }.map {
        JiraTransition(id: $0.name, name: $0.name, toStatusName: $0.name, toStatusCategory: $0.category)
    }
}

/// True for a bare JIRA key like `PROJ-45`, which search opens directly.
public func isJiraIssueKey(_ text: String) -> Bool {
    text.range(of: #"^[A-Za-z][A-Za-z0-9_]*-\d+$"#, options: .regularExpression) != nil
}

/// A placeholder row for opening a JIRA key; the detail view fills it in.
/// Keys are upper-case, so every field comes from the normalised key and
/// the star and link joins still match.
public func jiraSummaryForKey(_ text: String) -> IssueSummary {
    let key = text.uppercased()
    let project = key.replacingOccurrences(of: #"-\d+$"#, with: "", options: .regularExpression)
    return IssueSummary(provider: .jira, sourceKey: project, sourceLabel: project, externalId: key,
                        displayId: key, title: key)
}

/// The id in a bare work item id, with or without a leading `#`.
public func workItemId(_ text: String) -> String? {
    guard text.range(of: #"^#?\d{1,10}$"#, options: .regularExpression) != nil else { return nil }
    return text.hasPrefix("#") ? String(text.dropFirst()) : text
}

/// A placeholder row for opening a work item by id.
public func boardsSummaryForId(_ id: String) -> IssueSummary {
    IssueSummary(provider: .azure, sourceKey: "", sourceLabel: "", externalId: id, displayId: "#\(id)",
                 title: "#\(id)")
}

/// The sidecar's `/items` route takes at most this many ids.
public let maxStarredWorkItems = 200

/// The JQL that loads starred JIRA tickets as full rows, or nil with none.
public func starredJiraJQL(_ stars: [IssueStar]) -> String? {
    let keys = stars.map(\.externalId).filter(isJiraIssueKey)
    guard !keys.isEmpty else { return nil }
    return "issuekey in (\(keys.joined(separator: ","))) ORDER BY updated DESC"
}

/// The starred work item ids to load, capped at what `/items` takes.
public func starredWorkItemIds(_ stars: [IssueStar]) -> [String] {
    Array(stars.map(\.externalId).filter { workItemId($0) == $0 }.prefix(maxStarredWorkItems))
}

/// JIRA labels typed into the editor: separated by spaces or commas.
public func splitJiraLabels(_ text: String) -> [String] {
    text.split(whereSeparator: { $0 == "," || $0.isWhitespace }).map(String.init)
}

/// Azure tags may contain spaces, so they're separated by `;` or `,`.
public func splitBoardsTags(_ text: String) -> [String] {
    text.split(whereSeparator: { $0 == ";" || $0 == "," })
        .map { $0.trimmingCharacters(in: .whitespaces) }
        .filter { !$0.isEmpty }
}

/// What a label or assignee picker offers: what the issue already carries,
/// then the rest of what the repo has. A label since deleted from the repo
/// is still on the issue, so it needs a row to uncheck, or Save puts it back.
public func offeredOptions(applied: [String], available: [String]) -> [String] {
    applied + available.filter { !applied.contains($0) }
}

/// Adds or removes one value from a picker's staged selection.
public func toggled(_ values: [String], _ value: String) -> [String] {
    values.contains(value) ? values.filter { $0 != value } : values + [value]
}

/// Why a picker list is empty. Saying "no labels in this repo" when the
/// filter just matched nothing would be wrong, so each case reads apart.
public func pickerEmptyReason(itemNoun: String, loadError: String?, loading: Bool, optionCount: Int,
                              emptyText: String) -> String {
    if let loadError { return "Could not load \(itemNoun): \(loadError)" }
    if loading { return "Loading…" }
    return optionCount == 0 ? emptyText : "No matches."
}

/// True when the tracker answered that it isn't set up (`400 … not
/// configured`), which the page explains instead of reporting as a failure.
public func isNotConfigured(_ error: Error) -> Bool {
    if case let YarvisError.http(_, message, _) = error {
        return message.range(of: "not configured", options: .caseInsensitive) != nil
    }
    return false
}

/// The Start work dialog's confirm label.
public func startWorkButtonLabel(busy: Bool, selectedRepos: Int) -> String {
    busy ? "Starting…" : selectedRepos == 0 ? "Start (scratch)" : "Start"
}

/// The repos last picked when starting work on a ticket, kept per server and
/// per project (`StartWorkTicket.pickerKey`), as the web keeps them per project.
public struct RememberedStartRepos {
    private let defaults: UserDefaults
    private let server: URL

    public init(defaults: UserDefaults = .standard, server: URL) {
        self.defaults = defaults
        self.server = server
    }

    func key(_ pickerKey: String) -> String {
        serverScopedKey("jira-start-repos:\(pickerKey)", server: server)
    }

    /// The saved picks that are still registered.
    public func load(pickerKey: String, registered: [Repo]) -> Set<String> {
        let saved = defaults.stringArray(forKey: key(pickerKey)) ?? []
        return Set(saved.filter { id in registered.contains { $0.id == id } })
    }

    public func save(_ repoIds: [String], pickerKey: String) {
        defaults.set(repoIds, forKey: key(pickerKey))
    }
}

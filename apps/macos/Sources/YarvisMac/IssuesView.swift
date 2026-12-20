import SwiftUI
import YarvisClient

/// The Issues page: a provider toggle over the GitHub, JIRA and Azure Boards views.
struct IssuesView: View {
    @Bindable var model: IssuesModel

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Picker("Provider", selection: $model.provider) {
                    ForEach(IssueProvider.allCases) { Text($0.label).tag($0) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                Spacer()
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            Divider()
            switch model.provider {
            case .github: GithubIssuesView(model: model.github)
            case .jira: TrackerIssuesView(model: model.jira)
            case .azure: TrackerIssuesView(model: model.azure)
            }
        }
        .onAppear { model.appeared() }
    }
}

// MARK: - GitHub

struct GithubIssuesView: View {
    @Bindable var model: GithubIssuesModel

    var body: some View {
        if let detail = model.selected {
            GithubIssueDetailView(model: detail) { model.selected = nil }
                .id(detail.summary.key)
        } else if model.repos?.isEmpty == true {
            VStack(alignment: .leading, spacing: 12) {
                Text("No repositories are set to pull issues. Enable “Pull issues” on a repo in Settings → "
                    + "Repositories to see its issues here.")
                    .foregroundStyle(.secondary)
                refreshButton
            }
            .padding(20)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    header
                    switch model.tab {
                    case .assigned:
                        GroupedIssueList(model: model, issues: model.assigned,
                                         emptyText: "No issues assigned to you in the configured repos.")
                    case .all:
                        GroupedIssueList(model: model, issues: model.all,
                                         emptyText: "No open issues in the configured repos.")
                    case .filters:
                        filtersTab
                    }
                    if let error = model.error { ErrorText(error) }
                    // Apart from the list error, so a stale failed refresh can't
                    // hide the start the user just clicked.
                    if let error = model.startFlow.error { ErrorText(error) }
                }
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .sheet(isPresented: $model.creating) {
                GithubCreateIssueSheet(client: model.client, repos: model.repos ?? []) { model.created($0) }
            }
        }
    }

    private var header: some View {
        HStack {
            IssueTabs(tabs: GithubIssuesModel.Tab.allCases, selection: $model.tab, title: \.title, count: model.count)
            Spacer()
            refreshButton
            Button("+ New issue") { model.creating = true }
                .disabled(model.repos?.isEmpty ?? true)
        }
    }

    private var refreshButton: some View {
        Button(model.loading ? "Refreshing…" : "↻ Refresh") { model.refresh() }
            .disabled(model.loading)
            .help("Refresh issues")
    }

    private var filtersTab: some View {
        VStack(alignment: .leading, spacing: 12) {
            FilterChips(filters: model.filters, run: { model.runFilter($0.query) }, delete: model.deleteFilter)
            HStack {
                TextField("Filter name", text: $model.newFilterName)
                    .frame(width: 140)
                    .accessibilityLabel("Name for the new saved filter")
                TextField("is:open is:issue label:bug ...", text: $model.newFilterQuery)
                    .accessibilityLabel("GitHub search query for the new saved filter")
                    .onSubmit { model.addFilter() }
                Button("Add") { model.addFilter() }
            }
            .textFieldStyle(.roundedBorder)
            if let results = model.filterResults {
                GroupedIssueList(model: model, issues: results, emptyText: "No matches.")
            }
        }
    }
}

/// GitHub issues under repo headers, newest first.
private struct GroupedIssueList: View {
    let model: GithubIssuesModel
    let issues: [IssueSummary]
    let emptyText: String

    var body: some View {
        if issues.isEmpty {
            Text(emptyText).foregroundStyle(.secondary)
        } else {
            VStack(alignment: .leading, spacing: 16) {
                ForEach(groupIssuesBySource(issues), id: \.label) { group in
                    VStack(alignment: .leading, spacing: 6) {
                        GroupHeader(title: group.label, count: group.issues.count)
                        IssueRowsBox {
                            ForEach(group.issues) { issue in
                                IssueRow(
                                    issue: issue, starred: model.isStarred(issue), link: model.link(issue),
                                    busy: model.isStarting(issue), startLabel: "Start work on this issue",
                                    openLabel: "Open externally", showStatus: false,
                                    onStar: { model.toggleStar(issue) }, onOpen: { model.open(issue) },
                                    onStart: { model.startWork(issue) }
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

// MARK: - JIRA and Azure Boards

struct TrackerIssuesView: View {
    @Bindable var model: TrackerIssuesModel

    var body: some View {
        Group {
            if let selected = model.selected {
                switch selected {
                case .jira(let detail):
                    JiraIssueDetailView(model: detail) { model.selected = nil }.id(detail.summary.key)
                case .azure(let detail):
                    BoardsItemDetailView(model: detail) { model.selected = nil }.id(detail.summary.key)
                }
            } else if model.configured == false {
                Text(model.notConfiguredText)
                    .foregroundStyle(.secondary)
                    .padding(20)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            } else {
                list
            }
        }
        .sheet(item: pendingBinding(model.startFlow)) { ticket in
            StartWorkSheet(flow: model.startFlow, ticket: ticket)
        }
    }

    private var list: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                HStack {
                    IssueTabs(tabs: TrackerIssuesModel.Tab.allCases, selection: $model.tab, title: \.title,
                              count: model.count)
                    Spacer()
                    if model.refreshing { ProgressView().controlSize(.small) }
                    if model.kind == .jira {
                        Button("+ New issue") { model.creating = true }
                    }
                }
                if model.loading {
                    Text("Loading…").foregroundStyle(.secondary)
                } else {
                    switch model.tab {
                    case .assigned: StatusGroupedIssueList(model: model, issues: model.assigned,
                                                           emptyText: model.emptyText.assigned)
                    case .created: StatusGroupedIssueList(model: model, issues: model.created,
                                                          emptyText: model.emptyText.created)
                    case .starred: StatusGroupedIssueList(model: model, issues: model.starredIssues,
                                                          emptyText: model.emptyText.starred)
                    case .search: searchTab
                    }
                }
                if let error = model.error { ErrorText(error) }
                // The dialog shows its own start failures while it's open.
                if model.startFlow.pending == nil, let error = model.startFlow.error { ErrorText(error) }
            }
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .sheet(isPresented: $model.creating) {
            JiraCreateIssueSheet(client: model.client) { _ in model.refresh() }
        }
    }

    private var searchTab: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                TextField(model.searchPlaceholder, text: $model.searchText)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityLabel(model.kind == .jira ? "JQL query or issue key"
                        : "WIQL query, title text or work item id")
                    .onSubmit { model.submitSearch() }
                Button("Search") { model.submitSearch() }
            }
            if !model.filters.isEmpty {
                FilterChips(filters: model.filters, run: model.runFilter, delete: model.deleteFilter)
            }
            if let results = model.searchResults {
                HStack {
                    TextField(model.saveFilterPlaceholder, text: $model.newFilterName)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 200)
                        .accessibilityLabel("Name for the saved filter")
                    Button("Save filter") { model.saveFilter() }
                        .disabled(model.newFilterName.trimmingCharacters(in: .whitespaces).isEmpty
                            || model.searchText.trimmingCharacters(in: .whitespaces).isEmpty)
                }
                StatusGroupedIssueList(model: model, issues: results, emptyText: "No matches.")
            }
        }
    }
}

/// Rows grouped by project, then by workflow status.
private struct StatusGroupedIssueList: View {
    let model: TrackerIssuesModel
    let issues: [IssueSummary]
    let emptyText: String

    var body: some View {
        if issues.isEmpty {
            Text(emptyText).foregroundStyle(.secondary)
        } else {
            VStack(alignment: .leading, spacing: 20) {
                ForEach(groupIssuesByProjectAndStatus(issues), id: \.project) { group in
                    VStack(alignment: .leading, spacing: 10) {
                        GroupHeader(title: group.project, count: group.issues.count)
                        ForEach(group.statuses, id: \.status) { status in
                            VStack(alignment: .leading, spacing: 4) {
                                HStack(spacing: 6) {
                                    StatusBadge(name: status.status, category: status.category)
                                    Text("\(status.issues.count)").font(.caption).foregroundStyle(.secondary)
                                }
                                IssueRowsBox {
                                    ForEach(status.issues) { issue in
                                        IssueRow(
                                            issue: issue, starred: model.isStarred(issue), link: model.link(issue),
                                            busy: model.startFlow.isStarting(issue),
                                            startLabel: "Start work on this ticket",
                                            openLabel: "Open in \(model.kind.label)", showStatus: true,
                                            onStar: { model.toggleStar(issue) }, onOpen: { model.open(issue) },
                                            onStart: { model.startWork(issue) }
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The open Start work dialog, as a sheet binding. Dismissing it cancels.
@MainActor
func pendingBinding(_ flow: TrackerStartWork) -> Binding<IdentifiedTicket?> {
    Binding(
        get: { flow.pending.map(IdentifiedTicket.init) },
        set: { if $0 == nil { flow.cancel() } }
    )
}

struct IdentifiedTicket: Identifiable {
    let ticket: StartWorkTicket
    var id: String { ticket.externalId }
    init(_ ticket: StartWorkTicket) { self.ticket = ticket }
}

// MARK: - Shared pieces

/// The underlined tab strip, with each tab's count.
private struct IssueTabs<Tab: Hashable & Identifiable>: View {
    let tabs: [Tab]
    @Binding var selection: Tab
    let title: KeyPath<Tab, String>
    let count: (Tab) -> Int?

    var body: some View {
        HStack(spacing: 4) {
            ForEach(tabs) { tab in
                Button {
                    selection = tab
                } label: {
                    HStack(spacing: 4) {
                        Text(tab[keyPath: title])
                        if let n = count(tab) { Text("\(n)").font(.caption).foregroundStyle(.secondary) }
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 5)
                    .overlay(alignment: .bottom) {
                        if selection == tab { Rectangle().fill(Color.accentColor).frame(height: 2) }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(selection == tab ? .primary : .secondary)
            }
        }
    }
}

private struct GroupHeader: View {
    let title: String
    let count: Int

    var body: some View {
        HStack(spacing: 6) {
            Text(title).font(.headline)
            Text("(\(count))").font(.caption).foregroundStyle(.secondary)
        }
    }
}

private struct IssueRowsBox<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        VStack(spacing: 0) {
            Group { content }
        }
        .background(Color.secondary.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(Color.secondary.opacity(0.2)))
    }
}

private struct FilterChips: View {
    let filters: [IssueFilter]
    let run: (IssueFilter) -> Void
    let delete: (IssueFilter) -> Void

    var body: some View {
        if !filters.isEmpty {
            HStack(spacing: 6) {
                ForEach(filters) { filter in
                    HStack(spacing: 4) {
                        Button(filter.name) { run(filter) }.buttonStyle(.plain)
                        Button { delete(filter) } label: { Image(systemName: "xmark").font(.caption2) }
                            .buttonStyle(.plain)
                            .foregroundStyle(.secondary)
                            .help("Delete filter")
                    }
                    .font(.caption)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.secondary.opacity(0.3)))
                }
            }
        }
    }
}

/// One list row: star, title and labels, the meta line, then status, the
/// in-progress badge, Start work and open externally.
private struct IssueRow: View {
    let issue: IssueSummary
    let starred: Bool
    let link: IssueLink?
    let busy: Bool
    let startLabel: String
    let openLabel: String
    /// JIRA and Azure rows show their status, type and assignee.
    let showStatus: Bool
    let onStar: () -> Void
    let onOpen: () -> Void
    let onStart: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            Button(action: onStar) {
                Image(systemName: starred ? "star.fill" : "star")
                    .foregroundStyle(starred ? Color.orange : Color.secondary)
            }
            .buttonStyle(.plain)
            .help(starred ? "Unstar" : "Star")
            .accessibilityLabel(starred ? "Unstar" : "Star")
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    // A button rather than only the row's tap, so VoiceOver can open it.
                    Button(action: onOpen) { Text(issue.title).lineLimit(1) }
                        .buttonStyle(.plain)
                        .help(issue.title)
                    ForEach(Array(issue.labels.prefix(3)), id: \.name) { label in
                        LabelPill(label: showStatus ? IssueLabel(name: label.name) : label)
                    }
                }
                Text(metaLine).font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
            Spacer(minLength: 8)
            if showStatus { StatusBadge(name: issue.statusName ?? "", category: issue.statusCategory) }
            if link?.localStatus == "in_progress" { InProgressBadge() }
            Button(action: onStart) {
                Image(systemName: "play.fill").font(.caption)
                    .foregroundStyle(busy ? Color.accentColor : Color.secondary)
                    .symbolEffect(.pulse, isActive: busy)
            }
            .buttonStyle(.plain)
            .disabled(busy)
            .help("Start work")
            .accessibilityLabel(startLabel)
            Button { openExternal(issue.url) } label: { Image(systemName: "arrow.up.right") }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .help(openLabel)
                .accessibilityLabel(openLabel)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .contentShape(Rectangle())
        .onTapGesture(perform: onOpen)
        .contextMenu {
            Button("Open", action: onOpen)
            Button(starred ? "Unstar" : "Star", action: onStar)
            Button("Start work", action: onStart).disabled(busy)
            Divider()
            Button(openLabel) { openExternal(issue.url) }.disabled(issue.url.isEmpty)
            Button("Copy link") { copyToPasteboard(issue.url) }.disabled(issue.url.isEmpty)
        }
    }

    private var metaLine: String {
        if showStatus {
            var line = issue.displayId
            if let type = issue.issueType, !type.isEmpty { line += " · \(type)" }
            line += " · \(issue.author.isEmpty ? "no reporter" : issue.author)"
            line += issue.assignees.first.map { " → \($0)" } ?? " → unassigned"
            return line
        }
        var line = "\(issue.displayId) · \(issue.author) · opened \(relativeTime(issue.createdAt))"
        if issue.commentCount > 0 { line += " · \(issue.commentCount) 💬" }
        return line
    }
}

/// A status coloured by its category: grey for to-do, blue for in
/// progress, green for done.
struct StatusBadge: View {
    let name: String
    let category: String?

    var body: some View {
        if !name.isEmpty {
            Text(name)
                .font(.caption2)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(color.opacity(0.25), in: RoundedRectangle(cornerRadius: 4))
                .foregroundStyle(color == .gray ? Color.primary : color)
        }
    }

    private var color: Color {
        switch category {
        case "done": return .green
        case "in_progress": return .blue
        default: return .gray
        }
    }
}

/// A label, in the label's own colour when the provider gives one.
struct LabelPill: View {
    let label: IssueLabel

    var body: some View {
        let tint = label.color.flatMap(parseHexColor).map { Color(.sRGB, red: $0.red, green: $0.green, blue: $0.blue) }
        Text(label.name)
            .font(.caption2)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background((tint ?? .gray).opacity(tint == nil ? 0.2 : 0.13), in: RoundedRectangle(cornerRadius: 4))
            .foregroundStyle(tint ?? .secondary)
    }
}

struct InProgressBadge: View {
    var body: some View {
        Text("in progress")
            .font(.caption)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(Color.indigo.opacity(0.3), in: RoundedRectangle(cornerRadius: 4))
    }
}

struct ErrorText: View {
    let text: String
    init(_ text: String) { self.text = text }

    var body: some View {
        Text(text).foregroundStyle(.red).font(.callout).textSelection(.enabled)
    }
}

@MainActor private let relativeTimeFormatter: RelativeDateTimeFormatter = {
    let f = RelativeDateTimeFormatter()
    f.unitsStyle = .full
    return f
}()

/// "3 days ago", or nothing for a date that doesn't parse, as the web's
/// `formatRelativeTime`.
@MainActor
func relativeTime(_ iso: String) -> String {
    guard let date = parseISODate(iso) else { return "" }
    return relativeTimeFormatter.localizedString(for: date, relativeTo: Date())
}

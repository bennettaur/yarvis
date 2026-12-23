import SwiftUI
import YarvisClient

/// Links work to an existing workspace: an open task, a GitHub issue from one
/// of its issue-enabled repos, a JIRA ticket by key or URL, or a new ticket
/// drafted from the workspace. The web's `LinkWorkModal`, with its wording.
struct LinkWorkSheet: View {
    let model: WorkspaceDetailModel
    let detail: WorkspaceDetail
    @Environment(\.dismiss) private var dismiss
    @State private var tab: Source = .tasks
    @State private var busy = false
    @State private var error: String?
    @State private var newTicket = NewTicketForm()

    enum Source: String, CaseIterable, Identifiable {
        case tasks = "Tasks"
        case github = "GitHub"
        case jira = "JIRA"
        case new = "New ticket"

        var id: String { rawValue }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Link work").font(.headline)
                Spacer()
                Button { dismiss() } label: { Image(systemName: "xmark") }
                    .buttonStyle(.borderless)
                    .keyboardShortcut(.cancelAction)
                    .help("Close")
                    .accessibilityLabel("Close")
                    .disabled(filing)
            }
            Picker("Source", selection: $tab) {
                ForEach(Source.allCases) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .disabled(filing)
            if let error { Text(error).font(.caption).foregroundStyle(.red) }
            switch tab {
            case .tasks:
                LinkTasksTab(model: model, linked: detail.tasks, disabled: busy) { id in
                    link { await model.linkTask(id) }
                }
            case .github:
                LinkGithubTab(model: model, detail: detail, disabled: busy) { issue in
                    link { await model.linkIssue(LinkIssueInput(github: issue)) }
                }
            case .jira:
                LinkJiraTab(disabled: busy) { input in
                    link { await model.linkIssue(input) }
                }
            case .new:
                NewTicketTab(model: model, form: $newTicket, disabled: busy) { input in
                    link { await model.linkIssue(input) }
                } onFiled: {
                    dismiss()
                }
            }
        }
        .padding(16)
        .frame(minWidth: 420, idealWidth: 480, maxWidth: 640, minHeight: 360, idealHeight: 440)
        .interactiveDismissDisabled(filing)
    }

    /// Leaving while a ticket is filed would hide how it ended, and filing it
    /// again from a new sheet would make a second one.
    private var filing: Bool { newTicket.working == .filing }

    private func link(_ action: @escaping () async -> String?) {
        busy = true
        error = nil
        Task {
            if let failure = await action() {
                error = failure
                busy = false
            } else {
                dismiss()
            }
        }
    }
}

private struct LinkTasksTab: View {
    let model: WorkspaceDetailModel
    let linked: [WorkspaceTask]
    let disabled: Bool
    let onPick: (String) -> Void
    @State private var tasks: [WorkspaceTask]?
    @State private var query = ""

    var body: some View {
        Group {
            if let tasks {
                let linkable = linkableTasks(tasks, linked: linked, query: "")
                if linkable.isEmpty {
                    LinkHint("No open tasks to link.")
                } else {
                    let shown = linkableTasks(tasks, linked: linked, query: query)
                    TextField("Filter tasks…", text: $query).textFieldStyle(.roundedBorder)
                    if shown.isEmpty {
                        LinkHint("No matching tasks.")
                    } else {
                        ScrollView {
                            VStack(spacing: 4) {
                                ForEach(shown) { task in
                                    PickRow(disabled: disabled, action: { onPick(task.id) }) {
                                        Text(task.title).fixedSize(horizontal: false, vertical: true)
                                        Spacer(minLength: 6)
                                        Text((task.scope ?? "").uppercased())
                                            .font(.caption2).foregroundStyle(.secondary)
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                LinkHint("Loading tasks…")
            }
        }
        .task {
            // As on the web, a failed load reads as nothing to link.
            tasks = (try? await model.client.openTasks()) ?? []
        }
    }
}

private struct LinkGithubTab: View {
    let model: WorkspaceDetailModel
    let detail: WorkspaceDetail
    let disabled: Bool
    let onPick: (IssueSummary) -> Void
    @State private var issues: [IssueSummary]?
    @State private var loadError: String?
    @State private var query = ""

    var body: some View {
        let repos = githubIssueRepoKeys(detail)
        Group {
            if repos.isEmpty {
                LinkHint("No repo in this workspace has issues enabled.")
            } else if let loadError {
                LinkHint("Couldn’t load issues: \(loadError)")
            } else if let issues {
                if githubIssuesInRepos(issues, detail: detail).isEmpty {
                    LinkHint("No open issues in this workspace’s repos.")
                } else {
                    let shown = linkableIssues(issues, detail: detail, query: query)
                    TextField("Filter issues…", text: $query).textFieldStyle(.roundedBorder)
                    if shown.isEmpty {
                        LinkHint("No matching issues.")
                    } else {
                        ScrollView {
                            VStack(spacing: 4) {
                                ForEach(shown) { issue in
                                    PickRow(disabled: disabled, action: { onPick(issue) }) {
                                        Text(issue.title).fixedSize(horizontal: false, vertical: true)
                                        Spacer(minLength: 6)
                                        Text(issue.displayId)
                                            .font(.caption2.monospaced()).foregroundStyle(.secondary)
                                            .help("GitHub issue number")
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                LinkHint("Loading issues…")
            }
        }
        .task {
            guard !repos.isEmpty else { return }
            do {
                issues = try await model.client.issuesAll()
            } catch {
                loadError = error.localizedDescription
            }
        }
    }
}

private struct LinkJiraTab: View {
    let disabled: Bool
    let onSubmit: (LinkIssueInput) -> Void
    @State private var key = ""
    @State private var title = ""
    @State private var url = ""

    var body: some View {
        let input = jiraLinkInput(key: key, title: title, url: url)
        VStack(alignment: .leading, spacing: 8) {
            Text("Enter a JIRA issue by key or URL. Searching by JQL comes later.")
                .font(.caption).foregroundStyle(.secondary)
            Text("Issue key or URL").font(.caption.weight(.medium))
            TextField("PROJ-123", text: $key).textFieldStyle(.roundedBorder).onSubmit(submit)
            Text("Title (optional)").font(.caption.weight(.medium))
            TextField("Short description", text: $title).textFieldStyle(.roundedBorder).onSubmit(submit)
            Text("URL (optional)").font(.caption.weight(.medium))
            TextField("https://your-org.atlassian.net/browse/PROJ-123", text: $url)
                .textFieldStyle(.roundedBorder).onSubmit(submit)
            HStack {
                Text(input.map { "Links \($0.externalId)" } ?? "Expecting e.g. PROJ-123")
                    .font(.caption2).foregroundStyle(.secondary)
                Spacer()
                Button("Link ticket", action: submit)
                    .keyboardShortcut(.defaultAction)
                    .disabled(disabled || input == nil)
            }
            Spacer(minLength: 0)
        }
    }

    private func submit() {
        guard !disabled, let input = jiraLinkInput(key: key, title: title, url: url) else { return }
        onSubmit(input)
    }
}

/// One row to pick: the whole row is the button.
private struct PickRow<Label: View>: View {
    let disabled: Bool
    let action: () -> Void
    @ViewBuilder let label: () -> Label

    var body: some View {
        Button(action: action) {
            HStack(spacing: 6) { label() }
                .font(.callout)
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
        }
        .buttonStyle(.plain)
        .disabled(disabled)
    }
}

private struct LinkHint: View {
    let text: String

    init(_ text: String) { self.text = text }

    var body: some View {
        Text(text)
            .font(.caption).foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

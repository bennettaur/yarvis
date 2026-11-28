import SwiftUI
import YarvisClient

/// New GitHub issue: one of the repos set to pull issues, a title and an
/// optional description.
struct GithubCreateIssueSheet: View {
    let client: YarvisClient
    let repos: [IssueRepo]
    let onCreated: (IssueSummary) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var repoId = ""
    @State private var title = ""
    @State private var bodyText = ""
    @State private var busy = false
    @State private var error: String?

    var body: some View {
        let repo = repos.first { $0.id == repoId }
        SheetFrame(title: "New GitHub issue", error: error) {
            Picker("Repository", selection: $repoId) {
                ForEach(repos) { Text("\($0.owner)/\($0.repo)").tag($0.id) }
            }
            TextField("Title", text: $title, prompt: Text("Short title"))
            LabeledEditor(label: "Description", placeholder: "Optional description (Markdown)", text: $bodyText)
        } buttons: {
            Button("Cancel") { dismiss() }
            Button(busy ? "Creating…" : "Create") {
                guard let repo else { return }
                busy = true
                error = nil
                Task {
                    do {
                        let created = try await client.createIssue(
                            owner: repo.owner, repo: repo.repo,
                            title: title.trimmingCharacters(in: .whitespaces),
                            body: bodyText.trimmingCharacters(in: .whitespacesAndNewlines))
                        onCreated(created)
                        dismiss()
                    } catch {
                        self.error = error.localizedDescription
                        busy = false
                    }
                }
            }
            .buttonStyle(.borderedProminent)
            .disabled(busy || repo == nil || title.trimmingCharacters(in: .whitespaces).isEmpty)
        }
        .onAppear { if repoId.isEmpty { repoId = repos.first?.id ?? "" } }
    }
}

/// New JIRA issue: a project and issue type (sub-tasks left out, since they
/// can't stand alone), a summary and an optional description.
struct JiraCreateIssueSheet: View {
    let client: YarvisClient
    let onCreated: (IssueSummary) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var projects: [JiraProject] = []
    @State private var projectKey = ""
    @State private var issueTypes: [JiraIssueType] = []
    @State private var issueTypeName = ""
    @State private var summary = ""
    @State private var description = ""
    @State private var busy = false
    @State private var error: String?

    var body: some View {
        SheetFrame(title: "New JIRA issue", error: error) {
            HStack {
                Picker("Project", selection: $projectKey) {
                    if projects.isEmpty { Text("Loading…").tag("") }
                    ForEach(projects) { Text("\($0.name) (\($0.key))").tag($0.key) }
                }
                Picker("Type", selection: $issueTypeName) {
                    if issueTypes.isEmpty { Text("—").tag("") }
                    ForEach(issueTypes) { Text($0.name).tag($0.name) }
                }
            }
            TextField("Summary", text: $summary, prompt: Text("Short summary"))
            LabeledEditor(label: "Description", placeholder: "Optional description", text: $description)
        } buttons: {
            Button("Cancel") { dismiss() }
            Button(busy ? "Creating…" : "Create") { submit() }
                .buttonStyle(.borderedProminent)
                .disabled(busy || projectKey.isEmpty || issueTypeName.isEmpty
                    || summary.trimmingCharacters(in: .whitespaces).isEmpty)
        }
        .task {
            do {
                projects = try await client.jiraProjects()
                if let first = projects.first { projectKey = first.key }
            } catch {
                self.error = error.localizedDescription
            }
        }
        .task(id: projectKey) {
            guard !projectKey.isEmpty else {
                issueTypes = []
                issueTypeName = ""
                return
            }
            do {
                let usable = try await client.jiraProjectIssueTypes(projectKey).filter { !$0.subtask }
                issueTypes = usable
                issueTypeName = usable.first?.name ?? ""
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func submit() {
        busy = true
        error = nil
        let text = description.trimmingCharacters(in: .whitespacesAndNewlines)
        Task {
            do {
                let created = try await client.jiraCreateIssue(
                    projectKey: projectKey, summary: summary.trimmingCharacters(in: .whitespaces),
                    issueTypeName: issueTypeName, description: text.isEmpty ? nil : text)
                onCreated(created)
                dismiss()
            } catch {
                self.error = error.localizedDescription
                busy = false
            }
        }
    }
}

/// The Start work dialog for a JIRA ticket or Azure work item. Neither is
/// tied to a repo, so the user picks the repos (none for a scratch
/// workspace; the last pick is remembered per project) and the status to
/// move it to, since which one means "started" varies per workflow.
struct StartWorkSheet: View {
    let flow: TrackerStartWork
    let ticket: IdentifiedTicket
    @State private var repos: [Repo] = []
    @State private var selected: Set<String> = []
    @State private var statusChoice = "none"
    @State private var error: String?
    @State private var loading = true

    var body: some View {
        let t = ticket.ticket
        SheetFrame(title: "Start work on \(t.displayId)", error: nil) {
            Text("Select the repos to build the workspace from. Leave all unchecked for a scratch workspace "
                + "with no repo.")
                .font(.caption)
                .foregroundStyle(.secondary)
            if let error { Text(error).font(.caption).foregroundStyle(.red) }
            if loading {
                Text("Loading repos…").foregroundStyle(.secondary)
            } else if repos.isEmpty {
                Text("No repos registered. Add one in Settings → Repositories, or start a scratch workspace.")
                    .foregroundStyle(.secondary)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(repos) { repo in
                            Toggle(isOn: Binding(
                                get: { selected.contains(repo.id) },
                                set: { if $0 { selected.insert(repo.id) } else { selected.remove(repo.id) } }
                            )) {
                                HStack {
                                    Text(repo.name)
                                    Text(repo.fullName).font(.caption).foregroundStyle(.secondary)
                                }
                            }
                            .toggleStyle(.checkbox)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 240)
            }
            Divider()
            Picker("Move ticket to", selection: $statusChoice) {
                Text("Don’t change status").tag("none")
                ForEach(t.transitions) { Text($0.toStatusName).tag($0.id) }
            }
        } buttons: {
            if let startError = flow.error {
                Text(startError).font(.caption).foregroundStyle(.red)
                Spacer()
            }
            // Closing mid-start would drop the dialog while the workspace is
            // still being created, then jump to it anyway when it lands.
            Button("Cancel") { flow.cancel() }
                .disabled(flow.starting)
            Button(startWorkButtonLabel(busy: flow.starting, selectedRepos: selected.count)) { confirm(t) }
                .buttonStyle(.borderedProminent)
                .disabled(flow.starting)
        }
        .interactiveDismissDisabled(flow.starting)
        .onAppear { statusChoice = defaultTransition(t.transitions)?.id ?? "none" }
        .task {
            do {
                let rows = try await flow.client.repos()
                repos = rows
                // The last repos used for this project, minus any since removed.
                let saved = UserDefaults.standard.stringArray(forKey: storageKey(t)) ?? []
                selected = Set(saved.filter { id in rows.contains { $0.id == id } })
            } catch {
                self.error = error.localizedDescription
            }
            loading = false
        }
    }

    private func storageKey(_ t: StartWorkTicket) -> String {
        serverScopedKey("jira-start-repos:\(t.pickerKey)", server: flow.client.baseURL)
    }

    private func confirm(_ t: StartWorkTicket) {
        let ids = repos.map(\.id).filter(selected.contains)
        UserDefaults.standard.set(ids, forKey: storageKey(t))
        let choice = StartWorkChoice(repoIds: ids, transitionId: statusChoice == "none" ? nil : statusChoice)
        Task { await flow.confirm(choice) }
    }
}

private struct SheetFrame<Content: View, Buttons: View>: View {
    let title: String
    let error: String?
    @ViewBuilder let content: Content
    @ViewBuilder let buttons: Buttons

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(title).font(.headline)
            if let error { Text(error).font(.caption).foregroundStyle(.red) }
            content
            HStack {
                Spacer()
                buttons
            }
        }
        .padding(20)
        .frame(width: 480)
    }
}

private struct LabeledEditor: View {
    let label: String
    let placeholder: String
    @Binding var text: String

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            ZStack(alignment: .topLeading) {
                TextEditor(text: $text).frame(minHeight: 120)
                if text.isEmpty {
                    Text(placeholder).foregroundStyle(.tertiary).padding(.leading, 5).allowsHitTesting(false)
                }
            }
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.secondary.opacity(0.3)))
        }
    }
}

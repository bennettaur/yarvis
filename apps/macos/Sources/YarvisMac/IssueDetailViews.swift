import SwiftUI
import YarvisClient

// MARK: - GitHub

struct GithubIssueDetailView: View {
    @Bindable var model: GithubIssueDetailModel
    let onBack: () -> Void
    @State private var editingLabels = false
    @State private var editingAssignees = false

    var body: some View {
        let summary = model.summary
        VStack(spacing: 0) {
            DetailBar(onBack: onBack, context: "\(summary.sourceLabel) · \(summary.displayId)") {
                Text(model.state)
                    .font(.caption)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background((model.state == "open" ? Color.green : Color.gray).opacity(0.25),
                                in: RoundedRectangle(cornerRadius: 4))
            } actions: {
                Button("Open on GitHub ↗") { openExternal(summary.url) }
                if let url = clipboardSafeURL(summary.url) {
                    CopyButton(text: url, help: "Copy the GitHub link to \(summary.displayId)")
                }
                // Waits for the detail, so it can't act on a state the list
                // read before someone else closed the issue.
                Button(model.state == "open" ? "Close issue" : "Reopen issue") { Task { await model.toggleState() } }
                    .disabled(model.busyField || model.detail == nil)
                Button(model.startFlow.startingKey != nil ? "Starting…" : "Start work") {
                    Task { await model.startWork() }
                }
                .buttonStyle(.borderedProminent)
                .disabled(model.startFlow.startingKey != nil || model.detail == nil)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    VStack(alignment: .leading, spacing: 4) {
                        EditableTitle(title: model.title, help: "Edit title", busy: model.busyField,
                                      save: model.saveTitle)
                        Text("\(summary.author) opened this \(relativeTime(summary.createdAt))")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    HStack(alignment: .top, spacing: 32) {
                        labelsField
                        assigneesField
                    }
                    WarningsBox(warnings: model.startFlow.warnings)
                    if let error = model.error { ErrorText(error) }
                    if let error = model.startFlow.error { ErrorText(error) }
                    BodySection(heading: "Description", loaded: model.detail != nil, text: model.detail?.body ?? "",
                                busy: model.busyField, hideLoading: model.error != nil, save: model.saveBody)
                    if let detail = model.detail {
                        CommentsSection(comments: detail.comments, draft: $model.commentDraft,
                                        posting: model.postingComment) { Task { await model.postComment() } }
                    }
                }
                .padding(20)
                .frame(maxWidth: 760, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
        }
        .task { await model.load() }
    }

    private var labelsField: some View {
        VStack(alignment: .leading, spacing: 4) {
            FieldHeading(title: "Labels") {
                if model.detail != nil {
                    Button { editingLabels = true } label: { Image(systemName: "pencil") }
                        .buttonStyle(.plain).foregroundStyle(.secondary).help("Edit labels")
                        .popover(isPresented: $editingLabels) {
                            let meta = model.repoMeta
                            SetPicker(
                                itemNoun: "labels",
                                options: offeredOptions(applied: model.labels.map(\.name),
                                                        available: (meta?.labels ?? []).map(\.name)),
                                initial: model.labels.map(\.name), busy: model.busyField,
                                loading: meta == nil && model.repoMetaError == nil, loadError: model.repoMetaError,
                                truncated: meta?.truncated.labels ?? false, emptyText: "No labels in this repo.",
                                save: model.saveLabels, close: { editingLabels = false }
                            ) { name in
                                // The issue's own labels are searched too, so one the repo
                                // no longer offers keeps its colour.
                                let color = ((meta?.labels ?? []) + model.labels).first { $0.name == name }?.color
                                LabelPill(label: IssueLabel(name: name, color: color))
                            }
                            .onAppear { model.loadRepoMeta() }
                        }
                }
            }
            if model.labels.isEmpty {
                Text("No labels.").foregroundStyle(.secondary)
            } else {
                HStack(spacing: 4) { ForEach(model.labels, id: \.name) { LabelPill(label: $0) } }
            }
        }
    }

    private var assigneesField: some View {
        VStack(alignment: .leading, spacing: 4) {
            FieldHeading(title: "Assignees") {
                if model.detail != nil {
                    Button { editingAssignees = true } label: { Image(systemName: "pencil") }
                        .buttonStyle(.plain).foregroundStyle(.secondary).help("Edit assignees")
                        .popover(isPresented: $editingAssignees) {
                            let meta = model.repoMeta
                            SetPicker(
                                itemNoun: "assignees",
                                options: offeredOptions(applied: model.assignees, available: meta?.assignees ?? []),
                                initial: model.assignees, busy: model.busyField,
                                loading: meta == nil && model.repoMetaError == nil, loadError: model.repoMetaError,
                                truncated: meta?.truncated.assignees ?? false,
                                emptyText: "Nobody can be assigned in this repo.",
                                save: model.saveAssignees, close: { editingAssignees = false }
                            ) { Text($0) }
                            .onAppear { model.loadRepoMeta() }
                        }
                }
            }
            if model.assignees.isEmpty {
                Text("Unassigned.").foregroundStyle(.secondary)
            } else {
                Text(model.assignees.joined(separator: ", "))
            }
        }
    }
}

/// Picks a subset of what the repo offers (its labels, or the users it
/// accepts as assignees), staged until Save like the other editors here.
private struct SetPicker<Row: View>: View {
    let itemNoun: String
    let options: [String]
    let initial: [String]
    let busy: Bool
    let loading: Bool
    let loadError: String?
    let truncated: Bool
    let emptyText: String
    let save: ([String]) async -> Bool
    let close: () -> Void
    @ViewBuilder let row: (String) -> Row
    @State private var filter = ""
    @State private var draft: [String]?

    var body: some View {
        let needle = filter.trimmingCharacters(in: .whitespaces).lowercased()
        let shown = needle.isEmpty ? options : options.filter { $0.lowercased().contains(needle) }
        let selected = draft ?? initial
        VStack(alignment: .leading, spacing: 0) {
            TextField("Filter \(itemNoun)…", text: $filter)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Filter \(itemNoun)")
                .padding(8)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    if shown.isEmpty {
                        Text(pickerEmptyReason(itemNoun: itemNoun, loadError: loadError, loading: loading,
                                               optionCount: options.count, emptyText: emptyText))
                            .font(.caption).foregroundStyle(.secondary).padding(8)
                    }
                    ForEach(shown, id: \.self) { option in
                        Button {
                            draft = toggled(selected, option)
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "checkmark").font(.caption)
                                    .opacity(selected.contains(option) ? 1 : 0)
                                row(option)
                                Spacer()
                            }
                            .padding(.horizontal, 8)
                            .padding(.vertical, 4)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            .frame(maxHeight: 240)
            if truncated {
                Divider()
                Text("Showing the first 100 — this repo has more.")
                    .font(.caption).foregroundStyle(.orange).padding(8)
            }
            Divider()
            HStack {
                Button(busy ? "Saving…" : "Save") {
                    Task { if await save(selected) { close() } }
                }
                .buttonStyle(.borderedProminent)
                .disabled(busy)
                Button("Cancel", action: close)
            }
            .padding(8)
        }
        .frame(width: 260)
    }
}

// MARK: - JIRA

struct JiraIssueDetailView: View {
    @Bindable var model: JiraIssueDetailModel
    let onBack: () -> Void
    @State private var editingAssignee = false

    var body: some View {
        let summary = model.summary
        let detail = model.detail
        VStack(spacing: 0) {
            DetailBar(onBack: onBack,
                      context: "\(detail?.summary.sourceLabel ?? summary.sourceLabel) · \(model.displayId)") {
                if let detail {
                    StatusBadge(name: detail.summary.statusName ?? "", category: detail.summary.statusCategory)
                }
            } actions: {
                Button("Open in JIRA ↗") { openExternal(model.url) }
                if let url = clipboardSafeURL(model.url) {
                    CopyButton(text: url, help: "Copy the JIRA link to \(model.displayId)")
                }
                Button(model.startFlow.starting ? "Starting…" : "Start work") { model.startWork() }
                    .buttonStyle(.borderedProminent)
                    .disabled(model.startFlow.starting || detail == nil)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    VStack(alignment: .leading, spacing: 4) {
                        EditableTitle(title: model.title, help: "Edit summary", busy: model.busyField,
                                      save: model.saveSummary)
                        Text(((detail?.summary.issueType).map { "\($0) · " } ?? "")
                            + "\(summary.author) opened this \(relativeTime(summary.createdAt))")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    FieldGrid {
                        GridField(title: "Status") {
                            if let detail, !detail.transitions.isEmpty {
                                Menu(detail.summary.statusName ?? "") {
                                    ForEach(detail.transitions) { t in
                                        Button("→ \(t.toStatusName)") { Task { await model.transition(t.id) } }
                                    }
                                }
                                .disabled(model.busyField)
                                .fixedSize()
                            } else {
                                Text(detail?.summary.statusName ?? "…")
                            }
                        }
                        GridField(title: "Assignee") {
                            if let detail {
                                Button {
                                    editingAssignee = true
                                } label: {
                                    Text("\(detail.assignee ?? "Unassigned") ") + Text(Image(systemName: "pencil"))
                                }
                                .buttonStyle(.plain)
                                .help("Change assignee")
                                .popover(isPresented: $editingAssignee) {
                                    JiraAssigneePicker(model: model) { editingAssignee = false }
                                }
                            } else {
                                Text("…").foregroundStyle(.secondary)
                            }
                        }
                        GridField(title: "Reporter") { Text(detail?.reporter ?? summary.author) }
                        GridField(title: "Priority") { Text(detail?.priority ?? "—") }
                    }
                    TagsField(title: "Labels", labels: model.labels, editable: true, help: "Edit labels",
                              draft: { $0.map(\.name).joined(separator: " ") }, placeholder: "space-separated labels",
                              emptyText: "No labels.", busy: model.busyField, save: model.saveLabels)
                    WarningsBox(warnings: model.startFlow.warnings)
                    if let error = model.error { ErrorText(error) }
                    if model.startFlow.pending == nil, let error = model.startFlow.error { ErrorText(error) }
                    BodySection(heading: "Description", loaded: detail != nil, text: detail?.body ?? "",
                                busy: model.busyField, hideLoading: model.error != nil, save: model.saveDescription)
                    if let detail, !detail.linkedIssues.isEmpty {
                        VStack(alignment: .leading, spacing: 6) {
                            SectionHeading("Linked issues")
                            ForEach(detail.linkedIssues, id: \.self) { l in
                                HStack(spacing: 8) {
                                    Text(l.linkType).font(.caption).foregroundStyle(.secondary)
                                    Button(l.key) { openExternal(l.url) }
                                        .buttonStyle(.link).font(.caption.monospaced())
                                    Text(l.summary).lineLimit(1)
                                    StatusBadge(name: l.statusName, category: l.statusCategory)
                                }
                                .padding(8)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .background(Color.secondary.opacity(0.06), in: RoundedRectangle(cornerRadius: 6))
                            }
                        }
                    }
                    CommentsSection(comments: detail?.comments, draft: $model.commentDraft,
                                    posting: model.savingComment, canPost: true) { Task { await model.addComment() } }
                }
                .padding(20)
                .frame(maxWidth: 760, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
        }
        .task { await model.load() }
        .sheet(item: pendingBinding(model.startFlow)) { ticket in
            StartWorkSheet(flow: model.startFlow, ticket: ticket)
        }
    }
}

/// Searches the users the ticket can be assigned to, or unassigns it.
private struct JiraAssigneePicker: View {
    let model: JiraIssueDetailModel
    let close: () -> Void
    @State private var query = ""
    @State private var results: [JiraUser] = []
    @State private var error: String?
    @State private var busy = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            TextField("Search users…", text: $query)
                .textFieldStyle(.roundedBorder)
                .padding(8)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    if let error { Text(error).font(.caption).foregroundStyle(.red).padding(8) }
                    pickButton(nil) { Text("Unassign").foregroundStyle(.secondary) }
                    ForEach(results) { user in
                        pickButton(user.accountId) {
                            VStack(alignment: .leading) {
                                Text(user.displayName)
                                if let email = user.email { Text(email).font(.caption).foregroundStyle(.secondary) }
                            }
                        }
                    }
                }
            }
            .frame(maxHeight: 240)
            Divider()
            Button("Cancel", action: close).buttonStyle(.plain).font(.caption).foregroundStyle(.secondary).padding(8)
        }
        .frame(width: 240)
        .task(id: query) {
            // Waits for a pause in typing, as the web's 250ms debounce.
            try? await Task.sleep(for: .milliseconds(250))
            guard !Task.isCancelled else { return }
            do {
                results = try await model.assignableUsers(query)
                error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func pickButton<Label: View>(_ accountId: String?, @ViewBuilder label: () -> Label) -> some View {
        Button {
            busy = true
            error = nil
            Task {
                if await model.assign(accountId) { close() } else { error = model.error }
                busy = false
            }
        } label: {
            label().frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 8).padding(.vertical, 4)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(busy)
    }
}

// MARK: - Azure Boards

struct BoardsItemDetailView: View {
    @Bindable var model: BoardsItemDetailModel
    let onBack: () -> Void

    var body: some View {
        let summary = model.summary
        let detail = model.detail
        VStack(spacing: 0) {
            DetailBar(onBack: onBack,
                      context: "\(detail?.summary.sourceLabel ?? summary.sourceLabel) · \(model.displayId)") {
                if let detail {
                    StatusBadge(name: detail.summary.statusName ?? "", category: detail.summary.statusCategory)
                }
            } actions: {
                Button("Open in Azure Boards ↗") { openExternal(model.url) }
                    .disabled(model.url.isEmpty)
                if let url = clipboardSafeURL(model.url) {
                    CopyButton(text: url, help: "Copy the Azure Boards link to \(model.displayId)")
                }
                Button(model.startFlow.starting ? "Starting…" : "Start work") { model.startWork() }
                    .buttonStyle(.borderedProminent)
                    .disabled(model.startFlow.starting || detail == nil)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    VStack(alignment: .leading, spacing: 4) {
                        EditableTitle(title: model.title, help: "Edit title", busy: model.busyField,
                                      editable: detail != nil, save: model.saveTitle)
                        if let detail {
                            Text([detail.summary.issueType ?? "",
                                  "\(detail.summary.author) created this \(relativeTime(detail.summary.createdAt))"]
                                .filter { !$0.isEmpty }.joined(separator: " · "))
                                .font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    FieldGrid {
                        GridField(title: "State") {
                            if let detail, !detail.states.isEmpty {
                                Menu(detail.summary.statusName ?? "") {
                                    ForEach(detail.states.filter { $0.name != detail.summary.statusName },
                                            id: \.name) { s in
                                        Button("→ \(s.name)") { Task { await model.setState(s.name) } }
                                    }
                                }
                                .accessibilityLabel("Change state")
                                .disabled(model.busyField)
                                .fixedSize()
                            } else {
                                Text(detail?.summary.statusName ?? "…")
                            }
                        }
                        GridField(title: "Assignee") {
                            if let detail {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(detail.assignee ?? "Unassigned")
                                    HStack(spacing: 8) {
                                        Button("Assign to me") { Task { await model.assign(toSelf: true) } }
                                        if detail.assignee != nil {
                                            Button("Unassign") { Task { await model.assign(toSelf: false) } }
                                        }
                                    }
                                    .buttonStyle(.plain)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .disabled(model.busyField)
                                }
                            } else {
                                Text("…").foregroundStyle(.secondary)
                            }
                        }
                        GridField(title: "Created by") { Text(detail?.summary.author ?? summary.author) }
                        GridField(title: "Priority") { Text(detail?.priority ?? "—") }
                    }
                    TagsField(title: "Tags", labels: model.labels, editable: detail != nil, help: "Edit tags",
                              draft: { $0.map(\.name).joined(separator: "; ") }, placeholder: "tags separated by ; or ,",
                              emptyText: "No tags.", busy: model.busyField, save: model.saveTags)
                    WarningsBox(warnings: model.startFlow.warnings)
                    if let error = model.error { ErrorText(error) }
                    if model.startFlow.pending == nil, let error = model.startFlow.error { ErrorText(error) }
                    BodySection(heading: detail?.bodyField == "reproSteps" ? "Repro steps" : "Description",
                                loaded: detail != nil, text: detail?.body ?? "", busy: model.busyField,
                                note: "Saved as plain text, so formatting from Azure is replaced.",
                                hideLoading: model.error != nil, save: model.saveDescription)
                    CommentsSection(comments: detail?.comments, draft: $model.commentDraft,
                                    posting: model.savingComment, canPost: detail != nil) {
                        Task { await model.addComment() }
                    }
                }
                .padding(20)
                .frame(maxWidth: 760, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
        }
        .task { await model.load() }
        .sheet(item: pendingBinding(model.startFlow)) { ticket in
            StartWorkSheet(flow: model.startFlow, ticket: ticket)
        }
    }
}

// MARK: - Shared pieces

/// The bar over a detail view: Back, where the item lives, its state, then
/// the actions on the right.
private struct DetailBar<Badge: View, Actions: View>: View {
    let onBack: () -> Void
    let context: String
    @ViewBuilder let badge: Badge
    @ViewBuilder let actions: Actions

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Button("← Back", action: onBack)
                Text(context).font(.caption).foregroundStyle(.secondary)
                badge
                Spacer()
                actions
            }
            .controlSize(.small)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            Divider()
        }
    }
}

private struct EditableTitle: View {
    let title: String
    let help: String
    let busy: Bool
    var editable = true
    let save: (String) async -> Bool
    @State private var draft: String?

    var body: some View {
        if let current = draft {
            HStack {
                TextField(help, text: Binding(get: { current }, set: { draft = $0 }))
                    .textFieldStyle(.roundedBorder)
                Button(busy ? "Saving…" : "Save") {
                    Task { if await save(current) { draft = nil } }
                }
                .buttonStyle(.borderedProminent)
                .disabled(busy || current.trimmingCharacters(in: .whitespaces).isEmpty)
                Button("Cancel") { draft = nil }
            }
        } else {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(title).font(.title3.weight(.medium)).textSelection(.enabled)
                if editable {
                    Button { draft = title } label: { Image(systemName: "pencil") }
                        .buttonStyle(.plain).foregroundStyle(.secondary).help(help)
                }
            }
        }
    }
}

/// The labels or tags line, with a one-line text editor.
private struct TagsField: View {
    let title: String
    let labels: [IssueLabel]
    let editable: Bool
    let help: String
    let draft: ([IssueLabel]) -> String
    let placeholder: String
    let emptyText: String
    let busy: Bool
    let save: (String) async -> Bool
    @State private var editing: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            FieldHeading(title: title) {
                if editable, editing == nil {
                    Button { editing = draft(labels) } label: { Image(systemName: "pencil") }
                        .buttonStyle(.plain).foregroundStyle(.secondary).help(help)
                }
            }
            if let current = editing {
                HStack {
                    TextField(placeholder, text: Binding(get: { current }, set: { editing = $0 }))
                        .textFieldStyle(.roundedBorder)
                        .accessibilityLabel(title)
                    Button(busy ? "Saving…" : "Save") { Task { if await save(current) { editing = nil } } }
                        .buttonStyle(.borderedProminent)
                        .disabled(busy)
                    Button("Cancel") { editing = nil }
                }
            } else if labels.isEmpty {
                Text(emptyText).foregroundStyle(.secondary)
            } else {
                HStack(spacing: 4) { ForEach(labels, id: \.name) { LabelPill(label: IssueLabel(name: $0.name)) } }
            }
        }
    }
}

/// The description, rendered as markdown, with an editor.
private struct BodySection: View {
    let heading: String
    let loaded: Bool
    let text: String
    let busy: Bool
    var note: String?
    var hideLoading = false
    let save: (String) async -> Bool
    @State private var editing: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                SectionHeading(heading)
                if loaded, editing == nil {
                    Button { editing = text } label: { Image(systemName: "pencil") }
                        .buttonStyle(.plain).foregroundStyle(.secondary).help("Edit description")
                }
            }
            if !loaded {
                if !hideLoading { ProgressView().controlSize(.small) }
            } else if let current = editing {
                if let note { Text(note).font(.caption).foregroundStyle(.secondary) }
                TextEditor(text: Binding(get: { current }, set: { editing = $0 }))
                    .font(.body)
                    .frame(minHeight: 160)
                    .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.secondary.opacity(0.3)))
                    .accessibilityLabel("Description")
                HStack {
                    Button(busy ? "Saving…" : "Save") { Task { if await save(current) { editing = nil } } }
                        .buttonStyle(.borderedProminent)
                        .disabled(busy)
                    Button("Cancel") { editing = nil }
                }
            } else if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                Text("No description.").foregroundStyle(.secondary)
            } else {
                MarkdownText(text).textSelection(.enabled)
            }
        }
    }
}

private struct CommentsSection: View {
    /// Nil while the detail loads.
    let comments: [IssueComment]?
    @Binding var draft: String
    let posting: Bool
    var canPost = true
    let post: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionHeading(comments.map { "Comments (\($0.count))" } ?? "Comments")
            ForEach(Array((comments ?? []).enumerated()), id: \.offset) { _, c in
                VStack(alignment: .leading, spacing: 4) {
                    Text("\(c.author) · \(relativeTime(c.createdAt))").font(.caption).foregroundStyle(.secondary)
                    MarkdownText(c.body).textSelection(.enabled)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.secondary.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
            }
            ZStack(alignment: .topLeading) {
                TextEditor(text: $draft)
                    .frame(minHeight: 60)
                    .accessibilityLabel("Add a comment")
                if draft.isEmpty {
                    Text("Add a comment…").foregroundStyle(.tertiary).padding(.leading, 5).allowsHitTesting(false)
                }
            }
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.secondary.opacity(0.3)))
            Button(posting ? "Posting…" : "Comment", action: post)
                .buttonStyle(.borderedProminent)
                .disabled(posting || !canPost || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }
}

private struct WarningsBox: View {
    let warnings: [String]

    var body: some View {
        if !warnings.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(warnings, id: \.self) { Text($0) }
            }
            .font(.caption)
            .foregroundStyle(.orange)
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
        }
    }
}

private struct FieldGrid<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        HStack(alignment: .top, spacing: 24) { content }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.secondary.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
    }
}

private struct GridField<Content: View>: View {
    let title: String
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title.uppercased()).font(.caption).foregroundStyle(.secondary)
            content
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct FieldHeading<Trailing: View>: View {
    let title: String
    @ViewBuilder let trailing: Trailing

    var body: some View {
        HStack(spacing: 6) {
            Text(title.uppercased()).font(.caption).foregroundStyle(.secondary)
            trailing
        }
    }
}

private struct SectionHeading: View {
    let text: String
    init(_ text: String) { self.text = text }

    var body: some View {
        Text(text.uppercased()).font(.subheadline.weight(.medium)).foregroundStyle(.secondary)
    }
}

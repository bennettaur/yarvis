import SwiftUI
import YarvisClient

// MARK: - Activity

struct MemoryEventsView: View {
    @Bindable var model: MemoryEventsModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Picker("Filter events by domain", selection: $model.domain) {
                    Text("All activity").tag("")
                    ForEach(model.domains, id: \.self) { Text($0).tag($0) }
                }
                .labelsHidden()
                .fixedSize()
                TextField("Search events", text: $model.query, prompt: Text("Search events…"))
                    .labelsHidden()
                    .frame(minWidth: 140, idealWidth: 260, maxWidth: 320)
                    .onSubmit { model.apply() }
                Spacer()
                Button("Search") { model.apply() }
                MemoryRefreshing(active: model.refreshing && model.page != nil)
                if !model.range.isReversed {
                    Text(eventRangeLabel(offset: model.offset, pageSize: MemoryEventsModel.pageSize, total: model.total))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            HStack(spacing: 12) {
                RangeEnd(label: "From", date: $model.range.from, initial: model.range.starting())
                RangeEnd(label: "To", date: $model.range.to, initial: model.range.ending())
                ForEach(EventQuickRange.allCases, id: \.self) { quick in
                    Button(quick.rawValue) { model.range = quick.range() }
                }
                Button("Clear") { model.range = EventRange() }
                    .disabled(model.range == EventRange())
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    if model.range.isReversed {
                        Text(EventRange.reversedMessage).foregroundStyle(.red)
                    } else if model.loading {
                        MemoryLoading(label: "Loading events…")
                    } else if let page = model.page, !page.items.isEmpty {
                        VStack(spacing: 0) {
                            ForEach(page.items) { event in
                                EventRow(event: event)
                                if event.id != page.items.last?.id { Divider() }
                            }
                        }
                        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
                    } else {
                        Text("Nothing recorded for this filter.").foregroundStyle(.secondary)
                    }
                    HStack {
                        Button("Newer") { model.offset = max(0, model.offset - MemoryEventsModel.pageSize) }
                            .disabled(model.offset == 0)
                        Button("Older") { model.offset += MemoryEventsModel.pageSize }
                            .disabled(model.shownTo >= model.total)
                    }
                    MemoryError(text: model.typesError ?? model.error)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }
}

/// One end of the date range. `DatePicker` can't be empty, so an unset end is
/// a button that fills it in.
private struct RangeEnd: View {
    let label: String
    @Binding var date: Date?
    let initial: Date

    var body: some View {
        HStack(spacing: 4) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            if let value = date {
                DatePicker(label, selection: Binding(get: { value }, set: { date = $0 }),
                           displayedComponents: [.date, .hourAndMinute])
                    .labelsHidden()
                Button { date = nil } label: { Image(systemName: "xmark.circle.fill") }
                    .buttonStyle(.borderless)
                    .help("Clear the \(label.lowercased()) date and time")
                    .accessibilityLabel("Clear \(label)")
            } else {
                Button("Any time") { date = initial }
                    .help("Set the \(label.lowercased()) date and time")
            }
        }
    }
}

private struct EventRow: View {
    let event: EventRecord

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(event.type).font(.caption.monospaced())
                if let source = event.source {
                    Text(source).font(.caption).foregroundStyle(.tertiary)
                }
                Spacer()
                Text(memoryDateTime(event.occurredAt)).font(.caption).foregroundStyle(.tertiary)
                // Whether the consolidation job has folded it in yet: the
                // difference between "not summarized" and "not recorded".
                if event.processedAt == nil {
                    MemoryPill(text: "new", color: .gray)
                        .help("Not yet summarized into your memories")
                }
            }
            if event.payload != nil {
                Text(event.payloadSummary)
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
    }
}

// MARK: - Agent todos

struct AgentTodosView: View {
    let model: AgentTodosModel
    @State private var pendingDelete: AgentTodo?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("What the assistant has taken on. Its own list — your tasks live on the Tasks tab.")
                    .foregroundStyle(.secondary)
                Spacer()
                MemoryRefreshing(active: model.refreshing && model.todos != nil)
                Button(model.showClosed ? "Hide closed" : "Show closed") { model.showClosed.toggle() }
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    if model.loading {
                        MemoryLoading(label: "Loading todos…")
                    } else if let todos = model.todos, !todos.isEmpty {
                        VStack(spacing: 0) {
                            ForEach(todos) { todo in
                                TodoRow(todo: todo, model: model) { pendingDelete = todo }
                                if todo.id != todos.last?.id { Divider() }
                            }
                        }
                        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
                    } else if model.todos != nil {
                        Text("Nothing on the assistant's list.").foregroundStyle(.secondary)
                    }
                    MemoryError(text: model.error)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .confirmDeletion(of: $pendingDelete, title: "Delete this todo?", preview: \.title) { todo in
            Task { await model.delete(todo.id) }
        }
    }
}

private func todoStatusColor(_ status: TodoStatus) -> Color {
    switch status {
    case .pending: return .gray
    case .inProgress: return .indigo
    case .blocked: return .orange
    case .done: return .green
    case .wontDo: return .secondary
    }
}

private func priorityTextColor(_ priority: String) -> Color {
    switch priority {
    case "urgent": return .red
    case "high": return .orange
    case "low": return .secondary.opacity(0.6)
    default: return .secondary
    }
}

private struct TodoRow: View {
    let todo: AgentTodo
    let model: AgentTodosModel
    let delete: () -> Void

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            MemoryPill(text: todo.status.label, color: todoStatusColor(todo.status))
            VStack(alignment: .leading, spacing: 2) {
                Text(todo.title).textSelection(.enabled)
                (Text(todo.priority).foregroundColor(priorityTextColor(todo.priority))
                    + Text((todo.dueAt.map { " · due \(memoryDate($0))" } ?? "")
                        + (todo.details.map { " · \($0)" } ?? "")))
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                // The progress log is why a blocked todo is worth keeping: it
                // carries what it is blocked on.
                ForEach(Array(todo.recentNotes.enumerated()), id: \.offset) { _, note in
                    Text("\(memoryDate(note.at)) — \(note.text)").font(.caption).foregroundStyle(.secondary)
                }
            }
            Spacer(minLength: 0)
            if !todo.status.isClosed {
                Button("Done") { Task { await model.markDone(todo.id) } }
                    .buttonStyle(.link)
                    .font(.caption)
                    .help("Mark done")
            }
            Button(action: delete) { Image(systemName: "xmark") }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)
                .help("Delete")
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }
}

// MARK: - Artifacts

struct MemoryArtifactsView: View {
    let model: MemoryArtifactsModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Documents the assistant wrote: briefs, reports and its own notes.")
                    .foregroundStyle(.secondary)
                Spacer()
                MemoryRefreshing(active: model.refreshing && model.artifacts != nil)
            }
            if model.loading {
                MemoryLoading(label: "Loading artifacts…")
            } else if model.artifacts != nil, model.list.isEmpty {
                Text("The assistant hasn't written anything yet.").foregroundStyle(.secondary)
            } else if model.artifacts != nil {
                HStack(alignment: .top, spacing: 12) {
                    ArtifactList(model: model).frame(minWidth: 220, idealWidth: 290, maxWidth: 360)
                    ArtifactReader(model: model)
                }
            }
            MemoryError(text: model.listError)
            MemoryError(text: model.deleteError)
        }
        .frame(maxHeight: .infinity, alignment: .top)
    }
}

private struct ArtifactList: View {
    let model: MemoryArtifactsModel
    @State private var pendingDelete: ArtifactSummary?

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Toggle("Select all artifacts", isOn: Binding(get: { model.allChecked }, set: { _ in model.toggleAll() }))
                    .toggleStyle(.checkbox)
                    .labelsHidden()
                    .disabled(model.deleting)
                bulkBar
            }
            .font(.caption)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            Divider()
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(model.list) { artifact in
                        ArtifactRow(artifact: artifact, model: model) { pendingDelete = artifact }
                        if artifact.id != model.list.last?.id { Divider() }
                    }
                }
            }
        }
        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
        .confirmDeletion(of: $pendingDelete, title: "Delete this artifact?", preview: \.title) { artifact in
            Task { await model.removeOne(artifact.id) }
        }
    }

    @ViewBuilder private var bulkBar: some View {
        if let ids = model.confirmIds {
            Text("Delete \(ids.count) for good?")
            Spacer()
            Button("Delete \(ids.count)", role: .destructive) { Task { await model.removeConfirmed(ids) } }
                .buttonStyle(.borderedProminent)
                .tint(.red)
                .controlSize(.small)
                .disabled(model.deleting)
            Button("Cancel") { model.confirmIds = nil }
                .buttonStyle(.link)
                .disabled(model.deleting)
                .keyboardShortcut(.cancelAction)
        } else if model.checkedIds.isEmpty {
            Text("Select to delete several").foregroundStyle(.secondary)
            Spacer()
        } else {
            Text("\(model.checkedIds.count) selected")
            Spacer()
            Button("Delete selected") { model.askToDeleteChecked() }
                .buttonStyle(.link)
                .foregroundStyle(.red)
                .disabled(model.deleting)
        }
    }
}

private struct ArtifactRow: View {
    let artifact: ArtifactSummary
    let model: MemoryArtifactsModel
    let delete: () -> Void

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Toggle("Select \(artifact.title)", isOn: Binding(get: { model.checked.contains(artifact.id) },
                                                             set: { _ in model.toggle(artifact.id) }))
                .toggleStyle(.checkbox)
                .labelsHidden()
                .disabled(model.deleting)
            Button { model.select(artifact.id) } label: {
                VStack(alignment: .leading, spacing: 2) {
                    Text(artifact.title).lineLimit(1)
                        .foregroundStyle(artifact.id == model.selectedId ? .primary : .secondary)
                    HStack(spacing: 4) {
                        Text("\(artifactWriterLabel(artifact.createdBy)) · \(memoryDateTime(artifact.updatedAt))")
                        if artifact.untrusted {
                            Text("· untrusted")
                                .foregroundStyle(.orange)
                                .help("May contain text from a web page, ticket or message, not only from you")
                        }
                    }
                    .font(.caption)
                    .foregroundStyle(.tertiary)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            Button(action: delete) { Image(systemName: "xmark") }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)
                .disabled(model.deleting)
                .help("Delete")
                .accessibilityLabel("Delete \(artifact.title)")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
    }
}

private struct ArtifactReader: View {
    let model: MemoryArtifactsModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 8) {
                if model.selected == nil {
                    Text("Pick an artifact to read it.").foregroundStyle(.secondary)
                } else if model.selectedLoading {
                    MemoryLoading(label: "Loading…")
                } else if let artifact = model.selectedArtifact {
                    HStack(alignment: .top) {
                        Text(artifact.title).font(.headline)
                        Spacer()
                        Button("Open beside chat") { model.openBesideChat(artifact.id) }
                            .controlSize(.small)
                    }
                    Text("Source: \(artifactWriterLabel(artifact.createdBy))")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    if artifact.format == "excalidraw" {
                        Text("A diagram. Open it beside the chat to see it.").foregroundStyle(.secondary)
                    } else {
                        MarkdownText(artifact.content)
                    }
                }
                MemoryError(text: model.selectedError)
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
    }
}

// MARK: - Projects

private func projectStatusColor(_ status: ProjectStatus) -> Color {
    switch status {
    case .active: return .indigo
    case .paused: return .orange
    case .shipped: return .green
    case .abandoned: return .gray
    }
}

private func priorityPillColor(_ priority: String) -> Color {
    switch priority {
    case "urgent": return .red
    case "high": return .orange
    default: return .gray
    }
}

struct MemoryProjectsView: View {
    let model: MemoryProjectsModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .top) {
                    Text("Tell the assistant about a project in chat and it appears here, with the tickets and "
                        + "priorities it is tracking.")
                        .foregroundStyle(.secondary)
                    MemoryRefreshing(active: model.refreshing && model.projects != nil)
                }
                if model.loading {
                    MemoryLoading(label: "Loading projects…")
                } else if model.projects != nil, model.list.isEmpty {
                    Text("No projects yet.").foregroundStyle(.secondary)
                } else {
                    picker
                }
                if let overview = model.overview { ProjectOverviewCard(overview: overview, model: model) }
                MemoryError(text: model.error)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    /// Wraps onto more rows when the projects don't fit across, as the web's does.
    private var picker: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 160), spacing: 6, alignment: .leading)],
                  alignment: .leading, spacing: 6) {
            ForEach(model.list) { project in
                Button { model.select(project.id) } label: {
                    HStack(spacing: 6) {
                        Text(project.name)
                        MemoryPill(text: project.status.rawValue, color: projectStatusColor(project.status))
                            .help(project.status.hint)
                    }
                }
                .buttonStyle(.bordered)
                .tint(project.id == model.selected ? .accentColor : nil)
            }
        }
    }
}

private struct ProjectOverviewCard: View {
    let overview: ProjectOverview
    let model: MemoryProjectsModel

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text(overview.project.name).font(.headline)
                    Spacer()
                    Picker("Status", selection: Binding(get: { overview.project.status },
                                                        set: { status in Task { await model.setStatus(status) } })) {
                        ForEach(ProjectStatus.allCases) { Text($0.rawValue).tag($0) }
                    }
                    .labelsHidden()
                    .fixedSize()
                    .controlSize(.small)
                }
                if let summary = overview.project.summary, !summary.isEmpty {
                    Text(summary).foregroundStyle(.secondary)
                }
                if let focus = overview.project.focus, !focus.isEmpty {
                    Text("Focus: \(focus)").foregroundStyle(.indigo)
                }
            }
            VStack(alignment: .leading, spacing: 4) {
                MemoryHeading("Tracked tickets")
                if overview.items.isEmpty {
                    Text("Nothing tracked yet.").foregroundStyle(.secondary)
                }
                ForEach(overview.items) { item in
                    HStack(alignment: .top, spacing: 8) {
                        MemoryPill(text: item.priority, color: priorityPillColor(item.priority))
                        VStack(alignment: .leading, spacing: 1) {
                            Text(item.label).textSelection(.enabled)
                            if let note = item.note, !note.isEmpty {
                                Text(note).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        Spacer(minLength: 0)
                        Button("Done") { Task { await model.finishItem(item.id) } }
                            .buttonStyle(.link)
                            .font(.caption)
                    }
                }
            }
            if !overview.openTasks.isEmpty {
                VStack(alignment: .leading, spacing: 2) {
                    MemoryHeading("Your open tasks")
                    ForEach(overview.openTasks) { task in
                        HStack(spacing: 8) {
                            Text(task.title)
                            Text(task.detail).font(.caption).foregroundStyle(.tertiary)
                        }
                    }
                }
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
    }
}

import SwiftUI
import YarvisClient

/// The Tasks page, as the web's `TasksPanel`: whose tasks to show, an add
/// form, the open tasks in groups, and the ones recently done.
struct TasksView: View {
    @Bindable var model: TasksModel
    /// Off in an Omni widget, which shows only tasks.
    var showsInProgress = true
    @Environment(AppModel.self) private var app
    @FocusState private var addFieldFocused: Bool

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                HStack {
                    Picker("Whose tasks", selection: $model.filter) {
                        ForEach(TasksModel.OwnerFilter.allCases) { Text($0.title).tag($0) }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .fixedSize()
                    Spacer()
                    if model.refreshing && model.tasks != nil { ProgressView().controlSize(.small) }
                }
                if model.filter != .yarvis { addForm }
                if model.tasks == nil && model.error == nil {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text("Loading tasks…").foregroundStyle(.secondary)
                    }
                } else {
                    groups
                }
                if let error = model.error {
                    Text(error).foregroundStyle(.red).font(.callout)
                }
            }
            .padding(20)
            .frame(maxWidth: 720)
            .frame(maxWidth: .infinity)
        }
        .onAppear { model.appeared() }
    }

    private var addForm: some View {
        HStack(spacing: 8) {
            TextField("Add a task...", text: $model.newTitle)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("New task")
                .focused($addFieldFocused)
                .onSubmit(add)
            Picker("Task scope", selection: $model.newScope) {
                Text("Today").tag(UserTask.Scope.daily)
                Text("This week").tag(UserTask.Scope.weekly)
            }
            .labelsHidden()
            .fixedSize()
            Button("Add", action: add)
                .buttonStyle(.borderedProminent)
        }
        .padding(12)
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 10))
    }

    /// Back to the field afterwards, so the next task can be typed straight
    /// away even after clicking Add.
    private func add() {
        Task {
            await model.add()
            addFieldFocused = true
        }
    }

    @ViewBuilder private var groups: some View {
        let today = taskToday()
        let open = model.tasks ?? []
        if model.filter != .yarvis {
            let groups = TaskGroups(open.filter { $0.owner == .user }, today: today)
            if !groups.overdue.isEmpty {
                TaskGroupView(model: model, title: "Overdue", caption: "Carry over or complete to clear",
                              tasks: groups.overdue, accent: .gray, today: today)
            }
            TaskGroupView(model: model, title: "Today", caption: nil, tasks: groups.today, accent: .indigo,
                          today: today)
            if !groups.upcoming.isEmpty {
                TaskGroupView(model: model, title: "Upcoming", caption: "Due on a later day",
                              tasks: groups.upcoming, accent: .indigo, today: today)
            }
            TaskGroupView(model: model, title: "This week", caption: "No fixed day", tasks: groups.weekly,
                          accent: .purple, today: today)
            if !groups.fromAgents.isEmpty {
                TaskGroupView(model: model, title: "From coding agents",
                              caption: "Work a coding session left for you or a later session",
                              tasks: groups.fromAgents, accent: .gray, today: today)
            }
            if showsInProgress, let attention = app.attention {
                InProgressSection(model: attention.wip) { attention.open($0) }
            }
        }
        if model.filter != .mine {
            TaskGroupView(model: model, title: "Yarvis's tasks", caption: "What the assistant has taken on itself",
                          tasks: open.filter { $0.owner == .yarvis }, accent: .green, today: today)
        }
        if !model.done.isEmpty {
            TaskGroupView(model: model, title: "Done",
                          caption: "Recently finished. Click the check to reopen one.",
                          tasks: model.done, accent: .gray, today: today, showOwner: model.filter == .all)
        }
    }
}

/// The attention bar's In progress list without the tasks, which have groups
/// of their own on this page. Hidden while it has nothing to say.
private struct InProgressSection: View {
    let model: WipModel
    let open: (WipItem) -> Void

    var body: some View {
        let items = wipWithoutTasks(model.overview.items)
        let hidden = items.isEmpty && model.overview.unavailable.isEmpty && model.error == nil
        VStack(alignment: .leading, spacing: 0) {
            if !hidden {
                TaskCardHeader(title: "In progress", caption: "Pull requests, tickets and workspaces you have open",
                               count: items.count, accent: .gray)
                Divider()
                VStack(alignment: .leading, spacing: 8) { WipList(model: model, items: items, open: open) }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 10)
            }
        }
        .modifier(TaskCard(shown: !hidden))
        .task { await model.follow() }
    }
}

private struct TaskCard: ViewModifier {
    var shown = true

    func body(content: Content) -> some View {
        content
            .background(.quaternary.opacity(shown ? 0.5 : 0), in: RoundedRectangle(cornerRadius: 12))
            .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.quaternary).opacity(shown ? 1 : 0))
    }
}

private struct TaskCardHeader: View {
    let title: String
    let caption: String?
    let count: Int
    let accent: Color

    var body: some View {
        HStack(spacing: 10) {
            RoundedRectangle(cornerRadius: 2).fill(accent).frame(width: 4, height: 20)
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(.headline)
                if let caption { Text(caption).font(.caption).foregroundStyle(.secondary) }
            }
            Spacer()
            Text("\(count)")
                .font(.caption)
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
                .background(.quaternary, in: Capsule())
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
    }
}

private struct TaskGroupView: View {
    let model: TasksModel
    let title: String
    let caption: String?
    let tasks: [UserTask]
    let accent: Color
    let today: String
    var showOwner = false
    @State private var pendingDelete: UserTask?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            TaskCardHeader(title: title, caption: caption, count: tasks.count, accent: accent)
            Divider()
            if tasks.isEmpty {
                Text("Nothing here yet.")
                    .foregroundStyle(.tertiary)
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
            } else {
                VStack(spacing: 0) {
                    ForEach(tasks) { task in
                        TaskRowView(model: model, task: task, today: today, showOwner: showOwner) {
                            requestDelete(task)
                        }
                        if task.id != tasks.last?.id { Divider().padding(.horizontal, 8) }
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
            }
        }
        .modifier(TaskCard())
        .confirmDeletion(of: $pendingDelete, title: "Delete this task?", preview: \.title) { task in
            Task { await model.delete(task) }
        }
    }

    /// Asks first for one of Yarvis's tasks, since the user may not know what
    /// it's for. The user's own are deleted at once.
    private func requestDelete(_ task: UserTask) {
        if task.owner == .yarvis {
            pendingDelete = task
        } else {
            Task { await model.delete(task) }
        }
    }
}

private struct TaskRowView: View {
    let model: TasksModel
    let task: UserTask
    let today: String
    var showOwner = false
    let onDelete: () -> Void
    @State private var hovering = false
    /// The focused row action, so keyboard focus shows the actions hover does.
    @FocusState private var focusedAction: String?

    private var isDone: Bool { task.status == .done }
    /// The assistant's own tasks aren't work to open a workspace for.
    private var canWorkOn: Bool { !isDone && task.owner == .user }

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Button { toggleDone() } label: {
                Image(systemName: isDone ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(isDone ? AnyShapeStyle(.green) : AnyShapeStyle(.secondary))
                    .imageScale(.large)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(toggleLabel)
            .help(toggleLabel)
            VStack(alignment: .leading, spacing: 2) {
                Text(task.title)
                    .strikethrough(isDone)
                    .foregroundStyle(isDone ? .secondary : .primary)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .help(task.title)
                details
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if showOwner { chip(task.owner == .yarvis ? "Yarvis" : "Mine", .secondary) }
            if let stage = task.stage { chip(stage.label, stageColor(stage)) }
            if let target = task.targetDate { dateChip(target) }
            if canWorkOn {
                rowAction("folder.badge.plus", label: "Create workspace for this task", help: "Create workspace") {
                    model.createWorkspace(for: task, startWork: false)
                }
                rowAction("play.fill", label: "Start work on this task", help: "Start work") {
                    model.createWorkspace(for: task, startWork: true)
                }
            }
            rowAction("xmark", label: "Delete task", action: onDelete)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .background(hovering ? Color.secondary.opacity(0.08) : .clear, in: RoundedRectangle(cornerRadius: 6))
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .contextMenu {
            Button(toggleLabel) { toggleDone() }
            if canWorkOn {
                Button("Create workspace") { model.createWorkspace(for: task, startWork: false) }
                Button("Start work") { model.createWorkspace(for: task, startWork: true) }
            }
            Divider()
            Button("Delete task", role: .destructive, action: onDelete)
        }
    }

    private var toggleLabel: String { isDone ? "Reopen task" : "Mark complete" }

    private func toggleDone() {
        Task { if isDone { await model.reopen(task) } else { await model.complete(task) } }
    }

    /// The line under a title, and the last few notes of its progress log.
    @ViewBuilder private var details: some View {
        // The user knows what their own notes say; someone else's need reading.
        let notes = task.reporter == .user ? nil : task.notes
        let line = [task.priority, task.dueAt.map { "due \(memoryDate($0))" }, task.reporterLabel, notes]
            .compactMap { $0 }
            .joined(separator: " · ")
        if !line.isEmpty {
            Text(line)
                .font(.caption)
                .foregroundStyle(task.priority == "urgent" && !isDone ? .red : .secondary)
                .lineLimit(2)
                .help(line)
        }
        ForEach(Array(task.recentProgress.enumerated()), id: \.offset) { _, note in
            Text("\(memoryDate(note.at)) — \(note.text)").font(.caption).foregroundStyle(.secondary)
        }
    }

    private func stageColor(_ stage: UserTask.Stage) -> Color {
        switch stage {
        case .inProgress: return .indigo
        case .blocked: return .orange
        case .wontDo: return .secondary
        }
    }

    private func chip(_ text: String, _ tint: Color) -> some View {
        Text(text)
            .font(.caption)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .foregroundStyle(tint)
            .background(tint.opacity(0.15), in: RoundedRectangle(cornerRadius: 4))
    }

    private func dateChip(_ target: String) -> some View {
        let overdue = !isDone && taskIsOverdue(target, today: today)
        let tint: Color = overdue ? .red : target == today ? .indigo : .secondary
        return chip(describeTaskDate(target, today: today), tint)
    }

    /// Shown on hover, as on the web; kept in the layout so the row doesn't shift.
    private func rowAction(_ symbol: String, label: String, help: String? = nil,
                           action: @escaping () -> Void) -> some View {
        Button(action: action) { Image(systemName: symbol) }
            .buttonStyle(.borderless)
            .foregroundStyle(.secondary)
            .opacity(hovering || focusedAction != nil ? 1 : 0)
            .focused($focusedAction, equals: label)
            .accessibilityLabel(label)
            .help(help ?? label)
    }
}

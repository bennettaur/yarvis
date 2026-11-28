import SwiftUI
import YarvisClient

/// The Tasks page, as the web's `TasksPanel`: an add form over the Overdue,
/// Today, Upcoming and This week lists.
struct TasksView: View {
    @Bindable var model: TasksModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                HStack {
                    Spacer()
                    if model.refreshing && model.tasks != nil { ProgressView().controlSize(.small) }
                }
                addForm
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
                .onSubmit { Task { await model.add() } }
            Picker("Task scope", selection: $model.newScope) {
                Text("Today").tag(UserTask.Scope.daily)
                Text("This week").tag(UserTask.Scope.weekly)
            }
            .labelsHidden()
            .fixedSize()
            Button("Add") { Task { await model.add() } }
                .buttonStyle(.borderedProminent)
        }
        .padding(12)
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 10))
    }

    @ViewBuilder private var groups: some View {
        let groups = model.groups
        let today = taskToday()
        if !groups.overdue.isEmpty {
            TaskGroupView(model: model, title: "Overdue", caption: "Carry over or complete to clear",
                          tasks: groups.overdue, accent: .gray, today: today)
        }
        TaskGroupView(model: model, title: "Today", caption: nil, tasks: groups.today, accent: .indigo, today: today)
        if !groups.upcoming.isEmpty {
            TaskGroupView(model: model, title: "Upcoming", caption: "Due on a later day",
                          tasks: groups.upcoming, accent: .indigo, today: today)
        }
        TaskGroupView(model: model, title: "This week", caption: "No fixed day", tasks: groups.weekly,
                      accent: .purple, today: today)
    }
}

private struct TaskGroupView: View {
    let model: TasksModel
    let title: String
    let caption: String?
    let tasks: [UserTask]
    let accent: Color
    let today: String

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                RoundedRectangle(cornerRadius: 2).fill(accent).frame(width: 4, height: 20)
                VStack(alignment: .leading, spacing: 1) {
                    Text(title).font(.headline)
                    if let caption { Text(caption).font(.caption).foregroundStyle(.secondary) }
                }
                Spacer()
                Text("\(tasks.count)")
                    .font(.caption)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(.quaternary, in: Capsule())
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            Divider()
            if tasks.isEmpty {
                Text("Nothing here yet.")
                    .foregroundStyle(.tertiary)
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
            } else {
                VStack(spacing: 0) {
                    ForEach(tasks) { task in
                        TaskRowView(model: model, task: task, today: today)
                        if task.id != tasks.last?.id { Divider().padding(.horizontal, 8) }
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
            }
        }
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 12))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.quaternary))
    }
}

private struct TaskRowView: View {
    let model: TasksModel
    let task: UserTask
    let today: String
    @State private var hovering = false

    private var done: Bool { task.status == .done }

    var body: some View {
        HStack(spacing: 10) {
            Button { Task { await model.complete(task) } } label: {
                Image(systemName: done ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(done ? .green : .secondary)
                    .imageScale(.large)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(done ? "Completed" : "Mark complete")
            Text(task.title)
                .lineLimit(1)
                .truncationMode(.tail)
                .strikethrough(done)
                .foregroundStyle(done ? .secondary : .primary)
                .help(task.title)
                .frame(maxWidth: .infinity, alignment: .leading)
            if let target = task.targetDate { dateChip(target) }
            if task.status == .open {
                rowAction("folder.badge.plus", label: "Create workspace for this task", help: "Create workspace") {
                    model.createWorkspace(for: task, startWork: false)
                }
                rowAction("play.fill", label: "Start work on this task", help: "Start work") {
                    model.createWorkspace(for: task, startWork: true)
                }
            }
            rowAction("xmark", label: "Delete task", help: nil) {
                Task { await model.delete(task) }
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .background(hovering ? Color.secondary.opacity(0.08) : .clear, in: RoundedRectangle(cornerRadius: 6))
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
    }

    private func dateChip(_ target: String) -> some View {
        let overdue = task.status == .open && taskIsOverdue(target, today: today)
        let tint: Color = overdue ? .red : target == today ? .indigo : .secondary
        return Text(describeTaskDate(target, today: today))
            .font(.caption)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .foregroundStyle(tint)
            .background(tint.opacity(0.15), in: RoundedRectangle(cornerRadius: 4))
    }

    /// Shown on hover, as on the web; kept in the layout so the row doesn't shift.
    private func rowAction(_ symbol: String, label: String, help: String?,
                           action: @escaping () -> Void) -> some View {
        Button(action: action) { Image(systemName: symbol) }
            .buttonStyle(.borderless)
            .foregroundStyle(.secondary)
            .opacity(hovering ? 1 : 0)
            .accessibilityLabel(label)
            .help(help ?? label)
    }
}

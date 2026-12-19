import SwiftUI
import YarvisClient

/// The Jobs page, as the web's `ScheduledJobsPanel`: the job list on the
/// left, and the open job's editor and run history on the right.
struct JobsView: View {
    @Bindable var model: JobsModel

    var body: some View {
        HStack(alignment: .top, spacing: 0) {
            jobList
                .frame(width: 300)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if model.draft != nil {
                        GroupBox { JobEditor(model: model).padding(8) }
                    } else {
                        Text("Pick a job to see its runs, or create one.").foregroundStyle(.secondary)
                    }
                    if model.selectedId != nil {
                        GroupBox { runHistory.padding(8) }
                    }
                }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .task { await model.appeared() }
        .confirmationDialog("Discard unsaved changes?", isPresented: Binding(
            get: { model.pendingSwitch != nil },
            set: { if !$0 { model.pendingSwitch = nil } }
        )) {
            Button("Discard changes", role: .destructive) { model.confirmSwitch() }
            Button("Keep editing", role: .cancel) { model.pendingSwitch = nil }
        } message: {
            Text("Your edits to this job haven't been saved.")
        }
        .confirmationDialog(
            "Delete “\(model.pendingDelete?.job.name ?? "")”?",
            isPresented: Binding(get: { model.pendingDelete != nil }, set: { if !$0 { model.pendingDelete = nil } }),
            presenting: model.pendingDelete
        ) { status in
            Button("Delete", role: .destructive) { Task { await model.deleteJob(status) } }
            Button("Cancel", role: .cancel) { model.pendingDelete = nil }
        } message: { _ in
            Text("This can't be undone.")
        }
    }

    private var jobList: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("JOBS").font(.caption.weight(.medium)).foregroundStyle(.secondary)
                if model.loading && model.loaded { ProgressView().controlSize(.mini) }
                Spacer()
                Button("New job") { model.requestNew() }
            }
            TextField("Search jobs", text: $model.searchText)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Search jobs")
            if let error = model.listError {
                Text(error).foregroundStyle(.red).font(.callout)
            }
            if model.jobs.isEmpty && model.loaded {
                Text("No scheduled jobs yet. A job is a prompt, a schedule, and the agent that runs it.")
                    .foregroundStyle(.secondary).font(.callout)
            } else if model.visibleJobs.isEmpty && !model.jobs.isEmpty {
                Text("No jobs match your search.").foregroundStyle(.secondary).font(.callout)
            }
            List(model.visibleJobs, selection: Binding(
                get: { model.selectedId },
                set: { id in if let status = model.jobs.first(where: { $0.id == id }) { model.requestSelect(status) } }
            )) { status in
                JobRow(status: status, running: model.isRunning(status)).tag(status.id)
                    .contextMenu {
                        Button("Run now") { Task { await model.runNow(status.id) } }
                            .disabled(!model.canRunNow(status.id))
                        Button("Edit") { model.requestSelect(status) }
                        Divider()
                        Button("Delete…", role: .destructive) { model.pendingDelete = status }
                    }
                    .accessibilityActions {
                        if model.canRunNow(status.id) {
                            Button("Run now") { Task { await model.runNow(status.id) } }
                        }
                        Button("Edit") { model.requestSelect(status) }
                        Button("Delete…", role: .destructive) { model.pendingDelete = status }
                    }
            }
            .listStyle(.sidebar)
        }
        .padding(12)
    }

    private var runHistory: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("RUN HISTORY").font(.caption.weight(.medium)).foregroundStyle(.secondary)
                if model.runsLoading && !model.runs.isEmpty { ProgressView().controlSize(.mini) }
                Spacer()
                if let id = model.selectedId {
                    Button("Run now") { Task { await model.runNow(id) } }
                        .disabled(!model.canRunNow(id))
                        .help(model.canRunNow(id) ? "Run this job now, off its schedule" : "Already running.")
                }
            }
            if let notice = model.runNotice {
                Text(notice).foregroundStyle(.secondary).font(.callout)
            }
            if let error = model.runsError {
                Text(error).foregroundStyle(.red).font(.callout)
            }
            if model.runs.isEmpty {
                Text("This job hasn't run yet.").foregroundStyle(.secondary).font(.callout)
            } else {
                VStack(spacing: 0) {
                    ForEach(model.runs) { run in
                        JobRunRow(run: run)
                        if run.id != model.runs.last?.id { Divider() }
                    }
                }
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(.separator))
            }
        }
    }
}

private struct JobRow: View {
    let status: ScheduledJobStatus
    /// Running on its schedule, or a Run now from here still waiting.
    let running: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Text(status.job.name).lineLimit(1).help(status.job.name)
                if running {
                    Text("running").font(.caption).foregroundStyle(.orange)
                } else if let last = status.lastRun {
                    Text(last.status).font(.caption)
                        .foregroundStyle(last.status == "error" ? .red : .green)
                        .help("Result of the most recent run.")
                }
            }
            HStack(spacing: 6) {
                Text(status.job.target.kind.title)
                Text("·")
                Text(describeNextRun(status)).lineLimit(1)
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .padding(.vertical, 2)
    }
}

/// A run's output is the reason the history is kept, so the row opens in place.
private struct JobRunRow: View {
    let run: ScheduledJobRun
    @State private var open = false

    private var statusColor: Color {
        switch run.status {
        case "ok": return .green
        case "error": return .red
        default: return .orange
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button { open.toggle() } label: {
                HStack(spacing: 12) {
                    Text(run.status).fontWeight(.medium).foregroundStyle(statusColor)
                        .frame(width: 50, alignment: .leading)
                    if let started = parseISODate(run.startedAt) {
                        Text(started, format: .dateTime)
                    }
                    Text(run.trigger).font(.caption).foregroundStyle(.tertiary)
                    Spacer()
                    Text(describeRunDuration(run)).font(.caption).foregroundStyle(.tertiary)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if open {
                ScrollView {
                    Text(run.body.isEmpty ? "No output." : run.body)
                        .font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(10)
                }
                .frame(maxHeight: 380)
                .background(.background.secondary)
            }
        }
    }
}

/// The form for one job, as the web's `JobEditor`. The Agent choice swaps
/// which fields follow: a specialist for Yarvis, a directory for Claude Code.
private struct JobEditor: View {
    @Bindable var model: JobsModel

    private static let cronHint = "Five fields — minute, hour, day of month, month, day of week — in this machine's "
        + "local time; for example 0 9 * * 1-5 is 09:00 on weekdays."

    /// Not `Binding($model.draft)`: that force-unwraps, and a field can still
    /// write through it in the update after Cancel or Delete clears the draft.
    private var draft: Binding<ScheduledJobInput> {
        Binding(
            get: { model.draft ?? ScheduledJobInput() },
            set: { if model.draft != nil { model.draft = $0 } }
        )
    }

    var body: some View {
        if model.draft != nil {
            VStack(alignment: .leading, spacing: 14) {
                if let error = model.editorError {
                    Text(error).foregroundStyle(.red)
                        .padding(8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(.red.opacity(0.1), in: RoundedRectangle(cornerRadius: 6))
                }
                HStack(alignment: .top, spacing: 12) {
                    field("Name") { TextField("", text: draft.name, prompt: Text("Morning sweep")) }
                    field("Schedule (cron)") {
                        TextField("", text: draft.cron, prompt: Text("0 9 * * 1-5")).help(Self.cronHint)
                    }
                }
                HStack(spacing: 6) {
                    ForEach(cronPresets, id: \.cron) { preset in
                        Button(preset.label) { draft.wrappedValue.cron = preset.cron }
                            .help(preset.cron)
                            .buttonStyle(.bordered)
                            .buttonBorderShape(.capsule)
                            .controlSize(.small)
                    }
                }
                field("Description") {
                    TextField("", text: optional(draft.description), prompt: Text("What this job is for"))
                }
                field("Prompt") {
                    TextEditor(text: draft.prompt)
                        .font(.system(.body, design: .monospaced))
                        .frame(minHeight: 128)
                        .overlay(alignment: .topLeading) {
                            if draft.wrappedValue.prompt.isEmpty {
                                Text("What the agent should do on every run")
                                    .foregroundStyle(.tertiary).padding(.leading, 5).allowsHitTesting(false)
                            }
                        }
                        .overlay(RoundedRectangle(cornerRadius: 4).stroke(.separator))
                }
                GroupBox {
                    VStack(alignment: .leading, spacing: 12) {
                        field("Agent") {
                            Picker("", selection: Binding(
                                get: { draft.wrappedValue.target.kind },
                                set: { draft.wrappedValue.target = .blank($0) }
                            )) {
                                ForEach(AgentJobTarget.Kind.allCases, id: \.self) { Text($0.title).tag($0) }
                            }
                            .labelsHidden()
                        }
                        targetFields(draft.target)
                    }
                    .padding(6)
                }
                Toggle("Run on this schedule", isOn: draft.enabled)
                HStack {
                    Button(model.saving ? "Saving…" : model.selectedId != nil ? "Save changes" : "Create job") {
                        Task { await model.save() }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(!draft.wrappedValue.canSave || model.saving)
                    Button("Cancel") { model.cancel() }
                    if model.selectedId != nil {
                        Spacer()
                        Button(model.confirmingDelete ? "Delete for good?" : "Delete", role: .destructive) {
                            if model.confirmingDelete {
                                Task { await model.deleteOpenJob() }
                            } else {
                                model.confirmingDelete = true
                            }
                        }
                    }
                }
            }
        }
    }

    @ViewBuilder private func targetFields(_ target: Binding<AgentJobTarget>) -> some View {
        switch target.wrappedValue {
        case .yarvis(let specialist):
            field("Specialist") {
                Picker("", selection: Binding(
                    get: { specialist ?? "" },
                    set: { target.wrappedValue = .yarvis(specialist: $0.isEmpty ? nil : $0) }
                )) {
                    Text("Default agent").tag("")
                    // A saved specialist that is gone or failed to load still
                    // needs a row, or the picker shows nothing selected.
                    if let specialist, !model.specialists.contains(where: { $0.name == specialist }) {
                        Text(specialist).tag(specialist)
                    }
                    ForEach(model.specialists, id: \.name) { Text($0.name).tag($0.name) }
                }
                .labelsHidden()
                if let error = model.specialistsError {
                    Text(error).foregroundStyle(.red).font(.caption)
                }
            }
        case .claudeCode(let cwd, let modelName, let permissionMode):
            VStack(alignment: .leading, spacing: 12) {
                field("Working directory") {
                    TextField("", text: Binding(
                        get: { cwd },
                        set: { target.wrappedValue = .claudeCode(cwd: $0, model: modelName, permissionMode: permissionMode) }
                    ), prompt: Text("/Users/you/dev/project"))
                }
                HStack(alignment: .top, spacing: 12) {
                    field("Model") {
                        TextField("", text: Binding(
                            get: { modelName ?? "" },
                            set: {
                                target.wrappedValue = .claudeCode(cwd: cwd, model: $0.isEmpty ? nil : $0,
                                                                  permissionMode: permissionMode)
                            }
                        ), prompt: Text("default"))
                    }
                    field("Permissions") {
                        Picker("", selection: Binding(
                            get: { permissionMode ?? "" },
                            set: {
                                target.wrappedValue = .claudeCode(cwd: cwd, model: modelName,
                                                                  permissionMode: $0.isEmpty ? nil : $0)
                            }
                        )) {
                            Text("Claude Code's default").tag("")
                            ForEach(claudePermissionModes, id: \.self) { Text($0).tag($0) }
                        }
                        .labelsHidden()
                        .help("What the headless session may do without asking; passed to claude --permission-mode.")
                    }
                }
                Text("The session runs headless with nobody to answer a permission prompt, so it can only do what "
                    + "this mode allows without asking. It starts in this directory as you, and reads the "
                    + "directory's own Claude Code configuration — point it somewhere you trust.")
                    .font(.caption).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                if let permissionMode, unattendedPermissionModes.contains(permissionMode) {
                    Text("This mode asks for nothing at all: on every scheduled run the agent can edit files and run "
                        + "commands in that directory unsupervised, including whatever a file it reads there tells it "
                        + "to.")
                        .font(.caption)
                        .padding(8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(.orange.opacity(0.15), in: RoundedRectangle(cornerRadius: 6))
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }

    private func field(_ label: String, @ViewBuilder _ content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label.uppercased()).font(.caption.weight(.medium)).foregroundStyle(.secondary)
            content().textFieldStyle(.roundedBorder)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// An empty field sends null, as the web editor does.
    private func optional(_ value: Binding<String?>) -> Binding<String> {
        Binding(get: { value.wrappedValue ?? "" }, set: { value.wrappedValue = $0.isEmpty ? nil : $0 })
    }
}

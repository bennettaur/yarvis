import SwiftUI
import YarvisClient

/// The Automations page, as the web's `AutomationsPanel`: everything that runs
/// without the user on the left, and the open one on the right.
struct AutomationsView: View {
    @Bindable var model: AutomationsModel
    @State private var showOff = false

    /// The open job and whether it runs, to see its run end.
    private struct OpenRun: Equatable {
        var id: String?
        var running: Bool
    }

    var body: some View {
        let rows = model.rows
        let openRow = rows.first { $0.id == model.openRowId }
        let paneOpen = model.draft != nil || model.newKind != nil || openRow != nil
        HStack(alignment: .top, spacing: 0) {
            ScrollView {
                list(rows, compact: paneOpen).padding(20).frame(maxWidth: .infinity, alignment: .leading)
            }
            if paneOpen {
                Divider()
                ScrollView {
                    pane(openRow).padding(20).frame(maxWidth: .infinity, alignment: .leading)
                }
                .accessibilityElement(children: .contain)
                .accessibilityLabel("Details")
            }
        }
        .environment(\.workspaceNames, model.workspaceNames)
        // Workspace mentions are links; send them the way the Heads down page does.
        .environment(\.openURL, OpenURLAction { url in
            MainActor.assumeIsolated { model.openLink(url) }
            return .handled
        })
        .task { await model.follow() }
        .task(id: model.anyRunning) { await model.pollWhileRunning() }
        .task(id: rows.map(\.nextAt)) { await model.refreshWhenDue() }
        // The open job's history gains its result when a run on the schedule ends.
        .onChange(of: OpenRun(id: model.selectedId, running: model.openStatus?.running ?? false)) { old, new in
            if let id = new.id, id == old.id, old.running, !new.running { Task { await model.loadRuns(id) } }
        }
        .confirmationDialog("Discard unsaved changes?", isPresented: Binding(
            get: { model.pendingSwitch != nil },
            set: { if !$0 { model.pendingSwitch = nil } }
        )) {
            Button("Discard changes", role: .destructive) { model.confirmSwitch() }
            Button("Keep editing", role: .cancel) { model.pendingSwitch = nil }
        } message: {
            Text("What you typed hasn't been saved.")
        }
        .confirmationDialog(
            "\(model.pendingRemoval?.removal?.label ?? "") “\(model.pendingRemoval?.title ?? "")”?",
            isPresented: Binding(get: { model.pendingRemoval != nil }, set: { if !$0 { model.pendingRemoval = nil } }),
            presenting: model.pendingRemoval
        ) { row in
            if let removal = row.removal {
                Button(removal.label, role: .destructive) { Task { await model.remove(row) } }
                Button(removal.keep, role: .cancel) { model.pendingRemoval = nil }
            }
        } message: { row in
            Text(verbatim: row.removal?.message ?? "")
        }
    }

    // MARK: The list

    @ViewBuilder private func list(_ rows: [Automation], compact: Bool) -> some View {
        let visible = rows.filter { $0.matches(model.searchText) }
        let on = visible.filter(\.on)
        let off = visible.filter { !$0.on }
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("AUTOMATIONS").font(.caption.weight(.medium)).foregroundStyle(.secondary)
                if model.refreshing && !model.firstLoad { ProgressView().controlSize(.mini) }
                Spacer()
                Button("New") { model.requestNew(.job) }
            }
            TextField("Search automations", text: $model.searchText)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Search automations")
            ErrorLine(text: model.listError)
            LoadError(what: "scheduled jobs", list: model.jobs)
            LoadError(what: "routines", list: model.routines)
            LoadError(what: "watches", list: model.streams)
            LoadError(what: "chat tasks", list: model.tasks)
            LoadError(what: "when heads down runs next", list: model.headsDown)
            if let state = model.headsDown.value, state.run == nil, on.contains(where: \.needsPass) {
                HStack(spacing: 4) {
                    Text("Heads down is off, so routines and watches won't run.").foregroundStyle(.orange)
                    Button("Open Heads down") { model.openHeadsDown() }.buttonStyle(.link)
                }
                .font(.callout)
            }
            if model.firstLoad {
                Text("Loading…").foregroundStyle(.secondary)
            } else if rows.isEmpty, !model.anyLoadError, model.jobs.value != nil {
                Text("Nothing is scheduled yet.").foregroundStyle(.secondary)
            }
            if !rows.isEmpty, visible.isEmpty {
                Text("Nothing matches your search.").foregroundStyle(.secondary)
            }
            if !on.isEmpty { box(on, compact: compact) }
            if !off.isEmpty {
                // A search opens the fold, so what it found is in view.
                DisclosureGroup("Off (\(off.count))", isExpanded: Binding(
                    get: { showOff || !model.searchText.isEmpty }, set: { showOff = $0 }
                )) {
                    VStack(alignment: .leading, spacing: 8) {
                        if off.contains(where: \.shipsOff) {
                            Text("Most shipped routines start off because they need setup or reach other people. Open one to read what it needs before you turn it on.")
                                .font(.caption).foregroundStyle(.secondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        box(off, compact: compact)
                    }
                    .padding(.top, 6)
                }
            }
            if let routines = model.routines.value { routineFiles(routines) }
            BuiltInJobsView(client: model.client)
        }
    }

    private func box(_ rows: [Automation], compact: Bool) -> some View {
        VStack(spacing: 0) {
            ForEach(rows) { row in
                AutomationRowView(model: model, row: row, compact: compact)
                if row.id != rows.last?.id { Divider() }
            }
        }
        .overlay(RoundedRectangle(cornerRadius: 6).stroke(.separator))
    }

    @ViewBuilder private func routineFiles(_ routines: HeadsDownRoutines) -> some View {
        ForEach(routines.problems, id: \.path) { problem in
            Text(verbatim: "\(problem.path): \(problem.message)").font(.caption).foregroundStyle(.red).textSelection(.enabled)
        }
        HStack(spacing: 4) {
            (Text("Routines are files in ") + Text(verbatim: routines.userDir).monospaced() + Text("."))
                .foregroundStyle(.secondary).textSelection(.enabled)
            Button("Reload files") { Task { await model.reloadRoutineFiles() } }
                .buttonStyle(.link)
                .disabled(model.reloadingFiles)
        }
        .font(.caption)
    }

    // MARK: The pane

    @ViewBuilder private func pane(_ openRow: Automation?) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            if let kind = model.newKind {
                VStack(alignment: .leading, spacing: 4) {
                    Picker("Kind", selection: Binding(get: { kind }, set: { model.requestNew($0) })) {
                        ForEach(AutomationsModel.NewKind.allCases) { Text($0.label).tag($0) }
                    }
                    .pickerStyle(.radioGroup)
                    .horizontalRadioGroupLayout()
                    .labelsHidden()
                    Text(kind.hint).font(.caption).foregroundStyle(.secondary)
                }
            }
            if model.draft != nil {
                GroupBox { JobEditor(model: model).padding(8) }
            }
            if model.selectedId != nil {
                GroupBox { runHistory.padding(8) }
            }
            if model.newKind == .routine {
                GroupBox { RoutineForm(model: model).padding(8) }
            } else if model.newKind == .watch {
                GroupBox { WatchForm(model: model).padding(8) }
            }
            if let openRow { GroupBox { details(openRow).padding(8) } }
        }
    }

    private func details(_ row: Automation) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top) {
                Text(verbatim: row.title).font(.headline)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Button("Close") { model.close() }.buttonStyle(.link)
            }
            switch row.source {
            case .routine(let routine): RoutineDetail(routine: routine)
            case .watch(let stream): WatchDetail(model: model, row: row, stream: stream).id(row.id)
            case .task(let task): ChatTaskDetail(task: task)
            case .job: EmptyView()
            }
        }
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

/// One source's failure, with a way to try only that one again.
private struct LoadError<Value: Sendable>: View {
    let what: String
    let list: LoadedList<Value>

    var body: some View {
        if let error = list.error {
            HStack(spacing: 4) {
                Text(verbatim: "Couldn't load \(what): \(error)").foregroundStyle(.red)
                Button("Retry") { Task { await list.refresh() } }.buttonStyle(.link)
            }
            .font(.callout)
        }
    }
}

/// One automation on one line: on or off, what it is, how it last went and when it runs next.
private struct AutomationRowView: View {
    @Bindable var model: AutomationsModel
    let row: Automation
    /// Beside an open pane there is room only for the name and the next run.
    let compact: Bool

    private var busy: Bool { model.savingRows.contains(row.id) }

    private var jobId: String? {
        if case .job(let status) = row.source { return status.id }
        return nil
    }

    /// A row the user should read before turning on says what it does.
    private var note: String? {
        guard row.shipsOff, case .routine(let r) = row.source else { return nil }
        return r.description
    }

    private var resultColor: Color {
        switch row.result?.tone {
        case .ok: return .green
        case .error: return .red
        case .running: return .orange
        case .plain, nil: return .secondary
        }
    }

    var body: some View {
        HStack(spacing: 10) {
            Group {
                if case .task = row.source {
                    Color.clear
                } else {
                    Toggle("", isOn: Binding(get: { row.on }, set: { _ in Task { await model.toggle(row) } }))
                        .toggleStyle(.checkbox)
                        .labelsHidden()
                        .disabled(busy)
                        .accessibilityLabel("\(row.title) is on")
                }
            }
            .frame(width: 16, height: 16)
            Button { model.requestOpen(row) } label: { label }
                .buttonStyle(.plain)
            Group {
                if let removal = row.removal {
                    Button { model.pendingRemoval = row } label: { Image(systemName: "xmark").font(.caption) }
                        .buttonStyle(.plain)
                        .foregroundStyle(.secondary)
                        .disabled(busy)
                        .help(removal.label)
                        .accessibilityLabel("\(removal.label) \(row.title)")
                } else {
                    Color.clear
                }
            }
            .frame(width: 16, height: 16)
        }
        .padding(.horizontal, 10)
        .background(model.isOpen(row) ? Color.accentColor.opacity(0.12) : .clear)
        .contextMenu { if let jobId { jobActions(jobId) } }
        .accessibilityActions { if let jobId { jobActions(jobId) } }
    }

    private var label: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 1) {
                Text(verbatim: row.title).lineLimit(1).help(Text(verbatim: row.title))
                if let note {
                    Text(verbatim: note).font(.caption).foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if !compact {
                Text(row.label).foregroundStyle(.secondary).frame(width: 110, alignment: .leading)
                Text(verbatim: row.result?.text ?? "").foregroundStyle(resultColor)
                    .lineLimit(1)
                    .help(Text(verbatim: row.result?.text ?? ""))
                    .frame(width: 170, alignment: .leading)
            }
            Text(row.next).lineLimit(1).truncationMode(.tail).help(row.next)
                .frame(width: compact ? 150 : 230, alignment: .trailing)
        }
        .font(.callout)
        .padding(.vertical, 7)
        .contentShape(Rectangle())
    }

    @ViewBuilder private func jobActions(_ id: String) -> some View {
        Button("Run now") { Task { await model.runNow(id) } }.disabled(!model.canRunNow(id))
        Button("Edit") { model.requestOpen(row) }
        Divider()
        Button("Delete…", role: .destructive) { model.pendingRemoval = row }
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
                    Text(run.body.isEmpty ? "No output." : showInvisible(run.body))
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
    @Bindable var model: AutomationsModel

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
                    Button("Cancel") { model.close() }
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

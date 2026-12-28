import SwiftUI
import YarvisClient

// What the Automations page's pane shows for a routine, a watch or a chat
// task, the blank forms for the first two, and the built-in jobs under the list.

/// What a routine does and where it comes from.
struct RoutineDetail: View {
    let routine: HeadsDownRoutine

    var body: some View {
        let r = routine
        VStack(alignment: .leading, spacing: 8) {
            Text(verbatim: showInvisible(r.description)).font(.callout)
            Text(standing).foregroundStyle(.secondary)
            if r.heldBy == "retry" {
                Text("Didn't finish last time; tries again \(relative(r.dueAt) ?? "").").foregroundStyle(.orange)
            }
            if !r.tools.isEmpty {
                (Text("Tools: ").foregroundColor(.secondary) + Text(showInvisible(r.tools.joined(separator: ", "))).monospaced())
                    .textSelection(.enabled)
            }
            if !r.config.isEmpty {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Settings:").foregroundStyle(.secondary)
                    // Sorted, since JSON objects carry no order a decoder keeps.
                    ForEach(r.config.keys.sorted(), id: \.self) { key in
                        (Text(showInvisible(key)).monospaced().foregroundColor(.secondary) + Text(": ")
                            + Text(showInvisible(r.config[key]?.text ?? "")))
                            .padding(.leading, 12)
                            .textSelection(.enabled)
                    }
                }
            }
            VStack(alignment: .leading, spacing: 4) {
                Text("What a pass is told to do:").foregroundStyle(.secondary)
                Text(showInvisible(r.body))
                    .textSelection(.enabled)
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 6))
            }
            if let path = r.path {
                Text(verbatim: path).monospaced().foregroundStyle(.secondary).textSelection(.enabled)
            } else {
                Text("Shipped with Yarvis. To change what it does, save a routine with the same name in your "
                     + "routines folder; it replaces this one.")
                    .foregroundStyle(.secondary)
            }
        }
        .font(.caption)
        .fixedSize(horizontal: false, vertical: true)
    }

    private var standing: String {
        var parts = [describeCadence(routine)]
        if let done = relative(routine.lastDoneAt) {
            parts.append("done \(done)")
        } else if routine.enabled {
            parts.append("not done in the last 30 days")
        }
        if !routine.enabled { parts.append(routineOffReason(routine)) }
        return parts.joined(separator: ", ")
    }

    private func relative(_ iso: String?) -> String? {
        iso.flatMap(parseISODate)?.formatted(.relative(presentation: .named))
    }
}

/// What a watch looks for, what the last check saw, and a place to tell it more.
struct WatchDetail: View {
    let model: AutomationsModel
    let row: Automation
    let stream: WorkStream
    @Environment(\.workspaceNames) private var names

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(headsDownMentions(showInvisible(stream.watchCondition ?? ""), names: names))
                .font(.callout).textSelection(.enabled)
            Text(pace).foregroundStyle(.secondary)
            if let finding = stream.waitingOn {
                (Text("Last check: ").foregroundColor(.secondary) + Text(headsDownMentions(showInvisible(finding), names: names)))
                    .textSelection(.enabled)
            }
            HeadsDownStreamLinks(links: stream.links, openWorkspace: model.openWorkspace)
            HeadsDownStreamComments(stream: stream, comments: stream.comments ?? [], armed: true,
                                    onDraft: { model.formTouched = $0 }) { action in
                try await action(model.client)
                await model.streams.refresh()
            }
            Button("Done") { Task { await model.finishWatch(row, stream) } }
                .disabled(model.savingRows.contains(row.id))
                .accessibilityLabel("Mark \(row.title) done")
        }
        .font(.caption)
    }

    private var pace: String {
        [stream.watchEveryMinutes.map(routineCadence), stream.expiresAt.map { "until \(headsDownDateTime($0))" }]
            .compactMap(\.self).joined(separator: " ")
    }
}

/// What the assistant told itself to do. A model wrote it, so it is never rendered as markdown.
struct ChatTaskDetail: View {
    let task: ScheduledTask

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Scheduled by the assistant on \(headsDownDateTime(task.createdAt)), to run "
                 + (task.wakesPass ? "in a heads-down pass." : "in the chat it came from."))
                .foregroundStyle(.secondary)
            Text(verbatim: showInvisible(task.prompt))
                .textSelection(.enabled)
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 6))
        }
        .font(.caption)
    }
}

/// A condition to be told about once, saved the way Omni Chat saves one.
struct WatchForm: View {
    let model: AutomationsModel
    @State private var title = ""
    @State private var condition = ""
    @State private var busy = false
    @State private var error: String?

    private func trimmed(_ s: String) -> String { s.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 4) {
                Text("Name").font(.caption).foregroundStyle(.secondary)
                TextField("Release 2.4 is out", text: $title).textFieldStyle(.roundedBorder).accessibilityLabel("Name")
            }
            VStack(alignment: .leading, spacing: 4) {
                Text("Tell me when").font(.caption).foregroundStyle(.secondary)
                TextField("acme/web has a published release tagged v2.4.0", text: $condition, axis: .vertical)
                    .lineLimit(3...8)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityLabel("Tell me when")
            }
            Text("Heads down checks it every hour for 7 days. For another pace, ask the assistant in a chat.")
                .font(.caption).foregroundStyle(.secondary)
            HStack(spacing: 12) {
                Button("Start watching", action: save)
                    .buttonStyle(.borderedProminent)
                    .disabled(busy || trimmed(title).isEmpty || trimmed(condition).isEmpty)
                Button("Cancel", action: model.close).buttonStyle(.link)
                if let error { Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled) }
            }
        }
        .onChange(of: [title, condition]) { model.formTouched = true }
        .onDisappear { model.formTouched = false }
    }

    private func save() {
        busy = true
        error = nil
        let (title, condition) = (trimmed(title), trimmed(condition))
        Task {
            defer { busy = false }
            do {
                try await model.createWatch(title: title, condition: condition)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

/// The jobs Yarvis ships as code, folded, since they need the user only when one fails.
struct BuiltInJobsView: View {
    let client: YarvisClient
    @State private var jobs: LoadedList<[JobStatus]>
    @State private var dueRefresh = DueRefresh()
    @State private var open = false
    @State private var busy: String?
    @State private var outcome: String?

    init(client: YarvisClient) {
        self.client = client
        _jobs = State(initialValue: LoadedList { try await client.jobs() })
    }

    private var times: [Date] {
        (jobs.value ?? []).filter { !$0.runsEveryMinute }.compactMap { $0.nextRunAt.flatMap(parseISODate) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let list = jobs.value {
                if !list.isEmpty { fold(list) }
            } else if let error = jobs.error {
                Text(verbatim: "Couldn't load built-in jobs: \(error)").font(.callout).foregroundStyle(.red)
            }
        }
        .task { await jobs.refresh() }
        .task(id: times) {
            await dueRefresh.run(times: { times }, refresh: { Task { await jobs.refresh() } })
        }
    }

    private func fold(_ list: [JobStatus]) -> some View {
        let failed = list.filter { $0.lastStatus == "error" }.count
        return DisclosureGroup(isExpanded: $open) {
            VStack(alignment: .leading, spacing: 8) {
                if let outcome { Text(verbatim: outcome).foregroundStyle(.secondary).textSelection(.enabled) }
                ForEach(list) { job in
                    row(job)
                    if job.id != list.last?.id { Divider() }
                }
            }
            .padding(.top, 6)
        } label: {
            Text("Built-in jobs (\(list.count))").foregroundColor(.secondary)
                + Text(failed > 0 ? ", \(failed) failed" : "").foregroundColor(.red)
        }
        .font(.caption)
    }

    private func row(_ job: JobStatus) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                Text(job.name).font(.callout.monospaced()).lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Text(job.scheduleLine()).foregroundStyle(.secondary)
                Text(job.lastRunLine { $0.formatted(.relative(presentation: .named)) })
                    .foregroundStyle(job.lastStatus == "error" ? .red : .secondary)
                    .lineLimit(1)
                Button(busy == job.name ? "Running…" : "Run now") { Task { await run(job.name) } }
                    .controlSize(.small)
                    .disabled(busy == job.name || job.running)
                    .accessibilityLabel("Run \(job.name) now")
            }
            Text(job.description).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            if let error = job.lastError { Text(verbatim: error).foregroundStyle(.red).textSelection(.enabled) }
        }
    }

    private func run(_ name: String) async {
        busy = name
        outcome = nil
        defer { busy = nil }
        do {
            outcome = try await client.runJob(name).outcome(job: name)
            await jobs.refresh()
        } catch {
            outcome = error.localizedDescription
        }
    }
}

/// A new routine, written to the user's routines folder.
struct RoutineForm: View {
    let model: AutomationsModel
    @State private var name = ""
    @State private var description = ""
    @State private var once = false
    @State private var every = "1d"
    @State private var workingHours = false
    @State private var nightShift = "run"
    @State private var tools = ""
    @State private var instructions = ""
    @State private var busy = false
    @State private var error: String?

    private func blank(_ s: String) -> Bool { s.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top, spacing: 12) {
                VStack(alignment: .leading, spacing: 4) {
                    Text("Name").font(.caption).foregroundStyle(.secondary)
                    TextField("check-release", text: $name)
                        .textFieldStyle(.roundedBorder)
                        .font(.body.monospaced())
                        .accessibilityLabel("Routine name")
                        .onChange(of: name) { _, value in
                            if value != value.lowercased() { name = value.lowercased() }
                        }
                }
                .frame(width: 220)
                VStack(alignment: .leading, spacing: 4) {
                    Text("Description").font(.caption).foregroundStyle(.secondary)
                    TextField("One line, shown in this list", text: $description)
                        .textFieldStyle(.roundedBorder)
                        .accessibilityLabel("Routine description")
                }
            }
            HStack(spacing: 16) {
                Picker("Schedule", selection: $once) {
                    Text("Repeats every").tag(false)
                    Text("Once, on the next pass with room").tag(true)
                }
                .pickerStyle(.radioGroup)
                .horizontalRadioGroupLayout()
                .labelsHidden()
                TextField("1d", text: $every)
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 70)
                    .disabled(once)
                    .accessibilityLabel("Repeats every")
                    .help("Such as 30m, 3h or 1d. 15m to 30d.")
                Toggle("Working hours only", isOn: $workingHours).toggleStyle(.checkbox)
                Picker("Night shift", selection: $nightShift) {
                    Text("runs as usual").tag("run")
                    Text("runs less often").tag("slow")
                    Text("skipped").tag("skip")
                }
                .fixedSize()
            }
            VStack(alignment: .leading, spacing: 4) {
                Text("Tools it uses (optional, comma-separated names from the Tool manager)")
                    .font(.caption).foregroundStyle(.secondary)
                TextField("slack_read_channel, list_events", text: $tools)
                    .textFieldStyle(.roundedBorder)
                    .font(.body.monospaced())
                    .accessibilityLabel("Routine tools")
            }
            VStack(alignment: .leading, spacing: 4) {
                Text("What a pass should do, in your own words").font(.caption).foregroundStyle(.secondary)
                TextEditor(text: $instructions)
                    .font(.body)
                    .frame(height: 110)
                    .overlay(alignment: .topLeading) {
                        if instructions.isEmpty {
                            Text("Read the #releases channel since yesterday and leave me a note in the bell listing "
                                 + "what shipped. If nothing shipped, count it as done.")
                                .foregroundStyle(.tertiary).padding(.leading, 5).allowsHitTesting(false)
                        }
                    }
                    .overlay(RoundedRectangle(cornerRadius: 5).strokeBorder(.quaternary))
                    .accessibilityLabel("Routine instructions")
            }
            Text("A pass runs this with nobody watching. Anything that reaches other people still waits for your "
                 + "approval. You can also ask the assistant in a chat to write one for you.")
                .font(.caption).foregroundStyle(.secondary)
            HStack(spacing: 12) {
                Button("Save routine", action: save)
                    .buttonStyle(.borderedProminent)
                    .disabled(busy || blank(name) || blank(description) || blank(instructions))
                Button("Cancel", action: model.close).buttonStyle(.link)
                if let error { Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled) }
            }
        }
        // Any edit counts, as on the web, even one typed back out.
        .onChange(of: draft) { model.formTouched = true }
        .onDisappear { model.formTouched = false }
    }

    private var draft: NewHeadsDownRoutine {
        NewHeadsDownRoutine(
            name: name, description: description, schedule: once ? .once : .every(every),
            workingHours: workingHours, nightShift: nightShift, tools: parseRoutineTools(tools), body: instructions)
    }

    private func save() {
        let routine = draft
        busy = true
        error = nil
        Task {
            defer { busy = false }
            do {
                try await model.createRoutine(routine)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

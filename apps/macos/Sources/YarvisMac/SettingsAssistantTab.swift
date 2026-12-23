import SwiftUI
import YarvisClient

/// Settings → Assistant: the turn budget, the complexity tiers, Yarvis's
/// suggestions, the delegation specialists, the background jobs and keeping the Mac awake.
struct SettingsAssistantTab: View {
    let client: YarvisClient
    @State private var specialistsCreated = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 24) {
            ChatBudgetSection(client: client)
            Divider()
            ComplexityModelSection(client: client)
            Divider()
            ImprovementsSection(client: client) { specialistsCreated += 1 }
            Divider()
            // Rebuilt when a suggested specialist is created, so the list shows it.
            SpecialistSection(client: client).id(specialistsCreated)
            Divider()
            JobsSection(client: client)
            Divider()
            KeepAwakeSection(client: client)
        }
    }
}

private struct ChatBudgetSection: View {
    let client: YarvisClient
    @State private var config: ChatConfig?
    @State private var error: String?
    @State private var saving = false
    @State private var saved = false
    /// The number fields as typed, keyed by label; parsed on Save.
    @State private var drafts: [String: String] = [:]

    private static let steps = ("Tool-calling steps per turn", \ChatConfig.maxSteps)
    private static let resultChars = ("Tool result shown in chat", \ChatConfig.toolResultChars)
    private static let compactAt = ("Summarize the chat past (tokens)", \ChatConfig.compactAtTokens)
    private static let outputCap = "Output tokens per reply"

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            SettingsSectionHeader(title: "Turn budget", blurb: "How far the agent may go answering one message. Applies to Chat, Omni Chat and Telegram, from the next turn onwards.")
            ErrorLine(text: error)
            if let config { form(config) }
        }
        .task {
            do { show(try await client.chatConfig()) } catch { self.error = error.localizedDescription }
        }
    }

    private func show(_ next: ChatConfig) {
        config = next
        var text: [String: String] = [:]
        for (label, key) in [Self.steps, Self.resultChars, Self.compactAt] { text[label] = String(next[keyPath: key]) }
        text[Self.outputCap] = next.maxOutputTokens.map(String.init) ?? ""
        drafts = text
    }

    private func draft(_ label: String) -> Binding<String> {
        Binding(get: { drafts[label] ?? "" }, set: { drafts[label] = $0 })
    }

    private func number(_ field: (String, WritableKeyPath<ChatConfig, Int>), hint: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(field.0)
            SettingsHint(hint)
            TextField(field.0, text: draft(field.0))
                .labelsHidden().textFieldStyle(.roundedBorder).frame(width: 120)
        }
    }

    @ViewBuilder
    private func form(_ config: ChatConfig) -> some View {
        number(Self.steps,
               hint: "A turn that runs out of steps stops without a reply, so leave room for multi-step work.")
        VStack(alignment: .leading, spacing: 4) {
            Toggle(isOn: Binding(get: { config.maxOutputTokens != nil }, set: { on in
                self.config?.maxOutputTokens = on ? ChatConfig.defaultOutputCap : nil
                drafts[Self.outputCap] = on ? String(ChatConfig.defaultOutputCap) : ""
            })) {
                VStack(alignment: .leading, spacing: 1) {
                    Text("Cap the reply length")
                    Text("Off by default: the provider already has its own limit, and a second, lower one only truncates a long answer.")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            if config.maxOutputTokens != nil {
                TextField(Self.outputCap, text: draft(Self.outputCap))
                    .labelsHidden().textFieldStyle(.roundedBorder).frame(width: 120).padding(.leading, 22)
            }
        }
        number(Self.resultChars, hint: "Characters of each tool's result kept in the chat's activity list. The model always sees the whole result; raise this to read it back when debugging a tool.")
        number(Self.compactAt, hint: "Once a chat's history is estimated to pass this, its older messages are replaced by a summary. A model with its own value under Settings → Models uses that instead; keep this under the smallest context window of any model without one.")
        HStack {
            Button(saving ? "Saving…" : "Save") { Task { await save() } }
                .buttonStyle(.borderedProminent).disabled(saving)
            if saved { Text("Saved").font(.caption).foregroundStyle(.secondary) }
        }
    }

    private func save() async {
        guard var next = config else { return }
        saved = false
        do {
            for (label, key) in [Self.steps, Self.resultChars, Self.compactAt] {
                next[keyPath: key] = try SettingsNumber.whole(drafts[label] ?? "", label: label).get()
            }
            if next.maxOutputTokens != nil {
                next.maxOutputTokens = try SettingsNumber.whole(drafts[Self.outputCap] ?? "", label: Self.outputCap).get()
            }
        } catch {
            self.error = error.message
            return
        }
        saving = true
        defer { saving = false }
        do {
            show(try await client.saveChatConfig(next))
            error = nil
            saved = true
        } catch {
            self.error = error.localizedDescription
        }
    }
}

private struct ComplexityModelSection: View {
    let client: YarvisClient
    @State private var config: [String: ModelSelection?] = [:]
    @State private var providers: [ProviderInfo] = []
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SettingsSectionHeader(title: "Complexity tiers", blurb: "The model behind low-, medium- and max-complexity internal work. A specialist opts into a tier with complexity: in its definition instead of naming a model directly.")
            SettingsCard {
                ForEach(ComplexityTiers.all, id: \.tier) { tier in
                    HStack(alignment: .top, spacing: 12) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(tier.tier.capitalized).font(.callout)
                            Text(tier.hint).font(.caption).foregroundStyle(.tertiary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        .frame(width: 150, alignment: .leading)
                        ModelSelectionPicker(label: tier.tier, selection: config[tier.tier] ?? nil,
                                             providers: providers) { picked in
                            Task { await save(tier.tier, picked) }
                        }
                    }
                }
            }
            ErrorLine(text: error)
        }
        .task {
            do {
                async let saved = client.complexityModelConfig()
                async let catalog = client.chatProviders()
                (config, providers) = try await (saved, catalog)
                error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func save(_ tier: String, _ selection: ModelSelection?) async {
        let previous = config[tier] ?? nil
        config[tier] = .some(selection)
        do {
            config = try await client.saveComplexityModel(tier: tier, selection)
            error = nil
        } catch {
            // A selection left on screen next to an error would look saved when it wasn't.
            config[tier] = .some(previous)
            self.error = error.localizedDescription
        }
    }
}

/// What Yarvis suggested would help it, to accept or dismiss. Accepting a specialist saves the file shown here.
private struct ImprovementsSection: View {
    let client: YarvisClient
    let onCreated: () -> Void
    @State private var suggestions: [ImprovementSuggestion]?
    @State private var busy = false
    @State private var error: String?

    private var pending: [ImprovementSuggestion] { (suggestions ?? []).filter { $0.status == "pending" } }
    private var kept: [ImprovementSuggestion] { (suggestions ?? []).filter { $0.status == "accepted" } }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SettingsSectionHeader(title: "Suggestions from Yarvis", blurb: "Things Yarvis noticed would help it work for you, at most one a day. Creating a specialist saves the file shown. Keeping any other idea only keeps it on this list; nothing is built. One you dismiss isn't suggested again.")
            if suggestions != nil && pending.isEmpty {
                Text("No suggestions waiting.").foregroundStyle(.tertiary)
            }
            ForEach(pending) { suggestion in
                row(suggestion)
                Divider()
            }
            if !kept.isEmpty {
                Text("Ideas you kept").font(.caption).foregroundStyle(.secondary)
                ForEach(kept) { suggestion in
                    HStack(alignment: .firstTextBaseline) {
                        Text("\(suggestion.title) — \(suggestion.reason)").font(.callout).foregroundStyle(.secondary)
                        Spacer()
                        Button("Remove") { dismiss(suggestion) }.buttonStyle(.link).font(.caption)
                    }
                }
            }
            ErrorLine(text: error)
        }
        .disabled(busy)
        .task {
            do { suggestions = try await client.improvements() } catch { self.error = error.localizedDescription }
        }
    }

    private func row(_ suggestion: ImprovementSuggestion) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(suggestion.title)
                Text(suggestion.kindLabel).font(.caption).foregroundStyle(.secondary)
                if suggestion.suggestedBy == "heads-down" {
                    Text("from heads-down mode").font(.caption).foregroundStyle(.tertiary)
                }
            }
            Text(suggestion.reason).font(.callout).foregroundStyle(.secondary)
            if suggestion.fromOutsideContent {
                Text("Yarvis had read text other people wrote when it suggested this. Check that it is something you want.")
                    .font(.caption).foregroundStyle(.orange)
            }
            if let file = suggestion.file {
                Text(file.path).font(.system(size: 11, design: .monospaced)).foregroundStyle(.tertiary)
                    .textSelection(.enabled)
                ScrollView {
                    Text(file.content).font(.caption.monospaced()).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(6)
                }
                .frame(maxHeight: 320)
                .background(.background.opacity(0.6), in: RoundedRectangle(cornerRadius: 5))
            }
            HStack {
                Button("Dismiss") { dismiss(suggestion) }
                Spacer()
                Button(suggestion.file == nil ? "Keep idea" : "Create specialist") {
                    answer {
                        try await client.acceptImprovement(suggestion)
                        if suggestion.file != nil { onCreated() }
                    }
                }
                .buttonStyle(.borderedProminent)
            }
            .controlSize(.small)
        }
    }

    private func dismiss(_ suggestion: ImprovementSuggestion) {
        answer { try await client.dismissImprovement(id: suggestion.id) }
    }

    /// Reloads after a failure too: another device may have answered it.
    private func answer(_ action: @escaping () async throws -> Void) {
        busy = true
        error = nil
        Task {
            var failure: String?
            do { try await action() } catch { failure = error.localizedDescription }
            do { suggestions = try await client.improvements() } catch { failure = failure ?? error.localizedDescription }
            error = failure
            busy = false
        }
    }
}

private struct SpecialistSection: View {
    let client: YarvisClient
    @State private var catalog: SpecialistCatalog?
    @State private var expanded: String?
    @State private var status: String?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                SettingsSectionHeader(title: "Delegation specialists")
                Spacer()
                Button("Reload from disk") { Task { await reload() } }.controlSize(.small)
            }
            VStack(alignment: .leading, spacing: 4) {
                SettingsHint("The assistant hands multi-step work to these, each in its own context with only the tools its file lists. Add your own by dropping a markdown file in \(catalog?.userDir ?? "~/.yarvis/agents") — YAML frontmatter for tools, model (or complexity) and maxSteps, and the body as the prompt. A file named after one that ships replaces it. A file with extends: <name> adds its tools and body to a shipped one instead. A file with kind: decision is a decision specialist instead: it has no tools and picks one of a set of options on the decision model.")
                if let dir = catalog?.userDir {
                    Button("copy path") { copyToPasteboard(dir) }.buttonStyle(.link).font(.caption)
                }
            }
            if let problems = catalog?.problems, !problems.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(problems, id: \.path) { Text($0.message).font(.caption).foregroundStyle(.red) }
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.red.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
            }
            ForEach(catalog?.specialists ?? []) { specialist in
                row(specialist)
                Divider()
            }
            if catalog?.specialists.isEmpty == true {
                Text("No specialists loaded.").foregroundStyle(.tertiary)
            }
            if let status { Text(status).font(.callout).foregroundStyle(.secondary) }
            ErrorLine(text: error)
        }
        .task {
            do { catalog = try await client.specialists() } catch { self.error = error.localizedDescription }
        }
    }

    private func tag(_ text: String, _ color: Color = .secondary) -> some View {
        Text(text).font(.system(size: 10)).padding(.horizontal, 4)
            .background(color.opacity(0.2), in: RoundedRectangle(cornerRadius: 3))
    }

    private func row(_ s: Specialist) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(s.name).font(.system(.callout, design: .monospaced))
                tag(s.badge)
                if s.kind == "decision" {
                    tag("decision", .blue)
                    if !s.choices.isEmpty {
                        Text(s.choices.joined(separator: " / ")).font(.caption).foregroundStyle(.tertiary)
                    }
                } else {
                    Text("\(s.tools.count) tool(s)").font(.caption).foregroundStyle(.tertiary)
                    Text(s.modelLine).font(.caption).foregroundStyle(.tertiary)
                    Text("\(s.maxSteps) steps").font(.caption).foregroundStyle(.tertiary)
                }
                if !s.enabled { tag("disabled") }
                if !s.unattended.isEmpty {
                    tag("acts unattended", .orange).help("Acts without asking: \(s.unattended.joined(separator: ", "))")
                }
                Spacer()
                Button(expanded == s.name ? "Hide" : "Show prompt") {
                    expanded = expanded == s.name ? nil : s.name
                }
                .buttonStyle(.link).font(.caption)
            }
            Text(s.description).font(.callout).foregroundStyle(.secondary)
            if !s.unattended.isEmpty {
                Text("Can \(s.unattended.joined(separator: ", ")) on its own — a delegated run has no way to ask you first.")
                    .font(.caption).foregroundStyle(.orange)
            }
            if expanded == s.name {
                Text(s.path).font(.system(size: 11, design: .monospaced)).foregroundStyle(.tertiary)
                    .textSelection(.enabled)
                if !s.tools.isEmpty {
                    Text(s.tools.joined(separator: ", ")).font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.secondary)
                }
                if !s.addedTools.isEmpty {
                    Text("Your file adds: \(s.addedTools.joined(separator: ", "))").font(.system(size: 11))
                        .foregroundStyle(.secondary)
                }
                ScrollView {
                    Text(s.prompt).font(.caption).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(6)
                }
                .frame(maxHeight: 240)
                .background(.background.opacity(0.6), in: RoundedRectangle(cornerRadius: 5))
            }
        }
    }

    private func reload() async {
        do {
            let next = try await client.reloadSpecialists()
            catalog = next
            status = "Loaded \(next.specialists.count) specialist(s)."
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
    }
}

private struct JobsSection: View {
    let client: YarvisClient
    @State private var jobs: [JobStatus] = []
    @State private var configState: JobConfigResult?
    @State private var configError: String?
    @State private var busy: String?
    @State private var outcome: String?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SettingsSectionHeader(title: "Background jobs", blurb: "These fold the activity log and your Claude Code sessions into memory. Running one by hand does exactly what the schedule would.")
            if let configState { digestConsent(configState) }
            ForEach(jobs) { job in
                row(job)
                Divider()
            }
            if jobs.isEmpty { Text("No jobs registered.").foregroundStyle(.tertiary) }
            if let outcome { Text(outcome).font(.callout).foregroundStyle(.secondary) }
            ErrorLine(text: error)
        }
        .task { await load() }
    }

    /// Asks "may this read my sessions and send them to a provider", the one
    /// place where local files leave the machine, so both the switch and the
    /// folder list are explicit.
    private func digestConsent(_ state: JobConfigResult) -> some View {
        let config = state.config
        let allowed = Set(config.ccDigestProjectDirs)
        return SettingsCard {
            Toggle(isOn: Binding(get: { config.ccDigestEnabled }, set: { on in
                var next = config
                next.ccDigestEnabled = on
                Task { await saveConfig(next) }
            })) {
                VStack(alignment: .leading, spacing: 1) {
                    Text("Summarize my Claude Code sessions each night")
                    Text("Transcripts are read from ~/.claude and sent to your configured LLM provider. They often contain pasted secrets and other people's data, so this is off until you turn it on and choose which projects it may read.")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            if config.ccDigestEnabled {
                Text("PROJECTS IT MAY READ" + (allowed.isEmpty ? " — none chosen, so nothing is digested" : ""))
                    .font(.caption).foregroundStyle(.secondary)
                if state.availableProjectDirs.isEmpty {
                    Text("No Claude Code projects found on this machine.").foregroundStyle(.tertiary)
                } else {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 4) {
                            ForEach(state.availableProjectDirs, id: \.dir) { project in
                                Toggle(isOn: Binding(get: { allowed.contains(project.dir) }, set: { on in
                                    var dirs = allowed
                                    if on { dirs.insert(project.dir) } else { dirs.remove(project.dir) }
                                    var next = config
                                    next.ccDigestProjectDirs = config.ccDigestProjectDirs.filter(dirs.contains)
                                        + (on ? [project.dir] : [])
                                    Task { await saveConfig(next) }
                                })) {
                                    Text(project.path ?? project.dir).font(.system(.caption, design: .monospaced))
                                        .lineLimit(1).truncationMode(.middle)
                                }
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 220)
                }
            }
            ErrorLine(text: configError)
        }
    }

    private func row(_ job: JobStatus) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline) {
                Text(job.name).font(.system(.callout, design: .monospaced))
                Text(job.scheduleLine).font(.caption).foregroundStyle(.tertiary)
                if job.running {
                    Text("running").font(.caption).foregroundStyle(.indigo)
                } else if job.due {
                    Text("due").font(.caption).foregroundStyle(.orange)
                }
                Spacer()
                Button(busy == job.name ? "Running…" : "Run now") { Task { await trigger(job.name) } }
                    .controlSize(.small).disabled(busy == job.name || job.running)
            }
            Text(job.description).font(.callout).foregroundStyle(.secondary)
            if let finished = job.lastFinishedAt {
                (Text("last run \(Self.localTime(finished)) · ")
                    + Text(job.lastStatus ?? "").foregroundColor(Self.statusColor(job.lastStatus)))
                    .font(.caption).foregroundStyle(.tertiary)
            } else {
                Text("never run").font(.caption).foregroundStyle(.tertiary)
            }
            if let lastError = job.lastError { Text(lastError).font(.caption).foregroundStyle(.red) }
        }
    }

    private static func localTime(_ iso: String) -> String {
        let parser = ISO8601DateFormatter()
        parser.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let date = parser.date(from: iso) ?? ISO8601DateFormatter().date(from: iso)
        return date?.formatted(date: .numeric, time: .standard) ?? iso
    }

    private static func statusColor(_ status: String?) -> Color {
        switch status {
        case "ok": return .green
        case "error": return .red
        default: return .secondary
        }
    }

    private func load() async {
        do {
            jobs = try await client.jobs()
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
        do {
            configState = try await client.jobConfig()
            configError = nil
        } catch {
            configError = error.localizedDescription
        }
    }

    private func saveConfig(_ config: JobConfig) async {
        do {
            let saved = try await client.saveJobConfig(config)
            configState?.config = saved
            configError = nil
            // The digest's "due" state depends on the switch, so re-read the list too.
            jobs = try await client.jobs()
        } catch {
            configError = error.localizedDescription
        }
    }

    private func trigger(_ name: String) async {
        busy = name
        outcome = nil
        defer { busy = nil }
        do {
            outcome = try await client.runJob(name).outcome(job: name)
            await load()
        } catch {
            self.error = error.localizedDescription
        }
    }
}

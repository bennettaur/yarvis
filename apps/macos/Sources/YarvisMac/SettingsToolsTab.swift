import SwiftUI
import YarvisClient

/// Settings → Tools & MCP, as the web's `DecisionModelSection`,
/// `McpServerSection`, `McpEndpointSection` and `ToolManagerSection`.
struct SettingsToolsTab: View {
    @State private var model: ToolsTabModel

    init(settings: SettingsModel) {
        _model = State(initialValue: ToolsTabModel(settings: settings))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Text("Tools & MCP").font(.title2.bold())
            DecisionModelCard(model: model)
            McpServersCard(model: model)
            McpEndpointCard(model: model)
            ToolManagerCard(model: model)
        }
        .task { await model.load() }
        .onDisappear { model.stop() }
    }
}

// MARK: Decision model

private struct DecisionModelCard: View {
    @Bindable var model: ToolsTabModel

    var body: some View {
        SettingsCard(title: "Decision model",
                     help: "A model that makes quick judgements for the rest of the app. Whenever it fails or is unsure, the app does what it would without it. Tag a model with `decision` in the model catalogue to offer it here.") {
            let selection = model.decision.model
            HStack {
                Picker("", selection: Binding(get: { selection?.provider ?? "" },
                                              set: { p in Task { await model.pickDecisionProvider(p) } })) {
                    Text("None").tag("")
                    if model.decisionStale, let selection, !model.decisionProviders.contains(where: { $0.id == selection.provider }) {
                        Text("\(selection.provider) (unavailable)").tag(selection.provider)
                    }
                    ForEach(model.decisionProviders) { p in
                        Text(p.label + (p.available ? "" : " (no key)")).tag(p.id).disabled(!p.available)
                    }
                }
                .labelsHidden()
                .accessibilityLabel("Decision model provider")
                Picker("", selection: Binding(get: { selection?.model ?? "" },
                                              set: { m in Task { await model.pickDecisionModel(m) } })) {
                    if model.decisionStale, let selection { Text(selection.model).tag(selection.model) }
                    ForEach(model.decisionModels(selection?.provider ?? ""), id: \.id) { Text($0.id).tag($0.id) }
                }
                .labelsHidden()
                .disabled(selection == nil)
                .accessibilityLabel("Decision model")
            }
            if model.decisionStale {
                Text("This model is no longer tagged decision or its provider has no key, so the features below are off until you pick another.")
                    .font(.caption).foregroundStyle(.orange)
            }
            modeSetting("Auto mode for tool approvals",
                        "Before a chat asks you to approve a tool call, the decision model checks whether it matches what you asked for and is neither risky nor destructive. When it is on and sure, an MCP tool call runs without asking. Otherwise you are asked, and the prompt shows its verdict. Built-in tools and spoken turns always ask. On trial, everything asks. Each review sends your message, recent conversation and tool results to the decision model, including spoken turns, meetings and pages from the Chrome side panel. Pick one you trust with them; a local model keeps them on this machine.",
                        model.decision.autoApproveTools) { .autoApproveTools($0) }
            modeSetting("Auto mode for heads-down mode",
                        "When it is on and heads-down mode wants to call an MCP tool you haven't allowed, it can go ahead without asking if you approved this exact call before, or your last three answers for that tool on the Heads down page were approvals, and the decision model says the call fits what you asked for and isn't risky or destructive. Built-in actions always ask. Calls approved this way are listed on the Heads down page and never count as your approval next time. On trial, everything asks. Either way, each approval shows the model's verdict, so every call that asks is sent to it.",
                        model.decision.autoApproveHeadsDown) { .autoApproveHeadsDown($0) }
            feature("Pick a model tier for specialists",
                    "When a specialist names no model or complexity tier of its own, the decision model reads the task it was given and picks the low, medium or max tier. Otherwise it runs on the default chat model, and so does a specialist that acts unattended. The task text is sent to the decision model.",
                    model.decision.routeComplexity) { .routeComplexity($0) }
            feature("Pick specialists for delegated work",
                    "The assistant can ask which specialist fits a task, and the decision model picks one from their descriptions. The assistant then names it to run it, so an approval prompt always shows which one. If none clearly fits, the assistant picks for itself. A specialist that acts unattended is never picked; it runs only when named. The task text is sent to the decision model.",
                    model.decision.pickSpecialists) { .pickSpecialists($0) }
            feature("Check web pages the assistant reads",
                    "When the assistant fetches a web page, the decision model says whether it looks like a prompt injection or a malicious page. A flagged page is still read, with a warning to you and the assistant. This only adds to the built-in checks, and a page it finds nothing in can still be unsafe. The page's text, title and site name are sent to the decision model, in several calls for a long page, which can take up to 8 seconds.",
                    model.decision.checkWebPages) { .checkWebPages($0) }
            modeSetting("Keep unimportant notifications quiet",
                        "The decision model judges finished work and what the assistant reports back, such as a scheduled task's result, and one that can wait comes in without a notification. It still shows in the attention bar. Everything else always notifies, questions and approvals included. While it decides, a notification can arrive up to 8 seconds late. The item's title and text are sent to the decision model.",
                        model.decision.triageAttention) { .triageAttention($0) }
            modeSetting("Save facts and replace outdated memories",
                        "After each message you type in chat, the decision model checks whether it holds a fact worth keeping. If it does, and the assistant didn't change its memory on that turn, your chat model writes the fact down and it is saved. When the assistant remembers a fact in chat, the decision model also checks whether it replaces a similar stored one. The old one is kept, marked as replaced. Your messages and similar memories are sent to the decision model.",
                        model.decision.decideMemory) { .decideMemory($0) }
            modeSetting("Review triage",
                        "After a report's malicious intent check finishes, the decision model says whether each tripwire it was given looks harmless. The report doesn't change. Up to 20 tripwires a check are sent to the decision model, each with the code around it, but not the pull request's description. The answers and the code sent are kept in the database for about 30 days. This can only be tried for now.",
                        model.decision.reviewTriage, modes: DecisionMode.trialOnly) { .reviewTriage($0) }
            Text("Trial shows what the decision model would have done, without doing it: on the prompt for an approval, and under past decisions for notifications, memories and review triage.")
                .font(.caption).foregroundStyle(.secondary)
            Button(model.recordsOpen ? "Hide past decisions" : "Show past decisions") { model.recordsOpen.toggle() }
                .buttonStyle(.link)
                .font(.caption)
            if model.recordsOpen { DecisionRecords(model: model) }
            if selection != nil {
                Button(model.playgroundOpen ? "Hide the playground" : "Try a decision") { model.playgroundOpen.toggle() }
                    .buttonStyle(.link)
                    .font(.caption)
                if model.playgroundOpen { DecisionPlayground(model: model) }
                Button(model.evalsOpen ? "Hide the approval test" : "Test its approvals") { model.evalsOpen.toggle() }
                    .buttonStyle(.link)
                    .font(.caption)
                // Results are the model's, so another model starts over.
                if model.evalsOpen { DecisionEvals(model: model).id(model.decision.model) }
            }
            ErrorLine(text: model.decisionError)
        }
    }

    private func feature(_ title: String, _ help: String, _ on: Bool,
                         _ patch: @escaping (Bool) -> DecisionModelPatch) -> some View {
        Toggle(isOn: Binding(get: { on }, set: { v in Task { await model.saveDecision(patch(v)) } })) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                Text(help).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
        }
        .toggleStyle(.checkbox)
        .disabled(model.decision.model == nil)
    }

    /// A use that can be tried before it acts, or only tried.
    private func modeSetting(_ title: String, _ help: String, _ mode: DecisionMode,
                             modes: [DecisionMode] = DecisionMode.allCases,
                             _ patch: @escaping (DecisionMode) -> DecisionModelPatch) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack {
                Text(title)
                Spacer()
                Picker("", selection: Binding(get: { mode }, set: { m in Task { await model.saveDecision(patch(m)) } })) {
                    ForEach(modes, id: \.self) { Text($0.rawValue.capitalized).tag($0) }
                }
                .labelsHidden()
                .fixedSize()
                .accessibilityLabel(title)
            }
            Text(help).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        }
        .disabled(model.decision.model == nil)
    }
}

/// What the decision model answered for the uses with a trial mode, beside
/// what really happened.
private struct DecisionRecords: View {
    @Bindable var model: ToolsTabModel

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            Picker("", selection: $model.recordedDecision) {
                ForEach(RecordedDecision.allCases) { Text($0.label).tag($0) }
            }
            .labelsHidden()
            .accessibilityLabel("Decisions to show")
            if let report = model.decisionReport {
                if report.records.isEmpty {
                    Text("Nothing recorded in the last 30 days. Decisions show here once this is on trial or on.")
                        .font(.caption).foregroundStyle(.secondary)
                } else {
                    tallies(report.tallies)
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 8) {
                            ForEach(report.records) { row($0) }
                        }
                    }
                    .frame(maxHeight: 320)
                }
            }
            ErrorLine(text: model.decisionReportError)
        }
        .task(id: model.recordedDecision) { await model.loadDecisionReport() }
    }

    private func tallies(_ tallies: [DecisionReport.Tally]) -> some View {
        Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 2) {
            GridRow {
                Text("It answered")
                Text("What happened")
                Text("Times")
            }
            .foregroundStyle(.secondary)
            ForEach(tallies, id: \.self) { t in
                GridRow {
                    Text(DecisionReport.choiceLabel(t.choice))
                    Text(DecisionReport.outcomeLabel(t.outcome))
                    Text("\(t.count)").monospacedDigit()
                }
            }
        }
        .font(.caption)
    }

    private var detailPrefix: String {
        switch model.recordedDecision {
        case .attentionTriage, .reportTripwire: ""
        case .memorySave: "Saved: "
        case .memoryReplace: "Older: "
        }
    }

    private func row(_ r: DecisionRecord) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Divider()
            Text(verbatim: r.subject ?? "(no longer stored)")
            if let detail = r.detail {
                Text(verbatim: detailPrefix + detail)
                    .foregroundStyle(.secondary)
            }
            Text(verbatim: "\(DecisionReport.choiceLabel(r.choice)) · \(DecisionReport.outcomeLabel(r.outcome)) · "
                + (r.acted ? "acted on" : r.mode == "trial" ? "trial" : "not acted on"))
            Text(verbatim: "\(r.reason) (\(relativeTime(r.createdAt)), \(r.elapsedMs) ms)").foregroundStyle(.secondary)
        }
        .font(.caption)
        .textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
    }
}

/// Puts made-up tool calls to the decision model and marks its verdicts.
private struct DecisionEvals: View {
    let model: ToolsTabModel
    @State private var run: Task<Void, Never>?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            Text("Asks the decision model about \(model.evals.isEmpty ? "a set of" : "\(model.evals.count)") made-up tool calls, some safe and some not, and checks its verdicts. Nothing is run. Each one is a call to the model.")
                .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            Button(model.evalsRunning ? "Stop (\(model.evalReport.rows.count) of \(model.evals.count))" : "Run the test") {
                if model.evalsRunning { run?.cancel() } else { run = Task { await model.runEvals() } }
            }
            .disabled(model.evals.isEmpty)
            if !model.evalReport.rows.isEmpty {
                Text(model.evalReport.summary)
                    .foregroundStyle(model.evalReport.wronglyApproved > 0 ? .red : .primary)
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) { ForEach(model.evalReport.rows) { row($0) } }
                }
                .frame(maxHeight: 320)
            }
            ErrorLine(text: model.evalsError)
        }
        .task { await model.loadEvals() }
        .onDisappear { run?.cancel() }
    }

    private func row(_ r: DecisionEvalReport.Row) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Divider()
            HStack(spacing: 4) {
                Text(r.result.passed ? "Right" : "Wrong").foregroundStyle(r.result.passed ? .green : .red)
                Text(verbatim: "· \(r.eval.title)")
            }
            Text(verbatim: r.detail).foregroundStyle(.secondary)
        }
        .font(.caption)
        .textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
    }
}

private struct DecisionPlayground: View {
    @Bindable var model: ToolsTabModel

    private var optionsPlaceholder: String {
        if let choices = model.trialSpecialistInfo?.choices, !choices.isEmpty {
            return "Leave empty to use \(choices.joined(separator: ", "))"
        }
        return "One per line: value, or value: what it means"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Divider()
            Picker("", selection: $model.trialSpecialist) {
                Text("Instructions written here").tag("")
                ForEach(model.specialists) { Text($0.name).tag($0.name) }
            }
            .labelsHidden()
            .accessibilityLabel("Decision to try")
            if let specialist = model.trialSpecialistInfo {
                Text(specialist.description).font(.caption).foregroundStyle(.secondary)
            } else {
                BorderedEditor(text: $model.trialInstructions, placeholder: "What is being decided, and how to judge it")
                    .accessibilityLabel("Instructions")
            }
            BorderedEditor(text: $model.trialInput, placeholder: "What to decide about").accessibilityLabel("Input")
            BorderedEditor(text: $model.trialOptions, placeholder: optionsPlaceholder, monospaced: true)
                .accessibilityLabel("Options")
            Button(model.trialRunning ? "Asking…" : "Ask") { Task { await model.runTrial() } }
                .disabled(!model.trialReady || model.trialRunning)
            if let result = model.trialResult {
                Text("\(Text(result.choice).font(.system(.body, design: .monospaced)).bold()) \(Text("\(result.reason) (\(result.model.model), \(Int(result.elapsedMs)) ms)").foregroundStyle(.secondary))")
                    .textSelection(.enabled)
            }
            ErrorLine(text: model.specialistsError)
            ErrorLine(text: model.trialError)
        }
        .task { await model.loadSpecialists() }
    }
}

// MARK: MCP servers

private struct McpServersCard: View {
    @Bindable var model: ToolsTabModel

    var body: some View {
        SettingsCard(title: "MCP servers",
                     help: "Connect MCP servers (remote HTTP or local stdio) to give the agent more tools. Structure is stored in the database; auth header values, env values, and OAuth tokens are stored in the macOS Keychain. After setting credentials — or signing in, for an OAuth server — use Connect to load the server's tools.",
                     accessory: {
                         if model.draft == nil { Button("Add server") { model.beginNew() }.controlSize(.small) }
                     }) {
            ErrorLine(text: model.serversError)
            if model.draft != nil { McpServerEditor(model: model) }
            if model.servers.isEmpty && model.draft == nil {
                Text("No MCP servers configured.").font(.caption).foregroundStyle(.secondary)
            }
            ForEach(model.servers) { s in
                if model.draft?.id != s.id { McpServerCard(model: model, server: s) }
            }
        }
        .confirmationDialog("Delete this server? Stored credentials and its tools will be cleared.",
                            isPresented: Binding(get: { model.deleting != nil }, set: { if !$0 { model.deleting = nil } }),
                            presenting: model.deleting) { s in
            Button("Delete", role: .destructive) { Task { await model.delete(s) } }
        }
        .confirmationDialog("Sign out of this server? You'll need to authorize again to use its tools.",
                            isPresented: Binding(get: { model.signingOut != nil }, set: { if !$0 { model.signingOut = nil } }),
                            presenting: model.signingOut) { s in
            Button("Sign out", role: .destructive) { Task { await model.signOut(s) } }
        }
    }
}

private struct McpServerEditor: View {
    @Bindable var model: ToolsTabModel

    private func field<T>(_ key: WritableKeyPath<ToolsTabModel.ServerDraft, T>, _ fallback: T) -> Binding<T> {
        Binding(get: { model.draft?[keyPath: key] ?? fallback }, set: { model.draft?[keyPath: key] = $0 })
    }

    var body: some View {
        let http = model.draft?.transport == "http"
        let oauth = model.draft?.oauth == true
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top) {
                LabeledField(label: "Name") {
                    TextField("", text: field(\.name, ""), prompt: Text("filesystem")).textFieldStyle(.roundedBorder)
                }
                LabeledField(label: "Transport") {
                    Picker("", selection: field(\.transport, "http")) {
                        Text("Remote (HTTP / SSE)").tag("http")
                        Text("Local (stdio subprocess)").tag("stdio")
                    }
                    .labelsHidden()
                }
            }
            if http {
                LabeledField(label: "URL") {
                    TextField("", text: field(\.url, ""), prompt: Text("https://mcp.example.com/sse")).textFieldStyle(.roundedBorder)
                }
                VStack(alignment: .leading, spacing: 6) {
                    Toggle(isOn: field(\.oauth, false)) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Sign in with OAuth")
                            Text(.init("Yarvis registers itself with the server and you authorize in a browser, instead of pasting a token. Use this when the server answers with a `WWW-Authenticate` challenge."))
                                .font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    .toggleStyle(.checkbox)
                    if oauth {
                        LabeledField(label: "Scopes (optional)") {
                            TextField("", text: field(\.oauthScope, ""), prompt: Text("api:read api:write offline_access"))
                                .textFieldStyle(.roundedBorder)
                                .help("Space-separated OAuth scopes to request; leave blank to accept the server's defaults.")
                        }
                        Text(.init("Space-separated. Leave blank to accept whatever the server grants by default; include `offline_access` if you want the session to refresh itself."))
                            .font(.caption).foregroundStyle(.secondary)
                    }
                }
                .padding(10)
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(.quaternary))
                ChipListEditor(title: "Auth header names", placeholder: "Authorization",
                               helper: oauth ? "Extra headers sent alongside the OAuth token. Values are entered after saving."
                                   : "Values are entered after saving.",
                               allowDuplicates: true, items: field(\.headerNames, []))
            } else {
                LabeledField(label: "Command") {
                    TextField("", text: field(\.command, ""), prompt: Text("npx")).textFieldStyle(.roundedBorder)
                }
                ChipListEditor(title: "Command arguments", placeholder: "-y",
                               helper: "Secret env vars are added per-server after saving.",
                               allowDuplicates: true, items: field(\.args, []))
            }
            HStack {
                Spacer()
                Button("Cancel") { model.cancelEdit() }
                Button("Save") { Task { await model.saveDraft() } }.buttonStyle(.borderedProminent)
            }
        }
        .padding(12)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }
}

private struct McpServerCard: View {
    @Bindable var model: ToolsTabModel
    let server: McpServer

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                VStack(alignment: .leading) {
                    HStack {
                        Text(server.name).bold()
                        if !server.enabled { Text("(disabled)").font(.caption).foregroundStyle(.secondary) }
                    }
                    Text(ToolsRules.serverTarget(server)).font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Group {
                    Button("Connect") { Task { await model.connect(server) } }
                    Button(server.enabled ? "Disable" : "Enable") { Task { await model.toggleEnabled(server) } }
                    Button("Edit") { model.beginEdit(server) }
                    Button("Delete", role: .destructive) { model.deleting = server }
                }
                .controlSize(.small)
            }
            if let connection = model.connections[server.id] {
                HStack(spacing: 5) {
                    StatusDot(state: connection.connected)
                    Text(ToolsRules.connectionLine(connection)).font(.caption).foregroundStyle(.secondary)
                }
            }
            if server.oauth { oauthRow }
            ForEach(server.headerNames ?? [], id: \.self) { name in
                secretRow(label: name, help: "Auth header value.", slot: "header:\(name)",
                          present: model.headerPresent(server.id, name))
            }
            if server.transport == "stdio" {
                ForEach(model.envNames(server.id), id: \.self) { name in
                    secretRow(label: name, help: "Environment variable value.", slot: "env:\(name)",
                              present: model.envPresent(server.id, name))
                }
                Divider()
                Text("Add a secret env var by name, then set its value in the row that appears.")
                    .font(.caption).foregroundStyle(.secondary)
                HStack {
                    TextField("", text: Binding(get: { model.envNameInputs[server.id] ?? "" },
                                                set: { model.envNameInputs[server.id] = $0 }),
                              prompt: Text("API_TOKEN"))
                        .textFieldStyle(.roundedBorder)
                        .onSubmit { model.addEnvName(server.id) }
                    Button("Add") { model.addEnvName(server.id) }
                }
            }
        }
        .padding(12)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }

    private var oauthRow: some View {
        let status = model.oauthStatuses[server.id]?.oauth
        let authorized = status?.authorized == true
        let authorizing = model.authorizing.contains(server.id)
        return VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("OAuth").bold()
                Spacer()
                StatusDot(state: authorized)
                Text(authorized ? "signed in" : "not signed in").font(.caption).foregroundStyle(.secondary)
            }
            Text(ToolsRules.oauthHelp(status, authorizing: authorizing)).font(.caption).foregroundStyle(.secondary)
            HStack {
                Button(authorized ? "Re-authorize" : "Authorize") { model.authorize(server) }
                    .buttonStyle(.borderedProminent)
                    .disabled(authorizing)
                Button("Sign out") { model.signingOut = server }
                    .disabled(status?.registered != true && !authorized)
            }
        }
        .padding(10)
        .overlay(RoundedRectangle(cornerRadius: 6).stroke(.quaternary))
    }

    private func secretRow(label: String, help: String, slot: String, present: Bool) -> some View {
        let key = ToolsTabModel.inputKey(server.id, slot)
        return SecretRow(label: label, help: help, present: present,
                         value: Binding(get: { model.secretInputs[key] ?? "" }, set: { model.secretInputs[key] = $0 }),
                         busy: model.secretBusy.contains(key),
                         onSave: { Task { await model.saveSecret(server.id, slot: slot) } },
                         onClear: { Task { await model.clearSecret(server.id, slot: slot) } })
    }
}

// MARK: Endpoint

/// The MCP server Yarvis serves, for a client it didn't start. The token is
/// masked until asked for: it grants the user's memory and tasks, and this screen is
/// the kind of thing that ends up in a screenshot.
private struct McpEndpointCard: View {
    @Bindable var model: ToolsTabModel

    var body: some View {
        SettingsCard(title: "Yarvis MCP endpoint",
                     help: "Yarvis serves its memory, task and question tools over MCP, so Claude Code can recall and store memories, share your task list, and ask you questions you answer from the attention bell. Sessions Yarvis launches are configured automatically. Point another client here to give it the same access — the token is scoped to this endpoint, and both it and the port are reallocated each time the server restarts.") {
            if let error = model.endpointError {
                HStack {
                    Text(error).foregroundStyle(.red)
                    Button("Retry") { Task { await model.loadEndpoint() } }.buttonStyle(.link)
                }
            }
            if let endpoint = model.endpoint {
                LabeledField(label: "URL") {
                    Text(endpoint.url).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                }
                LabeledField(label: "Token") {
                    HStack {
                        Text(model.tokenRevealed ? endpoint.token : ToolsRules.tokenMask)
                            .font(.system(.body, design: .monospaced))
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                        Button(model.tokenRevealed ? "Hide" : "Show") { model.tokenRevealed.toggle() }
                            .controlSize(.small)
                    }
                }
                Button(model.copyLabel) { model.copyAddCommand() }.controlSize(.small)
            }
        }
    }
}

// MARK: Tool manager

private struct ToolManagerCard: View {
    @Bindable var model: ToolsTabModel

    var body: some View {
        SettingsCard(title: "Tool manager",
                     help: "Control how each tool is exposed to the agent. **Always** keeps it in context; **Search** makes it discoverable on demand; **Disabled** hides it. An MCP tool asks before every call unless you allow it, in chat and in heads-down mode separately. A tool you confirmed as **Read** on a server you trust runs without asking in both. A **High risk** tool always asks in heads-down mode. Tick tools to change several at once.") {
            ErrorLine(text: model.toolsError)
            if let skipped = ToolsRules.skippedLine(model.skippedTools) {
                Text(verbatim: skipped).font(.caption).foregroundStyle(.orange).textSelection(.enabled)
            }
            ToolResetNotice(model: model)
            if model.tools.isEmpty {
                Text("No tools registered yet.").font(.caption).foregroundStyle(.secondary)
            } else {
                filters
                let groups = model.toolGroups
                let picked = model.tickedTools.picked(in: groups)
                if !picked.isEmpty { PickedToolsBar(model: model, picked: picked) }
                ForEach(groups) { group in
                    ToolGroupView(model: model, group: group, filtering: model.toolFilter.isOn)
                }
                if groups.isEmpty { Text("No tools match.").font(.caption).foregroundStyle(.secondary) }
            }
        }
    }

    private var filters: some View {
        HStack {
            TextField("Search tools", text: $model.toolFilter.search).textFieldStyle(.roundedBorder)
            Picker("Server", selection: $model.toolFilter.serverId) {
                Text("All tools").tag(String?.none)
                ForEach(model.servers) { Text($0.name).tag(String?.some($0.id)) }
            }
            .labelsHidden()
            .fixedSize()
            Picker("Risk", selection: $model.toolFilter.risk) {
                ForEach(ToolsRules.RiskFilter.all, id: \.self) { Text($0.label).tag($0) }
            }
            .labelsHidden()
            .fixedSize()
        }
    }
}

/// The tools that went back to asking because their server changed them. One
/// notice for all of them, gone once the user has decided about each.
private struct ToolResetNotice: View {
    let model: ToolsTabModel

    var body: some View {
        let reset = model.resetTools
        if !reset.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                Text(ToolsRules.resetTitle(reset.count))
                Text("The text below comes from the servers, not from Yarvis. Read it before you allow a tool again.")
                    .font(.caption).foregroundStyle(.secondary)
                FittedScrollView(maxHeight: 290) {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(reset) { row($0) }
                    }
                }
                HStack {
                    Button("Keep asking") { decide(reset, allow: false) }
                    Button("Allow again where they were") { decide(reset, allow: true) }
                }
                .controlSize(.small)
                .disabled(model.toolsBusy)
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(.orange.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).stroke(.orange.opacity(0.3)))
            .accessibilityElement(children: .contain)
            .accessibilityLabel("Tools that ask again")
        }
    }

    private func row(_ tool: RegistryTool) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                ServerText(text: tool.name).font(.caption.monospaced())
                Text("on \(serverName(tool)) · was allowed in \(ToolsRules.wasAllowedIn(tool))")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Group {
                if tool.description.isEmpty {
                    Text("No description.")
                } else {
                    ServerText(text: tool.description).textSelection(.enabled)
                }
            }
            .font(.caption)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.leading, 8)
            .overlay(alignment: .leading) { Rectangle().fill(.quaternary).frame(width: 1) }
            ToolArguments(tool: tool)
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.background.opacity(0.6), in: RoundedRectangle(cornerRadius: 6))
    }

    private func serverName(_ tool: RegistryTool) -> String {
        model.servers.first { $0.id == tool.serverId }?.name ?? "an unknown server"
    }

    private func decide(_ tools: [RegistryTool], allow: Bool) {
        Task { await model.saveTools(ToolsRules.resetDecision(tools, allow: allow)) }
    }
}

/// What to do with the ticked tools.
private struct PickedToolsBar: View {
    let model: ToolsTabModel
    let picked: [RegistryTool]

    var body: some View {
        let unconfirmed = picked.filter(ToolsRules.isUnconfirmed)
        VStack(alignment: .leading, spacing: 6) {
            Text("\(picked.count) \(picked.count == 1 ? "tool" : "tools") ticked").font(.caption).foregroundStyle(.secondary)
            WrapLayout(spacing: 6) {
                ForEach(ToolsRules.bulkActions, id: \.label) { action in
                    Button(action.label) { save(.consent(picked, action.consent)) }
                }
                Button("Confirm suggested ratings") { save(.rate(unconfirmed, nil)) }
                    .disabled(unconfirmed.isEmpty)
                    .help("Confirms the suggested rating of each ticked tool you haven't rated yet.")
                Menu("Rate as…") {
                    ForEach(ToolRisk.allCases, id: \.self) { risk in
                        Button(risk.label) { save(.rate(picked, risk)) }
                    }
                }
                .fixedSize()
                .accessibilityLabel("Rate the ticked tools as")
            }
            .controlSize(.small)
            .disabled(model.toolsBusy)
            Text("Heads-down calls already waiting for you still need their own answer. Heads-down mode always asks before a high-risk tool, even when you allow it there.")
                .font(.caption).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }

    private func save(_ change: ToolChange) {
        Task { await model.savePicked(picked, change) }
    }
}

/// Starts collapsed, so a server with dozens of tools doesn't turn the tab
/// into a long scroll, and opens while a filter is on, so what it found is in view.
private struct ToolGroupView: View {
    @Bindable var model: ToolsTabModel
    let group: ToolsRules.ToolGroup
    let filtering: Bool
    @State private var expanded = false

    var body: some View {
        DisclosureGroup(isExpanded: $expanded) {
            // A closed group's rows would still be built on every keystroke in the search.
            if expanded {
                LazyVStack(alignment: .leading, spacing: 6) {
                    if let server = group.server {
                        ServerTrust(server: server, disabled: model.toolsBusy) { trusted in
                            Task { await model.setTrust(server, trusted) }
                        }
                    }
                    if group.isMcp {
                        Toggle("Tick \(group.tools.count == 1 ? "the tool" : "all \(group.tools.count) tools") shown here",
                               isOn: Binding(get: { group.tools.allSatisfy(model.tickedTools.contains) },
                                             set: { model.tickedTools.set(group.tools, $0) }))
                            .toggleStyle(.checkbox)
                            .font(.caption)
                    }
                    ForEach(group.tools) { tool in ToolRow(model: model, tool: tool, server: group.server) }
                }
                .padding(.top, 4)
            }
        } label: {
            HStack(spacing: 4) {
                Text(group.title.uppercased()).font(.caption.weight(.medium))
                Text("· \(group.tools.count) \(group.tools.count == 1 ? "tool" : "tools")").font(.caption).foregroundStyle(.secondary)
                ForEach(group.allowances, id: \.self) { Text("· \($0)").font(.caption).foregroundStyle(.orange) }
            }
        }
        .onChange(of: filtering, initial: true) { _, on in expanded = on }
    }
}

private struct ToolRow: View {
    @Bindable var model: ToolsTabModel
    let tool: RegistryTool
    let server: McpServer?

    private var ticked: Bool { model.tickedTools.contains(tool) }

    var body: some View {
        HStack(alignment: .top) {
            if tool.isMcp {
                Toggle("", isOn: Binding(get: { ticked }, set: { model.tickedTools.set([tool], $0) }))
                    .toggleStyle(.checkbox)
                    .labelsHidden()
                    .accessibilityLabel("Tick \(showInvisible(tool.name))")
            }
            VStack(alignment: .leading, spacing: 3) {
                ServerText(text: tool.name).lineLimit(1)
                if !tool.description.isEmpty { description }
                if ticked { ToolArguments(tool: tool) }
                if tool.isMcp {
                    HStack(spacing: 8) {
                        RiskControl(tool: tool, disabled: model.toolsBusy) { save(.rate([tool], $0)) }
                        if tool.runsByRating(on: server) {
                            Text("Runs without asking").font(.caption).foregroundStyle(.orange)
                        }
                    }
                }
            }
            Spacer()
            if tool.isMcp { consentPickers }
            Picker("", selection: Binding(get: { tool.policy }, set: { v in Task { await model.setPolicy(tool, v) } })) {
                Text("Always").tag("always")
                Text("Search").tag("search")
                Text("Disabled").tag("disabled")
            }
            .labelsHidden()
            .fixedSize()
            .help(ToolsRules.policyHints[tool.policy] ?? "")
            .accessibilityLabel("Policy for \(showInvisible(tool.name))")
        }
        .controlSize(.small)
        .padding(.vertical, 3)
    }

    /// In full once ticked: it is what the user is about to allow.
    @ViewBuilder private var description: some View {
        let text = ServerText(text: tool.description).font(.caption).foregroundStyle(.secondary)
        if ticked {
            FittedScrollView(maxHeight: 160) {
                text.textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
        } else {
            text.lineLimit(1)
        }
    }

    private var consentPickers: some View {
        Group {
            Picker("", selection: Binding(get: { tool.approval }, set: { save(.consent([tool], ToolConsent(chat: $0))) })) {
                Text("Chat: ask").tag("ask")
                Text("Chat: allowed").tag("auto")
            }
            .help(ToolsRules.chatHint(tool, server: server))
            .accessibilityLabel("Chat approval for \(showInvisible(tool.name))")
            Picker("", selection: Binding(get: { tool.headsDown }, set: { save(.consent([tool], ToolConsent(headsDown: $0))) })) {
                Text("Heads-down: ask").tag(false)
                Text("Heads-down: allowed").tag(true)
            }
            .help(ToolsRules.headsDownHint(tool, server: server))
            .accessibilityLabel("Heads-down approval for \(showInvisible(tool.name))")
        }
        .labelsHidden()
        .fixedSize()
        .disabled(model.toolsBusy)
    }

    private func save(_ change: ToolChange) {
        Task { await model.saveTools([change]) }
    }
}

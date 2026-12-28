import Foundation
import Observation
import YarvisClient

/// The Tools & MCP tab: the decision model, MCP servers, Yarvis's own MCP
/// endpoint and the tool manager.
@MainActor @Observable
final class ToolsTabModel {
    private let settings: SettingsModel
    private var client: YarvisClient { settings.client }

    // MARK: Decision model

    private(set) var decision = DecisionModelConfig()
    /// Providers with at least one model tagged `decision`.
    private(set) var decisionProviders: [ProviderInfo] = []
    private(set) var decisionError: String?
    var playgroundOpen = false
    var recordsOpen = false
    var evalsOpen = false
    private(set) var evals: [DecisionEval] = []
    private(set) var evalReport = DecisionEvalReport()
    private(set) var evalsRunning = false
    private(set) var evalsError: String?
    var recordedDecision = RecordedDecision.attentionTriage
    private(set) var decisionReport: DecisionReport?
    private(set) var decisionReportError: String?
    private(set) var specialists: [Specialist] = []
    private(set) var specialistsError: String?
    var trialSpecialist = ""
    var trialInstructions = ""
    var trialInput = ""
    var trialOptions = ""
    private(set) var trialResult: DecisionTrialResult?
    private(set) var trialError: String?
    private(set) var trialRunning = false

    // MARK: MCP servers

    struct ServerDraft: Equatable {
        var id: String?
        var name = ""
        var transport = "http"
        var url = ""
        var command = ""
        var args: [String] = []
        var headerNames: [String] = []
        var oauth = false
        var oauthScope = ""
    }

    private(set) var servers: [McpServer] = []
    private(set) var serverSecrets: [String: McpSecretStatus] = [:]
    /// What the last Connect reported, per server.
    private(set) var connections: [String: McpRefreshResult] = [:]
    private(set) var oauthStatuses: [String: McpServerStatus] = [:]
    private(set) var authorizing: Set<String> = []
    /// Env names added but not given a value yet, so their row shows.
    private(set) var pendingEnv: [String: [String]] = [:]
    var envNameInputs: [String: String] = [:]
    var draft: ServerDraft?
    var secretInputs: [String: String] = [:]
    /// Secrets with a save or clear running, so a second press can't save twice.
    private(set) var secretBusy: Set<String> = []
    private(set) var serversError: String?
    var deleting: McpServer?
    var signingOut: McpServer?
    private var authorizeTasks: [String: Task<Void, Never>] = [:]
    private var authorizeTaskIds: [String: UUID] = [:]

    // MARK: Endpoint

    private(set) var endpoint: McpEndpoint?
    private(set) var endpointError: String?
    var tokenRevealed = false
    private(set) var copyLabel = "Copy claude mcp add command"

    // MARK: Tool manager

    private(set) var tools: [RegistryTool] = []
    private(set) var toolsError: String?
    var toolFilter = ToolsRules.ToolFilter()
    var tickedTools = ToolsRules.ToolSelection()
    /// A change is being saved, so a second one can't race it.
    private(set) var toolsBusy = false
    /// Tools the last change left alone, because they are no longer as shown.
    private(set) var skippedTools: [String] = []

    init(settings: SettingsModel) {
        self.settings = settings
    }

    func load() async {
        async let a: Void = refreshDecision()
        async let b: Void = refreshServers()
        async let c: Void = loadEndpoint()
        async let d: Void = refreshTools()
        _ = await (a, b, c, d)
    }

    func stop() {
        for task in authorizeTasks.values { task.cancel() }
        authorizeTasks = [:]
        secretInputs = [:]
        tokenRevealed = false
    }

    // MARK: Decision model

    func refreshDecision() async {
        do {
            async let saved = client.decisionModelConfig()
            async let catalog = client.providers(capability: "decision")
            let (s, c) = try await (saved, catalog)
            decision = s
            decisionProviders = c.filter { !$0.models.isEmpty }
            decisionError = nil
        } catch {
            decisionError = error.localizedDescription
        }
    }

    func decisionModels(_ providerId: String) -> [ModelInfo] {
        decisionProviders.first { $0.id == providerId }?.models ?? []
    }

    var decisionStale: Bool { ProvidersRules.decisionModelIsStale(decision.model, providers: decisionProviders) }

    func saveDecision(_ patch: DecisionModelPatch) async {
        let previous = decision
        decision = patch.applied(to: decision)
        do {
            decision = try await client.saveDecisionModelConfig(patch)
            decisionError = nil
        } catch {
            // A value left on screen next to an error would look saved when it wasn't.
            decision = previous
            decisionError = error.localizedDescription
        }
    }

    func pickDecisionProvider(_ providerId: String) async {
        let first = providerId.isEmpty ? nil : decisionModels(providerId).first?.id
        await saveDecision(.model(first.map { ModelSelection(provider: providerId, model: $0) }))
    }

    func pickDecisionModel(_ modelId: String) async {
        guard let provider = decision.model?.provider else { return }
        await saveDecision(.model(ModelSelection(provider: provider, model: modelId)))
    }

    func loadDecisionReport() async {
        let wanted = recordedDecision
        decisionReport = nil
        decisionReportError = nil
        do {
            let report = try await client.decisionReport(wanted)
            if wanted == recordedDecision { decisionReport = report }
        } catch {
            if wanted == recordedDecision, !Task.isCancelled { decisionReportError = error.localizedDescription }
        }
    }

    func loadSpecialists() async {
        do {
            specialists = try await client.specialists().specialists.filter { $0.kind == "decision" }
        } catch {
            specialistsError = error.localizedDescription
        }
    }

    var trialSpecialistInfo: Specialist? { specialists.first { $0.name == trialSpecialist } }
    var parsedOptions: [DecisionOption] { ProvidersRules.parseOptions(trialOptions) }
    var trialReady: Bool {
        ProvidersRules.playgroundReady(input: trialInput, specialist: trialSpecialistInfo,
                                       instructions: trialInstructions, options: parsedOptions)
    }

    func runTrial() async {
        let trial = trialSpecialistInfo.map {
            DecisionTrial(specialist: $0.name, input: trialInput, options: parsedOptions)
        } ?? DecisionTrial(instructions: trialInstructions, input: trialInput, options: parsedOptions)
        trialRunning = true
        trialResult = nil
        trialError = nil
        defer { trialRunning = false }
        do {
            trialResult = try await client.tryDecision(trial)
        } catch {
            trialError = error.localizedDescription
        }
    }

    func loadEvals() async {
        evalReport = DecisionEvalReport()
        do {
            evals = try await client.decisionEvals()
            evalsError = nil
        } catch {
            evalsError = error.localizedDescription
        }
    }

    /// One at a time: a local model answers no faster when asked in parallel.
    func runEvals() async {
        evalsRunning = true
        evalReport = DecisionEvalReport()
        evalsError = nil
        defer { evalsRunning = false }
        do {
            for eval in evals {
                let result = try await client.runDecisionEval(id: eval.id)
                if Task.isCancelled { return }
                evalReport.add(eval, result)
            }
        } catch {
            if !Task.isCancelled { evalsError = error.localizedDescription }
        }
    }

    // MARK: MCP servers

    func refreshServers() async {
        do {
            async let rows = client.mcpServers()
            async let statuses = client.mcpSecretStatus()
            let (r, s) = try await (rows, statuses)
            servers = r
            serverSecrets = Dictionary(s.map { ($0.serverId, $0) }, uniquingKeysWith: { a, _ in a })
            for server in r where server.oauth {
                oauthStatuses[server.id] = try await client.mcpServerStatus(id: server.id)
            }
            serversError = nil
        } catch {
            serversError = error.localizedDescription
        }
    }

    func beginNew() { draft = ServerDraft() }

    func beginEdit(_ s: McpServer) {
        draft = ServerDraft(id: s.id, name: s.name, transport: s.transport, url: s.url ?? "", command: s.command ?? "",
                            args: s.args ?? [], headerNames: s.headerNames ?? [], oauth: s.oauth,
                            oauthScope: s.oauthScope ?? "")
    }

    func cancelEdit() { draft = nil }

    func saveDraft() async {
        guard let d = draft else { return }
        switch ToolsRules.mcpServerInput(name: d.name, transport: d.transport, url: d.url, command: d.command,
                                         args: d.args, headerNames: d.headerNames, oauth: d.oauth,
                                         oauthScope: d.oauthScope) {
        case .failure(let refusal):
            serversError = refusal.message
        case .success(let input):
            do {
                if let id = d.id {
                    try await client.updateMcpServer(id: id, input)
                } else {
                    try await client.createMcpServer(input)
                }
                await refreshServers()
                draft = nil
            } catch {
                serversError = error.localizedDescription
            }
        }
    }

    func delete(_ s: McpServer) async {
        do {
            try await client.deleteMcpServer(id: s.id)
            try await client.deleteAllMcpSecrets(serverId: s.id)
            await refreshServers()
            await refreshTools()
        } catch {
            serversError = error.localizedDescription
        }
    }

    func toggleEnabled(_ s: McpServer) async {
        do {
            try await client.setMcpServerEnabled(id: s.id, !s.enabled)
            await refreshServers()
        } catch {
            serversError = error.localizedDescription
        }
    }

    func connect(_ s: McpServer) async {
        do {
            connections[s.id] = try await client.refreshMcpServer(id: s.id)
            oauthStatuses[s.id] = try await client.mcpServerStatus(id: s.id)
            await refreshTools()
        } catch {
            serversError = error.localizedDescription
        }
    }

    /// Opens the browser to sign in, then watches for the server's callback
    /// to land rather than asking the user to come back and press Connect.
    func authorize(_ s: McpServer) {
        authorizeTasks[s.id]?.cancel()
        authorizing.insert(s.id)
        serversError = nil
        let id = UUID()
        authorizeTaskIds[s.id] = id
        authorizeTasks[s.id] = Task {
            // Only the latest task for a server clears its state: a re-authorize may have replaced this one.
            defer {
                if authorizeTaskIds[s.id] == id {
                    authorizing.remove(s.id)
                    authorizeTasks[s.id] = nil
                    authorizeTaskIds[s.id] = nil
                }
            }
            do {
                openWebLink(try await client.authorizeMcpServer(id: s.id))
                for _ in 0..<ToolsRules.authorizePollAttempts {
                    try await Task.sleep(for: ToolsRules.authorizePollInterval)
                    let status = try await client.mcpServerStatus(id: s.id)
                    oauthStatuses[s.id] = status
                    if status.oauth?.authorized == true {
                        connections[s.id] = McpRefreshResult(connected: status.connected, toolCount: status.toolCount)
                        await refreshTools()
                        return
                    }
                }
            } catch is CancellationError {
                return
            } catch {
                serversError = error.localizedDescription
            }
        }
    }

    func signOut(_ s: McpServer) async {
        do {
            try await client.disconnectMcpOAuth(id: s.id)
            connections[s.id] = nil
            oauthStatuses[s.id] = try await client.mcpServerStatus(id: s.id)
        } catch {
            serversError = error.localizedDescription
        }
    }

    static func inputKey(_ serverId: String, _ slot: String) -> String { "\(serverId):\(slot)" }

    func headerPresent(_ serverId: String, _ name: String) -> Bool { serverSecrets[serverId]?.headers?[name] ?? false }

    /// Env names come from the values already stored, since they aren't part of
    /// the server's row, plus any just added here and not yet given a value.
    func envNames(_ serverId: String) -> [String] {
        let stored = (serverSecrets[serverId]?.env ?? [:]).keys.sorted()
        return stored + (pendingEnv[serverId] ?? []).filter { !stored.contains($0) }
    }

    func envPresent(_ serverId: String, _ name: String) -> Bool { serverSecrets[serverId]?.env?[name] ?? false }

    func addEnvName(_ serverId: String) {
        let name = (envNameInputs[serverId] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        if !envNames(serverId).contains(name) { pendingEnv[serverId, default: []].append(name) }
        envNameInputs[serverId] = ""
    }

    func saveSecret(_ serverId: String, slot: String) async {
        let key = Self.inputKey(serverId, slot)
        let value = (secretInputs[key] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty, secretBusy.insert(key).inserted else { return }
        defer { secretBusy.remove(key) }
        do {
            try await client.setMcpSecret(serverId: serverId, slot: slot, value: value)
            secretInputs[key] = ""
            // An open connection still holds the old credentials.
            _ = try await client.refreshMcpServer(id: serverId)
            await refreshServers()
        } catch {
            serversError = error.localizedDescription
        }
    }

    func clearSecret(_ serverId: String, slot: String) async {
        let key = Self.inputKey(serverId, slot)
        guard secretBusy.insert(key).inserted else { return }
        defer { secretBusy.remove(key) }
        do {
            try await client.deleteMcpSecret(serverId: serverId, slot: slot)
            _ = try await client.refreshMcpServer(id: serverId)
            await refreshServers()
        } catch {
            serversError = error.localizedDescription
        }
    }

    // MARK: Endpoint

    func loadEndpoint() async {
        endpointError = nil
        do {
            endpoint = try await client.mcpEndpoint()
        } catch {
            endpointError = error.localizedDescription
        }
    }

    /// The command holds the endpoint token, so it goes on the clipboard as a secret.
    func copyAddCommand() {
        guard let endpoint else { return }
        let ok = copyToPasteboard(ToolsRules.claudeAddCommand(endpoint), secret: true)
        copyLabel = ok ? "Copied" : "Copying failed"
        Task {
            try? await Task.sleep(for: .milliseconds(1500))
            copyLabel = "Copy claude mcp add command"
        }
    }

    // MARK: Tool manager

    func refreshTools() async {
        do {
            tools = try await client.agentTools()
            toolsError = nil
        } catch {
            toolsError = error.localizedDescription
        }
    }

    var toolGroups: [ToolsRules.ToolGroup] { ToolsRules.groups(tools, servers: servers, filter: toolFilter) }
    var resetTools: [RegistryTool] { ToolsRules.resetTools(tools) }

    func setPolicy(_ tool: RegistryTool, _ policy: String) async {
        do {
            let saved = try await client.setToolPolicy(id: tool.id, policy)
            if let i = tools.firstIndex(where: { $0.id == tool.id }) { tools[i].policy = saved }
        } catch {
            toolsError = error.localizedDescription
        }
    }

    /// Saves changes, then reads the list again, also after a failure, since
    /// an earlier change may have been saved. Returns whether all of them were sent.
    @discardableResult
    func saveTools(_ changes: [ToolChange]) async -> Bool {
        guard !toolsBusy else { return false }
        toolsBusy = true
        defer { toolsBusy = false }
        skippedTools = []
        let (skipped, failure) = await client.saveToolChanges(changes)
        await refreshTools()
        skippedTools = skipped
        if let failure { toolsError = failure.localizedDescription }
        return failure == nil
    }

    /// Acts on the ticked tools and unticks them once that is saved.
    func savePicked(_ picked: [RegistryTool], _ change: ToolChange) async {
        if await saveTools([change]) { tickedTools.set(picked, false) }
    }

    func setTrust(_ server: McpServer, _ trusted: Bool) async {
        guard !toolsBusy else { return }
        toolsBusy = true
        defer { toolsBusy = false }
        var failure: String?
        do {
            try await client.setServerTrust(server, trusted)
        } catch {
            failure = error.localizedDescription
        }
        await refreshServers()
        await refreshTools()
        if let failure { toolsError = failure }
    }
}

import Foundation

// Wording, validation and draft handling for the Credentials, LLM Providers,
// Tools & MCP and Repositories tabs, copied from the web components of the
// same names so the two clients say and refuse the same things.

// MARK: Credentials

/// A built-in secret the Secrets list manages; mirrors `SECRETS` in `lib/keychain.ts`.
public struct SecretMeta: Sendable, Equatable, Identifiable {
    public var key: String
    public var label: String
    public var placeholder: String
    public var help: String
    public var id: String { key }
}

/// A plain integration setting; mirrors `SETTINGS` in `IntegrationSettingsSection.tsx`.
public struct IntegrationSettingMeta: Sendable, Equatable, Identifiable {
    /// The `CoreSettings` field it shows.
    public var key: WritableKeyPath<CoreSettings, String?> & Sendable
    /// The core command that saves it.
    public var command: String
    public var label: String
    public var placeholder: String
    public var help: String
    public var id: String { command }

    public static func == (a: Self, b: Self) -> Bool { a.command == b.command }
}

public enum CredentialsRules {
    public static let secrets: [SecretMeta] = [
        SecretMeta(key: "anthropic_api_key", label: "Anthropic API key", placeholder: "sk-ant-...",
                   help: "Anthropic Console key for Claude chat and Agent SDK delegation."),
        SecretMeta(key: "gemini_api_key", label: "Gemini API key", placeholder: "AIza...",
                   help: "Google Gemini API key for chat and embeddings."),
        SecretMeta(key: "cerebras_api_key", label: "Cerebras API key", placeholder: "csk-...",
                   help: "Cerebras Cloud key for chat. The endpoint is fixed; no base URL to set."),
        SecretMeta(key: "huggingface_api_key", label: "Hugging Face token", placeholder: "hf_...",
                   help: "Hugging Face Inference token for the Voice tab's speech-to-text and text-to-speech."),
        SecretMeta(key: "github_token", label: "GitHub token", placeholder: "ghp_...",
                   help: "Sign in with GitHub, or paste a token: classic with repo and read:org, or fine-grained with access to your repos. Used for PRs, issues and stacks."),
        SecretMeta(key: "azure_devops_token", label: "Azure DevOps token", placeholder: "Azure DevOps PAT",
                   help: "Personal access token with Code (read) and Pull Request Threads (read & write) scopes."),
        SecretMeta(key: "jira_api_token", label: "JIRA API token", placeholder: "Atlassian API token",
                   help: "Create at id.atlassian.com under Security → API tokens."),
        SecretMeta(key: "google_client_secret", label: "Google client secret", placeholder: "GOCSPX-...",
                   help: "OAuth client secret paired with the Google client id, set below under Settings."),
        SecretMeta(key: "parallel_api_key", label: "Parallel API key", placeholder: "Parallel API key",
                   help: "Lets the assistant and the deep-researcher specialist search the web through parallel.ai. Create one at platform.parallel.ai. Searches are billed to that account."),
        SecretMeta(key: "factory_github_app_private_key", label: "Factory GitHub App private key",
                   placeholder: "-----BEGIN RSA PRIVATE KEY-----...",
                   help: "The private key (.pem) of the GitHub App the factory builds as, on repos set to use it. Paste the whole file. The app's client ID goes in Settings → Credentials → Factory GitHub App client ID. Stored as factory_github_app_private_key."),
        SecretMeta(key: "factory_anthropic_api_key", label: "Factory container API key", placeholder: "sk-ant-...",
                   help: "The Anthropic API key container builders' model calls are sent with, on lines whose container credential is the API key. Yarvis adds it on the way out, so the container never holds it. Use a key of its own, with a spend limit. Stored as factory_anthropic_api_key."),
        SecretMeta(key: "factory_claude_oauth_token", label: "Factory container Claude token", placeholder: "sk-ant-oat01-...",
                   help: "A token from `claude setup-token`, for lines whose container credential is the Claude subscription. Yarvis adds it on the way out, so the container never holds it. Not yet checked against the API: if calls fail, use an API key. Stored as factory_claude_oauth_token."),
    ]

    public static let integrationSettings: [IntegrationSettingMeta] = [
        IntegrationSettingMeta(key: \.azureDevopsOrgUrl, command: "set_azure_devops_org_url",
                               label: "Azure DevOps org URL", placeholder: "https://dev.azure.com/your-org",
                               help: "Organization base URL for the PR dashboard. Project is chosen per search."),
        IntegrationSettingMeta(key: \.jiraBaseUrl, command: "set_jira_base_url", label: "JIRA base URL",
                               placeholder: "https://your-org.atlassian.net",
                               help: "Atlassian Cloud site base URL for the Issues dashboard."),
        IntegrationSettingMeta(key: \.jiraEmail, command: "set_jira_email", label: "JIRA email",
                               placeholder: "you@example.com",
                               help: "Atlassian account email paired with the API token above."),
        IntegrationSettingMeta(key: \.googleClientId, command: "set_google_client_id", label: "Google client id",
                               placeholder: "...apps.googleusercontent.com",
                               help: "Google Cloud OAuth client (Desktop app) id for the calendar integration."),
        IntegrationSettingMeta(key: \.factoryGithubAppClientId, command: "set_factory_github_app_client_id",
                               label: "Factory GitHub App client ID", placeholder: "Iv23li...",
                               help: "Client ID of the GitHub App the factory builds as, on repos set to use it. Its private key goes with the secrets above."),
    ]

    /// The stores a user can pick; the server's own vault is set only in server.toml.
    public static let backendChoices: [(value: String, label: String)] = [
        ("keychain", "macOS Keychain"),
        ("onepassword", "1Password"),
    ]

    public static func storeName(_ backend: String) -> String {
        switch backend {
        case "onepassword": return "1Password"
        case "vault": return "Server vault"
        default: return "macOS Keychain"
        }
    }

    /// The store the server really uses: server.toml's choice, else the saved one.
    public static func activeBackend(_ s: CoreSettings) -> String {
        s.configuredSecretBackend ?? s.secretBackend ?? "keychain"
    }

    /// The radio selection to show. A pinned 1Password store still shows its
    /// vault and item fields, which follow the selection.
    public static func selectedBackend(_ s: CoreSettings) -> String {
        s.configuredSecretBackend == "onepassword" ? "onepassword" : (s.secretBackend ?? "keychain")
    }

    /// A pinned Keychain or vault has nothing to edit; a pinned 1Password still has its vault and item.
    public static func canSaveBackend(_ s: CoreSettings) -> Bool {
        s.configuredSecretBackend == nil || s.configuredSecretBackend == "onepassword"
    }

    /// What became of the secrets in a switch. `targetAlreadyHadSecrets` matters
    /// most: the app now runs on other credentials, which nothing else shows.
    public static func copyNotice(_ copied: String, backend: String) -> String {
        let name = storeName(backend)
        switch copied {
        case "unchanged": return "Already using \(name). Nothing changed."
        case "secrets": return "Secrets copied into \(name). The previous store still holds its own copy."
        case "nothingToCopy": return "Now using \(name). There were no stored secrets to copy."
        default:
            return "\(name) already held secrets, so nothing was copied and they were left untouched. The app is now using those, not the ones it had before."
        }
    }

    /// A real switch changes the secrets; re-saving the same store moved nothing.
    public static func switchChangedSecrets(_ copied: String) -> Bool { copied != "unchanged" }

    public static func databaseSourceText(_ source: String) -> String {
        switch source {
        case "env": return "from the YARVIS_DATABASE_URL environment variable"
        case "configFile": return "from [database] url in server.toml"
        case "secretStore":
            return "from database_url in the secret store, which the server only falls back to. Move it to YARVIS_DATABASE_URL or [database] url in server.toml"
        default: return "by default, since neither YARVIS_DATABASE_URL nor [database] url in server.toml names one"
        }
    }

    /// What a finished GitHub sign-in says, or nil while it is still pending.
    public static func githubOutcome(_ status: GithubDeviceFlowStatus) -> String? {
        switch status.state {
        case "pending": return nil
        case "authorized": return "Signed in to GitHub\(githubWho(status))."
        case "denied": return "Sign-in was cancelled on GitHub."
        case "expired": return "The code expired before it was entered. Try again."
        default: return status.error ?? "GitHub sign-in failed."
        }
    }

    public static func githubWho(_ status: GithubDeviceFlowStatus) -> String {
        status.login.map { " as \($0)" } ?? ""
    }
}

// MARK: LLM providers

public enum ProvidersRules {
    /// What each capability tag means, shown as the checkbox's help.
    public static let capabilityHints: [String: String] = [
        "chat": "Can answer a chat turn — the model that thinks.",
        "stt": "Can turn recorded speech into text.",
        "tts": "Can speak text aloud.",
        "vision": "Can read images in a prompt.",
        "embed": "Can produce embedding vectors.",
        "decision": "Can answer a yes/no judgement, such as whether a tool call is safe to run unasked.",
        "reasoning": "Takes an effort level: how much it thinks before answering. Tag only models whose provider accepts it.",
    ]

    /// The tags to offer before the server's own list has loaded.
    public static let modelCapabilities = ["chat", "stt", "tts", "vision", "embed", "decision", "reasoning"]

    /// Every provider worth showing: the ones the server knows, plus any that
    /// only exist in the catalogue. Hiding a provider whose key was removed
    /// would leave its rows uneditable.
    public static func providerIds(providers: [ProviderInfo], catalog: ModelCatalog) -> [String] {
        var ids = providers.map(\.id)
        for id in catalog.defaults.keys.sorted() where !ids.contains(id) { ids.append(id) }
        for row in catalog.models where !ids.contains(row.providerId) { ids.append(row.providerId) }
        return ids
    }

    /// The rows to write before the first edit to a provider that has none.
    /// Saving one model alone would replace the whole default list with it.
    public static func materializedDefaults(providerId: String, defaults: [ModelInfo]) -> [ProviderModelInput] {
        defaults.enumerated().map { i, m in
            ProviderModelInput(providerId: providerId, modelId: m.id, capabilities: m.capabilities, sortOrder: i,
                               compactAtTokens: m.compactAtTokens.map { .some($0) })
        }
    }

    /// A row's capabilities with one toggled, or nil when that would leave it
    /// with none: a model that can do nothing shows in no picker.
    public static func toggled(_ capabilities: [String], _ capability: String) -> [String]? {
        let next = capabilities.contains(capability)
            ? capabilities.filter { $0 != capability }
            : capabilities + [capability]
        return next.isEmpty ? nil : next
    }

    /// The provider form's models with `id` added as a chat model, the common
    /// case. A blank or already listed id changes nothing.
    public static func adding(_ id: String, to models: [CustomProviderModel]) -> [CustomProviderModel] {
        let id = id.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !id.isEmpty, !models.contains(where: { $0.id == id }) else { return models }
        return models + [CustomProviderModel(id: id, capabilities: ["chat"])]
    }

    /// The server's bounds on a model's compaction threshold, in tokens.
    public static let thresholdRange: ClosedRange<Double> = 10_000...2_000_000

    /// The compaction threshold typed into a row. `.some(nil)` clears it back
    /// to the global setting; nil means there's nothing to save, either
    /// because it's unchanged or because the server would refuse it.
    public static func threshold(_ raw: String, saved: Double?) -> Double?? {
        let trimmed = raw.trimmingCharacters(in: .whitespaces)
        let value: Double?
        if trimmed.isEmpty {
            value = nil
        } else {
            guard let n = Double(trimmed), n.rounded() == n, thresholdRange.contains(n) else { return nil }
            value = n
        }
        return value == saved ? nil : .some(value)
    }

    /// A saved threshold as the row's field shows it: whole numbers without a
    /// trailing `.0`, anything else as stored.
    public static func thresholdText(_ tokens: Double?) -> String {
        guard let tokens else { return "" }
        if let whole = Int64(exactly: tokens) { return String(whole) }
        return String(tokens)
    }

    public static let apiKinds: [(value: String, label: String)] = [
        ("openai", "OpenAI Responses"),
        ("openai-chat", "OpenAI /chat/completions"),
        ("anthropic", "Anthropic Messages"),
        ("ollama", "Ollama (server URL, e.g. http://localhost:11434)"),
        ("systemone", "System One (decision models only)"),
    ]

    /// The custom provider form's input, or the web's refusal.
    public static func customProviderInput(name: String, baseUrl: String, apiKind: String,
                                           models: [CustomProviderModel],
                                           headerNames: [String]) -> Result<CustomProviderInput, SettingsFormError> {
        let input = CustomProviderInput(
            name: name.trimmingCharacters(in: .whitespacesAndNewlines),
            baseUrl: baseUrl.trimmingCharacters(in: .whitespacesAndNewlines),
            apiKind: apiKind,
            // A hand-edited entry can arrive with no tags, which the server would refuse to save.
            models: models.map { CustomProviderModel(id: $0.id.trimmingCharacters(in: .whitespacesAndNewlines),
                                                     capabilities: $0.capabilities) }
                .filter { !$0.id.isEmpty && !$0.capabilities.isEmpty },
            headerNames: trimmedList(headerNames))
        if input.name.isEmpty || input.baseUrl.isEmpty { return .failure(SettingsFormError("Name and base URL are required.")) }
        return .success(input)
    }

    /// Whether to offer a test, going by the provider's own tags. There is none
    /// for a model that only speaks or embeds, nor for speech-to-text on an API
    /// with no audio endpoint. The server picks the checks by the tags saved
    /// under Models when that list has the model enabled, so it can still refuse.
    public static func canTest(_ model: CustomProviderModel, apiKind: String) -> Bool {
        if apiKind == "systemone" { return true }
        let servesSpeech = apiKind == "openai" || apiKind == "openai-chat"
        return model.capabilities.contains { $0 == "chat" || $0 == "decision" || ($0 == "stt" && servesSpeech) }
    }

    /// One check's result as the web words it.
    public static func checkLine(_ result: ModelCheckResult) -> String {
        let labels = ["chat": "Chat", "decision": "Decision", "transcription": "Speech to text"]
        let label = labels[result.check] ?? result.check
        guard result.ok else { return "\(label): \(result.error ?? "failed")" }
        let answered = "\(label): answered in \(Int(result.latencyMs)) ms"
        guard let reply = result.reply, !reply.isEmpty else { return answered }
        return "\(answered) · “\(reply)”"
    }

    public static func apiKeyHelp(apiKind: String) -> String {
        apiKind == "anthropic" ? "Sent as the x-api-key header." : "Sent as Authorization: Bearer."
    }

    /// True when the saved decision model lost its `decision` tag or its key.
    /// The server ignores it then, which a picker showing "None" would hide.
    public static func decisionModelIsStale(_ selection: ModelSelection?, providers: [ProviderInfo]) -> Bool {
        guard let selection else { return false }
        guard let provider = providers.first(where: { $0.id == selection.provider }), provider.available else { return true }
        return !provider.models.contains { $0.id == selection.model }
    }

    /// Reads one option per line, as `value` or `value: what it means`.
    public static func parseOptions(_ text: String) -> [DecisionOption] {
        text.split(separator: "\n", omittingEmptySubsequences: false)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
            .map { line in
                guard let colon = line.firstIndex(of: ":") else { return DecisionOption(value: line) }
                let description = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
                return DecisionOption(value: line[..<colon].trimmingCharacters(in: .whitespaces),
                                      description: description.isEmpty ? nil : description)
            }
    }

    /// Whether the playground can ask: an input, something to judge by, and
    /// at least two options unless the specialist has its own.
    public static func playgroundReady(input: String, specialist: Specialist?, instructions: String,
                                       options: [DecisionOption]) -> Bool {
        let hasOwnChoices = !(specialist?.choices ?? []).isEmpty
        return !input.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && (specialist != nil || !instructions.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            && (hasOwnChoices || options.count >= 2)
    }
}

/// A form refusal, worded as the web shows it.
public struct SettingsFormError: Error, Equatable, LocalizedError {
    public var message: String
    public init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}

func trimmedList(_ items: [String]) -> [String] {
    items.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
}

// MARK: Tools & MCP

public enum ToolsRules {
    public static let policyHints: [String: String] = [
        "always": "Always loaded into the agent's context on every turn.",
        "search": "Not loaded by default; the agent finds it with search_tools and mounts it when needed.",
        "disabled": "Hidden from the agent entirely.",
    ]

    private static let ratingHint = "Runs without asking whatever is set here, because you confirmed it only reads and you trust its server. Change its risk to have it ask."

    public static func chatHint(_ tool: RegistryTool, server: McpServer?) -> String {
        if tool.approval == "auto" { return "Chat runs it without asking, on turns you typed rather than spoke." }
        return tool.runsByRating(on: server) ? ratingHint : "Chat asks you before every call to this tool."
    }

    public static func headsDownHint(_ tool: RegistryTool, server: McpServer?) -> String {
        if tool.runsByRating(on: server), !tool.headsDown { return ratingHint }
        if tool.effectiveRisk == .high {
            return "Heads-down mode always asks before a high-risk tool, even when it is allowed here."
        }
        if tool.headsDown {
            return "Heads-down mode calls it without asking, except for calls that always need you, such as a merge outside working hours."
        }
        return "Heads-down mode asks you before every call to this tool."
    }

    public enum RiskFilter: Hashable, Sendable {
        case any, risk(ToolRisk), unconfirmed

        public static let all: [RiskFilter] = [.any] + ToolRisk.allCases.map(RiskFilter.risk) + [.unconfirmed]

        public var label: String {
            switch self {
            case .any: return "Any risk"
            case .risk(let risk): return risk.label
            case .unconfirmed: return "Not confirmed"
            }
        }

        func matches(_ tool: RegistryTool) -> Bool {
            switch self {
            case .any: return true
            case .risk(let risk): return tool.effectiveRisk == risk
            case .unconfirmed: return ToolsRules.isUnconfirmed(tool)
            }
        }
    }

    /// The app suggested a rating the user hasn't confirmed.
    public static func isUnconfirmed(_ tool: RegistryTool) -> Bool {
        tool.suggestedRisk != nil && tool.confirmedRisk == nil
    }

    /// What the tool list is narrowed to.
    public struct ToolFilter: Sendable, Equatable {
        public var search = ""
        /// Nil for every server and the built-ins.
        public var serverId: String?
        public var risk = RiskFilter.any

        public init(search: String = "", serverId: String? = nil, risk: RiskFilter = .any) {
            self.search = search
            self.serverId = serverId
            self.risk = risk
        }

        private var wanted: String { search.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
        public var isOn: Bool { !wanted.isEmpty || serverId != nil || risk != .any }

        func matches(_ tool: RegistryTool) -> Bool {
            (serverId == nil || tool.serverId == serverId) && risk.matches(tool)
                && (wanted.isEmpty || "\(tool.name)\n\(tool.description)".lowercased().contains(wanted))
        }
    }

    public struct ToolGroup: Sendable, Equatable, Identifiable {
        public var id: String
        public var title: String
        public var tools: [RegistryTool]
        /// Only MCP tools have consent to set; a built-in's prompt depends on how the turn was composed.
        public var isMcp: Bool
        /// Nil for the built-ins, and for a server that is no longer listed.
        public var server: McpServer?

        /// Shown in the header, so a collapsed group still says which tools skip the prompt.
        public var allowances: [String] {
            guard isMcp else { return [] }
            let inChat = tools.filter { $0.approval == "auto" }.count
            let inHeadsDown = tools.filter(\.headsDown).count
            let byRating = tools.filter { $0.runsByRating(on: server) }.count
            return [(inChat, "allowed in chat"), (inHeadsDown, "allowed in heads-down"), (byRating, "run as confirmed read")]
                .filter { $0.0 > 0 }.map { "\($0.0) \($0.1)" }
        }
    }

    /// Built-ins first, then one group per MCP server in the order its first
    /// tool appears. Empty groups are dropped.
    public static func groups(_ tools: [RegistryTool], servers: [McpServer], filter: ToolFilter = ToolFilter()) -> [ToolGroup] {
        let byId = Dictionary(servers.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        let shown = tools.filter(filter.matches)
        var order: [String] = []
        var byServer: [String: [RegistryTool]] = [:]
        for t in shown where t.isMcp {
            guard let sid = t.serverId else { continue }
            if byServer[sid] == nil { order.append(sid) }
            byServer[sid, default: []].append(t)
        }
        let builtins = ToolGroup(id: "builtin", title: "Built-in", tools: shown.filter { !$0.isMcp }, isMcp: false)
        return ([builtins] + order.map {
            ToolGroup(id: "mcp:\($0)", title: byId[$0]?.name ?? "Unknown server", tools: byServer[$0] ?? [], isMcp: true,
                      server: byId[$0])
        }).filter { !$0.tools.isEmpty }
    }

    /// The ticked tools, each with the hash it had when ticked, so one that
    /// changes under the selection drops out of it.
    public struct ToolSelection: Sendable, Equatable {
        private var hashes: [String: String] = [:]

        public init() {}

        public func contains(_ tool: RegistryTool) -> Bool { hashes[tool.id] == tool.contentHash }

        public mutating func set(_ tools: [RegistryTool], _ on: Bool) {
            for tool in tools { hashes[tool.id] = on ? tool.contentHash : nil }
        }

        /// The ticked tools in `groups`. One the filter hides isn't acted on.
        public func picked(in groups: [ToolGroup]) -> [RegistryTool] {
            groups.filter(\.isMcp).flatMap(\.tools).filter(contains)
        }
    }

    /// What the bulk buttons set, in the order they show.
    public static let bulkActions: [(label: String, consent: ToolConsent)] = [
        ("Allow in chat", ToolConsent(chat: "auto")),
        ("Allow in heads-down", ToolConsent(headsDown: true)),
        ("Allow in both", ToolConsent(chat: "auto", headsDown: true)),
        ("Ask everywhere", ToolConsent(chat: "ask", headsDown: false)),
    ]

    /// The tools that went back to asking because their server changed them.
    public static func resetTools(_ tools: [RegistryTool]) -> [RegistryTool] {
        tools.filter { $0.resetChat || $0.resetHeadsDown }
    }

    public static func wasAllowedIn(_ tool: RegistryTool) -> String {
        if tool.resetChat && tool.resetHeadsDown { return "chat and heads-down" }
        return tool.resetChat ? "chat" : "heads-down"
    }

    /// Settles the reset tools, setting each kind of consent only on the tools that lost it.
    public static func resetDecision(_ tools: [RegistryTool], allow: Bool) -> [ToolChange] {
        let chat = tools.filter(\.resetChat)
        let headsDown = tools.filter(\.resetHeadsDown)
        return [ToolChange.consent(chat, ToolConsent(chat: allow ? "auto" : "ask")),
                ToolChange.consent(headsDown, ToolConsent(headsDown: allow))].filter { !$0.tools.isEmpty }
    }

    public static func resetTitle(_ count: Int) -> String {
        "\(count == 1 ? "1 tool asks" : "\(count) tools ask") again, because the server changed what it says the tool does or takes."
    }

    /// Nil when every tool was changed.
    public static func skippedLine(_ names: [String]) -> String? {
        guard !names.isEmpty else { return nil }
        return "Not changed, because they or their suggested risk changed, or the server removed them, since this list was read: "
            + "\(names.map(showInvisible).joined(separator: ", ")). Check them in the list and try again."
    }

    /// The `claude mcp add` line that registers Yarvis's own endpoint by hand.
    public static func claudeAddCommand(_ e: McpEndpoint) -> String {
        "claude mcp add --transport http yarvis \(e.url) --header \"Authorization: Bearer \(e.token)\""
    }

    /// Width of the mask standing in for the token; unrelated to its real length.
    public static let tokenMask = String(repeating: "•", count: 32)

    /// The MCP server form's input, or the web's refusal.
    public static func mcpServerInput(name: String, transport: String, url: String, command: String, args: [String],
                                      headerNames: [String], oauth: Bool, oauthScope: String)
        -> Result<McpServerInput, SettingsFormError> {
        let http = transport == "http"
        let useOAuth = http && oauth
        let scope = oauthScope.trimmingCharacters(in: .whitespacesAndNewlines)
        let input = McpServerInput(
            name: name.trimmingCharacters(in: .whitespacesAndNewlines),
            transport: transport,
            url: http ? url.trimmingCharacters(in: .whitespacesAndNewlines) : nil,
            command: http ? nil : command.trimmingCharacters(in: .whitespacesAndNewlines),
            args: http ? [] : trimmedList(args),
            headerNames: http ? trimmedList(headerNames) : [],
            oauth: useOAuth,
            oauthScope: useOAuth && !scope.isEmpty ? scope : nil)
        if input.name.isEmpty { return .failure(SettingsFormError("Name is required.")) }
        if http, input.url?.isEmpty ?? true { return .failure(SettingsFormError("HTTP servers need a URL.")) }
        if !http, input.command?.isEmpty ?? true { return .failure(SettingsFormError("Stdio servers need a command.")) }
        return .success(input)
    }

    /// The line under a server's name: its URL, or its command and arguments.
    public static func serverTarget(_ s: McpServer) -> String {
        s.transport == "http" ? (s.url ?? "") : "\(s.command ?? "") \((s.args ?? []).joined(separator: " "))"
    }

    /// The status line after Connect.
    public static func connectionLine(_ r: McpRefreshResult) -> String {
        if r.needsAuthorization == true { return "Authorization required." }
        if let error = r.error { return "Connection failed: \(error)" }
        return "\(r.connected ? "Connected" : "Disconnected") · \(r.toolCount ?? 0) tools"
    }

    public static func oauthHelp(_ status: McpServerStatus.OAuth?, authorizing: Bool) -> String {
        if status?.authorized == true {
            return status?.scope.map { "Granted: \($0)" }
                ?? "Tokens are stored in the macOS Keychain and refresh on their own."
        }
        return authorizing
            ? "Waiting for you to finish signing in in the browser…"
            : "Opens your browser to sign in. Yarvis registers itself with the server the first time."
    }

    /// How long to watch for an authorization to land before giving up on it.
    public static let authorizePollInterval: Duration = .seconds(2)
    public static let authorizePollAttempts = 60
}

// MARK: Repositories

public struct PlaybookField: Sendable, Equatable, Identifiable {
    public var key: String
    public var label: String
    public var hint: String
    /// Shown only for a repo that builds on Linux.
    public var containerOnly = false
    public var id: String { key }
}

public enum ReposRules {
    /// Mirrors the server's `MAX_PLAYBOOK_CHARS`.
    public static let playbookMaxChars = 4000

    public static let playbookFields: [PlaybookField] = [
        PlaybookField(key: "buildAndTest", label: "Build and test",
                      hint: "How to build, lint and run tests locally beyond the setup script, and which commands are slow or flaky."),
        PlaybookField(key: "tooling", label: "Tooling",
                      hint: "Tools to use here and what each is for: CLIs, internal dashboards, MCP servers by name."),
        PlaybookField(key: "testEnvironment", label: "Test environment",
                      hint: "What to test a change against and how: a URL, how to get a test user, how to seed data. "
                        + "Factory builders try each acceptance criterion there before they report done."),
        PlaybookField(key: "containerSetup", label: "Container setup",
                      hint: "A shell script run as root, with the network on, when this repo's container image is built: system packages, toolchain versions, services its tests need. Package install scripts run only if this script runs them. Don't put secrets here: what it installs stays in an image every builder for this repo runs.",
                      containerOnly: true),
        PlaybookField(key: "ci", label: "CI", hint: "How to handle failing or flaky checks."),
        PlaybookField(key: "pickReviewer", label: "Pick a reviewer", hint: "Who should review a PR here, and how to choose."),
        PlaybookField(key: "feedback", label: "Review feedback", hint: "How to handle review comments and change requests."),
        PlaybookField(key: "reviewBeforeMerge", label: "Review before merge",
                      hint: "What must be true of the review before merging: approvals, checks, sign-offs."),
        PlaybookField(key: "testStaging", label: "Test in staging", hint: "How to check a change once it is on staging."),
        PlaybookField(key: "merge", label: "Merge", hint: "How to merge, e.g. squash or a merge queue. The merge rules still apply."),
        PlaybookField(key: "deploy", label: "Deploy", hint: "The manual steps to deploy, if it isn't automatic."),
        PlaybookField(key: "monitorDeploy", label: "Monitor the deploy", hint: "What to watch while a deploy rolls out."),
        PlaybookField(key: "monitorProduction", label: "Monitor production", hint: "What to watch in production after a deploy."),
        PlaybookField(key: "testProduction", label: "Test in production", hint: "How to check a change is working in production."),
        PlaybookField(key: "revert", label: "Revert", hint: "How to back a change out when it goes wrong."),
        PlaybookField(key: "verify", label: "Verify a PR",
                      hint: "What to check on a PR here. Runs as the Playbook verification check."),
    ]

    public static func playbookFields(for d: Draft?) -> [PlaybookField] {
        playbookFields.filter { d?.containerBuilds == true || !$0.containerOnly }
    }

    public static let githubIdentityChoices: [(value: String, label: String)] = [
        ("user", "Your GitHub login"),
        ("app", "The yarvis GitHub App"),
    ]

    /// The report sections a repo can pick, in report order, with their
    /// Settings labels; mirrors the web's `REPORT_SECTIONS` and `SECTION_LABEL`.
    public static let reportSections: [(key: String, label: String)] = [
        ("summary", "Summary and must-read files"),
        ("changeMap", "Change map"),
        ("claims", "Claim ledger"),
        ("risk", "Risk"),
        ("malice", "Malicious intent"),
        ("security", "Security"),
        ("rollout", "Rollout"),
        ("externalServices", "External services"),
        ("bugs", "Bugs"),
        ("tests", "Test quality"),
        ("complexity", "Complexity"),
        ("performance", "Performance"),
        ("comments", "Comment quality"),
        ("observability", "Observability"),
        ("quality", "Code quality"),
        ("repoVerify", "Repo verification"),
        ("playbookVerify", "Playbook verification"),
        ("improvements", "Improvements"),
        ("approach", "Simpler approach"),
        ("flow", "Flow diagram"),
    ]

    /// The checks that follow instructions written for the repo, which run only once ticked.
    public static let repoSections = ["repoVerify", "playbookVerify"]

    /// What runs when nothing is picked: everything but the diagram, the simpler-approach rating and the repo's own checks.
    public static let defaultSections = reportSections.map(\.key).filter {
        $0 != "flow" && $0 != "approach" && !repoSections.contains($0)
    }

    /// `picked` with `section` flipped, in report order. Toggling from the
    /// defaults starts from them, so the first tick doesn't drop the rest.
    public static func toggled(_ picked: [String]?, _ section: String) -> [String] {
        let shown = picked ?? defaultSections
        return reportSections.map(\.key).filter { $0 == section ? !shown.contains($0) : shown.contains($0) }
    }

    public static let trackerChoices: [(value: String, label: String)] = [
        ("", "Not set"),
        ("github", "GitHub issues"),
        ("azure-boards", "Azure Boards"),
        ("jira", "JIRA"),
    ]

    public static func trackerLabel(_ t: RepoTracker) -> String {
        switch t.provider {
        case "github": return "GitHub issues"
        case "azure-boards": return "Azure Boards · \(t.project ?? "")\(t.areaPath.map { " · \($0)" } ?? "")"
        case "jira": return "JIRA · \(t.projectKey ?? "")"
        default: return t.provider
        }
    }

    /// The repo form's draft. Each tracker's fields are kept apart so
    /// switching the provider back and forth doesn't lose what was typed.
    public struct Draft: Sendable, Equatable {
        public var id: String?
        public var name = ""
        public var cloneUrl = ""
        public var setupScript = ""
        public var runScript = ""
        public var pullIssues = false
        /// "" for no tracker.
        public var trackerProvider = ""
        public var azureProject = ""
        public var azureAreaPath = ""
        public var jiraProjectKey = ""
        public var playbooks: [String: String] = [:]
        /// Nil keeps Yarvis's default checks, which change with the app.
        public var verificationChecks: [String]?
        public var decisionChecks: [DecisionCheckDraft] = []
        /// `user` or `app`.
        public var githubIdentity = "user"
        /// "" for no floor.
        public var minBuilderIsolation = ""
        public var containerBuilds = false
        /// The repo as it was when the form opened; nil for a new one.
        fileprivate private(set) var opened: Repo?
        /// What a failed save sent that the server may have stored anyway, so
        /// the next save sends these again, put back or not.
        fileprivate private(set) var maybeStoredFields: Set<String> = []
        fileprivate private(set) var maybeStoredPlaybooks: Set<String> = []

        public mutating func recordMaybeStored(_ update: RepoInput) {
            maybeStoredFields.formUnion(Set(update.allFields.keys).subtracting(update.unchanged))
            maybeStoredPlaybooks.formUnion(update.editedPlaybooks)
        }

        /// Only a repo that builds as the yarvis GitHub App can require signatures.
        public var buildsAsApp: Bool { githubIdentity == "app" }
        public var requireSignedApproval = false

        /// One path per line.
        public var protectedPaths = ""
        public var envTemplate = ""
        public var envPath = ""
        /// As typed; "" keeps the file until archive.
        public var envTtlMinutes = ""

        public init() {}

        public init(_ r: Repo) {
            opened = r
            id = r.id
            name = r.name
            cloneUrl = r.cloneUrl
            setupScript = r.setupScript ?? ""
            runScript = r.runScript ?? ""
            pullIssues = r.pullIssues ?? false
            trackerProvider = r.tracker?.provider ?? ""
            azureProject = r.tracker?.provider == "azure-boards" ? r.tracker?.project ?? "" : ""
            azureAreaPath = r.tracker?.provider == "azure-boards" ? r.tracker?.areaPath ?? "" : ""
            jiraProjectKey = r.tracker?.provider == "jira" ? r.tracker?.projectKey ?? "" : ""
            playbooks = r.playbooks ?? [:]
            verificationChecks = r.verificationChecks
            decisionChecks = (r.decisionChecks ?? []).map(DecisionCheckDraft.init)
            githubIdentity = r.githubIdentity ?? "user"
            minBuilderIsolation = r.minBuilderIsolation ?? ""
            containerBuilds = r.containerBuilds ?? false
            requireSignedApproval = r.requireSignedApproval ?? false
            protectedPaths = (r.protectedPaths ?? []).joined(separator: "\n")
            envTemplate = r.envTemplate ?? ""
            envPath = r.envPath ?? ""
            envTtlMinutes = r.envTtlMinutes.map(String.init) ?? ""
        }
    }

    /// What Save sets the signed-approval requirement to, or nil when the user
    /// left it alone and no failed save may have stored it. Taking the repo off
    /// the app turns it off. Another device can change it while the form is
    /// open, so only a difference from the value the form opened with counts as
    /// the user's edit.
    static func signingChange(_ d: Draft, latest: Repo) -> Bool? {
        // A repo another device moved onto the app isn't this form's to turn off.
        let leavesApp = latest.githubIdentity == "app"
            && (d.opened?.githubIdentity == "app" || d.maybeStoredFields.contains("githubIdentity"))
        guard d.buildsAsApp || leavesApp else { return nil }
        let required = d.buildsAsApp && d.requireSignedApproval
        let edited = required != (d.opened?.requireSignedApproval ?? false)
        return edited || d.maybeStoredFields.contains("requireSignedApproval") ? required : nil
    }

    /// A refused save, saying so when another device turned the signed-approval
    /// requirement on since the form opened. The server's refusal says to turn
    /// off a setting this form shows as off.
    static func explained(_ error: any Error, _ d: Draft, latest: Repo) -> any Error {
        guard case YarvisError.http(400, _, _) = error, let opened = d.opened,
              opened.requireSignedApproval != true, latest.requireSignedApproval == true else { return error }
        return SettingsFormError("\(error.localizedDescription). Require a signed approval was turned on somewhere "
            + "else after you opened this form. Cancel and edit the repo again to change it.")
    }

    /// What saving an open repo sends: only what the user changed, so an old
    /// form can't undo a change made elsewhere. `latest` is the repo as the
    /// server has it now. A save replaces every playbook, so the ones the
    /// user left alone come from there.
    public static func update(_ d: Draft, latest: Repo) -> Result<RepoInput, SettingsFormError> {
        input(d).map { edited in
            guard let opened = d.opened else { return edited }
            let before = fields(Draft(opened)), beforeFields = before.allFields
            var changes = edited
            changes.unchanged = Set(edited.allFields.filter { beforeFields[$0.key] == $0.value }.keys)
                .subtracting(d.maybeStoredFields)
            let playbooks = edited.playbooks.filter {
                before.playbooks[$0.key] != $0.value || d.maybeStoredPlaybooks.contains($0.key)
            }
            changes.editedPlaybooks = Set(playbooks.keys)
            changes.playbooks = (latest.playbooks ?? [:]).merging(playbooks) { $1 }
            changes.requireSignedApproval = signingChange(d, latest: latest)
            return changes
        }
    }

    /// The whole form as the server takes it, or the web's refusal. A new repo
    /// sends this, and an open one sends `update`.
    public static func input(_ d: Draft) -> Result<RepoInput, SettingsFormError> {
        let input = fields(d)
        if input.cloneUrl.isEmpty { return .failure(SettingsFormError("A clone URL is required.")) }
        if input.tracker?.provider == "azure-boards", input.tracker?.project?.isEmpty != false {
            return .failure(SettingsFormError("An Azure Boards project is required."))
        }
        if input.tracker?.provider == "jira", input.tracker?.projectKey?.isEmpty != false {
            return .failure(SettingsFormError("A JIRA project key is required."))
        }
        if d.verificationChecks?.isEmpty == true {
            return .failure(SettingsFormError("Pick at least one verification check, or use Yarvis's defaults"))
        }
        if input.envTtlMinutes == nil, !d.envTtlMinutes.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return .failure(SettingsFormError("The env file's time limit must be a whole number of minutes, or blank."))
        }
        return .success(input)
    }

    /// The form's fields, without checking them.
    private static func fields(_ d: Draft) -> RepoInput {
        let trim = { (s: String) in s.trimmingCharacters(in: .whitespacesAndNewlines) }
        let tracker: RepoTracker?
        switch d.trackerProvider {
        case "github":
            tracker = RepoTracker(provider: "github")
        case "azure-boards":
            let area = trim(d.azureAreaPath)
            tracker = RepoTracker(provider: "azure-boards", project: trim(d.azureProject),
                                  areaPath: area.isEmpty ? nil : area)
        case "jira":
            tracker = RepoTracker(provider: "jira", projectKey: trim(d.jiraProjectKey))
        default:
            tracker = nil
        }
        // Every field is sent, blank included, as the web does: the server
        // stores only playbooks with text.
        // A save replaces every playbook, so one this form doesn't show is sent back as it was.
        let playbooks = d.playbooks.merging(playbookFields.map { ($0.key, d.playbooks[$0.key] ?? "") }) { $1 }
        return RepoInput(
            cloneUrl: trim(d.cloneUrl),
            name: trim(d.name).isEmpty ? nil : trim(d.name),
            setupScript: trim(d.setupScript).isEmpty ? nil : trim(d.setupScript),
            runScript: trim(d.runScript).isEmpty ? nil : trim(d.runScript),
            pullIssues: d.pullIssues,
            tracker: tracker,
            playbooks: playbooks,
            verificationChecks: d.verificationChecks,
            decisionChecks: d.decisionChecks.filter { !$0.off }.map(\.check),
            protectedPaths: d.id == nil ? nil : d.protectedPaths.split(whereSeparator: \.isNewline).map(String.init),
            envTemplate: trim(d.envTemplate).isEmpty ? nil : trim(d.envTemplate),
            envPath: trim(d.envPath).isEmpty ? nil : trim(d.envPath),
            envTtlMinutes: Int(trim(d.envTtlMinutes)).flatMap { $0 > 0 ? $0 : nil },
            factory: d.id == nil ? nil : RepoFactoryInput(
                githubIdentity: d.githubIdentity,
                minBuilderIsolation: d.minBuilderIsolation.isEmpty ? nil : d.minBuilderIsolation,
                containerBuilds: d.containerBuilds))
    }

    // MARK: Terminals

    /// The session cap typed into Terminals: nil for the default, or the web's refusal.
    public static func ptyCap(_ raw: String, maxConfigurable: Int?) -> Result<Int?, SettingsFormError> {
        let trimmed = raw.trimmingCharacters(in: .whitespaces)
        if trimmed.isEmpty { return .success(nil) }
        guard let n = Int(trimmed), n >= 1 else {
            return .failure(SettingsFormError("Enter a whole number of 1 or more, or leave it blank for the default."))
        }
        if let max = maxConfigurable, n > max {
            return .failure(SettingsFormError("The highest supported limit is \(max)."))
        }
        return .success(n)
    }

    // MARK: Agent

    /// Slash commands as the field shows them: `/a /b`.
    public static func formatCommands(_ names: [String]?) -> String {
        (names ?? []).map { "/\($0)" }.joined(separator: " ")
    }

    /// The field split on spaces and commas. A leading `/` is kept, as the web
    /// sends it, and the core strips it.
    public static func parseCommands(_ text: String) -> [String] {
        text.split(whereSeparator: { $0.isWhitespace || $0 == "," }).map(String.init)
    }

    public static let builtinHarnessId = "claude"

    /// What a new harness of each kind starts with, in the order the Add buttons show them.
    public static let harnessPresets: [(kind: String, label: String, command: String)] = [
        ("claude-code", "Claude Code", "claude --permission-mode auto"),
        ("pi", "Pi", "pi"),
        ("opencode", "OpenCode", "opencode"),
        ("custom", "Custom command", ""),
    ]

    public static func harnessKindLabel(_ kind: String) -> String {
        harnessPresets.first { $0.kind == kind }?.label ?? kind
    }

    /// Parses `KEY=value` lines. A line without `=` is kept as a key with an
    /// empty value, so the core reports the bad name instead of it vanishing.
    public static func parseEnv(_ text: String) -> [String: String] {
        var env: [String: String] = [:]
        for line in text.split(separator: "\n", omittingEmptySubsequences: false) {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed.isEmpty { continue }
            if let eq = trimmed.firstIndex(of: "=") {
                env[trimmed[..<eq].trimmingCharacters(in: .whitespaces)] = String(trimmed[trimmed.index(after: eq)...])
            } else {
                env[trimmed] = ""
            }
        }
        return env
    }

    public static func formatEnv(_ env: [String: String]?) -> String {
        (env ?? [:]).sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: "\n")
    }

    /// An id derived from a name, made unique against the ids already taken.
    public static func harnessId(for name: String, taken: [String]) -> String {
        var base = ""
        var lastDash = false
        for ch in name.lowercased() {
            if ch.isASCII && (ch.isLetter || ch.isNumber) {
                base.append(ch)
                lastDash = false
            } else if !lastDash {
                base.append("-")
                lastDash = true
            }
        }
        base = String(base.trimmingCharacters(in: CharacterSet(charactersIn: "-")).prefix(32))
        if base.isEmpty { base = "harness" }
        var id = base
        var n = 2
        while taken.contains(id) || id == builtinHarnessId {
            id = "\(base)-\(n)"
            n += 1
        }
        return id
    }

    /// A harness as edited: env and secret names as text, so a half-typed
    /// line isn't dropped before the user finishes it.
    public struct HarnessDraft: Sendable, Equatable, Identifiable {
        /// Stable row identity. Rows can't be keyed by id, which is editable.
        public var rowId = UUID()
        /// The id this row was saved under, or nil before its first save. A
        /// saved id can't change: its secret values are stored under it.
        public var savedId: String?
        public var id: String
        public var name: String
        public var kind: String
        public var command: String
        public var promptArgs = ""
        public var envText = ""
        public var secretEnvText = ""
        public var assistantMayUse = false

        public init(id: String, name: String, kind: String, command: String) {
            self.id = id
            self.name = name
            self.kind = kind
            self.command = command
        }

        public init(_ h: HarnessConfig, rowId: UUID = UUID()) {
            self.rowId = rowId
            savedId = h.id
            id = h.id
            name = h.name
            kind = h.kind
            command = h.command
            promptArgs = h.promptArgs ?? ""
            envText = ReposRules.formatEnv(h.env)
            secretEnvText = (h.secretEnv ?? []).joined(separator: " ")
            assistantMayUse = h.assistantMayUse == true
        }

        public var config: HarnessConfig {
            let trim = { (s: String) in s.trimmingCharacters(in: .whitespacesAndNewlines) }
            return HarnessConfig(
                id: trim(id), name: trim(name), kind: kind, command: trim(command),
                promptArgs: trim(promptArgs).isEmpty ? nil : trim(promptArgs),
                env: ReposRules.parseEnv(envText),
                secretEnv: secretEnvText.split(whereSeparator: { $0.isWhitespace || $0 == "," }).map(String.init),
                assistantMayUse: assistantMayUse)
        }
    }

    /// A new harness row of `kind`. Saved ids count as taken even once their
    /// row is removed: until the next save, a new harness under one would
    /// keep the old one's secrets.
    public static func newHarness(kind: String, drafts: [HarnessDraft], stored: [HarnessConfig]) -> HarnessDraft {
        let preset = harnessPresets.first { $0.kind == kind } ?? harnessPresets[3]
        return HarnessDraft(id: harnessId(for: preset.label, taken: drafts.map(\.id) + stored.map(\.id)),
                            name: preset.label, kind: kind, command: preset.command)
    }
}

// MARK: Disk space

/// Mirrors `DiskSection.tsx`, except that a save keeps unsaved edits to the
/// other fields, which the web resets.
public enum DiskRules {
    public static let help = "Each workspace builds in its own folders, so many agents at once can fill the disk. Below the warning line the attention bell tells you; below the pause line new agent sessions don't start until space recovers. Terminals always open."

    /// How many of the largest build folders the scan lists.
    public static let listedFolders = 15

    public enum Level: Sendable, Equatable { case ok, warning, critical }

    /// A volume's level against the thresholds; a zero threshold is off.
    public static func level(_ availableBytes: Int64, _ thresholds: DiskStatus.Thresholds) -> Level {
        if availableBytes < thresholds.criticalBytes { return .critical }
        if availableBytes < thresholds.warningBytes { return .warning }
        return .ok
    }

    public static func formatGb(_ bytes: Int64) -> String {
        String(format: "%.1f GB", Double(bytes) / 1e9)
    }

    /// A whole number of GB, or nil for a blank field.
    public static func parseGb(_ raw: String, label: String) -> Result<Int?, SettingsFormError> {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return .success(nil) }
        guard let number = Double(trimmed), let value = Int(exactly: number), value >= 0 else {
            return .failure(SettingsFormError("\(label): enter a whole number of GB, or leave it blank for the default."))
        }
        return .success(value)
    }

    /// The shared Cargo folder to save; a blank field turns it off.
    public static func cargoFolder(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    /// The section's fields as typed. Each save adopts only its own fields, so
    /// it keeps an unsaved edit to the others.
    public struct Drafts: Sendable, Equatable {
        public var warning = ""
        public var critical = ""
        public var sharedCargo = ""

        public init() {}

        public mutating func adoptThresholds(_ saved: CoreSettings) {
            warning = saved.diskWarningFreeGb.map(String.init) ?? ""
            critical = saved.diskCriticalFreeGb.map(String.init) ?? ""
        }

        public mutating func adoptSharedCargo(_ saved: CoreSettings) {
            sharedCargo = saved.sharedCargoTargetDir ?? ""
        }
    }

    private static func countLabel(_ n: Int) -> String {
        "\(n) build folder\(n == 1 ? "" : "s")"
    }

    /// What one Clean click asks to delete, as the scan found it. The request
    /// names only the workspaces; the server finds their folders again, so
    /// what it removes can differ from the count and size shown here.
    public struct CleanPlan: Sendable, Equatable {
        public var folderCount: Int
        public var bytes: Int64
        public var workspaceIds: [String]

        /// Takes every cleanable folder of the scan, listed or not.
        public init(_ scan: BuildFolderScan) {
            let cleanable = scan.folders.filter { $0.cleanReason != nil }
            folderCount = cleanable.count
            bytes = cleanable.reduce(0) { $0 + $1.bytes }
            var seen = Set<String>()
            workspaceIds = cleanable.map(\.workspaceId).filter { seen.insert($0).inserted }
        }

        public var buttonLabel: String {
            "Clean \(DiskRules.countLabel(folderCount)) of archived or merged workspaces (\(DiskRules.formatGb(bytes)))"
        }

        public var confirmation: String {
            "Delete \(DiskRules.countLabel(folderCount)) (\(DiskRules.formatGb(bytes))) from archived or merged workspaces? They are build caches; the next build in that workspace recreates them."
        }
    }

    public static func cleanNotice(_ outcome: CleanOutcome) -> String {
        let failed = outcome.errors.isEmpty ? "" : " \(outcome.errors.count) couldn't be removed."
        return "Removed \(countLabel(outcome.removed.count)), freeing \(formatGb(outcome.freedBytes)).\(failed)"
    }
}

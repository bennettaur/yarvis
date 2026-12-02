import Foundation
import Testing
@testable import YarvisClient

private func client(_ status: Int = 200, _ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

/// A client whose answers come from `answer`, given each request's path.
private func scripted(_ answer: @escaping @Sendable (String) -> (Int, String)) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { req, _ in
        let (status, body) = answer(req.url?.path ?? "")
        return (status, json(body))
    }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func sent(_ id: String, _ n: Int = 0) throws -> (method: String?, path: String?, query: String?, body: JSONValue?) {
    let all = StubProtocol.recorded(id)
    try #require(all.count > n)
    let (req, body) = all[n]
    return (req.httpMethod, req.url?.path, req.url?.query, bodyJSON(body))
}

@Suite struct CoreSettingsAPITests {
    @Test func readsSettingsAndToleratesMissingFields() async throws {
        let (c, id) = client(200, #"{"maxPtySessions":null,"defaultMaxPtySessions":32,"secretBackend":"onepassword","future":1}"#)
        let s = try await c.coreSettings()
        #expect(s.defaultMaxPtySessions == 32 && s.maxPtySessions == nil && s.secretBackend == "onepassword")
        let r = try sent(id)
        #expect(r.method == "POST" && r.path == "/api/core/get_settings")
    }

    @Test func switchesTheSecretBackend() async throws {
        let (c, id) = client(200, #"{"settings":{"secretBackend":"onepassword"},"copied":"secrets"}"#)
        let result = try await c.setSecretBackend("onepassword", vault: "Private", item: nil)
        #expect(result.copied == "secrets" && result.settings.secretBackend == "onepassword")
        let r = try sent(id)
        #expect(r.path == "/api/core/set_secret_backend")
        #expect(r.body == .object(["backend": .string("onepassword"), "vault": .string("Private"), "item": .null]))
    }

    @Test func secretWritesNameTheKeyAndNeverReadAValue() async throws {
        let (c, id) = client(204, "")
        try await c.setSecret("github_token", value: "ghp_x")
        try await c.deleteSecret("github_token")
        #expect(try sent(id, 0).body == .object(["key": .string("github_token"), "value": .string("ghp_x")]))
        #expect(try sent(id, 1).path == "/api/core/delete_secret")
        let (list, _) = client(200, #"[{"key":"github_token","present":true}]"#)
        #expect(try await list.secretStatus() == [SecretStatus(key: "github_token", present: true)])
    }

    @Test func clearingAnIntegrationSettingSendsNull() async throws {
        let (c, id) = client(200, "{}")
        _ = try await c.setIntegrationSetting("set_jira_email", nil)
        let r = try sent(id)
        #expect(r.path == "/api/core/set_jira_email" && r.body == .object(["value": .null]))
    }

    @Test func databaseInfoMayBeNull() async throws {
        let (c, _) = client(200, "null")
        #expect(try await c.databaseInfo() == nil)
    }

    @Test func savesHarnessesWithTheirFullShape() async throws {
        let (c, id) = client(200, "{}")
        let h = HarnessConfig(id: "pi", name: "Pi", kind: "pi", command: "pi", env: ["A": "1"], secretEnv: ["KEY"])
        _ = try await c.setAgentHarnesses([h], defaultHarness: nil)
        let r = try sent(id)
        #expect(r.body?["defaultHarness"] == .null)
        #expect(r.body?["harnesses"] == .array([.object([
            "id": .string("pi"), "name": .string("Pi"), "kind": .string("pi"), "command": .string("pi"),
            "promptArgs": .null, "env": .object(["A": .string("1")]), "secretEnv": .array([.string("KEY")]),
            "assistantMayUse": .bool(false),
        ])]))
    }

    @Test func storesAHarnessSecretValue() async throws {
        let (c, id) = client(204, "")
        try await c.setAgentHarnessSecret(harnessId: "pi", key: "KEY", value: "v")
        let r = try sent(id)
        #expect(r.path == "/api/core/set_agent_harness_secret")
        #expect(r.body == .object(["harnessId": .string("pi"), "key": .string("KEY"), "value": .string("v")]))
    }

    @Test func providerSecretWritesNameTheSlot() async throws {
        let (c, id) = client(204, "")
        try await c.setCustomProviderSecret(providerId: "p1", slot: "header:X-Team", value: "t")
        try await c.deleteCustomProviderSecret(providerId: "p1", slot: "apiKey")
        let set = try sent(id, 0)
        #expect(set.path == "/api/core/set_custom_provider_secret")
        #expect(set.body == .object(["providerId": .string("p1"), "slot": .string("header:X-Team"), "value": .string("t")]))
        let delete = try sent(id, 1)
        #expect(delete.path == "/api/core/delete_custom_provider_secret")
        #expect(delete.body == .object(["providerId": .string("p1"), "slot": .string("apiKey")]))
    }

    @Test func mcpSecretWritesNameTheSlot() async throws {
        let (c, id) = client(204, "")
        try await c.setMcpSecret(serverId: "s1", slot: "env:TOKEN", value: "t")
        try await c.deleteMcpSecret(serverId: "s1", slot: "header:Authorization")
        let set = try sent(id, 0)
        #expect(set.path == "/api/core/set_mcp_secret")
        #expect(set.body == .object(["serverId": .string("s1"), "slot": .string("env:TOKEN"), "value": .string("t")]))
        let delete = try sent(id, 1)
        #expect(delete.path == "/api/core/delete_mcp_secret")
        #expect(delete.body == .object(["serverId": .string("s1"), "slot": .string("header:Authorization")]))
    }

    @Test func clearsAHarnessSecretWithNull() async throws {
        let (c, id) = client(204, "")
        try await c.setAgentHarnessSecret(harnessId: "pi", key: "KEY", value: nil)
        #expect(try sent(id).body == .object(["harnessId": .string("pi"), "key": .string("KEY"), "value": .null]))
    }

    @Test func restartWaitsForANewSidecar() async throws {
        let polls = Counter()
        let (c, id) = scripted { path in
            if path.hasSuffix("/restart_sidecar") { return (204, "") }
            // The baseline, then the old process still answering, then the new one.
            polls.bump()
            switch polls.value {
            case 1: return (200, #"{"uptimeMs":5000,"ready":true}"#)
            case 2: return (200, #"{"uptimeMs":5200,"ready":true}"#)
            case 3: return (503, "{}")
            default: return (200, #"{"uptimeMs":40,"ready":true}"#)
            }
        }
        try await c.restartSidecarAndWait(interval: .milliseconds(1))
        let paths = StubProtocol.recorded(id).map { $0.0.url?.path ?? "" }
        #expect(paths.first == "/api/sidecar/health")
        #expect(paths[1] == "/api/core/restart_sidecar")
        #expect(paths.count == 5)
    }

    @Test func restartGivesUpWhenTheSidecarNeverComesBack() async throws {
        let (c, _) = scripted { path in path.hasSuffix("/restart_sidecar") ? (204, "") : (503, "{}") }
        await #expect(throws: SidecarNotReady.self) {
            try await c.restartSidecarAndWait(timeout: .milliseconds(30), interval: .milliseconds(5))
        }
    }
}

@Suite struct SettingsSidecarAPITests {
    @Test func readsTheModelCatalog() async throws {
        let (c, id) = client(200, """
        {"capabilities":["chat","tts"],"defaults":{"anthropic":[{"id":"m1","capabilities":["chat"]}]},
         "models":[{"id":"r1","providerId":"gemini","modelId":"g","capabilities":["chat"],"enabled":true,"sortOrder":0,"compactAtTokens":90000}]}
        """)
        let catalog = try await c.modelCatalog()
        #expect(catalog.defaults["anthropic"]?.first?.id == "m1")
        #expect(catalog.models.first?.compactAtTokens == 90000)
        #expect(try sent(id).path == "/api/sidecar/api/model-catalog")
    }

    @Test func savingAModelSendsOnlyTheFieldsGiven() async throws {
        let (c, id) = client(200, "{}")
        try await c.saveProviderModel(ProviderModelInput(providerId: "p", modelId: "m", capabilities: ["chat"]))
        try await c.saveProviderModel(ProviderModelInput(providerId: "p", modelId: "m", capabilities: ["chat"],
                                                         sortOrder: 2, compactAtTokens: .some(nil)))
        let first = try sent(id, 0)
        #expect(first.method == "PUT")
        #expect(first.body == .object(["providerId": .string("p"), "modelId": .string("m"),
                                       "capabilities": .array([.string("chat")])]))
        #expect(try sent(id, 1).body?["compactAtTokens"] == .null)
        #expect(try sent(id, 1).body?["sortOrder"] == .number(2))
    }

    @Test func deletesAModelByQuery() async throws {
        let (c, id) = client(204, "")
        try await c.deleteProviderModel(providerId: "custom:a b", modelId: "m/1")
        let r = try sent(id)
        #expect(r.method == "DELETE" && r.path == "/api/sidecar/api/model-catalog/model")
        #expect(r.query == "providerId=custom%3Aa%20b&modelId=m%2F1")
    }

    @Test func patchesOneDecisionField() async throws {
        let (c, id) = client(200, #"{"model":null,"autoApproveTools":true,"autoApproveHeadsDown":false,"routeComplexity":false,"pickSpecialists":false}"#)
        let saved = try await c.saveDecisionModelConfig(.autoApproveTools(true))
        #expect(saved.autoApproveTools)
        let r = try sent(id)
        #expect(r.method == "PATCH" && r.body == .object(["autoApproveTools": .bool(true)]))
        _ = try await c.saveDecisionModelConfig(.model(nil))
        #expect(try sent(id, 1).body == .object(["model": .null]))
    }

    @Test func aSpecialistTrialLeavesOutEmptyOptions() async throws {
        let (c, id) = client(200, #"{"choice":"yes","reason":"fits","model":{"provider":"p","model":"m"},"elapsedMs":12}"#)
        let result = try await c.tryDecision(DecisionTrial(specialist: "safe-call", input: "x", options: []))
        #expect(result.choice == "yes")
        #expect(try sent(id).body == .object(["specialist": .string("safe-call"), "input": .string("x")]))
        _ = try await c.tryDecision(DecisionTrial(instructions: "judge", input: "x", options: [DecisionOption(value: "a")]))
        #expect(try sent(id, 1).body == .object(["instructions": .string("judge"), "input": .string("x"),
                                                 "options": .array([.object(["value": .string("a")])])]))
    }

    @Test func setsOnlyTheToolFieldGiven() async throws {
        let (c, id) = client(200, #"{"id":"mcp:s:t","source":"mcp","serverId":"s","name":"t","description":"","policy":"always","approval":"auto"}"#)
        let tool = try await c.setToolSettings(id: "mcp:s:t", approval: "auto")
        #expect(tool.approval == "auto")
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.url?.absoluteString.hasSuffix("/api/sidecar/api/mcp/tools/mcp:s:t") == true)
        #expect(bodyJSON(body) == .object(["approval": .string("auto")]))
    }

    @Test func createsAnMcpServer() async throws {
        let (c, id) = client(200, "{}")
        let input = try ToolsRules.mcpServerInput(name: "fs", transport: "stdio", url: "ignored", command: " npx ",
                                                  args: ["-y", " "], headerNames: ["X"], oauth: true, oauthScope: "s").get()
        try await c.createMcpServer(input)
        #expect(try sent(id).body == .object([
            "name": .string("fs"), "transport": .string("stdio"), "url": .null, "command": .string("npx"),
            "args": .array([.string("-y")]), "headerNames": .array([]), "oauth": .bool(false), "oauthScope": .null,
        ]))
    }

    @Test func savesARepoWithItsTracker() async throws {
        let (c, id) = client(200, "{}")
        var d = ReposRules.Draft()
        d.cloneUrl = " git@github.com:o/r.git "
        d.trackerProvider = "azure-boards"
        d.azureProject = "Web"
        try await c.updateRepo(id: "r1", try ReposRules.input(d).get())
        let r = try sent(id)
        #expect(r.method == "PATCH" && r.path == "/api/sidecar/api/repos/r1")
        #expect(r.body?["cloneUrl"] == .string("git@github.com:o/r.git"))
        #expect(r.body?["tracker"] == .object(["provider": .string("azure-boards"), "project": .string("Web")]))
        #expect(r.body?["verificationChecks"] == .null && r.body?["name"] == nil)
        #expect(r.body?["playbooks"]?["ci"] == .string(""))
    }

    @Test func readsAGithubSignInOutcome() async throws {
        let (c, id) = client(200, #"{"state":"authorized","login":"octo"}"#)
        let status = try await c.githubSignInStatus(id: "f1")
        #expect(CredentialsRules.githubOutcome(status) == "Signed in to GitHub as octo.")
        #expect(try sent(id).path == "/api/sidecar/api/github-auth/device/f1")
    }

    @Test func decodesAnMcpServerWithItsStructure() async throws {
        let (c, _) = client(200, #"[{"id":"s","name":"fs","transport":"stdio","url":null,"command":"npx","args":["-y"],"headerNames":[],"oauth":false,"oauthScope":null,"enabled":true}]"#)
        let s = try #require(try await c.mcpServers().first)
        #expect(ToolsRules.serverTarget(s) == "npx -y")
    }
}

@Suite struct CredentialsRulesTests {
    @Test func namesWhatBecameOfTheSecrets() {
        #expect(CredentialsRules.copyNotice("unchanged", backend: "keychain") == "Already using macOS Keychain. Nothing changed.")
        #expect(CredentialsRules.copyNotice("targetAlreadyHadSecrets", backend: "onepassword")
            .hasPrefix("1Password already held secrets"))
        #expect(!CredentialsRules.switchNeedsRestart("unchanged"))
        #expect(CredentialsRules.switchNeedsRestart("nothingToCopy"))
    }

    @Test func aPinnedStoreCanBeEditedOnlyFor1Password() {
        var s = CoreSettings()
        #expect(CredentialsRules.canSaveBackend(s) && CredentialsRules.activeBackend(s) == "keychain")
        s.configuredSecretBackend = "vault"
        s.secretBackend = "onepassword"
        #expect(!CredentialsRules.canSaveBackend(s))
        #expect(CredentialsRules.activeBackend(s) == "vault")
        #expect(CredentialsRules.storeName("vault") == "Server vault")
        s.configuredSecretBackend = "onepassword"
        s.secretBackend = nil
        #expect(CredentialsRules.canSaveBackend(s) && CredentialsRules.selectedBackend(s) == "onepassword")
    }

    @Test func githubOutcomes() {
        #expect(CredentialsRules.githubOutcome(GithubDeviceFlowStatus(state: "pending")) == nil)
        #expect(CredentialsRules.githubOutcome(GithubDeviceFlowStatus(state: "expired"))
            == "The code expired before it was entered. Try again.")
        #expect(CredentialsRules.githubOutcome(GithubDeviceFlowStatus(state: "failed", error: "boom")) == "boom")
        #expect(CredentialsRules.githubOutcome(GithubDeviceFlowStatus(state: "failed")) == "GitHub sign-in failed.")
        #expect(CredentialsRules.githubOutcome(GithubDeviceFlowStatus(state: "denied")) == "Sign-in was cancelled on GitHub.")
        #expect(CredentialsRules.githubOutcome(GithubDeviceFlowStatus(state: "authorized", login: "octo"))
            == "Signed in to GitHub as octo.")
    }

    @Test func namesWhoSignedIn() {
        #expect(CredentialsRules.githubWho(GithubDeviceFlowStatus(state: "authorized", login: "octo")) == " as octo")
        #expect(CredentialsRules.githubWho(GithubDeviceFlowStatus(state: "authorized")) == "")
    }

    @Test func saysWhereTheDatabaseURLCameFrom() {
        #expect(CredentialsRules.databaseSourceText("env") == "from the YARVIS_DATABASE_URL environment variable")
        #expect(CredentialsRules.databaseSourceText("configFile") == "from [database] url in server.toml")
        #expect(CredentialsRules.databaseSourceText("secretStore").hasPrefix("from database_url in the secret store"))
        #expect(CredentialsRules.databaseSourceText("default")
            == "by default, since neither YARVIS_DATABASE_URL nor [database] url in server.toml names one")
    }
}

@Suite struct ProvidersRulesTests {
    private let catalog = ModelCatalog(
        capabilities: ["chat"],
        defaults: ["b": [], "a": []],
        models: [ProviderModel(id: "1", providerId: "gone", modelId: "m", capabilities: ["chat"], enabled: true, sortOrder: 0)])

    @Test func listsProvidersFromTheSidecarThenTheCatalogue() {
        let providers = [ProviderInfo(id: "a", label: "A", models: [], available: true)]
        #expect(ProvidersRules.providerIds(providers: providers, catalog: catalog) == ["a", "b", "gone"])
    }

    @Test func writesDefaultsOutInOrder() {
        let rows = ProvidersRules.materializedDefaults(providerId: "p", defaults: [
            ModelInfo(id: "x", capabilities: ["chat"], compactAtTokens: 1000),
            ModelInfo(id: "y", capabilities: ["tts"]),
        ])
        #expect(rows.map(\.sortOrder) == [0, 1])
        #expect(rows[0].json["compactAtTokens"] == .number(1000))
        #expect(rows[1].json["compactAtTokens"] == nil)
    }

    @Test func neverLeavesARowWithNoCapability() {
        #expect(ProvidersRules.toggled(["chat"], "chat") == nil)
        #expect(ProvidersRules.toggled(["chat"], "tts") == ["chat", "tts"])
    }

    @Test func thresholdClearsSkipsAndRefuses() {
        #expect(ProvidersRules.threshold("", saved: 100_000) == .some(nil))
        #expect(ProvidersRules.threshold("100000", saved: 100_000) == nil)
        #expect(ProvidersRules.threshold("abc", saved: nil) == nil)
        #expect(ProvidersRules.threshold(" 20000 ", saved: nil) == .some(20000))
    }

    @Test func thresholdRefusesWhatTheSidecarRefuses() {
        #expect(ProvidersRules.threshold("20000.5", saved: nil) == nil)
        #expect(ProvidersRules.threshold("9999", saved: nil) == nil)
        #expect(ProvidersRules.threshold("2000001", saved: nil) == nil)
        #expect(ProvidersRules.threshold("1e300", saved: nil) == nil)
        #expect(ProvidersRules.threshold("10000", saved: nil) == .some(10000))
        #expect(ProvidersRules.threshold("2000000", saved: nil) == .some(2_000_000))
    }

    @Test func showsASavedThreshold() {
        #expect(ProvidersRules.thresholdText(nil) == "")
        #expect(ProvidersRules.thresholdText(150_000) == "150000")
        #expect(ProvidersRules.thresholdText(1500.5) == "1500.5")
        #expect(ProvidersRules.thresholdText(1e300) == "1e+300")
    }

    @Test func apiKeyHelpFollowsTheApiKind() {
        #expect(ProvidersRules.apiKeyHelp(apiKind: "anthropic") == "Sent as the x-api-key header.")
        #expect(ProvidersRules.apiKeyHelp(apiKind: "openai") == "Sent as Authorization: Bearer.")
    }

    @Test func customProvidersNeedANameAndURL() {
        #expect(throws: SettingsFormError("Name and base URL are required.")) {
            try ProvidersRules.customProviderInput(name: " ", baseUrl: "x", apiKind: "openai", models: [], headerNames: []).get()
        }
        let input = try? ProvidersRules.customProviderInput(name: "n", baseUrl: "u", apiKind: "openai",
                                                            models: [" a ", ""], headerNames: []).get()
        #expect(input?.models == ["a"])
    }

    @Test func flagsADecisionModelThatLostItsTagOrKey() {
        let sel = ModelSelection(provider: "p", model: "m")
        let tagged = ProviderInfo(id: "p", label: "P", models: [ModelInfo(id: "m", capabilities: ["decision"])], available: true)
        #expect(!ProvidersRules.decisionModelIsStale(sel, providers: [tagged]))
        var noKey = tagged
        noKey.available = false
        #expect(ProvidersRules.decisionModelIsStale(sel, providers: [noKey]))
        #expect(ProvidersRules.decisionModelIsStale(sel, providers: []))
        #expect(!ProvidersRules.decisionModelIsStale(nil, providers: []))
    }

    @Test func parsesPlaygroundOptions() {
        let options = ProvidersRules.parseOptions("yes: it fits\n\n no \nmaybe:")
        #expect(options == [DecisionOption(value: "yes", description: "it fits"), DecisionOption(value: "no"),
                            DecisionOption(value: "maybe")])
    }

    @Test func playgroundNeedsTwoOptionsUnlessTheSpecialistHasChoices() {
        let two = [DecisionOption(value: "a"), DecisionOption(value: "b")]
        #expect(!ProvidersRules.playgroundReady(input: "x", specialist: nil, instructions: "j", options: [two[0]]))
        #expect(ProvidersRules.playgroundReady(input: "x", specialist: nil, instructions: "j", options: two))
        #expect(!ProvidersRules.playgroundReady(input: " ", specialist: nil, instructions: "j", options: two))
        let own = Specialist(name: "s", description: "", kind: "decision", choices: ["y", "n"])
        #expect(ProvidersRules.playgroundReady(input: "x", specialist: own, instructions: "", options: []))
    }
}

@Suite struct ToolsRulesTests {
    private func tool(_ id: String, _ source: String, server: String? = nil, approval: String = "ask") -> RegistryTool {
        RegistryTool(id: id, source: source, serverId: server, name: id, description: "", policy: "always", approval: approval)
    }

    @Test func groupsBuiltinsThenEachServer() {
        let groups = ToolsRules.groups([tool("a", "mcp", server: "s2"), tool("b", "builtin"), tool("c", "mcp", server: "s1", approval: "auto"),
                                        tool("d", "mcp", server: "s2", approval: "auto")],
                                       servers: [McpServer(id: "s2", name: "Linear")])
        #expect(groups.map(\.title) == ["Built-in", "Linear", "Unknown server"])
        #expect(groups[1].autoCount == 1 && !groups[1].allAuto)
        #expect(groups[2].allAuto && groups[2].isMcp && !groups[0].isMcp)
        #expect(ToolsRules.groups([], servers: []).isEmpty)
    }

    @Test func buildsTheClaudeAddCommand() {
        #expect(ToolsRules.claudeAddCommand(McpEndpoint(url: "http://127.0.0.1:9/mcp", token: "t"))
            == #"claude mcp add --transport http yarvis http://127.0.0.1:9/mcp --header "Authorization: Bearer t""#)
    }

    @Test func refusesIncompleteServers() {
        #expect(throws: SettingsFormError("Name is required.")) {
            try ToolsRules.mcpServerInput(name: "", transport: "http", url: "u", command: "", args: [], headerNames: [], oauth: false, oauthScope: "").get()
        }
        #expect(throws: SettingsFormError("HTTP servers need a URL.")) {
            try ToolsRules.mcpServerInput(name: "n", transport: "http", url: " ", command: "", args: [], headerNames: [], oauth: false, oauthScope: "").get()
        }
        #expect(throws: SettingsFormError("Stdio servers need a command.")) {
            try ToolsRules.mcpServerInput(name: "n", transport: "stdio", url: "", command: "", args: [], headerNames: [], oauth: false, oauthScope: "").get()
        }
        let http = try? ToolsRules.mcpServerInput(name: "n", transport: "http", url: "u", command: "c", args: ["a"],
                                                  headerNames: ["H"], oauth: true, oauthScope: " ").get()
        #expect(http?.oauth == true && http?.oauthScope == nil && http?.args == [] && http?.command == nil)
    }

    @Test func describesAConnection() {
        #expect(ToolsRules.connectionLine(McpRefreshResult(connected: true, toolCount: 3)) == "Connected · 3 tools")
        #expect(ToolsRules.connectionLine(McpRefreshResult(connected: false, error: "nope")) == "Connection failed: nope")
        #expect(ToolsRules.connectionLine(McpRefreshResult(connected: false, needsAuthorization: true)) == "Authorization required.")
    }

    @Test func oauthHelpFollowsTheSignIn() {
        let authorized = McpServerStatus.OAuth(authorized: true, scope: "read write")
        #expect(ToolsRules.oauthHelp(authorized, authorizing: false) == "Granted: read write")
        #expect(ToolsRules.oauthHelp(McpServerStatus.OAuth(authorized: true), authorizing: false)
            == "Tokens are stored in the macOS Keychain and refresh on their own.")
        #expect(ToolsRules.oauthHelp(McpServerStatus.OAuth(authorized: false), authorizing: true)
            == "Waiting for you to finish signing in in the browser…")
        #expect(ToolsRules.oauthHelp(nil, authorizing: false)
            == "Opens your browser to sign in. Yarvis registers itself with the server the first time.")
    }
}

@Suite struct ReposRulesTests {
    @Test func refusesWhatTheWebRefuses() {
        var d = ReposRules.Draft()
        #expect(throws: SettingsFormError("A clone URL is required.")) { try ReposRules.input(d).get() }
        d.cloneUrl = "u"
        d.trackerProvider = "jira"
        #expect(throws: SettingsFormError("A JIRA project key is required.")) { try ReposRules.input(d).get() }
        d.trackerProvider = "azure-boards"
        #expect(throws: SettingsFormError("An Azure Boards project is required.")) { try ReposRules.input(d).get() }
        d.trackerProvider = ""
        d.verificationChecks = []
        #expect(throws: SettingsFormError("Pick at least one verification check, or use Yarvis's defaults")) {
            try ReposRules.input(d).get()
        }
    }

    @Test func keepsEachTrackersFieldsApart() throws {
        let repo = Repo(id: "r", name: "n", owner: "o", repo: "r", cloneUrl: "u",
                        tracker: RepoTracker(provider: "jira", projectKey: "PROJ"))
        var d = ReposRules.Draft(repo)
        #expect(d.jiraProjectKey == "PROJ" && d.azureProject.isEmpty)
        d.trackerProvider = "github"
        #expect(try ReposRules.input(d).get().tracker == RepoTracker(provider: "github"))
    }

    @Test func togglingAVerificationCheckStartsFromTheDefaults() {
        #expect(!ReposRules.defaultSections.contains("flow") && !ReposRules.defaultSections.contains("repoVerify"))
        let picked = ReposRules.toggled(nil, "repoVerify")
        #expect(picked == ReposRules.reportSections.map(\.key).filter { $0 != "flow" && $0 != "playbookVerify" })
        #expect(!ReposRules.toggled(picked, "summary").contains("summary"))
    }

    @Test func checksTheSessionCap() throws {
        #expect(try ReposRules.ptyCap(" ", maxConfigurable: 10).get() == nil)
        #expect(try ReposRules.ptyCap("4", maxConfigurable: 10).get() == 4)
        #expect(throws: SettingsFormError("Enter a whole number of 1 or more, or leave it blank for the default.")) {
            try ReposRules.ptyCap("1.5", maxConfigurable: nil).get()
        }
        #expect(throws: SettingsFormError("The highest supported limit is 10.")) {
            try ReposRules.ptyCap("11", maxConfigurable: 10).get()
        }
    }

    @Test func readsSlashCommands() {
        #expect(ReposRules.parseCommands("/a, b  /c") == ["/a", "b", "/c"])
        #expect(ReposRules.formatCommands(["a", "b"]) == "/a /b")
        #expect(ReposRules.formatCommands(nil) == "")
    }

    @Test func labelsEachTracker() {
        #expect(ReposRules.trackerLabel(RepoTracker(provider: "github")) == "GitHub issues")
        #expect(ReposRules.trackerLabel(RepoTracker(provider: "azure-boards", project: "P", areaPath: "P\\Team"))
            == "Azure Boards · P · P\\Team")
        #expect(ReposRules.trackerLabel(RepoTracker(provider: "azure-boards", project: "P")) == "Azure Boards · P")
        #expect(ReposRules.trackerLabel(RepoTracker(provider: "jira", projectKey: "ENG")) == "JIRA · ENG")
        #expect(ReposRules.trackerLabel(RepoTracker(provider: "linear")) == "linear")
    }

    @Test func labelsHarnessKinds() {
        #expect(ReposRules.harnessKindLabel("opencode") == "OpenCode")
        #expect(ReposRules.harnessKindLabel("other") == "other")
    }

    @Test func formatsHarnessEnvironmentSorted() {
        #expect(ReposRules.formatEnv(["B": "2", "A": "1"]) == "A=1\nB=2")
        #expect(ReposRules.formatEnv(nil) == "")
    }

    @Test func parsesHarnessEnvironment() {
        #expect(ReposRules.parseEnv("A=1\n\n B = two=2 \nBAD") == ["A": "1", "B": " two=2", "BAD": ""])
    }

    @Test func derivesUniqueHarnessIds() {
        #expect(ReposRules.harnessId(for: "Claude Code!", taken: []) == "claude-code")
        #expect(ReposRules.harnessId(for: "Claude Code", taken: ["claude-code"]) == "claude-code-2")
        #expect(ReposRules.harnessId(for: "Claude", taken: []) == "claude-2")
        #expect(ReposRules.harnessId(for: "!!!", taken: []) == "harness")
    }

    @Test func aRemovedSavedHarnessKeepsItsIdTaken() {
        let stored = [HarnessConfig(id: "pi", name: "Pi", kind: "pi", command: "pi")]
        let new = ReposRules.newHarness(kind: "pi", drafts: [], stored: stored)
        #expect(new.id == "pi-2" && new.command == "pi" && new.savedId == nil)
    }

    @Test func aHarnessDraftRoundTrips() {
        let saved = HarnessConfig(id: "oc", name: "OC", kind: "opencode", command: "opencode", promptArgs: "--prompt {prompt}",
                                  env: ["B": "2", "A": "1"], secretEnv: ["K1", "K2"], assistantMayUse: true)
        var d = ReposRules.HarnessDraft(saved)
        #expect(d.envText == "A=1\nB=2" && d.secretEnvText == "K1 K2" && d.savedId == "oc")
        #expect(d.config == saved)
        d.promptArgs = "  "
        #expect(d.config.promptArgs == nil)
    }
}

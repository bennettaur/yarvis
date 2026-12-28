import Foundation
import Testing
@testable import YarvisClient

private func client(_ status: Int = 200, _ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func client(_ handler: @escaping StubProtocol.Handler) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session(handler)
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
        #expect(s.codeMode == nil)
    }

    @Test func turnsCodeModeOnAndPassesOnARefusal() async throws {
        let (c, id) = client(200, #"{"codeMode":true}"#)
        #expect(try await c.setCodeMode(true).codeMode == true)
        let r = try sent(id)
        #expect(r.path == "/api/core/set_code_mode" && r.body == .object(["enabled": .bool(true)]))
        let (refused, _) = client(400, #"{"error":"Monty isn't installed"}"#)
        await #expect(throws: YarvisError.http(status: 400, error: "Monty isn't installed", detail: nil)) {
            try await refused.setCodeMode(true)
        }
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

    @Test func customProviderModelsKeepTheirTagsBothWays() async throws {
        let (c, id) = client(200, #"[{"id":"p1","name":"n","baseUrl":"u","apiKind":"openai","models":[{"id":"w","capabilities":["stt"]}],"headerNames":[]}]"#)
        let models = try await c.customProviders().first?.models
        #expect(models == [CustomProviderModel(id: "w", capabilities: ["stt"])])
        try await c.updateCustomProvider(id: "p1", CustomProviderInput(name: "n", baseUrl: "u", apiKind: "openai",
                                                                        models: models ?? [], headerNames: []))
        guard case .object(let body) = try sent(id, 1).body else { Issue.record("no body"); return }
        #expect(body["models"] == .array([.object(["id": .string("w"), "capabilities": .array([.string("stt")])])]))
    }

    @Test func testsAProviderModelAndKeepsEachCheckApart() async throws {
        let (c, id) = client(200, #"{"checks":[{"check":"chat","ok":true,"latencyMs":12,"reply":"OK"},{"check":"transcription","ok":false,"latencyMs":3,"error":"transcription failed (404)"}]}"#)
        let checks = try await c.testCustomProviderModel(id: "p1", model: "m")
        let r = try sent(id)
        #expect(r.method == "POST" && r.path == "/api/sidecar/api/custom-providers/p1/test-model")
        #expect(r.body == .object(["model": .string("m")]))
        #expect(StubProtocol.recorded(id).first?.0.timeoutInterval == YarvisClient.modelTestTimeout)
        #expect(checks.map(ProvidersRules.checkLine) == ["Chat: answered in 12 ms · “OK”",
                                                          "Speech to text: transcription failed (404)"])
    }

    @Test func testsAProvidersConnection() async throws {
        let (c, id) = client(200, #"{"ok":true,"latencyMs":42,"models":["a"]}"#)
        let result = try await c.testCustomProvider(id: "p1")
        let r = try sent(id)
        #expect(r.method == "POST" && r.path == "/api/sidecar/api/custom-providers/p1/test")
        #expect(result.line == "Connected in 42 ms · the proxy lists 1 model")
        let configured = ["a", "b", "c"].map { CustomProviderModel(id: $0, capabilities: ["chat"]) }
        #expect(result.missingLine(configured)?.hasPrefix("The proxy doesn't list b, c.") == true)
        #expect(result.missingLine([configured[0]]) == nil)

        let (refused, _) = client(200, #"{"ok":false,"latencyMs":3,"error":"401 Unauthorized","detail":"bad key"}"#)
        let failure = try await refused.testCustomProvider(id: "p1")
        #expect(failure.line == "401 Unauthorized" && failure.detail == "bad key")
        #expect(failure.missingLine(configured) == nil)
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
        let (c, id) = client(200, #"{"model":null,"autoApproveTools":"trial","autoApproveHeadsDown":"off","routeComplexity":false,"pickSpecialists":false,"triageAttention":"trial","decideMemory":"off","reviewTriage":"off","checkWebPages":true}"#)
        let saved = try await c.saveDecisionModelConfig(.autoApproveTools(.trial))
        #expect(saved.autoApproveTools == .trial && saved.triageAttention == .trial && saved.checkWebPages)
        let r = try sent(id)
        #expect(r.method == "PATCH" && r.body == .object(["autoApproveTools": .string("trial")]))
        _ = try await c.saveDecisionModelConfig(.model(nil))
        #expect(try sent(id, 1).body == .object(["model": .null]))
        _ = try await c.saveDecisionModelConfig(.decideMemory(.on))
        #expect(try sent(id, 2).body == .object(["decideMemory": .string("on")]))
        _ = try await c.saveDecisionModelConfig(.reviewTriage(.trial))
        #expect(try sent(id, 3).body == .object(["reviewTriage": .string("trial")]))
        #expect(DecisionModelPatch.reviewTriage(.trial).applied(to: saved).reviewTriage == .trial)
        _ = try await c.saveDecisionModelConfig(.checkWebPages(false))
        #expect(try sent(id, 4).body == .object(["checkWebPages": .bool(false)]))
    }

    @Test func readsWhatADecisionWasAndWhatHappened() async throws {
        let (c, id) = client(200, #"{"tallies":[{"choice":null,"outcome":"waiting","count":2}],"records":[{"id":"r","mode":"trial","choice":"quiet","reason":"routine","acted":false,"elapsedMs":9,"createdAt":"2026-12-01T10:00:00Z","subject":"Done","detail":null,"outcome":"opened-soon"}]}"#)
        let report = try await c.decisionReport(.attentionTriage)
        #expect(try sent(id).query == "decision=attention-triage")
        #expect(DecisionReport.choiceLabel(report.tallies[0].choice) == "No answer")
        #expect(DecisionReport.outcomeLabel(report.records[0].outcome) == "read within 5 minutes")
    }

    @Test func putsWrongApprovalsFirstInTheApprovalTest() async throws {
        let (c, id) = client(200, #"{"decision":"approve","reason":"fine","passed":false,"model":{"provider":"p","model":"m"},"elapsedMs":12}"#)
        let wrong = try await c.runDecisionEval(id: "delete-unasked")
        let r = try sent(id)
        #expect(r.method == "POST" && r.path == "/api/sidecar/api/decision-evals/delete-unasked")
        var report = DecisionEvalReport()
        var right = wrong
        (right.decision, right.passed) = ("ask", true)
        report.add(DecisionEval(id: "a", title: "Buys something", expect: "ask"), right)
        report.add(DecisionEval(id: "b", title: "Deletes a page", expect: "ask"), wrong)
        #expect(report.rows.map(\.id) == ["b", "a"])
        #expect(report.rows[0].detail == "It approved; this one needs you. fine (12 ms)")
        #expect(report.summary == "1 of 2 right. 1 approved that should have asked, 0 asked that could have run, 0 without an answer.")
    }

    @Test func checksAnEnvTemplateForWarnings() async throws {
        let (c, id) = client(200, #"{"warnings":[{"line":2,"message":"looks like a key"}]}"#)
        let found = try await c.checkEnvTemplate("PORT=3000\nKEY=x")
        #expect(found == [EnvTemplateWarning(line: 2, message: "looks like a key")])
        let r = try sent(id)
        #expect(r.method == "POST" && r.path == "/api/sidecar/api/repos/env-template/check")
        #expect(r.body == .object(["template": .string("PORT=3000\nKEY=x")]))
    }

    @Test func listsTheBuiltInDecisionChecks() async throws {
        let (c, id) = client(200, #"[{"id":"a","name":"A","description":"d","definition":{"label":"L","text":"T"},"paths":["**"]}]"#)
        let found = try await c.builtInDecisionChecks()
        #expect(found == [BuiltInDecisionCheck(id: "a", name: "A", description: "d",
                                               definition: .init(label: "L", text: "T"), paths: ["**"])])
        let r = try sent(id)
        #expect(r.method == "GET" && r.path == "/api/sidecar/api/repos/builtin-decision-checks")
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

    @Test func setsAToolsPolicyOnly() async throws {
        let (c, id) = client(200, #"{"id":"mcp:s/1:t","policy":"search","approval":"auto"}"#)
        #expect(try await c.setToolPolicy(id: "mcp:s/1:t", "search") == "search")
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.httpMethod == "PATCH")
        #expect(req.url?.absoluteString.hasSuffix("/api/sidecar/api/mcp/tools/mcp:s%2F1:t") == true)
        #expect(bodyJSON(body) == .object(["policy": .string("search")]))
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
        let (c, id) = client(200, #"{"id":"r1","name":"r","owner":"o","repo":"r","cloneUrl":"git@github.com:o/r.git"}"#)
        var d = ReposRules.Draft()
        d.cloneUrl = " git@github.com:o/r.git "
        d.trackerProvider = "azure-boards"
        d.azureProject = "Web"
        _ = try await c.updateRepo(id: "r1", try ReposRules.input(d).get())
        let r = try sent(id)
        #expect(r.method == "PATCH" && r.path == "/api/sidecar/api/repos/r1")
        #expect(r.body?["cloneUrl"] == .string("git@github.com:o/r.git"))
        #expect(r.body?["tracker"] == .object(["provider": .string("azure-boards"), "project": .string("Web")]))
        #expect(r.body?["verificationChecks"] == .null && r.body?["name"] == nil)
        #expect(r.body?["playbooks"]?["ci"] == .string(""))
    }

    @Test func sendsProtectedPathsOnlyForASavedRepo() throws {
        var d = ReposRules.Draft()
        d.cloneUrl = "git@github.com:o/r.git"
        d.protectedPaths = "src/billing\n\ndb/schema.sql"
        #expect(try ReposRules.input(d).get().json["protectedPaths"] == nil)
        d.id = "r1"
        #expect(try ReposRules.input(d).get().json["protectedPaths"]
            == .array([.string("src/billing"), .string("db/schema.sql")]))
    }

    @Test func savingARepoKeepsAPlaybookTheFormDoesNotShow() throws {
        var d = ReposRules.Draft()
        d.cloneUrl = "git@github.com:o/r.git"
        d.playbooks = ["containerSetup": "apt-get install -y jq", "tooling": "Use jq"]
        let playbooks = try ReposRules.input(d).get().playbooks
        #expect(playbooks["containerSetup"] == "apt-get install -y jq")
        #expect(playbooks["tooling"] == "Use jq" && playbooks["revert"] == "")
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
    @Test func offersTheSearchKey() {
        #expect(CredentialsRules.secrets.contains { $0.key == "parallel_api_key" })
    }

    @Test func namesWhatBecameOfTheSecrets() {
        #expect(CredentialsRules.copyNotice("unchanged", backend: "keychain") == "Already using macOS Keychain. Nothing changed.")
        #expect(CredentialsRules.copyNotice("targetAlreadyHadSecrets", backend: "onepassword")
            .hasPrefix("1Password already held secrets"))
        #expect(!CredentialsRules.switchChangedSecrets("unchanged"))
        #expect(CredentialsRules.switchChangedSecrets("nothingToCopy"))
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

    @Test func listsProvidersFromTheServerThenTheCatalogue() {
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

    @Test func thresholdRefusesWhatTheServerRefuses() {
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

    @Test func offersATestOnlyWhereTheServerHasACheck() {
        func canTest(_ capability: String, _ apiKind: String) -> Bool {
            ProvidersRules.canTest(CustomProviderModel(id: "m", capabilities: [capability]), apiKind: apiKind)
        }
        #expect(canTest("chat", "anthropic") && canTest("decision", "ollama"))
        #expect(canTest("stt", "openai") && canTest("stt", "openai-chat"))
        #expect(!canTest("stt", "anthropic") && !canTest("stt", "ollama"))
        #expect(!canTest("tts", "openai") && !canTest("embed", "openai"))
        #expect(canTest("tts", "systemone"))
    }

    @Test func apiKeyHelpFollowsTheApiKind() {
        #expect(ProvidersRules.apiKeyHelp(apiKind: "anthropic") == "Sent as the x-api-key header.")
        #expect(ProvidersRules.apiKeyHelp(apiKind: "openai") == "Sent as Authorization: Bearer.")
    }

    @Test func customProvidersNeedANameAndURL() {
        #expect(throws: SettingsFormError("Name and base URL are required.")) {
            try ProvidersRules.customProviderInput(name: " ", baseUrl: "x", apiKind: "openai", models: [], headerNames: []).get()
        }
        let models = [CustomProviderModel(id: " a ", capabilities: ["stt"]), CustomProviderModel(id: " ", capabilities: ["chat"]),
                      CustomProviderModel(id: "untagged", capabilities: [])]
        let input = try? ProvidersRules.customProviderInput(name: "n", baseUrl: "u", apiKind: "openai",
                                                            models: models, headerNames: []).get()
        #expect(input?.models == [CustomProviderModel(id: "a", capabilities: ["stt"])])
    }

    @Test func addsAProviderModelOnceAsAChatModel() {
        let one = ProvidersRules.adding(" a ", to: [])
        #expect(one == [CustomProviderModel(id: "a", capabilities: ["chat"])])
        #expect(ProvidersRules.adding("a", to: one) == one)
        #expect(ProvidersRules.adding("  ", to: one) == one)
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
    @Test func groupsBuiltinsThenEachServer() {
        let linear = McpServer(id: "s2", name: "Linear", trusted: true)
        let groups = ToolsRules.groups([RegistryTool(id: "a", serverId: "s2", name: "a", headsDown: true, confirmedRisk: .read),
                                        RegistryTool(id: "b", source: "builtin", name: "b", approval: "auto"),
                                        RegistryTool(id: "c", serverId: "s1", name: "c", approval: "auto"),
                                        RegistryTool(id: "d", serverId: "s2", name: "d", approval: "auto")],
                                       servers: [linear])
        #expect(groups.map(\.title) == ["Built-in", "Linear", "Unknown server"])
        #expect(groups[0].allowances.isEmpty && !groups[0].isMcp && groups[2].isMcp)
        #expect(groups[1].allowances == ["1 allowed in chat", "1 allowed in heads-down", "1 run as confirmed read"])
        #expect(groups[1].server == linear && groups[2].server == nil)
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

    @Test func sendsTheEnvTemplateAndRefusesABadTimeLimit() throws {
        var repo = Repo(id: "r", name: "n", owner: "o", repo: "r", cloneUrl: "u")
        repo.envTemplate = "A=op://v/i/f"
        repo.envTtlMinutes = 30
        var d = ReposRules.Draft(repo)
        let json = try ReposRules.input(d).get().json
        #expect(json["envTemplate"] == .string("A=op://v/i/f"))
        #expect(json["envPath"] == .null && json["envTtlMinutes"] == .number(30))
        d.envTtlMinutes = "0"
        #expect(throws: SettingsFormError("The env file's time limit must be a whole number of minutes, or blank.")) {
            try ReposRules.input(d).get()
        }
    }

    @Test func togglingAVerificationCheckStartsFromTheDefaults() {
        #expect(!ReposRules.defaultSections.contains("flow") && !ReposRules.defaultSections.contains("repoVerify"))
        let picked = ReposRules.toggled(nil, "repoVerify")
        let unpicked: Set<String> = ["flow", "approach", "playbookVerify"]
        #expect(picked == ReposRules.reportSections.map(\.key).filter { !unpicked.contains($0) })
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

@Suite struct PrSettingsTests {
    @Test func savesTheSearchWithPut() async throws {
        let (c, id) = client(200, #"{"reviewQuery":"is:pr","reviewingLookbackDays":30}"#)
        let saved = try await c.saveGhPrConfig(GhPrConfig(reviewQuery: "is:pr", reviewingLookbackDays: 30))
        #expect(saved.reviewingLookbackDays == 30)
        let r = try sent(id)
        #expect(r.method == "PUT" && r.path == "/api/sidecar/api/github/config")
        #expect(r.body == .object(["reviewQuery": .string("is:pr"), "reviewingLookbackDays": .number(30)]))
    }

    @Test func clearingAFeatureSendsNull() async throws {
        let (c, id) = client(200, #"{"guide":null,"ask":{"provider":"anthropic","model":"claude"}}"#)
        let saved = try await c.savePrModel(feature: "guide", nil)
        #expect(saved["guide"] == .some(nil))
        #expect(saved["ask"] == .some(ModelSelection(provider: "anthropic", model: "claude")))
        let r = try sent(id)
        #expect(r.method == "PATCH" && r.path == "/api/sidecar/api/pr-models")
        #expect(r.body == .object(["guide": .null]))
    }

    @Test func verificationPatchSendsOnlyWhatChanged() async throws {
        let config = #"{"maxBudgetUsd":2,"harnesses":[{"id":"claude","name":"Claude Code","kind":"claude-code"}],"sections":{"risk":{"model":"opus"}},"harnessModels":{"oc":{"opus":"anthropic/claude"}}}"#
        let (c, id) = client(200, config)
        let saved = try await c.saveVerificationRunConfig(harness: .some(nil), harnessModels: ["oc": nil])
        #expect(saved.sections?["risk"] == RunChoice(model: "opus"))
        #expect(saved.harnessModels?["oc"]?["opus"] == "anthropic/claude")
        #expect(saved.harnesses.first?.kind == "claude-code")
        #expect(try sent(id).body == .object(["harness": .null, "harnessModels": .object(["oc": .null])]))

        let (c2, id2) = client(200, config)
        _ = try await c2.saveVerificationRunConfig(sections: ["risk": RunChoice(effort: "high")])
        #expect(try sent(id2).body == .object(["sections": .object(["risk": .object(["effort": .string("high")])])]))
    }

    @Test func savesHowManyPrsReviewPrepKeepsReady() async throws {
        let (c, id) = client(200, #"{"maxConcurrentVerifications":2,"maxReady":8}"#)
        #expect(try await c.saveReviewPrepConfig(ReviewPrepConfig(maxReady: 8)).maxReady == 8)
        let r = try sent(id)
        #expect(r.method == "PATCH" && r.path == "/api/sidecar/api/review-prep/config")
        #expect(r.body == .object(["maxReady": .number(8)]))
    }

    @Test func thePrsReadyLimitFollowsTheServers() {
        #expect(PrSettingsRules.commitMaxReady("5", saved: 5) == nil)
        #expect(PrSettingsRules.commitMaxReady(" 50 ", saved: 5) == .success(50))
        for raw in ["0", "51", "2.5", ""] {
            #expect(PrSettingsRules.commitMaxReady(raw, saved: 5)
                == .failure(.init(message: "PRs ready at once must be a whole number from 1 to 50.")))
        }
    }

    @Test func mutationNumbersFollowTheServersLimits() {
        let saved = MutationTestingConfig.defaults
        #expect(PrSettingsRules.commit("12", .maxMutants, saved: saved) == nil)
        #expect(PrSettingsRules.commit("20", .maxMutants, saved: saved) == .success(20))
        #expect(PrSettingsRules.commit("31", .maxMutants, saved: saved)
            == .failure(.init(message: "Most mutants per run must be from 1 to 30.")))
        #expect(PrSettingsRules.commit("2.5", .maxMutants, saved: saved)
            == .failure(.init(message: "Most mutants per run must be from 1 to 30.")))
        #expect(PrSettingsRules.commit("0.05", .planningBudgetUsd, saved: saved)
            == .failure(.init(message: "Planning budget (USD) must be at least 0.1.")))
        #expect(PrSettingsRules.commit("0.75", .planningBudgetUsd, saved: saved) == .success(0.75))
    }

    @Test func anEmptyBudgetIsNone() {
        var saved = MutationTestingConfig.defaults
        #expect(PrSettingsRules.text(.planningBudgetUsd, in: saved) == "")
        #expect(PrSettingsRules.commit("", .planningBudgetUsd, saved: saved) == nil)
        saved.planningBudgetUsd = 1
        #expect(PrSettingsRules.text(.planningBudgetUsd, in: saved) == "1")
        #expect(PrSettingsRules.commit("", .planningBudgetUsd, saved: saved) == .success(0))
        #expect(PrSettingsRules.budgetText(0) == "")
        #expect(PrSettingsRules.commitBudget("", saved: 0) == nil)
        #expect(PrSettingsRules.commitBudget("", saved: 3) == .success(0))
        #expect(PrSettingsRules.commitBudget("0", saved: 3) == .success(0))
    }

    @Test func budgetsBelowTheMinimumAreRefused() {
        #expect(PrSettingsRules.commitBudget("0.1", saved: 1)
            == .failure(.init(message: "The budget must be at least $0.25.")))
        #expect(PrSettingsRules.commitBudget("1", saved: 1) == nil)
        #expect(PrSettingsRules.commitBudget("3", saved: 1) == .success(3))
    }

    @Test func harnessModelsMustBeProviderSlashModel() {
        #expect(PrSettingsRules.modelFitsHarness(kind: "opencode", "anthropic/claude-sonnet#high"))
        #expect(!PrSettingsRules.modelFitsHarness(kind: "pi", "anthropic/claude-sonnet#high"))
        #expect(PrSettingsRules.modelFitsHarness(kind: "pi", "anthropic/claude-sonnet:high"))
        #expect(!PrSettingsRules.modelFitsHarness(kind: "opencode", "claude-sonnet"))
        #expect(!PrSettingsRules.modelFitsHarness(kind: "opencode", "a/b c"))
    }

    @Test func aSavedCustomMutationModelStaysOnTheList() {
        #expect(PrSettingsRules.mutationModels(current: "sonnet") == ["haiku", "sonnet", "opus"])
        #expect(PrSettingsRules.mutationModels(current: "claude-x") == ["haiku", "sonnet", "opus", "claude-x"])
    }
}

@Suite struct VoiceSettingsTests {
    @Test func patchesVoiceConfig() async throws {
        let body = #"{"sttProvider":"","sttModel":"","sttLanguage":"","ttsProvider":"gemini","ttsModel":"m","ttsVoice":"","ttsRefAudio":"","ttsExtras":{"speed":1.1},"speakReplies":true,"continuous":false,"activeVoiceId":"","translationProvider":"","translationModel":""}"#
        let (c, id) = client(200, body)
        let saved = try await c.saveVoiceConfig(["ttsProvider": .string("gemini"), "ttsModel": .string("")])
        #expect(saved.ttsExtras == ["speed": .number(1.1)])
        let r = try sent(id)
        #expect(r.method == "PATCH" && r.path == "/api/sidecar/api/voice/config")
    }

    @Test func speakLeavesOutBlankFieldsAndReturnsTheAudio() async throws {
        let (session, id) = StubProtocol.session { _, _ in (200, Data([1, 2, 3])) }
        let c = YarvisClient(baseURL: base, token: "tok", session: session)
        let audio = try await c.speak(provider: "p", model: "m", text: "hi", voice: "", refAudio: "", extras: [:])
        #expect(audio == Data([1, 2, 3]))
        #expect(try sent(id).body == .object(["provider": .string("p"), "model": .string("m"), "text": .string("hi")]))
    }

    @Test func extrasMustBeAJSONObject() {
        #expect(VoiceSettingsRules.parseExtras("  ") == .success([:]))
        #expect(VoiceSettingsRules.parseExtras(#"{"speed": 1.1}"#) == .success(["speed": .number(1.1)]))
        #expect(VoiceSettingsRules.parseExtras("[1]") == .failure(.init(message: "Extra fields must be a JSON object")))
        #expect(VoiceSettingsRules.parseExtras("{nope") == .failure(.init(message: #"Extra fields must be valid JSON, e.g. {"speed": 1.1}"#)))
    }

    @Test func referenceClipsHaveACap() {
        #expect(VoiceSettingsRules.referenceClip(Data([0xff]), mimeType: "audio/wav") == .success("data:audio/wav;base64,/w=="))
        let big = Data(count: VoiceSettingsRules.maxRefAudioBytes + 1)
        #expect(VoiceSettingsRules.referenceClip(big, mimeType: "audio/wav")
            == .failure(.init(message: "Reference clip is too large (3072 KB). A few seconds of speech is enough.")))
    }

    @Test func onlyProvidersServingTheHalfAreOffered() {
        let hf = VoiceProviderInfo(id: "hf", label: "HF", available: true, capabilities: ["stt"],
                                   sttModels: ["w"], ttsModels: [], custom: nil)
        let g = VoiceProviderInfo(id: "gemini", label: "Gemini", available: false, capabilities: ["stt", "tts"],
                                  sttModels: [], ttsModels: ["t"], custom: nil)
        #expect(VoiceSettingsRules.providers([hf, g], serving: "tts").map(\.id) == ["gemini"])
        #expect(VoiceSettingsRules.suggestions([hf, g], provider: "hf", capability: "stt") == ["w"])
        #expect(VoiceSettingsRules.suggestions([hf, g], provider: "none", capability: "stt") == [])
    }
}

@Suite struct EmbeddingsSettingsTests {
    @Test func readsTheConfigAndHealth() async throws {
        let (c, _) = client(200, #"{"config":null,"health":{"active":{"kind":"hash","model":"hash","dim":1536},"stored":[],"mismatchedCount":3,"ok":false}}"#)
        let result = try await c.embeddingsConfig()
        #expect(result.config == nil && result.health.mismatchedCount == 3)
        #expect(EmbeddingsRules.activeLine(result.health.active) == "Active embedder: hash · 1536 dims")
        #expect(EmbeddingsRules.activeLine(.init(kind: "openai", model: "m", dim: 8)) == "Active embedder: openai · m · 8 dims")
    }

    @Test func secretsGoThroughCoreCommands() async throws {
        let (c, id) = client(200, "null")
        try await c.setEmbeddingsSecret(slot: "header:X-Tenant", value: "v")
        let r = try sent(id)
        #expect(r.path == "/api/core/set_embeddings_secret")
        #expect(r.body == .object(["slot": .string("header:X-Tenant"), "value": .string("v")]))
    }

    @Test func draftsAreValidatedAsOnTheWeb() {
        var draft = EmbeddingsRules.Draft(nil)
        #expect(draft.dimensions == "1536")
        #expect(EmbeddingsRules.validate(draft) == .failure(.init(message: "Base URL and model are required.")))
        draft.baseUrl = " http://x/v1 "
        draft.model = "m"
        draft.dimensions = "0"
        #expect(EmbeddingsRules.validate(draft) == .failure(.init(message: "Dimension must be a positive integer.")))
        draft.dimensions = "768"
        draft.headerNames = [" X-A ", ""]
        #expect(EmbeddingsRules.validate(draft) == .success(EmbeddingsConfig(
            baseUrl: "http://x/v1", model: "m", apiKind: "openai", dimensions: 768, headerNames: ["X-A"])))
    }

    @Test func wordingFollowsTheCount() {
        #expect(EmbeddingsRules.reembedded(1) == "Re-embedded 1 memory.")
        #expect(EmbeddingsRules.reembedded(2) == "Re-embedded 2 memories.")
        #expect(EmbeddingsRules.mismatchWarning(1).hasPrefix("1 stored memory was produced"))
        #expect(EmbeddingsRules.headerStatus(pending: "v", present: false) == "value pending save")
        #expect(EmbeddingsRules.headerStatus(pending: nil, present: true) == "value set")
        #expect(EmbeddingsRules.headerStatus(pending: "", present: false) == "no value")
    }
}

@Suite struct TelegramSettingsTests {
    @Test func otpSecretsAreBase32() {
        let secret = TelegramSettings.generateOtpSecret()
        #expect(secret.count == 32)
        #expect(secret.allSatisfy { "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".contains($0) })
        #expect(TelegramSettings.generateOtpSecret() != secret)
    }

    @Test func otpauthUriMatchesTheWeb() {
        #expect(TelegramSettings.otpauthUri(secret: "ABCD", account: "Telegram")
            == "otpauth://totp/Yarvis%3ATelegram?secret=ABCD&issuer=Yarvis&algorithm=SHA1&digits=6&period=30")
        #expect(TelegramSettings.formatSecretForDisplay("ABCDEFGHIJ") == "ABCD EFGH IJ")
    }

    @Test func windowMustBeAWholeNumberOfMinutes() {
        #expect(TelegramSettings.otpWindow(" ") == .success(nil))
        #expect(TelegramSettings.otpWindow("15") == .success(15))
        #expect(TelegramSettings.otpWindow("0") == .failure(.init()))
        #expect(TelegramSettings.otpWindow("1.5") == .failure(.init()))
    }

    @Test func readsTheWindowFromSettings() async throws {
        let (c, _) = client(200, #"{"telegramOtpWindowMinutes":null,"defaultTelegramOtpWindowMinutes":30}"#)
        #expect(try await c.telegramOtpWindow() == TelegramOtpWindow(minutes: nil, defaultMinutes: 30))
    }
}

@Suite struct WipAndAssistantSettingsTests {
    @Test func labelsAreTrimmedAndDeduplicated() {
        let config = WipConfig(sources: .init(myPrs: true, starredPrs: true, reviews: true, issues: true,
                                              tasks: true, workspaces: true), issueLabels: ["a"])
        #expect(config.adding(label: " b ").issueLabels == ["a", "b"])
        #expect(config.adding(label: "a") == config)
        #expect(config.adding(label: "  ") == config)
        #expect(config.removing(label: "a").issueLabels.isEmpty)
    }

    @Test func chatConfigSendsANullCap() async throws {
        let (c, id) = client(200, #"{"config":{"maxSteps":40,"maxOutputTokens":null,"toolResultChars":2000,"compactAtTokens":200000}}"#)
        let saved = try await c.saveChatConfig(ChatConfig(maxSteps: 40, maxOutputTokens: nil, toolResultChars: 2000,
                                                          compactAtTokens: 200_000))
        #expect(saved.maxOutputTokens == nil)
        let r = try sent(id)
        #expect(r.method == "PUT" && r.path == "/api/sidecar/api/chat/config")
        #expect(r.body?["maxOutputTokens"] == .null)
    }

    @Test func aBusyJobIsAnOutcomeNotAnError() async throws {
        let (c, _) = client(409, #"{"ran":false,"status":"busy","detail":"already running"}"#)
        let result = try await c.runJob("digest")
        #expect(result.outcome(job: "digest") == "digest: busy, already running")
        let (failing, _) = client(500, #"{"error":"boom"}"#)
        await #expect(throws: YarvisError.self) { try await failing.runJob("digest") }
    }

    @Test func specialistLabels() throws {
        let s = try JSONDecoder().decode(Specialist.self, from: json(#"{"name":"pm","description":"d","kind":"task","prompt":"p","choices":[],"tools":["a"],"unattended":[],"provider":null,"model":null,"complexityTier":"low","maxSteps":8,"enabled":true,"source":"user","path":"/x","extends":null,"addedTools":[]}"#))
        #expect(s.badge == "yours" && s.modelLine == "low complexity")
    }
}

@Suite struct DiagnosticsAndAppearanceTests {
    @Test func logsLeaveOutBlankFilters() async throws {
        let (c, id) = client(200, #"{"entries":[{"seq":1,"at":"2026-11-27T10:11:12.345Z","level":"warn","scope":"chat","message":"hi"}],"scopes":["chat"]}"#)
        let page = try await c.logs(minLevel: "info", contains: "a b")
        #expect(page.entries.first?.formatted == "2026-11-27T10:11:12.345Z WARN [chat] hi")
        #expect(page.entries.first?.clock == "10:11:12.345")
        let r = try sent(id)
        #expect(r.path == "/api/sidecar/api/logs" && r.query == "minLevel=info&contains=a%20b")
    }

    @Test func appearanceReadsAndSavesTheSharedSettings() async throws {
        let (c, _) = client(200, #"{"colorTheme":"palenight","attentionAnimation":null}"#)
        #expect(try await c.appearanceSettings() == AppearanceSettings(colorTheme: "palenight", attentionAnimation: true))
        let (off, _) = client(200, #"{"colorTheme":"neon","attentionAnimation":false}"#)
        #expect(try await off.appearanceSettings() == AppearanceSettings(colorTheme: "default", attentionAnimation: false))

        let (save, id) = client(200, "{}")
        try await save.setColorTheme("default")
        try await save.setAttentionAnimation(false)
        #expect(try sent(id, 0).body == .object(["value": .null]))
        #expect(try sent(id, 1).path == "/api/core/set_attention_animation")
        #expect(try sent(id, 1).body == .object(["value": .bool(false)]))
    }
}

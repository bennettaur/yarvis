import Foundation
import Testing
@testable import YarvisClient

// The request each Settings save sends, and the answers the tabs decode.

private func client(_ status: Int = 200, _ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func sent(_ id: String) throws -> (method: String?, path: String?, body: JSONValue?) {
    let (req, body) = try #require(StubProtocol.recorded(id).first)
    return (req.httpMethod, req.url?.path, bodyJSON(body))
}

private let specialistJSON = #"{"name":"pm","description":"d","kind":"task","prompt":"p","choices":[],"tools":["a"],"unattended":[],"provider":null,"model":null,"complexityTier":"low","maxSteps":8,"enabled":true,"source":"user","path":"/x","extends":null,"addedTools":[]}"#

@Suite struct AssistantSettingsRequestTests {
    @Test func savesTheWipConfigWithPut() async throws {
        let body = #"{"sources":{"myPrs":true,"starredPrs":false,"reviews":true,"issues":true,"tasks":true,"workspaces":false},"issueLabels":["in-progress"]}"#
        let (c, id) = client(200, body)
        let config = try JSONDecoder().decode(WipConfig.self, from: json(body))
        #expect(try await c.saveWipConfig(config) == config)
        let r = try sent(id)
        #expect(r.method == "PUT" && r.path == "/api/sidecar/api/wip/config")
        #expect(r.body?["issueLabels"] == .array([.string("in-progress")]))
        #expect(r.body?["sources"]?["starredPrs"] == .bool(false))
    }

    @Test func savesTheJobConfigWithPut() async throws {
        let (c, id) = client(200, #"{"config":{"ccDigestEnabled":true,"ccDigestProjectDirs":["-Users-me-x"],"ccDigestAllWorkspaces":true}}"#)
        let saved = try await c.saveJobConfig(
            JobConfig(ccDigestEnabled: true, ccDigestProjectDirs: ["-Users-me-x"], ccDigestAllWorkspaces: true))
        #expect(saved.ccDigestAllWorkspaces == true)
        #expect(saved.ccDigestProjectDirs == ["-Users-me-x"])
        let r = try sent(id)
        #expect(r.method == "PUT" && r.path == "/api/sidecar/api/jobs/config")
        #expect(r.body == .object(["ccDigestEnabled": .bool(true), "ccDigestProjectDirs": .array([.string("-Users-me-x")]),
                                   "ccDigestAllWorkspaces": .bool(true)]))
    }

    @Test func theAllWorkspacesChoiceIsSentOnlyWhenTheServerHasIt() async throws {
        for (choice, sentValue) in [(Bool?.none, JSONValue?.none), (false, .bool(false))] {
            let (c, id) = client(200, #"{"config":{"ccDigestEnabled":true,"ccDigestProjectDirs":[]}}"#)
            _ = try await c.saveJobConfig(JobConfig(ccDigestEnabled: true, ccDigestProjectDirs: [], ccDigestAllWorkspaces: choice))
            #expect(try sent(id).body?["ccDigestAllWorkspaces"] == sentValue)
        }
    }

    @Test func readsJobsAndTheirConfig() async throws {
        let (c, id) = client(200, #"{"jobs":[{"name":"digest","description":"d","schedule":{"kind":"daily","hour":3},"lastFinishedAt":null,"lastStatus":"ok","lastError":null,"running":false,"due":false}]}"#)
        let jobs = try await c.jobs()
        #expect(jobs.map(\.name) == ["digest"] && jobs.first?.lastStatus == "ok")
        #expect(try sent(id).path == "/api/sidecar/api/jobs")

        let (c2, _) = client(200, #"{"config":{"ccDigestEnabled":false,"ccDigestProjectDirs":[]},"availableProjectDirs":[{"dir":"-x","path":null},{"dir":"-y","path":"/y"}]}"#)
        let result = try await c2.jobConfig()
        #expect(result.availableProjectDirs == [.init(dir: "-x", path: nil), .init(dir: "-y", path: "/y")])
    }

    @Test func savesTheOffloadConfigWithPut() async throws {
        let body = #"{"maxConcurrent":2,"timeoutMinutes":30,"yarvisTier":"medium"}"#
        let (c, id) = client(200, body)
        let config = OffloadConfig(maxConcurrent: 2, timeoutMinutes: 30, yarvisTier: "medium")
        #expect(try await c.saveOffloadConfig(config) == config)
        let r = try sent(id)
        #expect(r.method == "PUT" && r.path == "/api/sidecar/api/offload/config")
        #expect(r.body == .object(["maxConcurrent": .number(2), "timeoutMinutes": .number(30), "yarvisTier": .string("medium")]))
    }

    @Test func readsTheOffloadConfig() async throws {
        let (c, id) = client(200, #"{"maxConcurrent":3,"timeoutMinutes":45,"yarvisTier":"low"}"#)
        let config = try await c.offloadConfig()
        #expect(config == OffloadConfig(maxConcurrent: 3, timeoutMinutes: 45, yarvisTier: "low"))
        let r = try sent(id)
        #expect(r.method == "GET" && r.path == "/api/sidecar/api/offload/config")
    }

    @Test func savesTheOffloadHarnessAndLeavesItOutForTheBuiltInAgent() async throws {
        let body = #"{"maxConcurrent":1,"timeoutMinutes":15,"yarvisTier":"max","harness":"qwen"}"#
        let (c, id) = client(200, body)
        let config = OffloadConfig(maxConcurrent: 1, timeoutMinutes: 15, yarvisTier: "max", harness: "qwen")
        #expect(try await c.saveOffloadConfig(config) == config)
        #expect(try sent(id).body == .object(["maxConcurrent": .number(1), "timeoutMinutes": .number(15), "yarvisTier": .string("max"), "harness": .string("qwen")]))
    }

    @Test func readsTheOffloadHarnesses() async throws {
        let (c, id) = client(200, #"{"harnesses":[{"id":"claude","name":"Claude Code","kind":"claude-code"}]}"#)
        #expect(try await c.offloadHarnesses() == [OffloadHarness(id: "claude", name: "Claude Code", kind: "claude-code")])
        #expect(try sent(id).path == "/api/sidecar/api/offload/harnesses")
    }

    @Test func clearingAComplexityTierSendsNull() async throws {
        let (c, id) = client(200, #"{"low":null}"#)
        let saved = try await c.saveComplexityModel(tier: "low", nil)
        #expect(saved["low"] == .some(nil))
        let r = try sent(id)
        #expect(r.method == "PATCH" && r.path == "/api/sidecar/api/complexity-models")
        #expect(r.body == .object(["low": .null]))
    }

    @Test func readsTheSpecialistCatalog() async throws {
        let (c, id) = client(200, #"{"specialists":[\#(specialistJSON)],"problems":[{"path":"/x/bad.md","message":"unknown key"}],"userDir":"/home/.yarvis/agents"}"#)
        let catalog = try await c.specialists()
        #expect(catalog.specialists.map(\.name) == ["pm"])
        #expect(catalog.problems == [.init(path: "/x/bad.md", message: "unknown key")])
        #expect(catalog.userDir == "/home/.yarvis/agents")
        #expect(try sent(id).path == "/api/sidecar/api/specialists")
    }

    @Test func readsTheSuggestions() async throws {
        let (c, id) = client(200, #"{"suggestions":[{"id":"s1","kind":"tool","title":"Read Figma","reason":"Twice.","fromOutsideContent":true,"suggestedBy":"heads-down","status":"pending","createdAt":"2026-12-20T10:00:00.000Z","file":null}]}"#)
        let suggestion = try #require(try await c.improvements().first)
        #expect(suggestion.kindLabel == "missing tool" && suggestion.fromOutsideContent && suggestion.file == nil)
        #expect(try sent(id).path == "/api/sidecar/api/improvements")
    }

    @Test func creatingASuggestedSpecialistSendsTheFileThatWasShown() async throws {
        let suggestion = ImprovementSuggestion(
            id: "s1", kind: "specialist", title: "t", reason: "r", fromOutsideContent: false,
            suggestedBy: "chat", status: "pending", file: .init(path: "/x/a.md", content: "---\nname: a\n"))
        let (c, id) = client(200, #"{"ok":true}"#)
        try await c.acceptImprovement(suggestion)
        let r = try sent(id)
        #expect(r.method == "POST" && r.path == "/api/sidecar/api/improvements/s1/accept")
        #expect(r.body == .object(["file": .string("---\nname: a\n")]))
    }

    @Test func dismissesASuggestion() async throws {
        let (c, id) = client(200, #"{"ok":true}"#)
        try await c.dismissImprovement(id: "s1")
        let r = try sent(id)
        #expect(r.method == "POST" && r.path == "/api/sidecar/api/improvements/s1/dismiss")
    }

    @Test func wholeNumbersAreParsedOnSave() {
        #expect(SettingsNumber.whole(" 40 ", label: "Steps") == .success(40))
        #expect(SettingsNumber.whole("", label: "Steps") == .failure(.init(message: "Steps must be a whole number.")))
        #expect(SettingsNumber.whole("2.5", label: "Steps") == .failure(.init(message: "Steps must be a whole number.")))
    }
}

@Suite struct EmbeddingsRequestTests {
    @Test func savesDeletesAndReembeds() async throws {
        let (c, id) = client(200, "{}")
        try await c.saveEmbeddingsConfig(EmbeddingsConfig(baseUrl: "http://localhost:4000/v1", model: "m",
                                                          apiKind: "openai", dimensions: 1536, headerNames: ["X-Tenant"]))
        let r = try sent(id)
        #expect(r.method == "PUT" && r.path == "/api/sidecar/api/memory/embeddings/config")
        #expect(r.body?["dimensions"] == .number(1536))
        #expect(r.body?["headerNames"] == .array([.string("X-Tenant")]))

        let (d, did) = client(200, "{}")
        try await d.deleteEmbeddingsConfig()
        let dr = try sent(did)
        #expect(dr.method == "DELETE" && dr.path == "/api/sidecar/api/memory/embeddings/config")

        let (e, eid) = client(200, #"{"reembedded":7}"#)
        #expect(try await e.reembedMemories() == 7)
        let er = try sent(eid)
        #expect(er.method == "POST" && er.path == "/api/sidecar/api/memory/reembed")
    }
}

@Suite struct PrSettingsRequestTests {
    @Test func mutationAndRereviewPatchesSendOnlyWhatChanged() async throws {
        let (c, id) = client(200, #"{"planningModel":null,"planningBudgetUsd":1,"explanationModel":"sonnet","explanationBudgetUsd":0.5,"maxMutants":20,"testTimeoutCapSeconds":300}"#)
        let saved = try await c.saveMutationTestingConfig(["planningModel": .null, "maxMutants": .number(20)])
        #expect(saved.planningModel == nil && saved.maxMutants == 20)
        let r = try sent(id)
        #expect(r.method == "PATCH" && r.path == "/api/sidecar/api/mutation-testing-config")
        #expect(r.body == .object(["planningModel": .null, "maxMutants": .number(20)]))

        let (c2, id2) = client(200, #"{"model":"opus","maxBudgetUsd":1,"autoStart":false}"#)
        _ = try await c2.saveRereviewRunConfig(autoStart: false)
        let r2 = try sent(id2)
        #expect(r2.method == "PATCH" && r2.path == "/api/sidecar/api/pr-models/rereview")
        #expect(r2.body == .object(["autoStart": .bool(false)]))
    }

    @Test func aVerificationPatchIsShownBeforeTheSaveReturns() {
        let config = VerificationRunConfig(
            maxBudgetUsd: 2, harness: "oc", harnesses: [], sectionDefaults: nil,
            sections: ["risk": RunChoice(model: "opus")], harnessModels: ["oc": ["opus": "a/b"], "pi": ["opus": "c/d"]])
        let first = VerificationRunConfigPatch(sections: ["tests": RunChoice(effort: "high")]).applied(to: config)
        // A second change made before the first save returns keeps the first.
        let second = VerificationRunConfigPatch(sections: ["risk": RunChoice(model: "haiku")]).applied(to: first)
        #expect(second.sections == ["risk": RunChoice(model: "haiku"), "tests": RunChoice(effort: "high")])

        let cleared = VerificationRunConfigPatch(maxBudgetUsd: 3, harness: .some(nil), harnessModels: ["pi": nil])
            .applied(to: config)
        #expect(cleared.maxBudgetUsd == 3 && cleared.harness == nil)
        #expect(cleared.harnessModels == ["oc": ["opus": "a/b"]])
        #expect(VerificationRunConfigPatch().applied(to: config) == config)
    }

    @Test func startingAReportOnLinkSavesOnlyThatField() async throws {
        let (c, id) = client(200, #"{"maxBudgetUsd":2,"harnesses":[],"startOnLink":true}"#)
        let patch = VerificationRunConfigPatch(startOnLink: false)
        let config = try await c.saveVerificationRunConfig(patch)
        #expect(try sent(id).body == .object(["startOnLink": .bool(false)]))
        #expect(config.startOnLink == true)
        #expect(patch.applied(to: config).startOnLink == false)
    }

    @Test func theSecondOpinionSavesOnlyTheFieldChanged() async throws {
        let saved = #"{"maxBudgetUsd":2,"harnesses":[],"secondOpinion":{"enabled":true,"harness":"oc"},"secondOpinionSameModel":["risk","malice"]}"#
        let (c, id) = client(200, saved)
        let config = try await c.saveVerificationRunConfig(VerificationRunConfigPatch(secondOpinionEnabled: true))
        #expect(try sent(id).body == .object(["secondOpinion": .object(["enabled": .bool(true)])]))
        #expect(config.secondOpinion == SecondOpinionConfig(enabled: true, harness: "oc"))
        #expect(secondOpinionSameModelText(config.secondOpinionSameModel ?? [])
            == "Same model as Risk, Malicious intent, so it may share their blind spots.")
        #expect(secondOpinionSameModelText([]) == nil)

        let (c2, id2) = client(200, saved)
        let back = VerificationRunConfigPatch(secondOpinionHarness: .some(nil))
        _ = try await c2.saveVerificationRunConfig(back)
        #expect(try sent(id2).body == .object(["secondOpinion": .object(["harness": .null])]))
        #expect(back.applied(to: config).secondOpinion == SecondOpinionConfig(enabled: true, harness: nil))
    }
}

@Suite struct TelegramVoiceAppearanceRequestTests {
    @Test func clearingTheOtpWindowSendsNull() async throws {
        let (c, id) = client(200, "null")
        try await c.setTelegramOtpWindowMinutes(nil)
        let r = try sent(id)
        #expect(r.path == "/api/core/set_telegram_otp_window_minutes" && r.body == .object(["value": .null]))

        let (c2, id2) = client(200, "null")
        try await c2.setTelegramOtpWindowMinutes(15)
        #expect(try sent(id2).body == .object(["value": .number(15)]))
    }

    @Test func anUnknownThemeFallsBackToDefault() {
        #expect(AppearanceSettings.parseTheme("bogus") == "default")
        #expect(AppearanceSettings.parseTheme(nil) == "default")
        #expect(AppearanceSettings.parseTheme("palenight") == "palenight")
    }

    @Test func anOversizedClipIsRefusedBeforeItIsRead() {
        #expect(VoiceSettingsRules.referenceClipSizeProblem(bytes: VoiceSettingsRules.maxRefAudioBytes) == nil)
        #expect(VoiceSettingsRules.referenceClipSizeProblem(bytes: VoiceSettingsRules.maxRefAudioBytes + 1)?.message
            == "Reference clip is too large (3072 KB). A few seconds of speech is enough.")
    }
}

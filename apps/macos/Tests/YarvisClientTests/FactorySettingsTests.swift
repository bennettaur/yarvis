import Foundation
import Testing
@testable import YarvisClient

private func client(_ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (200, json(body)) }
    return (YarvisClient(baseURL: base, token: "t", session: session), id)
}

private func repo(_ id: String) -> Repo {
    try! JSONDecoder().decode(Repo.self, from: json(#"""
    {"id":"\#(id)","name":"\#(id)","owner":"acme","repo":"\#(id)","cloneUrl":"git@github.com:acme/\#(id).git",
     "githubIdentity":"app","minBuilderIsolation":"locked","containerBuilds":true}
    """#))
}

@Suite struct FactoryLineDraftTests {
    @Test func aNewLineTakesAFreeIdAndAsksBeforeFedBuilds() {
        let first = FactoryLineDraft(FactoryLine(id: "line-2", name: "A"))
        let new = FactoryLineDraft.new(after: [first])
        #expect(new.line.id == "line-3")
        #expect(new.line.confirmFed == true && new.line.builderIsolation == "host" && new.line.containerCredential == "apiKey")
    }

    @Test func listsReposDeletedSinceTheLineWasSaved() {
        var d = FactoryLineDraft(FactoryLine(id: "a", name: "A", repos: ["r1", "gone"]))
        #expect(d.missingRepos([repo("r1")]) == ["gone"])
        d.toggleRepo("gone")
        d.toggleRepo("r2")
        #expect(d.line.repos == ["r1", "r2"])
    }

    @Test func feederTextStaysAsTyped() {
        var d = FactoryLineDraft(FactoryLine(id: "a", name: "A"))
        #expect(!d.canTurnFeederOn)
        d.toggleRepo("r1")
        d.setFeeder(on: true)
        #expect(d.line.feeder?.repo == "r1" && d.line.feeder?.keepQueued == 1)
        d.authorsText = "12, x9 34,"
        d.labelsText = " ready , ,good first issue"
        #expect(d.authorsText == "12, x9 34," && d.line.feeder?.authorIds == [12, 34])
        #expect(d.line.feeder?.labels == ["ready", "good first issue"])
        d.addAuthor(34)
        #expect(d.authorsText == "12, x9 34,")
        d.addAuthor(56)
        #expect(d.authorsText == "12, x9 34, 56" && d.line.feeder?.authorIds == [12, 34, 56])
        d.setFeeder(on: false)
        d.addAuthor(7)
        #expect(d.line.feeder == nil && d.authorsText.isEmpty)
    }

    @Test func onlyALocalCredentialHasAUrl() {
        var d = FactoryLineDraft(FactoryLine(id: "a", name: "A"))
        #expect(d.credential == "apiKey")
        d.credential = "local"
        #expect(d.line.localModelUrl == "")
        d.credential = "oauthToken"
        #expect(d.line.localModelUrl == nil)
    }

    @Test func warnsWhenNothingChecksTheCriteria() {
        var d = FactoryLineDraft(FactoryLine(id: "a", name: "A"))
        #expect(!d.criteriaUnchecked)
        d.line.criteriaReview = "skip"
        #expect(d.criteriaUnchecked)
        d.line.gateA = "ask"
        #expect(!d.criteriaUnchecked)
    }

    @Test func offersOnlyHarnessesTheAssistantMayStart() {
        var s = CoreSettings()
        s.defaultAgentName = "Claude"
        s.agentHarnesses = [
            HarnessConfig(id: "pi", name: "Pi", kind: "pi", command: "pi", assistantMayUse: true),
            HarnessConfig(id: "own", name: "Own", kind: "custom", command: "x"),
        ]
        #expect(FactoryLineRules.harnessChoices(s, current: "pi").map(\.name) == ["Claude", "Pi"])
        #expect(FactoryLineRules.harnessChoices(s, current: "own").first?.name == "own (unavailable)")
        s.defaultAgentHarness = "own"
        #expect(FactoryLineRules.harnessChoices(s, current: "own").map(\.name) == ["Claude", "Pi", "Own"])
    }
}

@Suite struct FactorySettingsRequestTests {
    @Test func savesLinesAndTheWarning() async throws {
        let (c, id) = client(#"{"factoryLines":[{"id":"a","name":"A","priority":"high","repos":[],"harness":"claude","merge":"ask","inFlight":{"limit":2,"mode":"warn"},"maxQuestionRounds":3,"onVague":"stop","gateA":"auto","criteriaReview":"on","criteriaReviewRounds":2,"fixRounds":2}],"factoryInFlightWarning":4}"#)
        let saved = try await c.setFactoryLines([FactoryLine(id: "a", name: "A")])
        #expect(saved.factoryLines?.first?.priority == "high" && saved.factoryInFlightWarning == 4)
        _ = try await c.setFactoryInFlightWarning(FactoryLineRules.warning(""))
        let requests = StubProtocol.recorded(id)
        #expect(requests[0].0.url?.path.hasSuffix("/set_factory_lines") == true)
        #expect(requests[1].0.url?.path.hasSuffix("/set_factory_in_flight_warning") == true)
        #expect(bodyJSON(requests[1].1)?["value"] == .null)
    }

    @Test func sendsEveryFieldOfALine() async throws {
        let (c, id) = client("{}")
        let line = FactoryLine(
            id: "a", name: "A", priority: "urgent", repos: ["r1", "r2"], harness: "pi", merge: "auto",
            inFlight: FactoryInFlight(limit: 4, mode: "warn"), maxQuestionRounds: 5, onVague: "ask", gateA: "ask",
            criteriaReview: "skip", criteriaReviewRounds: 4, fixRounds: 1,
            feeder: FactoryLineFeeder(kind: "other", repo: "r1", authorIds: [12, 34], keepQueued: 6, labels: ["ready"]),
            confirmFed: false, builderIsolation: "locked", containerCredential: "local", localModelUrl: "http://127.0.0.1:1")
        _ = try await c.setFactoryLines([line])
        #expect(bodyJSON(try #require(StubProtocol.recorded(id).first).1) == .object(["lines": .array([.object([
            "id": .string("a"), "name": .string("A"), "priority": .string("urgent"),
            "repos": .array([.string("r1"), .string("r2")]), "harness": .string("pi"), "merge": .string("auto"),
            "inFlight": .object(["limit": .number(4), "mode": .string("warn")]), "maxQuestionRounds": .number(5),
            "onVague": .string("ask"), "gateA": .string("ask"), "criteriaReview": .string("skip"),
            "criteriaReviewRounds": .number(4), "fixRounds": .number(1),
            "feeder": .object(["kind": .string("other"), "repo": .string("r1"),
                               "authorIds": .array([.number(12), .number(34)]), "keepQueued": .number(6),
                               "labels": .array([.string("ready")])]),
            "confirmFed": .bool(false), "builderIsolation": .string("locked"), "containerCredential": .string("local"),
            "localModelUrl": .string("http://127.0.0.1:1"),
        ])])]))
    }

    @Test func theWarningTakesOnlyDigits() {
        #expect(FactoryLineRules.digits("1x2٣ ") == "12" && FactoryLineRules.warning("12") == 12)
        #expect(FactoryLineRules.warning("") == nil)
    }

    @Test func looksUpALogin() async throws {
        let (c, id) = client(#"{"id":583231}"#)
        #expect(try await c.githubUserId(login: "a&b") == 583231)
        let url = try #require(StubProtocol.recorded(id).first?.0.url)
        #expect(url.absoluteString.hasSuffix("/api/factory/github-user-id?login=a%26b"))
    }

    @Test func sendsARepoItsFactoryFieldsOnlyOnAnUpdate() throws {
        let sent = try ReposRules.input(ReposRules.Draft(repo("r1"))).get().json
        #expect(sent["githubIdentity"] == .string("app"))
        #expect(sent["minBuilderIsolation"] == .string("locked") && sent["containerBuilds"] == .bool(true))
        var d = ReposRules.Draft(repo("r1"))
        d.minBuilderIsolation = ""
        #expect(try ReposRules.input(d).get().json["minBuilderIsolation"] == .null)
        d = ReposRules.Draft()
        d.cloneUrl = "u"
        #expect(try ReposRules.input(d).get().json["githubIdentity"] == nil)
    }

    @Test func containerSetupShowsOnlyForARepoThatBuildsOnLinux() {
        #expect(!ReposRules.playbookFields(for: ReposRules.Draft()).contains { $0.key == "containerSetup" })
        #expect(ReposRules.playbookFields(for: ReposRules.Draft(repo("r1"))).prefix(3).map(\.key)
            == ["buildAndTest", "tooling", "containerSetup"])
    }
}

@Suite struct FactoryContainersTests {
    @Test func readsTheRuntimeAndItsImages() async throws {
        let (c, _) = client(#"""
        {"runtime":{"architecture":"arm64","macosVersion":null,"containerVersion":null,"systemRunning":false,"claudeVersion":"2.0.0","problems":["Install container"]},
         "images":[{"key":"base","image":"base","repoId":null,"status":"failed","tag":"t","baseCommit":null,"startedAt":null,"finishedAt":null},
                   {"key":"repo:r1","image":"repo","repoId":"r1","status":"building","tag":null,"baseCommit":null,"startedAt":null,"finishedAt":null}]}
        """#)
        let status = try await c.containerStatus()
        #expect(status.isBuilding)
        #expect(status.runtime.facts.map(\.value) == ["arm64", "unknown", "not installed", "not running", "2.0.0"])
        #expect(ContainerImage.statusText(status.image(repoId: nil)) == "Last rebuild failed")
        #expect(ContainerImage.statusText(status.image(repoId: "r1")) == "Building…")
        #expect(ContainerImage.statusText(status.image(repoId: "r2")) == "Not built yet")
    }

    @Test func checksARepoLayer() async throws {
        let (c, id) = client(#"{"state":"stale","expectedTag":"x","commit":"0123456789abcdef"}"#)
        let freshness = try await c.checkContainerImage(repoId: "r1")
        #expect(freshness.text == "Out of date: its inputs changed since it was built (default branch at 0123456789ab).")
        try await c.rebuildContainerImage(repoId: nil)
        #expect(StubProtocol.recorded(id).map { $0.0.url?.path } == [
            "/api/sidecar/api/factory/containers/repos/r1/check", "/api/sidecar/api/factory/containers/base/rebuild",
        ])
    }
}

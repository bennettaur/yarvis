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
    /// Every field set, plus ones this app doesn't know at each level.
    private static let fullLine = #"""
    {"id":"a","name":"A","priority":"urgent","repos":["r1","r2"],"harness":"pi","merge":"auto",
     "inFlight":{"limit":4,"mode":"warn","burst":2},"maxQuestionRounds":5,"onVague":"ask","gateA":"ask",
     "breakdown":"always","gateB":"ask","criteriaReview":"skip","finalCheck":"skip","gateC":"ask",
     "tracker":{"kind":"azureBoards","project":"P","itemType":"Task","areaPath":"P\\Team","sprint":"next"},
     "criteriaReviewRounds":4,"fixRounds":1,
     "feeder":{"kind":"github-issues","repo":"r1","authorIds":[12,34],"keepQueued":6,"labels":["ready"],"milestone":"v2"},
     "confirmFed":false,"builderIsolation":"locked","containerCredential":"local",
     "localModelUrl":"http://127.0.0.1:1","retries":{"limit":3},"note":null}
    """#
    private static let otherLine = #"""
    {"id":"b","name":"B","priority":"high","repos":[],"harness":"claude","merge":"ask","inFlight":{"limit":2,"mode":"warn"},
     "maxQuestionRounds":3,"onVague":"stop","gateA":"auto","criteriaReview":"on","criteriaReviewRounds":2,"fixRounds":2,
     "feeder":null}
    """#

    private func lines(_ body: String) throws -> FactoryLineList {
        try JSONDecoder().decode(FactoryLineList.self, from: json(body))
    }

    private func raw(_ body: String) throws -> JSONValue { try JSONDecoder().decode(JSONValue.self, from: json(body)) }

    /// The names of the core commands sent, in order.
    private func commands(_ id: String) -> [String] {
        StubProtocol.recorded(id).map { $0.0.url?.lastPathComponent ?? "" }
    }

    @Test func loadingAndSavingLinesChangesNothing() async throws {
        let stored = "[\(Self.fullLine),\(Self.otherLine)]"
        let (c, id) = client(#"{"factoryLines":\#(stored)}"#)
        let opened = try #require(try await c.coreSettings().factoryLines)
        _ = try await c.setFactoryLines(FactoryLineDraft.drafts(opened), opened: opened)
        #expect(commands(id) == ["get_settings", "get_settings", "set_factory_lines"])
        #expect(bodyJSON(StubProtocol.recorded(id).last?.1) == .object(["lines": try raw(stored)]))
    }

    @Test func anEditChangesOnlyItsOwnField() throws {
        var d = try #require(FactoryLineDraft.drafts(lines("[\(Self.fullLine)]")).first)
        d.line.gateB = nil
        d.line.tracker?.areaPath = nil
        d.line.feeder?.keepQueued = 2
        d.line.inFlight.limit = 1
        let sent = try d.json(), stored = try raw(Self.fullLine)
        #expect(sent["gateB"] == nil && sent["tracker"]?["areaPath"] == nil)
        #expect(sent["tracker"]?["sprint"] == .string("next") && sent["retries"] == stored["retries"])
        #expect(sent["feeder"]?["keepQueued"] == .number(2) && sent["feeder"]?["milestone"] == .string("v2"))
        #expect(sent["inFlight"] == .object(["limit": .number(1), "mode": .string("warn"), "burst": .number(2)]))
        #expect(sent["gateC"] == stored["gateC"] && sent["merge"] == stored["merge"])
        d.setFeeder(on: false)
        #expect(try d.json()["feeder"] == nil)
    }

    @Test func anotherTrackerKeepsNoneOfTheOldOnesFields() throws {
        var d = try #require(FactoryLineDraft.drafts(lines("[\(Self.fullLine)]")).first)
        d.trackerKind = "azureBoards"
        #expect(d.line.tracker?.project == "P")
        d.trackerKind = "github"
        #expect(try d.json()["tracker"] == .object(["kind": .string("github")]))
        d.trackerKind = ""
        #expect(try d.json()["tracker"] == nil)
        d.trackerKind = "azureBoards"
        #expect(d.line.tracker?.itemType == "Task")
    }

    @Test func savesANewLine() async throws {
        let (c, id) = client("{}")
        var d = FactoryLineDraft.new(after: [])
        d.line.name = "A"
        _ = try await c.setFactoryLines([d], opened: FactoryLineList())
        let sent = bodyJSON(StubProtocol.recorded(id).last?.1)
        guard case .array(let list)? = sent?["lines"] else { Issue.record("no lines sent"); return }
        #expect(list.first?["id"] == .string("line-1") && list.first?["name"] == .string("A"))
        // The server reads a missing one as its default and refuses null.
        #expect(list.first?["gateC"] == nil && list.first?["breakdown"] == nil && list.first?["feeder"] == nil)
    }

    @Test func refusesToSaveOverALineItCantRead() async throws {
        let stored = #"[\#(Self.otherLine),{"id":"new","gateA":{"mode":"x"}}]"#
        // Unreadable from the start, or added since the lines were opened.
        for opened in [try lines(stored), try lines("[\(Self.otherLine)]")] {
            let (c, id) = client(#"{"factoryLines":\#(stored)}"#)
            await #expect(throws: FactoryLinesSaveError.unreadable(1)) {
                _ = try await c.setFactoryLines(FactoryLineDraft.drafts(opened), opened: opened)
            }
            #expect(commands(id) == ["get_settings"])
        }
        #expect(FactoryLinesSaveError.unreadable(1).localizedDescription.contains("saving here would delete it."))
    }

    @Test func refusesToSaveOverAChangeMadeElsewhere() async throws {
        let opened = try lines("[\(Self.fullLine)]")
        // A field this app knows, one it doesn't, a line added and a line removed.
        for now in [
            "[\(Self.fullLine.replacingOccurrences(of: #""fixRounds":1"#, with: #""fixRounds":3"#))]",
            "[\(Self.fullLine.replacingOccurrences(of: #""retries":{"limit":3}"#, with: #""retries":{"limit":4}"#))]",
            "[\(Self.fullLine),\(Self.otherLine)]",
            "[]",
        ] {
            let (c, id) = client(#"{"factoryLines":\#(now)}"#)
            await #expect(throws: FactoryLinesSaveError.changedElsewhere) {
                _ = try await c.setFactoryLines(FactoryLineDraft.drafts(opened), opened: opened)
            }
            #expect(commands(id) == ["get_settings"])
        }
    }

    /// They match what is being saved, but not what was opened.
    @Test func refusesToSaveOverTheSameLinesSavedMeanwhile() async throws {
        let now = Self.fullLine.replacingOccurrences(of: #""name":"A""#, with: #""name":"Sent""#)
        let (c, id) = client(#"{"factoryLines":[\#(now)]}"#)
        let opened = try lines("[\(Self.fullLine)]")
        var drafts = FactoryLineDraft.drafts(opened)
        drafts[0].line.name = "Sent"
        await #expect(throws: FactoryLinesSaveError.changedElsewhere) {
            _ = try await c.setFactoryLines(drafts, opened: opened)
        }
        #expect(commands(id) == ["get_settings"])
    }

    private func settings(_ lines: String) throws -> CoreSettings {
        try JSONDecoder().decode(CoreSettings.self, from: json(#"{"factoryLines":\#(lines)}"#))
    }

    @Test func linesEditedDuringASaveStayAndSaveNext() throws {
        var form = FactoryLinesForm()
        form.adopt(try settings("[\(Self.otherLine)]"))
        form.drafts[0].line.name = "Sent"
        let sent = form.drafts
        form.drafts[0].line.name = "Later"
        let answer = try settings("[\(Self.otherLine.replacingOccurrences(of: #""name":"B""#, with: #""name":"Sent""#))]")
        let tookOver = form.saved(answer, sent: sent)
        #expect(!tookOver && form.drafts[0].line.name == "Later")
        // The next save checks the server against what this one stored.
        #expect(form.opened == answer.factoryLines)

        let latest = form.drafts
        let tookOverNext = form.saved(answer, sent: latest)
        #expect(tookOverNext && form.drafts[0].line.name == "Sent" && form.drafts[0].id == latest[0].id)
    }

    @Test func aRefusedSaveKeepsTheEditsUntilAReload() throws {
        var form = FactoryLinesForm()
        form.adopt(try settings("[\(Self.otherLine)]"))
        form.drafts[0].line.name = "Mine"
        form.failed(YarvisError.http(status: 500, error: "down", detail: nil))
        #expect(!form.needsReload)
        form.failed(FactoryLinesSaveError.changedElsewhere)
        #expect(form.needsReload && form.drafts[0].line.name == "Mine" && form.unreadableMessage == nil)
        form.adopt(try settings(#"[\#(Self.fullLine),{"id":"new"}]"#))
        #expect(!form.needsReload && form.drafts.map(\.line.id) == ["a"] && form.unreadableMessage != nil)
    }

    @Test func knowsWhetherAReloadWouldLoseAnEdit() throws {
        var form = FactoryLinesForm()
        #expect(!form.hasEdits)
        form.adopt(try settings("[\(Self.fullLine),\(Self.otherLine)]"))
        #expect(!form.hasEdits)
        let loaded = form
        form.drafts[1].line.name = "Mine"
        #expect(form.hasEdits)
        form.drafts[1].line.name = loaded.drafts[1].line.name
        #expect(!form.hasEdits)
        form.drafts.append(.new(after: form.drafts))
        #expect(form.hasEdits)
        form = loaded
        form.drafts.removeLast()
        #expect(form.hasEdits)
    }

    @Test func aSavedLineKeepsItsRow() throws {
        let before = FactoryLineDraft.drafts(try lines("[\(Self.otherLine)]"))
        let after = FactoryLineDraft.drafts(try lines("[\(Self.fullLine),\(Self.otherLine)]"), previous: before)
        #expect(after[1].id == before[0].id && after[0].id != before[0].id)
    }

    @Test func aChoiceItDoesntKnowStaysInTheList() {
        let known = FactoryLineRules.mergeChoices
        #expect(FactoryLineRules.choices(known, current: "auto").count == known.count)
        #expect(FactoryLineRules.choices(known, current: "queue").last?.value == "queue")
    }

    @Test func clearsTheWarning() async throws {
        let (c, id) = client(#"{"factoryInFlightWarning":4}"#)
        #expect(try await c.setFactoryInFlightWarning(FactoryLineRules.warning("")).factoryInFlightWarning == 4)
        #expect(commands(id) == ["set_factory_in_flight_warning"])
        #expect(bodyJSON(StubProtocol.recorded(id).first?.1)?["value"] == .null)
    }

    @Test func theWarningTakesOnlyDigits() throws {
        #expect(FactoryLineRules.digits("1x2٣ ") == "12")
        #expect(try FactoryLineRules.warning("12") == 12)
        #expect(try FactoryLineRules.warning("") == nil)
        #expect(throws: SettingsFormError.self) { try FactoryLineRules.warning("99999999999999999999") }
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

    @Test func updatesOnlyWhatChangedInARepo() throws {
        let opened = repo("r1")
        var latest = opened
        latest.minBuilderIsolation = "container"
        latest.setupScript = "bun install"
        #expect(try ReposRules.update(ReposRules.Draft(opened), latest: latest).get().json == .object([:]))
        var d = ReposRules.Draft(opened)
        d.containerBuilds = false
        d.minBuilderIsolation = ""
        #expect(try ReposRules.update(d, latest: latest).get().json
            == .object(["containerBuilds": .bool(false), "minBuilderIsolation": .null]))
    }

    @Test func anEditedPlaybookKeepsTheOthersAsTheServerHasThem() throws {
        var opened = repo("r1")
        opened.playbooks = ["ci": "old", "merge": "squash", "future": "kept"]
        var latest = opened
        latest.playbooks = ["ci": "newer", "merge": "squash", "future": "kept", "deploy": "added"]
        var d = ReposRules.Draft(opened)
        d.playbooks["merge"] = "queue"
        #expect(try ReposRules.update(d, latest: latest).get().json == .object(["playbooks": .object([
            "ci": .string("newer"), "merge": .string("queue"), "future": .string("kept"), "deploy": .string("added"),
        ])]))
    }

    @Test func clearsAPlaybookAndDoesntBringBackADeletedOne() throws {
        var opened = repo("r1")
        opened.playbooks = ["ci": "old", "future": "gone"]
        var latest = opened
        latest.playbooks = ["ci": "old"]
        var d = ReposRules.Draft(opened)
        d.playbooks["ci"] = ""
        #expect(try ReposRules.update(d, latest: latest).get().json
            == .object(["playbooks": .object(["ci": .string("")])]))
    }

    @Test func aRepoTheFormWouldRefuseStillSendsOnlyTheEdit() throws {
        var opened = repo("r1")
        opened.verificationChecks = []
        var latest = opened
        latest.setupScript = "bun install"
        var d = ReposRules.Draft(opened)
        d.verificationChecks = ["summary"]
        #expect(try ReposRules.update(d, latest: latest).get().json
            == .object(["verificationChecks": .array([.string("summary")])]))
    }

    @Test func takingARepoOffTheAppTurnsSignedApprovalOff() throws {
        var saved = repo("r1")
        saved.requireSignedApproval = true
        var d = ReposRules.Draft(saved)
        d.githubIdentity = "user"
        #expect(try ReposRules.update(d, latest: saved).get().json
            == .object(["githubIdentity": .string("user"), "requireSignedApproval": .bool(false)]))
        saved.requireSignedApproval = false
        d = ReposRules.Draft(saved)
        d.githubIdentity = "user"
        #expect(try ReposRules.update(d, latest: saved).get().json == .object(["githubIdentity": .string("user")]))
    }

    @Test func containerSetupShowsOnlyForARepoThatBuildsOnLinux() {
        #expect(!ReposRules.playbookFields(for: ReposRules.Draft()).contains { $0.key == "containerSetup" })
        #expect(ReposRules.playbookFields(for: ReposRules.Draft(repo("r1"))).prefix(4).map(\.key)
            == ["buildAndTest", "tooling", "testEnvironment", "containerSetup"])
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

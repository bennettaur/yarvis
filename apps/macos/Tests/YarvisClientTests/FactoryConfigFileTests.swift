import Foundation
import Testing
@testable import YarvisClient

private func repo(_ id: String, _ name: String, cloneUrl: String? = nil, playbooks: [String: String] = [:],
                  paths: [String] = []) -> Repo {
    Repo(id: id, name: name, owner: "acme", repo: name, cloneUrl: cloneUrl ?? "https://github.com/acme/\(name).git",
         playbooks: playbooks, protectedPaths: paths)
}

private extension JSONValue {
    subscript(index: Int) -> JSONValue? {
        guard case .array(let items) = self, items.indices.contains(index) else { return nil }
        return items[index]
    }
}

private let feeder: JSONValue = .object([
    "kind": .string("github-issues"), "repo": .string("r1"), "authorIds": .array([.number(7)]),
    "keepQueued": .number(1), "labels": .array([.string("ready")]),
])

/// A line as the server stores it. A `.null` in `over` leaves that setting out.
private func line(_ over: [String: JSONValue] = [:]) -> JSONValue {
    guard case .object(var fields)? = try? FactoryLineDraft.new(after: []).json() else { fatalError("not an object") }
    let base: [String: JSONValue] = ["id": .string("main"), "name": .string("Main"),
                                     "repos": .array([.string("r1")]), "gateA": .string("ask")]
    fields.merge(base) { $1 }
    fields.merge(over) { $1 }
    return .object(fields.filter { $0.value != .null })
}

private func now(lines: [JSONValue] = [line()], repos: [Repo] = [repo("r1", "widget"), repo("r2", "gadget")],
                 harnessIds: [String] = ["claude"]) throws -> FactoryConfigNow {
    let settings = try JSONDecoder().decode(CoreSettings.self, from: JSONEncoder().encode(
        JSONValue.object(["factoryLines": .array(lines)])))
    var now = try FactoryConfigNow(settings: settings, repos: repos, config: .init(paused: false, buildTimeoutMinutes: 120))
    now.harnessIds = harnessIds
    return now
}

private func fileText(lines: [JSONValue] = [], repos: [JSONValue] = [], over: [String: JSONValue] = [:]) -> String {
    JSONValue.object([
        "yarvisFactory": .number(1), "lines": .array(lines), "inFlightWarning": .null,
        "buildTimeoutMinutes": .number(120), "repos": .array(repos),
    ].merging(over) { $1 }).prettyPrinted
}

private func plan(_ over: [String: JSONValue], from: FactoryConfigNow? = nil) throws -> FactoryConfigImport {
    let widget: [String: JSONValue] = ["repos": .array([.string("acme/widget")])]
    return FactoryConfigImport(try FactoryConfigFile(parsing: fileText(lines: [line(widget.merging(over) { $1 })])),
                               into: try from ?? now())
}

@Suite struct FactoryConfigFileTests {
    @Test func comesBackUnchangedOnAMachineWhoseReposHaveOtherIds() throws {
        let here = try now(lines: [line(["feeder": feeder, "aNewSetting": .string("kept")])], repos: [
            repo("r1", "widget", playbooks: ["tooling": "Use mise."], paths: ["ci"]),
            repo("r2", "gadget", playbooks: ["ci": "Not picked."]),
        ])
        #expect(here.lineRepoIds == ["r1"])
        let text = FactoryConfigFile(here, picked: ["r1"]).text
        #expect(!text.contains("Not picked."))
        let plan = FactoryConfigImport(try FactoryConfigFile(parsing: text),
                                       into: try now(lines: [], repos: [repo("other", "Widget")]))
        #expect(plan.notes.isEmpty && plan.lines.count == 1)
        #expect(plan.lines[0].isNew && plan.lines[0].json["repos"] == .array([.string("other")]))
        #expect(plan.lines[0].json["feeder"]?["repo"] == .string("other"))
        #expect(plan.lines[0].json["aNewSetting"] == .string("kept"))
        #expect(plan.lines[0].changes.contains("aNewSetting: kept"))
        #expect(plan.repos.map(\.repo.id) == ["other"] && plan.repos[0].addedPaths == ["ci"])
        #expect(plan.repos[0].playbooks == [.init(key: "tooling", label: "Tooling", text: "Use mise.", replaces: false)])
    }

    @Test func hasEachPlaybookCheckedAsItWasWritten() throws {
        let file = FactoryConfigFile(try now(repos: [repo("r1", "widget", playbooks: ["ci": "One\nTwo"])]), picked: ["r1"])
        #expect(file.textsToScan == [.init(place: "the CI playbook of acme/widget", text: "One\nTwo"),
                                     .init(place: "the file", text: file.text)])
    }

    @Test func namesAnAzureRepoByItsOrganizationAndProjectToo() throws {
        let azure = repo("r1", "widget", cloneUrl: "https://dev.azure.com/org/team/_git/widget")
        let file = FactoryConfigFile(try now(repos: [azure]), picked: [])
        #expect(file.lines[0]["repos"] == .array([.string("org/team/widget")]) && file.repos.isEmpty)
    }

    @Test func findsNothingToDoInWhatIsAlreadySaved() throws {
        #expect(try plan([:]).isEmpty)
    }

    @Test func asksAboutEachThingThatLetsTheFactoryDoMore() throws {
        let strict = line(["gateB": .string("ask"), "gateC": .string("ask"), "builderIsolation": .string("locked"),
                           "feeder": feeder])
        let loose: [String: JSONValue] = [
            "merge": .string("auto"), "gateA": .string("auto"), "gateB": .string("auto"), "gateC": .string("auto"),
            "criteriaReview": .string("skip"), "finalCheck": .string("skip"), "confirmFed": .bool(false),
            "builderIsolation": .string("host"), "harness": .string("other"),
            "feeder": .object(["kind": .string("github-issues"), "repo": .string("acme/widget"),
                               "authorIds": .array([.number(7), .number(9)]), "keepQueued": .number(1),
                               "labels": .array([])]),
        ]
        let found = try plan(loose, from: now(lines: [strict], harnessIds: ["claude", "other"]))
        #expect(found.lines[0].loosens == [
            "Merges its own PRs without asking you",
            "Builds without you approving the criteria (gate A)",
            "Builds a split into tickets without you approving it (gate B)",
            "Ends a run with several tickets without your sign-off (gate C)",
            "Skips the criteria checker",
            "Skips the final check of the merged code",
            "Builds issues it was fed without asking you first",
            "Starts its builders with the \"other\" harness",
            "Isolates its builders less: host",
            "Is fed issues by GitHub user 9",
            "Is fed issues without the \"ready\" label",
        ])
        #expect(found.confirmations.count == 11 && found.confirmations.contains("main: Skips the criteria checker"))
    }

    @Test func asksBeforeALineBuildsElsewhereOrSendsItsModelCallsElsewhere() throws {
        let found = try plan(["repos": .array([.string("acme/widget"), .string("acme/gadget")]),
                              "localModelUrl": .string("http://127.0.0.1:11434")])
        #expect(found.lines[0].loosens == ["Also builds in acme/gadget",
                                           "Sends its builders' model calls to http://127.0.0.1:11434"])
    }

    @Test func asksWhatANewLineDoesBeyondOnesAddedHere() throws {
        let found = try plan(["id": .string("new"), "merge": .string("auto"), "confirmFed": .bool(false),
                              "feeder": .object(["repo": .string("acme/widget"), "authorIds": .array([.number(7)])])])
        #expect(found.lines[0].isNew)
        #expect(found.lines[0].loosens == [
            "Merges its own PRs without asking you",
            "Builds issues it was fed without asking you first",
            "Is fed issues by GitHub user 7",
        ])
        #expect(!found.isAllowed(confirmed: []))
        #expect(!found.isAllowed(confirmed: ["new: Is fed issues by GitHub user 7"]))
        #expect(found.isAllowed(confirmed: found.confirmations))
        #expect(try !plan([:]).isAllowed(confirmed: []))
    }

    @Test func aFeederMovedToAnotherRepoAsksForItsAuthorsAgain() throws {
        let from = try now(lines: [line(["feeder": feeder])])
        func moved(to repo: String) throws -> FactoryConfigImport {
            try plan(["feeder": .object(["repo": .string(repo), "authorIds": .array([.number(7)]),
                                         "labels": .array([.string("ready")])])], from: from)
        }
        #expect(try moved(to: "acme/widget").lines[0].loosens.isEmpty)
        #expect(try moved(to: "acme/gadget").lines[0].loosens == ["Is fed issues by GitHub user 7"])
        let gone = try moved(to: "acme/gone")
        #expect(gone.lines[0].json["feeder"] == .null)
        #expect(gone.notes == ["The line \"Main\" gets no feeder: acme/gone isn't registered here."])
    }

    @Test func showsOnlyThePlaybooksThatDifferAndWhichReplaceYours() throws {
        let text = fileText(repos: [.object(["repo": .string("ACME/widget"), "protectedPaths": .array([]),
                                             "playbooks": .object(["ci": .string("New"), "tooling": .string("Same")])])])
        let here = try now(repos: [repo("r1", "widget", playbooks: ["ci": "Old", "tooling": "Same"])])
        let found = FactoryConfigImport(try FactoryConfigFile(parsing: text), into: here)
        #expect(found.repos[0].playbooks == [.init(key: "ci", label: "CI", text: "New", replaces: true)])
    }

    @Test func asksAboutAGateTheFileLeavesOut() throws {
        #expect(try plan(["gateA": .null]).lines[0].loosens == [
            "Builds without you approving the criteria (gate A)",
            "Builds a split into tickets without you approving it (gate B)",
        ])
    }

    @Test func doesntAskAboutAChangeThatOnlyTightens() throws {
        let found = try plan(["gateC": .string("ask"),
                              "inFlight": .object(["limit": .number(2), "mode": .string("hold")])])
        #expect(found.lines[0].loosens.isEmpty)
        #expect(found.lines[0].changes == ["Builds at once: 1 → 2", "Sign-off: auto → ask"])
    }

    @Test func saysWhatItCantBringOver() throws {
        let text = fileText(lines: [
            line(["id": .string("a"), "name": .string("A"), "repos": .array([.string("acme/gone")])]),
            line(["id": .string("b"), "name": .string("B"), "harness": .string("pi"),
                  "repos": .array([.string("acme/widget"), .string("acme/gone")])]),
        ], repos: [.object(["repo": .string("acme/gone"), "playbooks": .object([:]), "protectedPaths": .array([])])])
        let found = FactoryConfigImport(try FactoryConfigFile(parsing: text), into: try now())
        #expect(found.lines.map(\.id) == ["b"])
        #expect(found.lines[0].json["repos"] == .array([.string("r1")]))
        #expect(found.lines[0].json["harness"] == .string("claude"))
        #expect(found.notes == [
            "The line \"A\" is left out: none of its repos are registered here.",
            "The line \"B\" gets the built-in harness: \"pi\" isn't set up here, or the assistant may not start it.",
            "acme/gone isn't registered here. Add it under Repositories, then import again.",
        ])
    }

    private func refusal(_ text: String) -> String {
        do { _ = try FactoryConfigFile(parsing: text) } catch { return error.localizedDescription }
        return "none"
    }

    @Test func refusesInvisibleCharacters() {
        let withText = { (text: String) in fileText(repos: [
            .object(["repo": .string("acme/widget"), "playbooks": .object(["ci": .string(text)]),
                     "protectedPaths": .array([])]),
        ]) }
        #expect(refusal(withText("Run\u{200B} it")).hasPrefix("\"ci\" holds invisible characters"))
        #expect(refusal(withText("Run it\n\tthen stop")) == "none")
        #expect(refusal(fileText(over: ["a\u{200B}b": .null])).contains("holds invisible characters"))
    }

    @Test func refusesFilesItCantRead() {
        #expect(refusal("{").contains("isn't valid JSON"))
        let plain = line(["repos": .array([])])
        let odd: [String] = [
            "{}",
            "[]",
            fileText(over: ["yarvisFactory": .number(2)]),
            fileText(over: ["inFlightWarning": .string("3")]),
            fileText(lines: [.object(["id": .string("a")])]),
            fileText(lines: [plain, plain]),
            fileText(lines: [line(["merge": .object(["auto": .null])])]),
            fileText(lines: [line(["confirmFed": .number(0)])]),
            fileText(repos: [.object(["repo": .string("a/b"), "playbooks": .object(["nope": .string("x")]),
                                      "protectedPaths": .array([])])]),
            fileText(repos: ["acme/widget", "Acme/Widget"].map {
                .object(["repo": .string($0), "playbooks": .object([:]), "protectedPaths": .array([])])
            }),
        ]
        for text in odd { #expect(refusal(text).contains("can read"), "\(text)") }
    }

    @Test func wontWorkFromLinesItCantRead() {
        #expect(throws: FactoryLinesSaveError.self) { try now(lines: [line(), .object(["id": .number(4)])]) }
    }
}

@Suite struct FactoryConfigImportCallTests {
    @Test func asksTheServerForCredentialsInEachText() async throws {
        let (session, id) = StubProtocol.session { _, _ in (200, json(#"{"found":"a GitHub token"}"#)) }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        let file = FactoryConfigFile(try now(repos: [repo("r1", "widget", playbooks: ["ci": "One"])]), picked: ["r1"])
        #expect(try await client.scanFactoryConfig(file) == "a GitHub token")
        let (sent, body) = try #require(StubProtocol.recorded(id).first)
        #expect(sent.url?.path == "/api/sidecar/api/factory/config-file/scan")
        #expect(bodyJSON(body)?["texts"] == .array([
            .object(["place": .string("the CI playbook of acme/widget"), "text": .string("One")]),
            .object(["place": .string("the file"), "text": .string(file.text)]),
        ]))
    }

    /// Keeps the lines, playbooks and paths the file doesn't name.
    @Test func savesOnlyOverWhatTheFileNames() async throws {
        let other = line(["id": .string("other"), "aNewSetting": .bool(true)])
        let here = try now(lines: [other, line()], repos: [repo("r1", "widget", playbooks: ["tooling": "Mine"], paths: ["a"])])
        let text = fileText(
            lines: [line(["repos": .array([.string("acme/widget")]), "gateC": .string("ask")]),
                    line(["id": .string("new"), "repos": .array([.string("acme/widget")])])],
            repos: [.object(["repo": .string("acme/widget"), "playbooks": .object(["ci": .string("Theirs")]),
                             "protectedPaths": .array([.string("a"), .string("b")])])],
            over: ["inFlightWarning": .number(4), "buildTimeoutMinutes": .number(60)])
        let plan = FactoryConfigImport(try FactoryConfigFile(parsing: text), into: here)
        let settings = String(decoding: try JSONEncoder().encode(
            JSONValue.object(["factoryLines": .array([other, line()])])), as: UTF8.self)
        let (session, id) = StubProtocol.session { req, _ in
            let path = req.url?.path ?? ""
            if path.hasSuffix("/factory/config") { return (200, json(#"{"paused":true,"buildTimeoutMinutes":120}"#)) }
            return (200, json(path.contains("/repos/") ? "{}" : settings))
        }
        try await YarvisClient(baseURL: base, token: "t", session: session).applyFactoryImport(plan, over: here)

        let sent = StubProtocol.recorded(id).map { ($0.0.httpMethod ?? "", $0.0.url?.path ?? "", bodyJSON($0.1)) }
        let lines = try #require(sent.first { $0.1.hasSuffix("set_factory_lines") }?.2)
        let saved = lines["lines"] ?? lines["args"]?["lines"]
        #expect(saved?[0] == other)
        #expect(saved?[1]?["gateC"] == .string("ask") && saved?[1]?["repos"] == .array([.string("r1")]))
        #expect(saved?[2]?["id"] == .string("new") && saved?[3] == nil)
        let warning = try #require(sent.first { $0.1.hasSuffix("set_factory_in_flight_warning") }?.2)
        #expect((warning["value"] ?? warning["args"]?["value"]) == .number(4))
        let config = try #require(sent.last { $0.1.hasSuffix("/factory/config") && $0.0 != "GET" }?.2)
        #expect(config["buildTimeoutMinutes"] == .number(60) && config["paused"] == .bool(true))
        let patch = try #require(sent.first { $0.1.hasSuffix("/api/repos/r1") })
        #expect(patch.0 == "PATCH" && patch.2 == .object([
            "playbooks": .object(["tooling": .string("Mine"), "ci": .string("Theirs")]),
            "protectedPaths": .array([.string("a"), .string("b")]),
        ]))
    }

    @Test func savesNothingWhenTheLinesChangedMeanwhile() async throws {
        let here = try now()
        let text = fileText(lines: [line(["repos": .array([.string("acme/widget")]), "gateC": .string("ask")])],
                            repos: [.object(["repo": .string("acme/widget"), "playbooks": .object(["ci": .string("x")]),
                                             "protectedPaths": .array([])])],
                            over: ["inFlightWarning": .number(4), "buildTimeoutMinutes": .number(60)])
        let plan = FactoryConfigImport(try FactoryConfigFile(parsing: text), into: here)
        let (session, id) = StubProtocol.session { _, _ in (200, json(#"{"factoryLines":[]}"#)) }
        await #expect(throws: FactoryLinesSaveError.self) {
            try await YarvisClient(baseURL: base, token: "t", session: session).applyFactoryImport(plan, over: here)
        }
        #expect(StubProtocol.recorded(id).map { $0.0.url?.path ?? "" }.allSatisfy { $0.hasSuffix("/get_settings") })
    }
}

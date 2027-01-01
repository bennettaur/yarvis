import Foundation
import Testing
@testable import YarvisClient

private func client(_ status: Int = 200, _ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func url(_ s: String) -> URL { URL(string: s)! }

private let head = String(repeating: "a", count: 40)

@Suite struct SecurityKeysAPITests {
    @Test func listsKeysAndShowsOnlyActiveOnes() async throws {
        let (c, id) = client(200, """
        [{"id":"k1","name":"Work","vendor":"YubiKey","rpId":"localhost","createdBy":"d1","createdAt":3000,
          "lastUsedAt":null,"revokedAt":null},
         {"id":"k2","name":"Old","vendor":"Google Titan","rpId":"localhost","createdBy":null,"createdAt":3000,
          "lastUsedAt":5000,"revokedAt":9000}]
        """)
        let keys = try await c.securityKeys()
        let seconds = { (date: Date) in "\(Int(date.timeIntervalSince1970))s" }
        #expect(SecurityKeyRules.active(keys).map(\.id) == ["k1"])
        #expect(SecurityKeyRules.detail(keys[0], formatDate: seconds)
            == "YubiKey · works on localhost · added 3s · never used")
        #expect(SecurityKeyRules.detail(keys[1], formatDate: seconds)
            == "Google Titan · works on localhost · added 3s · last used 5s")
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/security-keys")
    }

    @Test func copiesTheWholeExport() async throws {
        let body = """
        {"version":1,"keys":[{"name":"Work","vendor":"YubiKey","credentialId":"c",
          "publicKey":{"kty":"EC","crv":"P-256","x":"a_b","y":"y"},"rpId":"localhost",
          "origin":"http://localhost:7878"}]}
        """
        let (c, id) = client(200, body)
        let export = try await c.exportSecurityKeys()
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/security-keys/export")
        #expect(export.origins == ["http://localhost:7878"])
        #expect(bodyJSON(json(export.fileText)) == bodyJSON(json(body)))
        #expect(export.fileText.contains("http://localhost:7878"))
        #expect(!export.fileText.contains("1.0"))
    }

    @Test func revokingAsksForACodeWhenTheServerWantsOne() async throws {
        let (session, id) = StubProtocol.session { req, _ in
            req.httpMethod == "DELETE" ? (403, json(#"{"error":"reauth_required"}"#)) : (200, json("{}"))
        }
        let c = YarvisClient(baseURL: base, token: "tok", session: session)
        await #expect(throws: YarvisError.reauthRequired) {
            try await c.withFreshCode({ _ in "123456" }) { try await c.revokeSecurityKey(id: "a/b") }
        }
        let sent = StubProtocol.recorded(id).map { "\($0.0.httpMethod ?? "") \($0.0.url?.absoluteString ?? "")" }
        #expect(sent == [
            "DELETE https://yarvis.example.ts.net/api/security-keys/a%2Fb",
            "POST https://yarvis.example.ts.net/api/auth/reverify",
            "DELETE https://yarvis.example.ts.net/api/security-keys/a%2Fb",
        ])
    }
}

@Suite struct SecurityKeyPageTests {
    @Test(arguments: [
        ("https://yarvis.example.ts.net", "https://yarvis.example.ts.net"),
        ("http://localhost:7878", "http://localhost:7878"),
        ("http://127.0.0.1:7878", "http://localhost:7878"),
        ("http://[::1]:7878", "http://localhost:7878"),
        ("https://100.64.0.1", nil),
        ("https://[fd7a::1]", nil),
    ] as [(String, String?)])
    func addsKeysOnlyOnAName(server: String, page: String?) {
        #expect(SecurityKeyRules.registrationPage(server: url(server))?.absoluteString == page)
    }

    @Test func signsOnTheAppsOwnAddressWhenAKeyWorksThere() {
        let origins = ["https://other.example.com", "https://yarvis.example.ts.net:443"]
        #expect(SecurityKeyRules.signingPage(origins: origins, server: base)?.host == "yarvis.example.ts.net")
    }

    @Test func signsOnAnotherAddressAKeyWasAddedOn() {
        #expect(SecurityKeyRules.signingPage(origins: ["https://other.example.com"], server: base)
            == url("https://other.example.com"))
    }

    @Test func aLocalhostKeyNeedsTheServerOnThisMac() {
        let origins = ["http://localhost:7878"]
        #expect(SecurityKeyRules.signingPage(origins: origins, server: base) == nil)
        #expect(SecurityKeyRules.signingPage(origins: origins, server: url("http://127.0.0.1:7878"))
            == url("http://localhost:7878"))
    }

    @Test func aLocalhostKeyFromAnotherPortIsNotThisServer() {
        let origins = ["http://localhost:1420", "http://localhost:7878"]
        for server in ["http://localhost:7878", "http://127.0.0.1:7878", "http://127.0.0.2:7878"] {
            #expect(SecurityKeyRules.signingPage(origins: origins, server: url(server)) == url("http://localhost:7878"))
        }
        #expect(SecurityKeyRules.signingPage(origins: ["http://localhost:1420"], server: url("http://localhost:7878"))
            == nil)
    }

    @Test func prefersHttpsWhenNoKeyWorksOnTheAppsOwnAddress() {
        let origins = ["http://localhost:7878", "https://other.example.com"]
        #expect(SecurityKeyRules.signingPage(origins: origins, server: url("http://127.0.0.2:7878"))
            == url("https://other.example.com"))
    }

    @Test func noUsableKeyMeansNoPage() {
        #expect(SecurityKeyRules.signingPage(origins: [], server: base) == nil)
        #expect(SecurityKeyRules.signingPage(origins: ["http://plain.example.com", "file:///x"], server: base) == nil)
    }
}

@Suite struct SignedApprovalStateTests {
    private let ref = PrRef.github(owner: "acme", repo: "web", number: 1)

    private func button(_ ref: PrRef, _ status: PrUiStatus = .awaitingReview, page: URL? = base,
                        head: String? = head, refusal: String? = nil) -> SignedApprovalState {
        signedApprovalState(ref, status: status, page: page, head: head, refusal: refusal)
    }

    @Test func isReadyOnAnOpenGithubPr() {
        for status in [PrUiStatus.draft, .ciFailing, .awaitingReview, .readyToMerge] {
            #expect(button(ref, status) == .ready(page: base, head: head))
        }
    }

    @Test func isHiddenWhereNothingCanBeSigned() {
        #expect(button(.azure(org: "o", project: "p", repo: "r", prId: 1)) == .hidden)
        #expect(button(ref, .merged) == .hidden)
        #expect(button(ref, .closed) == .hidden)
        #expect(button(ref, page: nil) == .hidden)
    }

    @Test func saysWhyThereIsNoCommitToSign() {
        #expect(button(ref, head: nil) == .disabled("There's no reviewed commit to sign yet"))
        #expect(button(ref, head: nil, refusal: "Too big") == .disabled("Too big"))
        #expect(button(ref, head: "abc1234") == .disabled("There's no reviewed commit to sign yet"))
    }

    @Test func signsOnlyTheCommitOfAWholeDiff() {
        func button(_ files: PrFileSet?) -> SignedApprovalState {
            let pin = prsMergePin(files, provider: .github)
            return self.button(ref, head: pin.head, refusal: pin.refusal)
        }
        #expect(button(PrFileSet(headSha: head, files: [], incomplete: false)) == .ready(page: base, head: head))
        #expect(button(PrFileSet(headSha: head, files: [], incomplete: true)) == .disabled(tooManyFilesToMerge))
        #expect(button(PrFileSet(headSha: nil, files: [], incomplete: false))
            == .disabled("There's no reviewed commit to sign yet"))
        #expect(button(nil) == .disabled("There's no reviewed commit to sign yet"))
    }

    @Test func warnsUnlessThePrIsStillAtTheCommit() {
        #expect(SecurityKeyRules.movedWarning(signing: head, latest: head) == nil)
        for latest in [String(repeating: "b", count: 40), ""] {
            #expect(SecurityKeyRules.movedWarning(signing: head, latest: latest)?.contains("moved past") == true)
        }
    }
}

@Suite struct SigningChangeTests {
    private func repo(required: Bool, identity: String = "app") -> Repo {
        Repo(id: "r", name: "n", owner: "o", repo: "r", cloneUrl: "u", githubIdentity: identity,
             requireSignedApproval: required)
    }

    private func change(_ saved: Repo, to required: Bool) -> Bool? {
        var d = ReposRules.Draft(saved)
        d.requireSignedApproval = required
        return ReposRules.signingChange(d, latest: saved)
    }

    @Test func sendsTheUsersChange() {
        #expect(change(repo(required: false), to: true) == true)
        #expect(change(repo(required: true), to: false) == false)
    }

    @Test func leavesAnUntouchedRequirementAlone() {
        #expect(change(repo(required: true), to: true) == nil)
        #expect(change(repo(required: true, identity: "user"), to: false) == nil)
    }

    @Test func anOldDraftNeverUndoesAChangeMadeElsewhere() {
        var d = ReposRules.Draft(repo(required: false))
        #expect(ReposRules.signingChange(d, latest: repo(required: true)) == nil)
        d.githubIdentity = "user"
        #expect(ReposRules.signingChange(d, latest: repo(required: true)) == nil)
        // Moved onto the app elsewhere, with the requirement already on.
        #expect(ReposRules.signingChange(ReposRules.Draft(repo(required: true, identity: "user")),
                                         latest: repo(required: true)) == nil)
    }

    @Test func readsTheRequirementFromTheServersRepo() throws {
        let read = try JSONDecoder().decode(Repo.self, from: json("""
        {"id":"r","name":"n","owner":"o","repo":"r","cloneUrl":"u","githubIdentity":"app",
         "requireSignedApproval":true}
        """))
        let d = ReposRules.Draft(read)
        #expect(d.buildsAsApp && d.requireSignedApproval)
    }
}

private let signedRepo = Repo(id: "r", name: "n", owner: "o", repo: "r", cloneUrl: "u", githubIdentity: "app",
                              requireSignedApproval: true)

/// Answers a repo save, with `repo` as the one it has.
private final class RepoServer: @unchecked Sendable {
    enum Answer {
        case saves, refuses, needsCode
        /// Wants a code, then fails to check it.
        case cannotCheckTheCode
        /// Fails with an error that doesn't say whether it saved.
        case breaks
        /// Too old to know `requireSignedApproval`, so it saves the rest.
        case ignoresTheRequirement
    }

    private let lock = NSLock()
    private var _answer: Answer
    private let repo: Repo?

    init(_ answer: Answer = .saves, repo: Repo? = signedRepo) {
        _answer = answer
        self.repo = repo
    }

    var answer: Answer {
        get { lock.withLock { _answer } }
        set { lock.withLock { _answer = newValue } }
    }

    private func patched(_ body: Data?) -> Data {
        var saved = repo!
        if answer != .ignoresTheRequirement, case .bool(let required)? = bodyJSON(body)?["requireSignedApproval"] {
            saved.requireSignedApproval = required
        }
        return try! JSONEncoder().encode(saved)
    }

    func client() -> (YarvisClient, String) {
        let (session, id) = StubProtocol.session { [self] req, body in
            switch (req.httpMethod, answer) {
            case ("GET", _): return (200, try! JSONEncoder().encode([repo].compactMap { $0 }))
            case ("POST", .cannotCheckTheCode): return (500, json(#"{"error":"it broke"}"#))
            case ("POST", _):
                answer = .saves
                return (200, json("{}"))
            case (_, .refuses): return (400, json(#"{"error":"bad clone URL"}"#))
            case (_, .needsCode), (_, .cannotCheckTheCode): return (403, json(#"{"error":"reauth_required"}"#))
            case (_, .breaks): return (500, json(#"{"error":"it broke"}"#))
            default: return (200, patched(body))
            }
        }
        return (YarvisClient(baseURL: base, token: "tok", session: session), id)
    }
}

/// The open form, which hears about a save whose answer was lost.
@MainActor private final class OpenForm {
    var draft: ReposRules.Draft
    init(_ draft: ReposRules.Draft) { self.draft = draft }
}

@Suite struct RepoSaveTests {
    private let saved = signedRepo

    /// The writes sent, in order.
    private func methods(_ id: String) -> [String] {
        StubProtocol.recorded(id).compactMap { $0.0.httpMethod }.filter { $0 != "GET" }
    }

    private func patches(_ id: String) -> [JSONValue?] {
        StubProtocol.recorded(id).filter { $0.0.httpMethod == "PATCH" }.map { bodyJSON($0.1) }
    }

    private func save(_ c: YarvisClient, _ d: ReposRules.Draft, code: String? = nil) async throws {
        try await save(c, OpenForm(d), code: code)
    }

    @MainActor private func save(_ c: YarvisClient, _ form: OpenForm, code: String? = nil) async throws {
        try await c.saveRepo(id: "r", form.draft, code: { _ in code },
                             maybeStored: { form.draft.recordMaybeStored($0) })
    }

    @Test func sendsOnlyTheEditOverTheRepoAsItIsNow() async throws {
        var now = saved
        now.setupScript = "bun install"
        now.playbooks = ["ci": "newer"]
        let (c, id) = RepoServer(repo: now).client()
        var d = ReposRules.Draft(saved)
        d.name = "renamed"
        d.playbooks["merge"] = "squash"
        try await save(c, d)
        #expect(patches(id) == [.object(["name": .string("renamed"), "playbooks": .object([
            "ci": .string("newer"), "merge": .string("squash"),
        ])])])
    }

    @Test func aRepoRemovedElsewhereIsNotSaved() async throws {
        let (c, id) = RepoServer(repo: nil).client()
        await #expect(throws: SettingsFormError("This repo was removed somewhere else.")) {
            try await save(c, ReposRules.Draft(saved))
        }
        #expect(methods(id).isEmpty)
    }

    /// The first save went through although it answered with an error, so an
    /// edit put back since still has to be sent.
    @Test @MainActor func sendsAnEditPutBackAfterASaveWhoseAnswerWasLost() async throws {
        let opened = Repo(id: "r", name: "n", owner: "o", repo: "r", cloneUrl: "u", playbooks: ["ci": "old"],
                          githubIdentity: "user")
        var now = opened
        now.githubIdentity = "app"
        now.playbooks = ["ci": "new"]
        let server = RepoServer(.breaks, repo: now)
        let (c, id) = server.client()
        let form = OpenForm(ReposRules.Draft(opened))
        form.draft.githubIdentity = "app"
        form.draft.playbooks["ci"] = "new"
        form.draft.requireSignedApproval = true
        await #expect(throws: YarvisError.self) { try await save(c, form) }

        server.answer = .saves
        form.draft.githubIdentity = "user"
        form.draft.playbooks["ci"] = "old"
        try await save(c, form)
        #expect(patches(id).last == .object(["githubIdentity": .string("user"),
                                             "playbooks": .object(["ci": .string("old")]),
                                             "requireSignedApproval": .bool(false)]))
    }

    /// Nothing was stored, so an edit put back has nothing to undo.
    @Test(arguments: [RepoServer.Answer.refuses, .needsCode, .cannotCheckTheCode])
    @MainActor private func forgetsAnEditTheServerRefused(_ refusal: RepoServer.Answer) async throws {
        let server = RepoServer(refusal)
        let (c, id) = server.client()
        let form = OpenForm(ReposRules.Draft(saved))
        form.draft.setupScript = "bun install"
        form.draft.requireSignedApproval = false
        let code = refusal == .cannotCheckTheCode ? "123456" : nil
        await #expect(throws: YarvisError.self) { try await save(c, form, code: code) }

        server.answer = .saves
        form.draft.setupScript = ""
        form.draft.requireSignedApproval = true
        form.draft.name = "renamed"
        try await save(c, form)
        #expect(patches(id).last == .object(["name": .string("renamed")]))
    }

    @Test func saysWhenTheRequirementWasTurnedOnElsewhere() async throws {
        let (c, _) = RepoServer(.refuses).client()
        var opened = saved
        opened.requireSignedApproval = false
        var d = ReposRules.Draft(opened)
        d.cloneUrl = "v"
        let error = await #expect(throws: SettingsFormError.self) { try await save(c, d) }
        #expect(error?.message == "bad clone URL. Require a signed approval was turned on somewhere else after you "
            + "opened this form. Cancel and edit the repo again to change it.")

    }

    @Test func showsTheServersErrorAloneWhenTheRequirementDidntChange() async throws {
        var off = saved
        off.requireSignedApproval = false
        let refusal = YarvisError.http(status: 400, error: "bad clone URL", detail: nil)
        for repo in [saved, off] {
            let (c, _) = RepoServer(.refuses, repo: repo).client()
            var d = ReposRules.Draft(repo)
            d.cloneUrl = "v"
            await #expect(throws: refusal) { try await save(c, d) }
        }
        // A failed save wasn't refused over the requirement.
        let (c, _) = RepoServer(.breaks).client()
        var d = ReposRules.Draft(off)
        d.cloneUrl = "v"
        await #expect(throws: YarvisError.http(status: 500, error: "it broke", detail: nil)) {
            try await save(c, d)
        }
    }

    @Test func sendsTheRequirementWithTheOtherFields() async throws {
        let (c, id) = RepoServer().client()
        var d = ReposRules.Draft(saved)
        d.requireSignedApproval = false
        d.cloneUrl = "v"
        try await save(c, d)
        #expect(methods(id) == ["PATCH"])
        #expect(patches(id) == [.object(["cloneUrl": .string("v"), "requireSignedApproval": .bool(false)])])
    }

    @Test func asksForACodeAndSendsTheWholeSaveAgain() async throws {
        let (c, id) = RepoServer(.needsCode).client()
        var d = ReposRules.Draft(saved)
        d.requireSignedApproval = false
        d.name = "renamed"
        try await save(c, d, code: "123456")
        #expect(methods(id) == ["PATCH", "POST", "PATCH"])
        #expect(patches(id).first == patches(id).last)
    }

    @Test @MainActor func aCancelledCodeSavesNothingAndKeepsTheEdits() async throws {
        let (c, id) = RepoServer(.needsCode).client()
        var d = ReposRules.Draft(saved)
        d.requireSignedApproval = false
        d.name = "renamed"
        let form = OpenForm(d)
        await #expect(throws: YarvisError.reauthRequired) { try await save(c, form) }
        #expect(methods(id) == ["PATCH"])
        #expect(form.draft == d)
    }

    /// The server may have made a change it answered with an error, so ticking
    /// the box back to where the form started still has to be sent.
    @Test @MainActor func sendsTheRequirementAgainAfterAChangeThatFailed() async throws {
        let server = RepoServer(.breaks)
        let (c, id) = server.client()
        let form = OpenForm(ReposRules.Draft(saved))
        form.draft.requireSignedApproval = false
        await #expect(throws: YarvisError.self) { try await save(c, form) }

        server.answer = .saves
        form.draft.requireSignedApproval = true
        try await save(c, form)
        #expect(patches(id).map { $0?["requireSignedApproval"] } == [.bool(false), .bool(true)])
    }

    @Test func leavesTheRequirementOutWhenItIsUntouched() async throws {
        let (c, id) = RepoServer().client()
        try await save(c, ReposRules.Draft(saved))
        #expect(patches(id) == [.object([:])])
    }

    @Test func saysWhenAnOldServerIgnoredTheRequirement() async throws {
        let (c, _) = RepoServer(.ignoresTheRequirement).client()
        var d = ReposRules.Draft(saved)
        d.requireSignedApproval = false
        let error = await #expect(throws: SettingsFormError.self) { try await save(c, d) }
        #expect(error?.message.contains("too old") == true)
        // It has nothing to say about a save that leaves the requirement alone.
        try await save(c, ReposRules.Draft(saved))
    }
}

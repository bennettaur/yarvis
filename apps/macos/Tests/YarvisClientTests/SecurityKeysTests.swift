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
        [{"id":"k1","name":"Work","vendor":"YubiKey","rpId":"localhost","createdBy":"d1","createdAt":0,
          "lastUsedAt":null,"revokedAt":null},
         {"id":"k2","name":"Old","vendor":"Google Titan","rpId":"localhost","createdBy":null,"createdAt":0,
          "lastUsedAt":5,"revokedAt":9}]
        """)
        let keys = try await c.securityKeys()
        #expect(SecurityKeyRules.active(keys).map(\.id) == ["k1"])
        #expect(SecurityKeyRules.detail(keys[0]) { _ in "day" }
            == "YubiKey · works on localhost · added day · never used")
        #expect(SecurityKeyRules.detail(keys[1]) { _ in "day" }.hasSuffix("last used day"))
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/security-keys")
    }

    @Test func copiesTheWholeExport() async throws {
        let body = """
        {"version":1,"keys":[{"name":"Work","vendor":"YubiKey","credentialId":"c",
          "publicKey":{"kty":"EC","crv":"P-256","x":"a_b","y":"y"},"rpId":"localhost",
          "origin":"http://localhost:7878"}]}
        """
        let (c, _) = client(200, body)
        let export = try await c.exportSecurityKeys()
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

    @Test func setsTheRepoRequirementOnItsOwnRoute() async throws {
        let (c, id) = client(200, "{}")
        try await c.setRequireSignedApproval(repoId: "r1", required: true)
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.httpMethod == "PUT" && req.url?.path == "/api/sidecar/api/repos/r1/signed-approval")
        #expect(bodyJSON(body) == .object(["required": .bool(true)]))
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

    @Test func noUsableKeyMeansNoPage() {
        #expect(SecurityKeyRules.signingPage(origins: [], server: base) == nil)
        #expect(SecurityKeyRules.signingPage(origins: ["http://plain.example.com", "file:///x"], server: base) == nil)
    }
}

@Suite struct SignedApprovalButtonTests {
    private let ref = PrRef.github(owner: "acme", repo: "web", number: 1)

    private func button(_ ref: PrRef, _ status: PrUiStatus = .awaitingReview, page: URL? = base,
                        head: String? = head, refusal: String? = nil) -> SignedApprovalButton {
        signedApprovalButton(ref, status: status, page: page, head: head, refusal: refusal)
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
    }
}

@Suite struct SigningChangeTests {
    private func repo(required: Bool, identity: String = "app") -> Repo {
        Repo(id: "r", name: "n", owner: "o", repo: "r", cloneUrl: "u", githubIdentity: identity,
             requireSignedApproval: required)
    }

    private func change(_ saved: Repo, to required: Bool, cloneUrl: String = "u") -> ReposRules.SigningChange? {
        var d = ReposRules.Draft(saved)
        d.requireSignedApproval = required
        return ReposRules.signingChange(d, saved: saved, cloneUrl: cloneUrl)
    }

    @Test func changesAfterTheRestOfTheSave() {
        #expect(change(repo(required: false), to: true) == .init(required: true, first: false))
        #expect(change(repo(required: true), to: false) == .init(required: false, first: false))
    }

    @Test func turnsOffFirstWhenTheCloneUrlChanges() {
        #expect(change(repo(required: true), to: false, cloneUrl: "v") == .init(required: false, first: true))
        #expect(change(repo(required: false), to: true, cloneUrl: "v") == .init(required: true, first: false))
    }

    @Test func leavesAnUntouchedRequirementAlone() {
        #expect(change(repo(required: true), to: true, cloneUrl: "v") == nil)
        #expect(change(repo(required: true, identity: "user"), to: false) == nil)
    }
}

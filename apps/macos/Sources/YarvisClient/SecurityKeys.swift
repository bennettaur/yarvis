import Foundation

/// One row of `GET /api/security-keys`, which includes revoked keys.
public struct SecurityKey: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var name: String
    public var vendor: String
    /// The host the key was registered on.
    public var rpId: String
    public var createdBy: String?
    public var createdAt: Int64
    public var lastUsedAt: Int64?
    public var revokedAt: Int64?
}

/// The active keys' public halves, as `.github/approval-keys.json` holds them.
public struct SecurityKeyExport: Sendable, Equatable {
    /// The server's answer, whole, so what is copied leaves nothing out.
    public let json: JSONValue

    /// The page address each key signs from, port included.
    public var origins: [String] {
        guard case .array(let keys)? = json["keys"] else { return [] }
        return keys.compactMap { $0["origin"]?.stringValue }
    }

    public var fileText: String { json.prettyPrinted + "\n" }
}

/// Which web pages a security key can be used from, and the wording around it.
/// The Mac app signs nothing itself: a key works only for the web address it
/// was added on, so adding a key and signing both happen in the browser.
public enum SecurityKeyRules {
    public static let help = "A YubiKey or Google Titan that signs your pull request approvals, so an approval needs "
        + "your touch and the key's PIN. A key signs only from the address it was added on. Add two, so losing one "
        + "doesn't lock you out."

    /// The web's words for an address WebAuthn refuses.
    public static let ipAddressRefusal =
        "Security keys don't work on an IP address. Open Yarvis on localhost or on its HTTPS name."

    public static func active(_ keys: [SecurityKey]) -> [SecurityKey] {
        keys.filter { $0.revokedAt == nil }
    }

    public static func detail(_ key: SecurityKey, formatDate: (Date) -> String) -> String {
        func day(_ ms: Int64) -> String { formatDate(Date(timeIntervalSince1970: Double(ms) / 1000)) }
        let used = key.lastUsedAt.map { "last used \(day($0))" } ?? "never used"
        return "\(key.vendor) · works on \(key.rpId) · added \(day(key.createdAt)) · \(used)"
    }

    public static func revokeQuestion(_ key: SecurityKey) -> String {
        "Revoke \(key.name)? This can't be undone: the key would have to be added anew."
    }

    /// The page to add a key on: this server's, by a name WebAuthn takes.
    /// Nil when the server is only known by an IP address other than this
    /// Mac's own loopback one, which `localhost` stands in for.
    public static func registrationPage(server: URL) -> URL? {
        let host = bareHost(server)
        if host == "127.0.0.1" || host == "::1" {
            var parts = URLComponents(url: server, resolvingAgainstBaseURL: false)
            parts?.host = "localhost"
            return parts?.url
        }
        return isIPAddress(host) ? nil : server
    }

    /// The page a registered key can sign on, or nil when none can from this
    /// Mac. Prefers the address this app uses, then any over https. A
    /// `localhost` key counts only on the port of a server on this Mac: another
    /// port, or another machine's `localhost`, isn't this server.
    public static func signingPage(origins: [String], server: URL) -> URL? {
        let pages = origins.compactMap { try? parseServerURL($0) }.filter { page in
            !isLoopback(bareHost(page)) || (isLoopback(bareHost(server)) && port(page) == port(server))
        }
        let own = registrationPage(server: server).map(address)
        return pages.first { address($0) == own } ?? pages.first { $0.scheme == "https" } ?? pages.first
    }

    /// What signing does, in the web's words.
    public static let signingEffect = "The yarvis bot takes the PR out of draft, approves this commit and "
        + "squash-merges it once its checks pass. The signature is posted on the PR as a comment."

    /// Shown in place of the way to the browser when the PR is no longer at
    /// the commit being signed.
    public static func movedWarning(signing head: String, latest: String) -> String? {
        guard latest != head else { return nil }
        return "The PR has moved past the commit you're looking at. Close this, reload the PR and read the new "
            + "commits first."
    }

    private static func address(_ url: URL) -> String {
        "\(url.scheme ?? "")://\(bareHost(url)):\(port(url))"
    }

    private static func port(_ url: URL) -> Int {
        url.port ?? (url.scheme == "https" ? 443 : 80)
    }

    private static func bareHost(_ url: URL) -> String {
        (url.host ?? "").lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
    }

    private static func isIPAddress(_ host: String) -> Bool {
        host.contains(":") || host.allSatisfy { $0 == "." || ("0"..."9").contains($0) }
    }
}

/// The "Approve with key" button on a PR's header.
public enum SignedApprovalState: Sendable, Equatable {
    case hidden
    /// Shown but off, with the reason.
    case disabled(String)
    /// Signing happens on `page`, for the commit on screen.
    case ready(page: URL, head: String)
}

/// Offered on an open GitHub PR when a registered key can sign from this Mac.
/// `head` is the commit on screen; without one there is nothing reviewed to sign.
public func signedApprovalState(_ ref: PrRef, status: PrUiStatus, page: URL?, head: String?,
                                refusal: String?) -> SignedApprovalState {
    guard case .github = ref, status != .merged, status != .closed, let page else { return .hidden }
    guard let head, isFullSha(head) else {
        return .disabled(refusal ?? "There's no reviewed commit to sign yet")
    }
    return .ready(page: page, head: head)
}

/// A repo save that turned the signed-approval requirement off and then failed.
public struct SigningTurnedOffError: Error, LocalizedError {
    public let cause: any Error

    public var errorDescription: String? {
        "Require a signed approval is now off for this repo, but the rest wasn't saved: \(cause.localizedDescription)"
    }
}

extension YarvisClient {
    /// Every key, revoked ones too. Needs `admin`.
    public func securityKeys() async throws -> [SecurityKey] {
        try await get([SecurityKey].self, "/api/security-keys")
    }

    /// The active keys' public halves. Needs `admin`.
    public func exportSecurityKeys() async throws -> SecurityKeyExport {
        SecurityKeyExport(json: try await get(JSONValue.self, "/api/security-keys/export"))
    }

    /// Needs `admin` and a fresh check.
    public func revokeSecurityKey(id: String) async throws {
        try await send("DELETE", "/api/security-keys/\(encodePathSegment(id))")
    }

    /// Sets whether factory PRs on a repo need a signed approval. Needs
    /// `admin` and a fresh check.
    public func setRequireSignedApproval(repoId: String, required: Bool) async throws {
        try await send("PUT", Self.sidecar("/api/repos/\(encodePathSegment(repoId))/signed-approval"),
                       body: .object(["required": .bool(required)]))
    }

    /// Saves an open repo's form on top of the repo as the server has it now.
    /// `code`, `sent` and `stored` are `updateRepo`'s.
    public func saveRepo(id: String, _ d: ReposRules.Draft,
                         code: @Sendable (_ refusal: String?) async -> String?,
                         sent: @MainActor @Sendable (_ update: RepoInput) -> Void,
                         stored: @MainActor @Sendable (_ required: Bool?) -> Void) async throws {
        guard let latest = try await repos().first(where: { $0.id == id }) else {
            throw SettingsFormError("This repo was removed somewhere else.")
        }
        let update = try ReposRules.update(d, latest: latest).get()
        try await updateRepo(id: id, update,
                             signing: ReposRules.signingChange(d, saved: latest, cloneUrl: update.cloneUrl),
                             code: code, sent: sent, stored: stored)
    }

    /// Saves a repo and any change to its signed-approval requirement, in the
    /// order the change asks for. `code` answers the server's request for a
    /// fresh code, as in `withFreshCode`. `stored` hears nil just before the
    /// requirement is sent and its value once the server has it, so an error in
    /// between leaves it unknown. `sent` hears the repo's fields once the
    /// server has them or may have them, so not after it refused them.
    func updateRepo(id: String, _ input: RepoInput, signing: ReposRules.SigningChange?,
                    code: @Sendable (_ refusal: String?) async -> String?,
                    sent: @MainActor @Sendable (_ update: RepoInput) -> Void,
                    stored: @MainActor @Sendable (_ required: Bool?) -> Void) async throws {
        func sendFields() async throws {
            do {
                try await updateRepo(id: id, input)
            } catch YarvisError.http(let status, let error, let detail) where (400..<500).contains(status) {
                throw YarvisError.http(status: status, error: error, detail: detail)
            } catch {
                await sent(input)
                throw error
            }
            await sent(input)
        }
        func changeSigning(_ required: Bool) async throws {
            await stored(nil)
            try await withFreshCode(code) {
                try await self.setRequireSignedApproval(repoId: id, required: required)
            }
            await stored(required)
        }
        if let signing, signing.beforeRepoUpdate {
            try await changeSigning(signing.required)
            do {
                try await sendFields()
            } catch {
                throw SigningTurnedOffError(cause: error)
            }
            return
        }
        try await sendFields()
        if let signing { try await changeSigning(signing.required) }
    }
}

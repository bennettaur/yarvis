import Foundation

/// A PR summary as the GitHub routes send it, with its identity inline.
private struct GithubRawSummary: Decodable {
    var number: Int
    var title, url, owner, repo, author, state, createdAt, updatedAt: String
    var draft: Bool
    var baseRef, headRef: String?

    var summary: PrSummary {
        PrSummary(ref: .github(owner: owner, repo: repo, number: number), title: title, url: url, author: author,
                  draft: draft, state: state, createdAt: createdAt, updatedAt: updatedAt,
                  baseRef: baseRef, headRef: headRef)
    }
}

/// A PR summary as the Azure routes send it. Azure gives no update time,
/// so the creation time stands in, as on the web.
private struct AzureRawSummary: Decodable {
    var prId: Int
    var title, url, org, project, repo, author, status, createdAt: String
    var draft: Bool

    var summary: PrSummary {
        PrSummary(ref: .azure(org: org, project: project, repo: repo, prId: prId), title: title, url: url,
                  author: author, draft: draft, state: status, createdAt: createdAt, updatedAt: createdAt)
    }
}

/// A server refusal's body: `{ error, reason }`.
private struct ProviderRefusal: Decodable {
    var error: String?
    var reason: String?
}

extension YarvisClient {
    private static func prsQuery(_ items: [(String, String)]) -> String {
        items.isEmpty ? "" : "?" + items.map { "\($0.0)=\(encodeQueryValue($0.1))" }.joined(separator: "&")
    }

    // MARK: Probes

    /// The status and body of a GET, without treating a 4xx as an error.
    /// A 401 the server sent about this device, rather than
    /// about a provider, still signs out.
    private func probe(_ path: String) async throws -> (status: Int, refusal: ProviderRefusal?) {
        let (data, res) = try await session.data(for: request("GET", path), delegate: SameOriginRedirects(origin: baseURL))
        guard let http = res as? HTTPURLResponse else { throw YarvisError.badResponse }
        let refusal = try? JSONDecoder().decode(ProviderRefusal.self, from: data)
        if http.statusCode == 401 && refusal?.reason == nil { try checkAuthed(data, res) }
        return (http.statusCode, refusal)
    }

    /// Whether a failed probe is an answer about the provider's credentials:
    /// any 4xx, or a 5xx whose reason says the provider rejected its token.
    private static func isRefusal(_ status: Int, _ refusal: ProviderRefusal?) -> Bool {
        (400..<500).contains(status) || (status >= 500 && refusal?.reason == "unauthorized")
    }

    /// Whether the saved GitHub token works. A rate limit, an upstream error
    /// or a server that isn't answering throws, since none says anything
    /// about the token.
    public func githubProbe() async throws -> GithubProbe {
        let path = Self.sidecar("/api/github/viewer")
        let (status, refusal) = try await probe(path)
        if (200..<300).contains(status) { return .working }
        guard Self.isRefusal(status, refusal), let reason = refusal?.reason, let error = refusal?.error,
              reason != "rate_limited", reason != "upstream_error"
        else {
            throw YarvisError.http(status: status, error: refusal?.error ?? HTTPURLResponse.localizedString(forStatusCode: status),
                                   detail: nil)
        }
        return reason == "missing_token" ? .noToken : .refused(error)
    }

    /// Whether the saved Azure DevOps token and organization work. A 5xx
    /// other than a rejected token throws.
    public func azureProbe() async throws -> AzureProbe {
        let (status, refusal) = try await probe(Self.sidecar("/api/azure/viewer"))
        if (200..<300).contains(status) { return .working }
        guard Self.isRefusal(status, refusal) else {
            throw YarvisError.http(status: status, error: refusal?.error ?? HTTPURLResponse.localizedString(forStatusCode: status),
                                   detail: nil)
        }
        return .unavailable(reason: refusal?.reason ?? "unknown")
    }

    // MARK: Lists

    public func githubSearch(_ query: String) async throws -> [PrSummary] {
        try await get([GithubRawSummary].self, Self.sidecar("/api/github/search" + Self.prsQuery([("q", query)])))
            .map(\.summary)
    }

    public func githubReviewing() async throws -> ReviewingList {
        struct RawInvolvement: Decodable {
            var summary: GithubRawSummary
            var merged: Bool
            var myReviewStates: [ReviewerState]
        }
        struct Raw: Decodable { var inProgress, complete: [RawInvolvement] }
        let raw = try await get(Raw.self, Self.sidecar("/api/github/reviewing"))
        let convert = { (r: RawInvolvement) in
            PrInvolvement(summary: r.summary.summary, merged: r.merged, myReviewStates: r.myReviewStates)
        }
        return ReviewingList(inProgress: raw.inProgress.map(convert), complete: raw.complete.map(convert))
    }

    public func githubPrConfig() async throws -> GithubPrConfig {
        try await get(GithubPrConfig.self, Self.sidecar("/api/github/config"))
    }

    public func azureSearch(scope: AzureScope, project: String? = nil) async throws -> [PrSummary] {
        var items = [("scope", scope.rawValue)]
        if let project, !project.isEmpty { items.append(("project", project)) }
        return try await get([AzureRawSummary].self, Self.sidecar("/api/azure/search" + Self.prsQuery(items)))
            .map(\.summary)
    }

    // MARK: The merge queue

    /// The user's open PRs, which could merge now, and what holds up the rest.
    public func mergeQueue() async throws -> MergeQueue {
        struct RawEntry: Decodable {
            var summary: GithubRawSummary
            var headSha: String
            var mergeMethod: MergeMethod?
            var ready: Bool
            var blockers: [MergeBlocker]

            enum CodingKeys: String, CodingKey { case headSha, mergeMethod, ready, blockers }

            // The summary's fields sit beside the entry's own.
            init(from decoder: Decoder) throws {
                summary = try GithubRawSummary(from: decoder)
                let c = try decoder.container(keyedBy: CodingKeys.self)
                headSha = try c.decode(String.self, forKey: .headSha)
                mergeMethod = try c.decodeIfPresent(MergeMethod.self, forKey: .mergeMethod)
                ready = try c.decode(Bool.self, forKey: .ready)
                blockers = try c.decode([MergeBlocker].self, forKey: .blockers)
            }
        }
        struct Raw: Decodable {
            var entries: [RawEntry]
            var truncated: Bool
        }
        let raw = try await get(Raw.self, Self.sidecar("/api/github/merge-queue"))
        return MergeQueue(entries: raw.entries.map {
            MergeQueueEntry(summary: $0.summary.summary, headSha: $0.headSha, mergeMethod: $0.mergeMethod,
                            ready: $0.ready, blockers: $0.blockers)
        }, truncated: raw.truncated)
    }

    /// The server checks and merges up to 50 PRs one at a time before it answers.
    static let queueMergeTimeout: TimeInterval = 15 * 60

    /// Merges the entries one at a time, in order, each pinned to the head the
    /// page showed. The server judges each afresh and stops at the first that
    /// can't merge.
    public func mergeQueued(_ entries: [MergeQueueEntry]) async throws -> QueueMergeResult {
        struct Key: Decodable {
            var owner, repo: String
            var number: Int
            var ref: PrRef { .github(owner: owner, repo: repo, number: number) }
        }
        struct Stopped: Decodable {
            var owner, repo: String
            var number: Int
            var reason: String
        }
        struct Raw: Decodable {
            var merged: [Key]
            var stopped: Stopped?
        }
        let prs: [JSONValue] = entries.compactMap { entry in
            guard case .github(let owner, let repo, let number) = entry.summary.ref else { return nil }
            return .object(["owner": .string(owner), "repo": .string(repo), "number": .number(Double(number)),
                            "headSha": .string(entry.headSha)])
        }
        var req = try request("POST", Self.sidecar("/api/github/merge-queue/merge"), body: .object(["prs": .array(prs)]))
        req.timeoutInterval = Self.queueMergeTimeout
        let (data, res) = try await session.data(for: req, delegate: SameOriginRedirects(origin: baseURL))
        try checkAuthed(data, res)
        let raw = try Self.decode(Raw.self, data)
        return QueueMergeResult(merged: raw.merged.map(\.ref), stopped: raw.stopped.map {
            .init(ref: .github(owner: $0.owner, repo: $0.repo, number: $0.number), reason: $0.reason)
        })
    }

    // MARK: Saved filters

    public func githubFilters() async throws -> [GithubFilter] {
        try await get([GithubFilter].self, Self.sidecar("/api/github/filters"))
    }

    public func createGithubFilter(name: String, query: String) async throws -> GithubFilter {
        try await post(GithubFilter.self, Self.sidecar("/api/github/filters"),
                       body: .object(["name": .string(name), "query": .string(query)]))
    }

    public func deleteGithubFilter(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/github/filters/\(encodePathSegment(id))"))
    }

    public func azureFilters() async throws -> [AzureFilter] {
        try await get([AzureFilter].self, Self.sidecar("/api/azure/filters"))
    }

    public func createAzureFilter(name: String, scope: AzureScope, project: String?) async throws -> AzureFilter {
        try await post(AzureFilter.self, Self.sidecar("/api/azure/filters"), body: .object([
            "name": .string(name), "scope": .string(scope.rawValue),
            "project": project.map(JSONValue.string) ?? .null,
        ]))
    }

    public func deleteAzureFilter(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/azure/filters/\(encodePathSegment(id))"))
    }

    // MARK: Stars

    public func prStars(_ provider: PrProvider) async throws -> [StarredPr] {
        switch provider {
        case .github:
            struct Raw: Decodable {
                var owner, repo: String
                var number: Int
                var title, url: String?
            }
            return try await get([Raw].self, Self.sidecar("/api/github/stars")).map {
                StarredPr(ref: .github(owner: $0.owner, repo: $0.repo, number: $0.number), title: $0.title, url: $0.url)
            }
        case .azure:
            struct Raw: Decodable {
                var org, project, repo: String
                var prId: Int
                var title, url: String?
            }
            return try await get([Raw].self, Self.sidecar("/api/azure/stars")).map {
                StarredPr(ref: .azure(org: $0.org, project: $0.project, repo: $0.repo, prId: $0.prId),
                          title: $0.title, url: $0.url)
            }
        }
    }

    public func addPrStar(_ ref: PrRef, title: String?, url: String?) async throws {
        var body: [String: JSONValue] = [
            "title": title.map(JSONValue.string) ?? .null,
            "url": url.map(JSONValue.string) ?? .null,
        ]
        let path: String
        switch ref {
        case .github(let owner, let repo, let n):
            body["owner"] = .string(owner)
            body["repo"] = .string(repo)
            body["number"] = .number(Double(n))
            path = "/api/github/stars"
        case .azure(let org, let project, let repo, let id):
            body["org"] = .string(org)
            body["project"] = .string(project)
            body["repo"] = .string(repo)
            body["prId"] = .number(Double(id))
            path = "/api/azure/stars"
        }
        try await send("POST", Self.sidecar(path), body: .object(body))
    }

    public func removePrStar(_ ref: PrRef) async throws {
        let seg = encodePathSegment
        switch ref {
        case .github(let owner, let repo, let n):
            try await send("DELETE", Self.sidecar("/api/github/stars/\(seg(owner))/\(seg(repo))/\(n)"))
        case .azure(let org, let project, let repo, let id):
            try await send("DELETE", Self.sidecar("/api/azure/stars/\(seg(org))/\(seg(project))/\(seg(repo))/\(id)"))
        }
    }

    // MARK: Files on the provider

    /// The PR's changed files as the provider lists them.
    public func prFiles(_ ref: PrRef) async throws -> PrFileSet {
        switch ref {
        case .github:
            return try await get(PrFileSet.self, Self.prPath(ref, "/files"))
        case .azure:
            return try await get(AzureFiles.self, Self.prPath(ref, "/files?withHead=true")).set
        }
    }

    /// A server older than `withHead` answers with the bare list, which names no commit.
    private struct AzureFiles: Decodable {
        let set: PrFileSet

        init(from decoder: Decoder) throws {
            if let files = try? [PrFile](from: decoder) {
                set = PrFileSet(headSha: nil, files: files, incomplete: false, outdatedServer: true)
            } else {
                set = try PrFileSet(from: decoder)
            }
        }
    }

    /// One file with its patch, at `sha`, the commit of the list it came
    /// from. GitHub's list already carries patches, so only Azure asks.
    public func prFileDiff(_ ref: PrRef, file: PrFile, sha: String?) async throws -> PrFile {
        guard case .azure = ref else { return file }
        let items = [("path", file.filename)] + (sha.map { [("ref", $0)] } ?? [])
        return try await get(PrFile.self, Self.prPath(ref, "/file" + Self.prsQuery(items)))
    }

    /// A file's whole text at a commit, to show the unchanged code a patch leaves out.
    public func prFileContent(_ ref: PrRef, path: String, sha: String) async throws -> String {
        struct Content: Decodable { var content: String }
        return try await get(Content.self, Self.prPath(ref, "/content" + Self.prsQuery([("path", path), ("ref", sha)])))
            .content
    }

    /// The last review wherever it was made, and how far `head` is past it.
    public func providerReviewMark(_ ref: PrRef, head: String?) async throws -> ProviderReviewMark {
        var items = ref.queryItems
        if let head, !head.isEmpty { items.append(("head", head)) }
        return try await get(ProviderReviewMark.self, Self.sidecar("/api/pr/review-mark" + Self.prsQuery(items)))
    }

    /// The failing step's output of one failed check run on the PR.
    public func checkLog(_ ref: PrRef, checkRunId: Int) async throws -> FailedJobLog {
        let items = ref.queryItems + [("checkRunId", String(checkRunId))]
        let found = try await get(FailedCiLogs.self, Self.sidecar("/api/pr/check-log" + Self.prsQuery(items)))
        guard let log = found.logs.first else { throw YarvisError.badResponse }
        return log
    }

    /// Logs opening a PR in the activity log. Best effort: callers ignore a failure.
    public func recordPrViewed(_ summary: PrSummary) async throws {
        try await send("POST", Self.sidecar("/api/events"), body: .object([
            "type": .string("pr.viewed"),
            "payload": .object(["ref": summary.ref.json, "title": .string(summary.title), "url": .string(summary.url)]),
            "source": .string(summary.ref.provider),
        ]))
    }
}

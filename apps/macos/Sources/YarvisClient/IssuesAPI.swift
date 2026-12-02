import Foundation

// The Issues page's routes: the shared issue routes (`/api/issues/:provider`,
// sidecar `issues/routes.ts`), JIRA (`/api/jira`) and Azure Boards
// (`/api/azure-boards`), as the web's `src/lib/issues/api.ts`,
// `src/lib/jira/api.ts` and `src/lib/azureBoards/api.ts` call them.

extension YarvisClient {
    // MARK: Shared issue routes

    private static func issues(_ provider: IssueProvider, _ path: String) -> String {
        sidecar("/api/issues/\(provider.rawValue)\(path)")
    }

    /// `owner/repo/id` for the GitHub detail routes. Each half is encoded so a
    /// malformed key can't add path segments.
    private static func githubIssuePath(_ sourceKey: String, _ externalId: String) -> String {
        let (owner, repo) = splitSourceKey(sourceKey)
        return "\(encodePathSegment(owner))/\(encodePathSegment(repo))/\(encodePathSegment(externalId))"
    }

    private static func splitSourceKey(_ sourceKey: String) -> (String, String) {
        guard let slash = sourceKey.firstIndex(of: "/") else { return (sourceKey, "") }
        return (String(sourceKey[..<slash]), String(sourceKey[sourceKey.index(after: slash)...]))
    }

    public func issueRepos() async throws -> [IssueRepo] {
        try await get([IssueRepo].self, Self.issues(.github, "/repos"))
    }

    public func issuesAssigned() async throws -> [IssueSummary] {
        try await get([IssueSummary].self, Self.issues(.github, "/assigned"))
    }

    public func issuesAll() async throws -> [IssueSummary] {
        try await get([IssueSummary].self, Self.issues(.github, "/all"))
    }

    /// A GitHub search, such as a saved filter's query.
    public func issuesSearch(_ query: String) async throws -> [IssueSummary] {
        try await get([IssueSummary].self, Self.issues(.github, "/search?q=\(encodeQueryValue(query))"))
    }

    public func issueDetail(sourceKey: String, externalId: String) async throws -> IssueDetail {
        try await get(IssueDetail.self, Self.issues(.github, "/detail/\(Self.githubIssuePath(sourceKey, externalId))"))
    }

    public func createIssue(owner: String, repo: String, title: String, body: String) async throws -> IssueSummary {
        let path = Self.issues(.github, "/create/\(encodePathSegment(owner))/\(encodePathSegment(repo))")
        return try await post(IssueSummary.self, path,
                              body: .object(["title": .string(title), "body": .string(body)]))
    }

    /// An edit of the fields that are set. `labels` and `assignees` replace the
    /// whole set, so an empty list clears it. Answers with fresh detail.
    public func updateIssue(sourceKey: String, externalId: String, title: String? = nil, body: String? = nil,
                            state: String? = nil, labels: [String]? = nil,
                            assignees: [String]? = nil) async throws -> IssueDetail {
        var fields: [String: JSONValue] = [:]
        if let title { fields["title"] = .string(title) }
        if let body { fields["body"] = .string(body) }
        if let state { fields["state"] = .string(state) }
        if let labels { fields["labels"] = .array(labels.map(JSONValue.string)) }
        if let assignees { fields["assignees"] = .array(assignees.map(JSONValue.string)) }
        let path = Self.issues(.github, "/detail/\(Self.githubIssuePath(sourceKey, externalId))")
        return try Self.decode(IssueDetail.self, await send("PATCH", path, body: .object(fields)))
    }

    /// Posts a comment; answers with fresh detail including it.
    public func addIssueComment(sourceKey: String, externalId: String, body: String) async throws -> IssueDetail {
        let path = Self.issues(.github, "/detail/\(Self.githubIssuePath(sourceKey, externalId))/comments")
        return try await post(IssueDetail.self, path, body: .object(["body": .string(body)]))
    }

    /// The labels and assignees the detail view's pickers offer.
    public func issueRepoMeta(sourceKey: String) async throws -> IssueRepoMeta {
        let (owner, repo) = Self.splitSourceKey(sourceKey)
        return try await get(IssueRepoMeta.self,
                             Self.issues(.github, "/repo-meta/\(encodePathSegment(owner))/\(encodePathSegment(repo))"))
    }

    public func issueFilters(_ provider: IssueProvider) async throws -> [IssueFilter] {
        try await get([IssueFilter].self, Self.issues(provider, "/filters"))
    }

    public func createIssueFilter(_ provider: IssueProvider, name: String, query: String) async throws {
        try await send("POST", Self.issues(provider, "/filters"),
                       body: .object(["name": .string(name), "query": .string(query)]))
    }

    public func deleteIssueFilter(_ provider: IssueProvider, id: String) async throws {
        try await send("DELETE", Self.issues(provider, "/filters/\(encodePathSegment(id))"))
    }

    public func issueStars(_ provider: IssueProvider) async throws -> [IssueStar] {
        try await get([IssueStar].self, Self.issues(provider, "/stars"))
    }

    public func addIssueStar(_ issue: IssueSummary) async throws {
        try await send("POST", Self.issues(issue.provider, "/stars"), body: .object([
            "sourceKey": .string(issue.sourceKey),
            "externalId": .string(issue.externalId),
            "title": .string(issue.title),
            "url": .string(issue.url),
        ]))
    }

    public func removeIssueStar(_ issue: IssueSummary) async throws {
        let query = "sourceKey=\(encodeQueryValue(issue.sourceKey))&externalId=\(encodeQueryValue(issue.externalId))"
        try await send("DELETE", Self.issues(issue.provider, "/stars?\(query)"))
    }

    public func issueLinks(_ provider: IssueProvider) async throws -> [IssueLink] {
        try await get([IssueLink].self, Self.issues(provider, "/links"))
    }

    /// Creates a workspace for a GitHub issue and links it. The sidecar starts
    /// Claude on the issue once the workspace is provisioned.
    public func startWork(_ issue: IssueSummary, title: String, body: String) async throws -> StartWorkResult {
        try await post(StartWorkResult.self, Self.issues(.github, "/start-work"), body: .object([
            "sourceKey": .string(issue.sourceKey),
            "externalId": .string(issue.externalId),
            "title": .string(title),
            "body": .string(body),
            "url": .string(issue.url),
        ]))
    }

    // MARK: JIRA

    private static func jiraIssue(_ key: String, _ rest: String = "") -> String {
        sidecar("/api/jira/issue/\(encodePathSegment(key))\(rest)")
    }

    /// The signed-in JIRA user; also the "is JIRA set up" probe.
    public func jiraViewer() async throws {
        try await send("GET", Self.sidecar("/api/jira/viewer"))
    }

    public func jiraAssigned() async throws -> [IssueSummary] {
        try await get([IssueSummary].self, Self.sidecar("/api/jira/assigned"))
    }

    public func jiraCreated() async throws -> [IssueSummary] {
        try await get([IssueSummary].self, Self.sidecar("/api/jira/created"))
    }

    public func jiraSearch(jql: String) async throws -> [IssueSummary] {
        try await get([IssueSummary].self, Self.sidecar("/api/jira/search?jql=\(encodeQueryValue(jql))"))
    }

    public func jiraIssueDetail(_ key: String) async throws -> JiraIssueDetail {
        try await get(JiraIssueDetail.self, Self.jiraIssue(key))
    }

    /// Edits the summary, description or labels; answers with fresh detail.
    public func jiraUpdateFields(_ key: String, summary: String? = nil, description: String? = nil,
                                 labels: [String]? = nil) async throws -> JiraIssueDetail {
        var fields: [String: JSONValue] = [:]
        if let summary { fields["summary"] = .string(summary) }
        if let description { fields["description"] = .string(description) }
        if let labels { fields["labels"] = .array(labels.map(JSONValue.string)) }
        return try Self.decode(JiraIssueDetail.self, await send("PATCH", Self.jiraIssue(key), body: .object(fields)))
    }

    public func jiraTransition(_ key: String, transitionId: String) async throws -> JiraIssueDetail {
        try await post(JiraIssueDetail.self, Self.jiraIssue(key, "/transition"),
                       body: .object(["transitionId": .string(transitionId)]))
    }

    /// Assigns the ticket to `accountId`, or unassigns it with nil.
    public func jiraAssign(_ key: String, accountId: String?) async throws -> JiraIssueDetail {
        let body = JSONValue.object(["accountId": accountId.map(JSONValue.string) ?? .null])
        return try Self.decode(JiraIssueDetail.self, await send("PUT", Self.jiraIssue(key, "/assignee"), body: body))
    }

    public func jiraAddComment(_ key: String, body: String) async throws {
        try await send("POST", Self.jiraIssue(key, "/comment"), body: .object(["body": .string(body)]))
    }

    public func jiraAssignableUsers(_ key: String, query: String) async throws -> [JiraUser] {
        try await get([JiraUser].self, Self.jiraIssue(key, "/assignable?query=\(encodeQueryValue(query))"))
    }

    public func jiraProjects() async throws -> [JiraProject] {
        try await get([JiraProject].self, Self.sidecar("/api/jira/projects"))
    }

    public func jiraProjectIssueTypes(_ projectKey: String) async throws -> [JiraIssueType] {
        try await get([JiraIssueType].self,
                      Self.sidecar("/api/jira/projects/\(encodePathSegment(projectKey))/issue-types"))
    }

    public func jiraCreateIssue(projectKey: String, summary: String, issueTypeName: String,
                                description: String?) async throws -> IssueSummary {
        var body: [String: JSONValue] = [
            "projectKey": .string(projectKey),
            "summary": .string(summary),
            "issueTypeName": .string(issueTypeName),
        ]
        if let description { body["description"] = .string(description) }
        return try await post(IssueSummary.self, Self.sidecar("/api/jira/issues"), body: .object(body))
    }

    public func jiraStartWork(_ ticket: StartWorkTicket, _ choice: StartWorkChoice) async throws -> StartWorkResult {
        var body = Self.startWorkBody(ticket, choice)
        body["transitionToInProgress"] = .bool(choice.transitionId != nil)
        if let id = choice.transitionId { body["transitionId"] = .string(id) }
        return try await post(StartWorkResult.self, Self.sidecar("/api/jira/start-work"), body: .object(body))
    }

    private static func startWorkBody(_ ticket: StartWorkTicket, _ choice: StartWorkChoice) -> [String: JSONValue] {
        [
            "sourceKey": .string(ticket.sourceKey),
            "externalId": .string(ticket.externalId),
            "title": .string(ticket.title),
            "body": .string(ticket.body),
            "url": .string(ticket.url),
            "repoIds": .array(choice.repoIds.map(JSONValue.string)),
        ]
    }

    // MARK: Azure Boards

    private static func boardsItem(_ id: String, _ rest: String = "") -> String {
        sidecar("/api/azure-boards/item/\(encodePathSegment(id))\(rest)")
    }

    /// The signed-in Azure user; also the "is Azure Boards set up" probe.
    public func boardsViewer() async throws {
        try await send("GET", Self.sidecar("/api/azure-boards/viewer"))
    }

    public func boardsAssigned() async throws -> [IssueSummary] {
        try await get([IssueSummary].self, Self.sidecar("/api/azure-boards/assigned"))
    }

    public func boardsCreated() async throws -> [IssueSummary] {
        try await get([IssueSummary].self, Self.sidecar("/api/azure-boards/created"))
    }

    /// A query starting with SELECT runs as WIQL; anything else searches open
    /// items by title.
    public func boardsSearch(_ query: String) async throws -> [IssueSummary] {
        let isWIQL = query.range(of: #"^\s*select\b"#, options: [.regularExpression, .caseInsensitive]) != nil
        let param = isWIQL ? "wiql" : "text"
        return try await get([IssueSummary].self,
                             Self.sidecar("/api/azure-boards/search?\(param)=\(encodeQueryValue(query))"))
    }

    public func boardsItems(_ ids: [String]) async throws -> [IssueSummary] {
        let list = ids.map(encodeQueryValue).joined(separator: ",")
        return try await get([IssueSummary].self, Self.sidecar("/api/azure-boards/items?ids=\(list)"))
    }

    public func boardsItemDetail(_ id: String) async throws -> BoardsWorkItemDetail {
        try await get(BoardsWorkItemDetail.self, Self.boardsItem(id))
    }

    /// Edits the title, the body (into `bodyField`) or the tags.
    public func boardsUpdateFields(_ id: String, title: String? = nil, body: String? = nil,
                                   bodyField: String = "description",
                                   tags: [String]? = nil) async throws -> BoardsWorkItemDetail {
        var fields: [String: JSONValue] = [:]
        if let title { fields["title"] = .string(title) }
        if let body { fields[bodyField == "reproSteps" ? "reproSteps" : "description"] = .string(body) }
        if let tags { fields["tags"] = .array(tags.map(JSONValue.string)) }
        return try Self.decode(BoardsWorkItemDetail.self, await send("PATCH", Self.boardsItem(id), body: .object(fields)))
    }

    public func boardsSetState(_ id: String, state: String) async throws -> BoardsWorkItemDetail {
        try await post(BoardsWorkItemDetail.self, Self.boardsItem(id, "/state"), body: .object(["state": .string(state)]))
    }

    /// Assigns the item to the signed-in user, or unassigns it.
    public func boardsAssign(_ id: String, toSelf: Bool) async throws -> BoardsWorkItemDetail {
        try Self.decode(BoardsWorkItemDetail.self,
                        await send("PUT", Self.boardsItem(id, "/assignee"), body: .object(["self": .bool(toSelf)])))
    }

    public func boardsAddComment(_ id: String, body: String) async throws -> IssueComment {
        try await post(IssueComment.self, Self.boardsItem(id, "/comment"), body: .object(["body": .string(body)]))
    }

    public func boardsStartWork(_ ticket: StartWorkTicket, _ choice: StartWorkChoice) async throws -> StartWorkResult {
        var body = Self.startWorkBody(ticket, choice)
        body["moveToInProgress"] = .bool(choice.transitionId != nil)
        if let state = choice.transitionId { body["state"] = .string(state) }
        return try await post(StartWorkResult.self, Self.sidecar("/api/azure-boards/start-work"), body: .object(body))
    }
}

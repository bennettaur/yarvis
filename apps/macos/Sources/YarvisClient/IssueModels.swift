import Foundation

// The Issues page's JSON shapes, from the sidecar's `issues/types.ts`,
// `jira/types.ts` and `azureBoards/types.ts` and the web client's
// `src/lib/issues`, `src/lib/jira` and `src/lib/azureBoards`. Provider
// values (state names, categories, issue types) stay free-form strings,
// since a tracker can report one this build has never seen.

public enum IssueProvider: String, Codable, Sendable, CaseIterable, Identifiable {
    case github, jira, azure

    public var id: String { rawValue }

    /// The provider toggle's label, and the name in "Open in …".
    public var label: String {
        switch self {
        case .github: return "GitHub"
        case .jira: return "JIRA"
        case .azure: return "Azure Boards"
        }
    }
}

public struct IssueLabel: Codable, Sendable, Equatable, Hashable {
    public var name: String
    /// Hex without the leading `#`, or nil when the provider has none.
    public var color: String?

    public init(name: String, color: String? = nil) {
        self.name = name
        self.color = color
    }
}

/// One issue, ticket or work item as a list row shows it. JIRA and Azure
/// Boards rows also carry their workflow status and type.
public struct IssueSummary: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var provider: IssueProvider
    public var sourceKey: String
    public var sourceLabel: String
    public var externalId: String
    public var displayId: String
    public var title: String
    public var url: String
    public var state: String
    public var author: String
    public var assignees: [String]
    public var labels: [IssueLabel]
    public var createdAt: String
    public var updatedAt: String
    public var commentCount: Int
    public var statusName: String?
    public var statusCategory: String?
    public var issueType: String?

    public var id: String { key }
    /// The key stars and links are joined on.
    public var key: String { issueKey(provider.rawValue, sourceKey, externalId) }

    public init(provider: IssueProvider, sourceKey: String, sourceLabel: String, externalId: String,
                displayId: String, title: String, url: String = "", state: String = "open",
                author: String = "", assignees: [String] = [], labels: [IssueLabel] = [],
                createdAt: String = "", updatedAt: String = "", commentCount: Int = 0,
                statusName: String? = nil, statusCategory: String? = nil, issueType: String? = nil) {
        self.provider = provider
        self.sourceKey = sourceKey
        self.sourceLabel = sourceLabel
        self.externalId = externalId
        self.displayId = displayId
        self.title = title
        self.url = url
        self.state = state
        self.author = author
        self.assignees = assignees
        self.labels = labels
        self.createdAt = createdAt
        self.updatedAt = updatedAt
        self.commentCount = commentCount
        self.statusName = statusName
        self.statusCategory = statusCategory
        self.issueType = issueType
    }

    enum CodingKeys: String, CodingKey {
        case provider, sourceKey, sourceLabel, externalId, displayId, title, url, state, author
        case assignees, labels, createdAt, updatedAt, commentCount, statusName, statusCategory, issueType
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.init(
            provider: try c.decode(IssueProvider.self, forKey: .provider),
            sourceKey: try c.decodeIfPresent(String.self, forKey: .sourceKey) ?? "",
            sourceLabel: try c.decodeIfPresent(String.self, forKey: .sourceLabel) ?? "",
            externalId: try c.decode(String.self, forKey: .externalId),
            displayId: try c.decodeIfPresent(String.self, forKey: .displayId) ?? "",
            title: try c.decodeIfPresent(String.self, forKey: .title) ?? "",
            url: try c.decodeIfPresent(String.self, forKey: .url) ?? "",
            state: try c.decodeIfPresent(String.self, forKey: .state) ?? "",
            author: try c.decodeIfPresent(String.self, forKey: .author) ?? "",
            assignees: try c.decodeIfPresent([String].self, forKey: .assignees) ?? [],
            labels: try c.decodeIfPresent([IssueLabel].self, forKey: .labels) ?? [],
            createdAt: try c.decodeIfPresent(String.self, forKey: .createdAt) ?? "",
            updatedAt: try c.decodeIfPresent(String.self, forKey: .updatedAt) ?? "",
            commentCount: try c.decodeIfPresent(Int.self, forKey: .commentCount) ?? 0,
            statusName: try c.decodeIfPresent(String.self, forKey: .statusName),
            statusCategory: try c.decodeIfPresent(String.self, forKey: .statusCategory),
            issueType: try c.decodeIfPresent(String.self, forKey: .issueType)
        )
    }
}

public struct IssueComment: Codable, Sendable, Equatable, Hashable {
    public var author: String
    public var body: String
    public var createdAt: String

    public init(author: String, body: String, createdAt: String) {
        self.author = author
        self.body = body
        self.createdAt = createdAt
    }

    enum CodingKeys: String, CodingKey { case author, body, createdAt }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        author = try c.decodeIfPresent(String.self, forKey: .author) ?? ""
        body = try c.decodeIfPresent(String.self, forKey: .body) ?? ""
        createdAt = try c.decodeIfPresent(String.self, forKey: .createdAt) ?? ""
    }
}

/// A GitHub issue with its body and comments. The JSON is the summary's
/// fields plus these, flat.
public struct IssueDetail: Decodable, Sendable, Equatable {
    public var summary: IssueSummary
    public var body: String
    public var comments: [IssueComment]

    enum CodingKeys: String, CodingKey { case body, comments }

    public init(summary: IssueSummary, body: String, comments: [IssueComment] = []) {
        self.summary = summary
        self.body = body
        self.comments = comments
    }

    public init(from decoder: Decoder) throws {
        summary = try IssueSummary(from: decoder)
        let c = try decoder.container(keyedBy: CodingKeys.self)
        body = try c.decodeIfPresent(String.self, forKey: .body) ?? ""
        comments = try c.decodeIfPresent([IssueComment].self, forKey: .comments) ?? []
    }
}

/// A repo configured to pull issues (`GET /api/issues/github/repos`).
public struct IssueRepo: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var id: String
    public var owner: String
    public var repo: String
    public var name: String

    public init(id: String, owner: String, repo: String, name: String) {
        self.id = id
        self.owner = owner
        self.repo = repo
        self.name = name
    }
}

/// The label and assignee sets a repo offers, for the detail view's pickers.
public struct IssueRepoMeta: Decodable, Sendable, Equatable {
    public struct Truncated: Decodable, Sendable, Equatable {
        public var labels: Bool
        public var assignees: Bool
    }

    public var labels: [IssueLabel]
    public var assignees: [String]
    /// Per set, whether the repo has more than the page that was listed.
    public var truncated: Truncated
}

public struct IssueFilter: Codable, Sendable, Equatable, Hashable, Identifiable {
    public var id: String
    public var provider: String
    public var name: String
    public var query: String
}

public struct IssueStar: Codable, Sendable, Equatable, Hashable {
    public var provider: String
    public var sourceKey: String
    public var externalId: String

    public var key: String { issueKey(provider, sourceKey, externalId) }
}

extension IssueLink {
    /// The key it joins to list rows on.
    public var key: String { issueKey(provider, sourceKey, externalId) }
}

public struct StartWorkResult: Decodable, Sendable, Equatable {
    public var workspaceId: String
    public var warnings: [String]

    public init(workspaceId: String, warnings: [String] = []) {
        self.workspaceId = workspaceId
        self.warnings = warnings
    }

    enum CodingKeys: String, CodingKey { case workspaceId, warnings }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        workspaceId = try c.decode(String.self, forKey: .workspaceId)
        warnings = try c.decodeIfPresent([String].self, forKey: .warnings) ?? []
    }
}

/// The key for an issue across list, star and link joins. Includes the
/// provider so two trackers' ids can't collide.
public func issueKey(_ provider: String, _ sourceKey: String, _ externalId: String) -> String {
    "\(provider):\(sourceKey)#\(externalId)"
}

// MARK: - JIRA

public struct JiraUser: Decodable, Sendable, Equatable, Hashable, Identifiable {
    public var accountId: String
    public var displayName: String
    public var email: String?

    public var id: String { accountId }
}

public struct JiraLinkedIssue: Decodable, Sendable, Equatable, Hashable {
    public var key: String
    public var summary: String
    public var statusName: String
    public var statusCategory: String
    public var linkType: String
    public var issueType: String
    public var url: String
}

/// A status the ticket can move to. Azure Boards states are offered in the
/// same shape, keyed by the state's name.
public struct JiraTransition: Decodable, Sendable, Equatable, Hashable, Identifiable {
    public var id: String
    public var name: String
    public var toStatusName: String
    public var toStatusCategory: String

    public init(id: String, name: String, toStatusName: String, toStatusCategory: String) {
        self.id = id
        self.name = name
        self.toStatusName = toStatusName
        self.toStatusCategory = toStatusCategory
    }
}

public struct JiraIssueDetail: Decodable, Sendable, Equatable {
    public var summary: IssueSummary
    public var body: String
    public var comments: [IssueComment]
    public var reporter: String
    public var assignee: String?
    public var assigneeAccountId: String?
    public var priority: String?
    public var linkedIssues: [JiraLinkedIssue]
    public var transitions: [JiraTransition]

    enum CodingKeys: String, CodingKey {
        case body, comments, reporter, assignee, assigneeAccountId, priority, linkedIssues, transitions
    }

    public init(from decoder: Decoder) throws {
        summary = try IssueSummary(from: decoder)
        let c = try decoder.container(keyedBy: CodingKeys.self)
        body = try c.decodeIfPresent(String.self, forKey: .body) ?? ""
        comments = try c.decodeIfPresent([IssueComment].self, forKey: .comments) ?? []
        reporter = try c.decodeIfPresent(String.self, forKey: .reporter) ?? ""
        assignee = try c.decodeIfPresent(String.self, forKey: .assignee)
        assigneeAccountId = try c.decodeIfPresent(String.self, forKey: .assigneeAccountId)
        priority = try c.decodeIfPresent(String.self, forKey: .priority)
        linkedIssues = try c.decodeIfPresent([JiraLinkedIssue].self, forKey: .linkedIssues) ?? []
        transitions = try c.decodeIfPresent([JiraTransition].self, forKey: .transitions) ?? []
    }
}

public struct JiraProject: Decodable, Sendable, Equatable, Hashable, Identifiable {
    public var id: String
    public var key: String
    public var name: String
}

public struct JiraIssueType: Decodable, Sendable, Equatable, Hashable, Identifiable {
    public var id: String
    public var name: String
    public var subtask: Bool
}

// MARK: - Azure Boards

public struct BoardsState: Decodable, Sendable, Equatable, Hashable {
    public var name: String
    public var category: String

    public init(name: String, category: String) {
        self.name = name
        self.category = category
    }
}

public struct BoardsRelation: Decodable, Sendable, Equatable, Hashable {
    public var id: Int
    public var relation: String
    public var title: String
    public var state: String
    public var type: String
    public var url: String
}

public struct BoardsWorkItemDetail: Decodable, Sendable, Equatable {
    public var summary: IssueSummary
    public var body: String
    public var comments: [IssueComment]
    public var assignee: String?
    public var priority: String?
    /// `description`, or `reproSteps` on a bug whose Description is empty:
    /// which field `body` was read from, and so which one an edit writes.
    public var bodyField: String
    /// Every state the item's type allows, in workflow order.
    public var states: [BoardsState]
    public var relations: [BoardsRelation]

    enum CodingKeys: String, CodingKey {
        case body, comments, assignee, priority, bodyField, states, relations
    }

    public init(summary: IssueSummary, body: String = "", comments: [IssueComment] = [],
                assignee: String? = nil, priority: String? = nil, bodyField: String = "description",
                states: [BoardsState] = [], relations: [BoardsRelation] = []) {
        self.summary = summary
        self.body = body
        self.comments = comments
        self.assignee = assignee
        self.priority = priority
        self.bodyField = bodyField
        self.states = states
        self.relations = relations
    }

    public init(from decoder: Decoder) throws {
        summary = try IssueSummary(from: decoder)
        let c = try decoder.container(keyedBy: CodingKeys.self)
        body = try c.decodeIfPresent(String.self, forKey: .body) ?? ""
        comments = try c.decodeIfPresent([IssueComment].self, forKey: .comments) ?? []
        assignee = try c.decodeIfPresent(String.self, forKey: .assignee)
        priority = try c.decodeIfPresent(String.self, forKey: .priority)
        bodyField = try c.decodeIfPresent(String.self, forKey: .bodyField) ?? "description"
        states = try c.decodeIfPresent([BoardsState].self, forKey: .states) ?? []
        relations = try c.decodeIfPresent([BoardsRelation].self, forKey: .relations) ?? []
    }
}

/// What the Start work dialog picked: the repos the workspace is built
/// from, and the status the ticket moves to, if any.
public struct StartWorkChoice: Sendable, Equatable {
    public var repoIds: [String]
    /// A transition id (JIRA) or a state name (Azure Boards); nil leaves the status alone.
    public var transitionId: String?

    public init(repoIds: [String], transitionId: String?) {
        self.repoIds = repoIds
        self.transitionId = transitionId
    }
}

/// A ticket waiting in the Start work dialog, from either tracker.
public struct StartWorkTicket: Sendable, Equatable {
    public var sourceKey: String
    public var externalId: String
    public var displayId: String
    public var title: String
    public var body: String
    public var url: String
    public var transitions: [JiraTransition]
    /// The key the dialog remembers the last repos under.
    public var pickerKey: String

    public init(jira detail: JiraIssueDetail) {
        sourceKey = detail.summary.sourceKey
        externalId = detail.summary.externalId
        displayId = detail.summary.displayId
        title = detail.summary.title
        body = detail.body
        url = detail.summary.url
        transitions = detail.transitions
        pickerKey = detail.summary.sourceKey
    }

    public init(boards detail: BoardsWorkItemDetail) {
        sourceKey = detail.summary.sourceKey
        externalId = detail.summary.externalId
        displayId = detail.summary.displayId
        title = detail.summary.title
        body = detail.body
        url = detail.summary.url
        transitions = statesAsTransitions(detail)
        // The prefix keeps an Azure project from sharing a JIRA project key's choice.
        pickerKey = "azure:\(detail.summary.sourceKey)"
    }
}

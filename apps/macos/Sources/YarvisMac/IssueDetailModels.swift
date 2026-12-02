import Foundation
import Observation
import YarvisClient

/// One GitHub issue: its body and comments, editing (title, description,
/// labels, assignees, open or closed), commenting and Start work. A model
/// is made per issue opened, so a write that lands after the user moved on
/// updates a model nothing shows.
@MainActor @Observable
final class GithubIssueDetailModel {
    let summary: IssueSummary
    private let client: YarvisClient
    private let onChanged: @MainActor () -> Void

    private(set) var detail: IssueDetail?
    private(set) var error: String?
    private(set) var busyField = false
    private(set) var postingComment = false
    var commentDraft = ""
    /// The repo's labels and assignees, fetched when a picker first opens.
    private(set) var repoMeta: IssueRepoMeta?
    private(set) var repoMetaError: String?
    private var repoMetaRequested = false
    let startFlow: GithubStartWork

    init(summary: IssueSummary, app: AppModel, client: YarvisClient,
         onStarted: @escaping @MainActor () -> Void, onChanged: @escaping @MainActor () -> Void) {
        self.summary = summary
        self.client = client
        self.onChanged = onChanged
        startFlow = GithubStartWork(app: app, client: client, onStarted: onStarted)
    }

    var title: String { detail?.summary.title ?? summary.title }
    var state: String { detail?.summary.state ?? summary.state }
    var labels: [IssueLabel] { detail?.summary.labels ?? summary.labels }
    var assignees: [String] { detail?.summary.assignees ?? summary.assignees }

    func load() async {
        do {
            detail = try await client.issueDetail(sourceKey: summary.sourceKey, externalId: summary.externalId)
        } catch {
            self.error = error.localizedDescription
        }
    }

    func loadRepoMeta() {
        guard !repoMetaRequested else { return }
        repoMetaRequested = true
        Task {
            do {
                repoMeta = try await client.issueRepoMeta(sourceKey: summary.sourceKey)
            } catch {
                // Kept for the open picker to report, or it says "Loading…" forever.
                repoMetaError = error.localizedDescription
            }
        }
    }

    /// Runs an edit and adopts the fresh detail the route answers with.
    /// Answers true when it saved, so the editor can close.
    private func write(_ setBusy: (Bool) -> Void, _ action: () async throws -> IssueDetail) async -> Bool {
        setBusy(true)
        error = nil
        defer { setBusy(false) }
        do {
            detail = try await action()
            onChanged()
            return true
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }

    private func edit(title: String? = nil, body: String? = nil, state: String? = nil,
                      labels: [String]? = nil, assignees: [String]? = nil) async -> Bool {
        await write({ busyField = $0 }) {
            try await client.updateIssue(sourceKey: summary.sourceKey, externalId: summary.externalId,
                                         title: title, body: body, state: state, labels: labels, assignees: assignees)
        }
    }

    func saveTitle(_ draft: String) async -> Bool {
        let title = draft.trimmingCharacters(in: .whitespaces)
        guard !title.isEmpty else { return false }
        return await edit(title: title)
    }

    func saveBody(_ draft: String) async -> Bool { await edit(body: draft) }
    func toggleState() async { _ = await edit(state: state == "open" ? "closed" : "open") }
    func saveLabels(_ names: [String]) async -> Bool { await edit(labels: names) }
    func saveAssignees(_ logins: [String]) async -> Bool { await edit(assignees: logins) }

    func postComment() async {
        let body = commentDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !body.isEmpty else { return }
        if await write({ postingComment = $0 }, {
            try await client.addIssueComment(sourceKey: summary.sourceKey, externalId: summary.externalId, body: body)
        }) {
            commentDraft = ""
        }
    }

    /// Built from the body on screen, not one fetched behind the user's back.
    func startWork() async {
        guard let detail else { return }
        await startFlow.start(summary, title: title, body: detail.body)
    }
}

/// One JIRA ticket: its fields, description, linked issues and comments,
/// with edits to the summary, description, status, assignee and labels.
@MainActor @Observable
final class JiraIssueDetailModel {
    let summary: IssueSummary
    private let client: YarvisClient

    private(set) var detail: JiraIssueDetail?
    private(set) var error: String?
    private(set) var busyField = false
    private(set) var savingComment = false
    var commentDraft = ""
    let startFlow: TrackerStartWork

    init(summary: IssueSummary, app: AppModel, client: YarvisClient, onStarted: @escaping @MainActor () -> Void) {
        self.summary = summary
        self.client = client
        startFlow = TrackerStartWork(kind: .jira, app: app, client: client, onStarted: onStarted)
    }

    var key: String { summary.externalId }
    var title: String { detail?.summary.title ?? summary.title }
    var labels: [IssueLabel] { detail?.summary.labels ?? summary.labels }
    var url: String { detail?.summary.url ?? summary.url }
    var displayId: String { detail?.summary.displayId ?? summary.displayId }

    func load() async {
        do {
            detail = try await client.jiraIssueDetail(key)
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func field(_ action: () async throws -> JiraIssueDetail) async -> Bool {
        busyField = true
        error = nil
        defer { busyField = false }
        do {
            detail = try await action()
            return true
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }

    func saveSummary(_ draft: String) async -> Bool {
        await field { try await client.jiraUpdateFields(key, summary: draft.trimmingCharacters(in: .whitespaces)) }
    }

    func saveDescription(_ draft: String) async -> Bool {
        await field { try await client.jiraUpdateFields(key, description: draft) }
    }

    func saveLabels(_ draft: String) async -> Bool {
        await field { try await client.jiraUpdateFields(key, labels: splitJiraLabels(draft)) }
    }

    func transition(_ id: String) async {
        _ = await field { try await client.jiraTransition(key, transitionId: id) }
    }

    func assign(_ accountId: String?) async -> Bool {
        await field { try await client.jiraAssign(key, accountId: accountId) }
    }

    func assignableUsers(_ query: String) async throws -> [JiraUser] {
        try await client.jiraAssignableUsers(key, query: query)
    }

    func addComment() async {
        let body = commentDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !body.isEmpty else { return }
        savingComment = true
        error = nil
        defer { savingComment = false }
        do {
            try await client.jiraAddComment(key, body: body)
            commentDraft = ""
            // Read again so the comment shows with the server's timestamp.
            detail = try await client.jiraIssueDetail(key)
        } catch {
            self.error = error.localizedDescription
        }
    }

    func startWork() {
        guard let detail else { return }
        startFlow.start(with: StartWorkTicket(jira: detail))
    }
}

/// One Azure Boards work item: its fields, description (or repro steps)
/// and comments, with edits to the title, description, state and tags,
/// and assigning to yourself or unassigning.
@MainActor @Observable
final class BoardsItemDetailModel {
    let summary: IssueSummary
    private let client: YarvisClient

    private(set) var detail: BoardsWorkItemDetail?
    private(set) var error: String?
    private(set) var busyField = false
    private(set) var savingComment = false
    var commentDraft = ""
    let startFlow: TrackerStartWork

    init(summary: IssueSummary, app: AppModel, client: YarvisClient, onStarted: @escaping @MainActor () -> Void) {
        self.summary = summary
        self.client = client
        startFlow = TrackerStartWork(kind: .azure, app: app, client: client, onStarted: onStarted)
    }

    var id: String { summary.externalId }
    var title: String { detail?.summary.title ?? summary.title }
    var labels: [IssueLabel] { detail?.summary.labels ?? summary.labels }
    var url: String { detail?.summary.url ?? summary.url }
    var displayId: String { detail?.summary.displayId ?? summary.displayId }

    func load() async {
        do {
            detail = try await client.boardsItemDetail(id)
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func field(_ action: () async throws -> BoardsWorkItemDetail) async -> Bool {
        busyField = true
        error = nil
        defer { busyField = false }
        do {
            detail = try await action()
            return true
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }

    func saveTitle(_ draft: String) async -> Bool {
        await field { try await client.boardsUpdateFields(id, title: draft.trimmingCharacters(in: .whitespaces)) }
    }

    /// Writes back to the field the text was read from: Repro Steps on a bug.
    func saveDescription(_ draft: String) async -> Bool {
        let bodyField = detail?.bodyField ?? "description"
        return await field { try await client.boardsUpdateFields(id, body: draft, bodyField: bodyField) }
    }

    func saveTags(_ draft: String) async -> Bool {
        await field { try await client.boardsUpdateFields(id, tags: splitBoardsTags(draft)) }
    }

    func setState(_ state: String) async {
        _ = await field { try await client.boardsSetState(id, state: state) }
    }

    func assign(toSelf: Bool) async {
        _ = await field { try await client.boardsAssign(id, toSelf: toSelf) }
    }

    func addComment() async {
        let body = commentDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !body.isEmpty else { return }
        savingComment = true
        error = nil
        defer { savingComment = false }
        do {
            let comment = try await client.boardsAddComment(id, body: body)
            commentDraft = ""
            detail?.comments.append(comment)
            detail?.summary.commentCount += 1
        } catch {
            self.error = error.localizedDescription
        }
    }

    func startWork() {
        guard let detail else { return }
        startFlow.start(with: StartWorkTicket(boards: detail))
    }
}

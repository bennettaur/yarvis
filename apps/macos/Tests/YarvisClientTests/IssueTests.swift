import Foundation
import Testing
@testable import YarvisClient

private func row(_ id: String, source: String = "acme/api", created: String = "2026-11-01T00:00:00Z",
                 status: String? = nil, category: String? = nil, provider: IssueProvider = .jira) -> IssueSummary {
    IssueSummary(provider: provider, sourceKey: source, sourceLabel: source, externalId: id, displayId: id,
                 title: id, createdAt: created, statusName: status, statusCategory: category)
}

private func transition(_ id: String, _ name: String, _ category: String) -> JiraTransition {
    JiraTransition(id: id, name: name, toStatusName: name, toStatusCategory: category)
}

@Suite struct IssueLogicTests {
    @Test func decodesRowsWithMissingFields() throws {
        let rows = try JSONDecoder().decode([IssueSummary].self, from: json("""
        [{"provider":"github","sourceKey":"acme/api","sourceLabel":"acme/api","externalId":"12","displayId":"#12",
          "title":"Crash","url":"https://github.com/acme/api/issues/12","state":"open","author":"ann",
          "assignees":[],"labels":[{"name":"bug","color":"d73a4a"},{"name":"x","color":null}],
          "createdAt":"2026-11-01T00:00:00Z","updatedAt":"2026-11-02T00:00:00Z","commentCount":3},
         {"provider":"jira","sourceKey":"PROJ","externalId":"PROJ-1","statusName":"To Do","statusCategory":"todo"}]
        """))
        #expect(rows[0].labels == [IssueLabel(name: "bug", color: "d73a4a"), IssueLabel(name: "x")])
        #expect(rows[0].key == "github:acme/api#12")
        #expect(rows[1].statusName == "To Do")
        #expect(rows[1].assignees.isEmpty)
        #expect(rows[1].statusCategory == "todo")
    }

    @Test func decodesFlatDetails() throws {
        let detail = try JSONDecoder().decode(BoardsWorkItemDetail.self, from: json("""
        {"provider":"azure","sourceKey":"Web","sourceLabel":"Web","externalId":"7","displayId":"#7","title":"Bug",
         "statusName":"Active","statusCategory":"in_progress","body":"steps","bodyField":"reproSteps",
         "assignee":null,"priority":"2","comments":[{"author":"bo","body":"hi","createdAt":"2026-11-03T00:00:00Z"}],
         "states":[{"name":"New","category":"todo"},{"name":"Active","category":"in_progress"},
                   {"name":"Closed","category":"done"}],"relations":[]}
        """))
        #expect(detail.summary.title == "Bug")
        #expect(detail.bodyField == "reproSteps")
        #expect(detail.comments.first?.author == "bo")
        // The current state isn't offered as a move.
        #expect(statesAsTransitions(detail).map(\.id) == ["New", "Closed"])
        let ticket = StartWorkTicket(boards: detail)
        #expect(ticket.pickerKey == "azure:Web")
        #expect(ticket.body == "steps")
    }

    @Test func groupsGithubIssuesNewestFirst() {
        let groups = groupIssuesBySource([
            row("1", source: "acme/old", created: "2026-01-01T00:00:00Z"),
            row("2", source: "acme/new", created: "2026-06-01T00:00:00Z"),
            row("3", source: "acme/old", created: "2026-09-01T00:00:00Z"),
            row("4", source: "acme/new", created: "2026-02-01T00:00:00Z"),
        ])
        #expect(groups.map(\.label) == ["acme/old", "acme/new"])
        #expect(groups[0].issues.map(\.externalId) == ["3", "1"])
        #expect(groups[1].issues.map(\.externalId) == ["2", "4"])
    }

    @Test func groupsTrackerRowsByProjectThenStatusCategory() {
        let groups = groupIssuesByProjectAndStatus([
            row("B-1", source: "Beta", status: "Done", category: "done"),
            row("A-1", source: "Alpha", status: "In Review", category: "in_progress"),
            row("A-2", source: "Alpha", status: "Backlog", category: "todo"),
            row("A-3", source: "Alpha", status: "Blocked", category: "in_progress"),
            row("A-4", source: "Alpha"),
        ])
        #expect(groups.map(\.project) == ["Alpha", "Beta"])
        #expect(groups[0].statuses.map(\.status) == ["Backlog", "No status", "Blocked", "In Review"])
        #expect(groups[0].issues.count == 4)
    }

    @Test func picksTheInProgressTransitionByName() {
        #expect(defaultTransition([
            transition("1", "Blocked", "in_progress"),
            transition("2", "In-Progress", "in_progress"),
            transition("3", "Done", "done"),
        ])?.id == "2")
        #expect(defaultTransition([transition("1", "Blocked", "in_progress")])?.id == "1")
        #expect(defaultTransition([transition("3", "Done", "done")]) == nil)
    }

    @Test func readsKeysAndIdsTypedIntoSearch() {
        #expect(isJiraIssueKey("proj-45"))
        #expect(!isJiraIssueKey("project = PROJ"))
        #expect(!isJiraIssueKey("PROJ-"))
        #expect(!isJiraIssueKey("1PROJ-4"))
        let summary = jiraSummaryForKey("proj_x-45")
        #expect(summary.externalId == "PROJ_X-45")
        #expect(summary.sourceKey == "PROJ_X")
        #expect(summary.key == "jira:PROJ_X#PROJ_X-45")
        #expect(workItemId("#1234") == "1234")
        #expect(workItemId("1234") == "1234")
        #expect(workItemId("12345678901") == nil)
        #expect(workItemId("login bug") == nil)
        #expect(workItemId("#") == nil)
        #expect(workItemId("12a") == nil)
        #expect(workItemId("1234567890") == "1234567890")
        #expect(boardsSummaryForId("9").displayId == "#9")
    }

    @Test func buildsStarredLookups() {
        let stars = [
            IssueStar(provider: "jira", sourceKey: "PROJ", externalId: "PROJ-1"),
            IssueStar(provider: "jira", sourceKey: "PROJ", externalId: "not a key"),
            IssueStar(provider: "jira", sourceKey: "PROJ", externalId: "PROJ-2"),
        ]
        #expect(starredJiraJQL(stars) == "issuekey in (PROJ-1,PROJ-2) ORDER BY updated DESC")
        #expect(starredJiraJQL([]) == nil)
        let ids = (0..<250).map { IssueStar(provider: "azure", sourceKey: "", externalId: "\($0)") }
        #expect(starredWorkItemIds(ids).count == maxStarredWorkItems)
        #expect(starredWorkItemIds(ids).last == "199")
        let mixed = ["#5", "abc", "7", "12a"].map { IssueStar(provider: "azure", sourceKey: "", externalId: $0) }
        #expect(starredWorkItemIds(mixed) == ["7"])
    }

    @Test func splitsLabelsAndTags() {
        #expect(splitJiraLabels(" a, b  c,,") == ["a", "b", "c"])
        #expect(splitBoardsTags("needs review; web , ;") == ["needs review", "web"])
        #expect(splitBoardsTags("  front  end  ;back end") == ["front  end", "back end"])
    }

    @Test func pickersKeepWhatTheIssueCarries() {
        #expect(offeredOptions(applied: ["gone", "bug"], available: ["bug", "docs"]) == ["gone", "bug", "docs"])
        #expect(toggled(["a", "b"], "a") == ["b"])
        #expect(toggled(["b"], "a") == ["b", "a"])
        #expect(pickerEmptyReason(itemNoun: "labels", loadError: "boom", loading: true, optionCount: 0,
                                  emptyText: "No labels in this repo.") == "Could not load labels: boom")
        #expect(pickerEmptyReason(itemNoun: "labels", loadError: nil, loading: true, optionCount: 0,
                                  emptyText: "x") == "Loading…")
        #expect(pickerEmptyReason(itemNoun: "labels", loadError: nil, loading: false, optionCount: 0,
                                  emptyText: "No labels in this repo.") == "No labels in this repo.")
        #expect(pickerEmptyReason(itemNoun: "labels", loadError: nil, loading: false, optionCount: 3,
                                  emptyText: "x") == "No matches.")
    }

    @Test func remembersStartReposPerProjectAndServer() throws {
        let suite = "issue-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let repo = { (id: String) in Repo(id: id, name: id, owner: "o", repo: id, cloneUrl: "") }
        let here = RememberedStartRepos(defaults: defaults, server: URL(string: "https://a.example")!)
        let elsewhere = RememberedStartRepos(defaults: defaults, server: URL(string: "https://b.example")!)
        here.save(["r1", "r2"], pickerKey: "PROJ")
        #expect(here.load(pickerKey: "PROJ", registered: [repo("r1"), repo("r2")]) == ["r1", "r2"])
        // A repo removed since is dropped from the picks.
        #expect(here.load(pickerKey: "PROJ", registered: [repo("r2")]) == ["r2"])
        #expect(here.load(pickerKey: "OTHER", registered: [repo("r1")]).isEmpty)
        #expect(elsewhere.load(pickerKey: "PROJ", registered: [repo("r1")]).isEmpty)
    }

    @Test func tellsNotConfiguredApartFromFailures() {
        #expect(isNotConfigured(YarvisError.http(status: 400, error: "jira not configured", detail: nil)))
        #expect(!isNotConfigured(YarvisError.http(status: 502, error: "upstream", detail: nil)))
        #expect(!isNotConfigured(URLError(.timedOut)))
        #expect(startWorkButtonLabel(busy: false, selectedRepos: 0) == "Start (scratch)")
        #expect(startWorkButtonLabel(busy: false, selectedRepos: 2) == "Start")
        #expect(startWorkButtonLabel(busy: true, selectedRepos: 2) == "Starting…")
    }
}

private func client(_ status: Int = 200, _ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private let githubDetail = """
{"provider":"github","sourceKey":"acme/api","sourceLabel":"acme/api","externalId":"12","displayId":"#12",
 "title":"Crash","body":"It crashes","comments":[]}
"""

private let jiraDetail = """
{"provider":"jira","sourceKey":"PROJ","sourceLabel":"Project","externalId":"PROJ-1","displayId":"PROJ-1",
 "title":"Do it","url":"https://acme.atlassian.net/browse/PROJ-1","body":"text","reporter":"ann",
 "assignee":null,"assigneeAccountId":null,"priority":null,"linkedIssues":[],
 "transitions":[{"id":"21","name":"Start","toStatusName":"In Progress","toStatusCategory":"in_progress"}]}
"""

@Suite struct IssuesAPITests {
    @Test func decodesStarsAndFilters() async throws {
        let (stars, _) = client(200, """
        [{"id":"s1","provider":"jira","sourceKey":"PROJ","externalId":"PROJ-1","title":null,"url":null,
          "createdAt":"2026-11-01T00:00:00Z"}]
        """)
        #expect(try await stars.issueStars(.jira) == [IssueStar(provider: "jira", sourceKey: "PROJ",
                                                                externalId: "PROJ-1")])
        let (filters, id) = client(200, """
        [{"id":"f1","provider":"azure","name":"Mine","query":"SELECT [System.Id]",
          "createdAt":"2026-11-01T00:00:00Z"}]
        """)
        #expect(try await filters.issueFilters(.azure) == [IssueFilter(id: "f1", provider: "azure", name: "Mine",
                                                                       query: "SELECT [System.Id]")])
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/sidecar/api/issues/azure/filters")
    }

    @Test func githubDetailRoutesEncodeTheRepo() async throws {
        let (c, id) = client(200, githubDetail)
        let detail = try await c.issueDetail(sourceKey: "acme/api", externalId: "12")
        #expect(detail.body == "It crashes")
        _ = try await c.updateIssue(sourceKey: "acme/api", externalId: "12", labels: [], assignees: ["ann"])
        _ = try await c.addIssueComment(sourceKey: "acme/api", externalId: "12", body: "on it")
        let reqs = StubProtocol.recorded(id)
        #expect(reqs[0].0.url?.path == "/api/sidecar/api/issues/github/detail/acme/api/12")
        #expect(reqs[1].0.httpMethod == "PATCH")
        // An empty list clears the set, so it's sent rather than left out.
        #expect(bodyJSON(reqs[1].1) == .object(["labels": .array([]), "assignees": .array([.string("ann")])]))
        #expect(reqs[2].0.url?.path == "/api/sidecar/api/issues/github/detail/acme/api/12/comments")
        #expect(bodyJSON(reqs[2].1) == .object(["body": .string("on it")]))
    }

    @Test func starsAndFiltersUseTheProvidersRoutes() async throws {
        let (c, id) = client(200, "{}")
        let issue = row("PROJ-1", source: "PROJ")
        try await c.addIssueStar(issue)
        try await c.removeIssueStar(issue)
        try await c.createIssueFilter(.azure, name: "Mine", query: "SELECT [System.Id]")
        try await c.deleteIssueFilter(.azure, id: "f1")
        let reqs = StubProtocol.recorded(id)
        #expect(reqs[0].0.url?.path == "/api/sidecar/api/issues/jira/stars")
        #expect(bodyJSON(reqs[0].1)?["externalId"] == .string("PROJ-1"))
        #expect(reqs[1].0.httpMethod == "DELETE")
        #expect(reqs[1].0.url?.query == "sourceKey=PROJ&externalId=PROJ%2D1")
        #expect(reqs[2].0.url?.path == "/api/sidecar/api/issues/azure/filters")
        #expect(reqs[3].0.url?.path == "/api/sidecar/api/issues/azure/filters/f1")
        #expect(reqs[3].0.httpMethod == "DELETE")
    }

    @Test func githubStartWorkSendsTheIssue() async throws {
        let (c, id) = client(200, #"{"workspaceId":"ws1","warnings":["Couldn't add the label"]}"#)
        let issue = IssueSummary(provider: .github, sourceKey: "acme/api", sourceLabel: "acme/api", externalId: "12",
                                 displayId: "#12", title: "Crash", url: "https://github.com/acme/api/issues/12")
        let result = try await c.startWork(issue, title: "Crash", body: "It crashes")
        #expect(result == StartWorkResult(workspaceId: "ws1", warnings: ["Couldn't add the label"]))
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.url?.path == "/api/sidecar/api/issues/github/start-work")
        #expect(bodyJSON(body)?["body"] == .string("It crashes"))
        #expect(bodyJSON(body)?["url"] == .string("https://github.com/acme/api/issues/12"))
    }

    @Test func jiraStartWorkSendsTheRepoAndTransitionPick() async throws {
        let (d, _) = client(200, jiraDetail)
        let ticket = StartWorkTicket(jira: try await d.jiraIssueDetail("PROJ-1"))
        #expect(ticket.transitions.map(\.id) == ["21"])
        #expect(ticket.pickerKey == "PROJ")

        let (c, id) = client(200, #"{"workspaceId":"ws2","warnings":[]}"#)
        _ = try await c.jiraStartWork(ticket, StartWorkChoice(repoIds: ["r1"], transitionId: "21"))
        _ = try await c.jiraStartWork(ticket, StartWorkChoice(repoIds: [], transitionId: nil))
        let reqs = StubProtocol.recorded(id)
        #expect(reqs[0].0.url?.path == "/api/sidecar/api/jira/start-work")
        let first = bodyJSON(reqs[0].1)
        #expect(first?["repoIds"] == .array([.string("r1")]))
        #expect(first?["transitionToInProgress"] == .bool(true))
        #expect(first?["transitionId"] == .string("21"))
        let second = bodyJSON(reqs[1].1)
        #expect(second?["transitionToInProgress"] == .bool(false))
        #expect(second?["transitionId"] == nil)
    }

    @Test func jiraEditsAndAssigning() async throws {
        let (c, id) = client(200, jiraDetail)
        _ = try await c.jiraUpdateFields("PROJ-1", labels: ["a", "b"])
        _ = try await c.jiraTransition("PROJ-1", transitionId: "21")
        _ = try await c.jiraAssign("PROJ-1", accountId: nil)
        let reqs = StubProtocol.recorded(id)
        #expect(reqs[0].0.httpMethod == "PATCH")
        #expect(bodyJSON(reqs[0].1) == .object(["labels": .array([.string("a"), .string("b")])]))
        #expect(reqs[1].0.url?.path == "/api/sidecar/api/jira/issue/PROJ-1/transition")
        #expect(reqs[2].0.httpMethod == "PUT")
        // Unassigning sends an explicit null.
        #expect(bodyJSON(reqs[2].1) == .object(["accountId": .null]))

        let (u, uid) = client(200, #"[{"accountId":"a1","displayName":"Ann","email":null}]"#)
        #expect(try await u.jiraAssignableUsers("PROJ-1", query: "an n").map(\.displayName) == ["Ann"])
        #expect(StubProtocol.recorded(uid).first?.0.url?.query == "query=an%20n")
    }

    @Test func boardsSearchPicksWIQLOrTitleText() async throws {
        let (c, id) = client(200, "[]")
        _ = try await c.boardsSearch("  select [System.Id] from WorkItems")
        _ = try await c.boardsSearch("login bug")
        _ = try await c.boardsItems(["1", "2"])
        let reqs = StubProtocol.recorded(id)
        #expect(reqs[0].0.url?.query?.hasPrefix("wiql=") == true)
        #expect(reqs[1].0.url?.query == "text=login%20bug")
        #expect(reqs[2].0.url?.query == "ids=1,2")
    }

    @Test func boardsWritesUseTheBodyFieldAndState() async throws {
        let detail = """
        {"provider":"azure","sourceKey":"Web","externalId":"7","bodyField":"reproSteps","states":[]}
        """
        let (c, id) = client(200, detail)
        _ = try await c.boardsUpdateFields("7", body: "steps", bodyField: "reproSteps")
        _ = try await c.boardsUpdateFields("7", tags: ["a b"])
        _ = try await c.boardsSetState("7", state: "Active")
        _ = try await c.boardsAssign("7", toSelf: true)
        let ticket = StartWorkTicket(boards: try await c.boardsItemDetail("7"))
        let reqs = StubProtocol.recorded(id)
        #expect(bodyJSON(reqs[0].1) == .object(["reproSteps": .string("steps")]))
        #expect(bodyJSON(reqs[1].1) == .object(["tags": .array([.string("a b")])]))
        #expect(reqs[2].0.url?.path == "/api/sidecar/api/azure-boards/item/7/state")
        #expect(bodyJSON(reqs[3].1) == .object(["self": .bool(true)]))

        let (s, sid) = client(200, #"{"workspaceId":"ws3"}"#)
        let result = try await s.boardsStartWork(ticket, StartWorkChoice(repoIds: [], transitionId: "Active"))
        #expect(result.warnings.isEmpty)
        let start = bodyJSON(StubProtocol.recorded(sid).first?.1)
        #expect(start?["moveToInProgress"] == .bool(true))
        #expect(start?["state"] == .string("Active"))
    }

    @Test func notConfiguredProbeReadsAsData() async throws {
        let (c, _) = client(400, #"{"error":"azure boards not configured","reason":"missing token"}"#)
        await #expect {
            try await c.boardsViewer()
        } throws: { isNotConfigured($0) }
    }
}

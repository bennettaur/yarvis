import Foundation
import Testing
@testable import YarvisClient

private func client(_ body: String, status: Int = 200) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

@Suite struct SessionsLabelTests {
    @Test func aSessionIsNamedByTitleThenPromptThenId() {
        #expect(CcSession(id: "s", title: "Fix login", firstPrompt: "hi").displayTitle == "Fix login")
        let long = String(repeating: "a", count: 100)
        #expect(CcSession(id: "s", firstPrompt: long).displayTitle == String(repeating: "a", count: 70))
        #expect(CcSession(id: "s").displayTitle == "s")
        #expect(CcSession(id: nil).displayTitle == "")
    }

    @Test func theMetaLineLeavesOutWhatsMissing() {
        let full = CcSession(id: "s", messageCount: 12, gitBranch: "main", updatedAt: "2026-11-24T09:00:00.000Z")
        #expect(full.metaLine == "main · 12 msgs · 2026-11-24")
        #expect(CcSession(id: "s", messageCount: 3).metaLine == "3 msgs")
    }

    @Test func projectsShowTheirPathAndCount() {
        #expect(CcProject(dir: "-Users-me-app", path: "/Users/me/app", sessionCount: 4).label == "/Users/me/app (4)")
        #expect(CcProject(dir: "-Users-me-app", sessionCount: 0).label == "-Users-me-app (0)")
    }
}

@Suite struct LiveSessionTests {
    private let full = #"""
    [{"workspaceId":"w1","workspaceName":"alpha","sessionKey":"ws-claude:w1","claudeSessionId":"s1",
      "blocked":false,"work":"testing","lastAction":"Bash cargo","model":"claude-opus-5-5",
      "contextTokens":84200,"contextWindow":200000,
      "subagents":[{"id":"a1","agentType":"Explore","work":"dreaming","lastAction":null,"model":null}]}]
    """#

    @Test func readsOneWorkspacesSessionsAndDropsAKindItDoesNotKnow() async throws {
        let (c, id) = client(full)
        let session = try #require(try await c.liveSessions(workspaceId: "w1").first)
        let url = try #require(StubProtocol.recorded(id)[0].0.url)
        #expect(url.path == "/api/sidecar/api/workspaces/live-sessions")
        #expect(url.query == "workspaceId=w1")
        #expect(session.summary == "🧪 testing · 1 subagent · claude-opus-5-5 · 42% context")
        #expect(session.contextLabel == "84k of 200k tokens (42%)")
        #expect(session.terminalLabel == "Agent tab")
        #expect(session.subagents[0].work == nil)
    }

    @Test func showsNothingForWhatClaudeCodeHasNotReported() async throws {
        let (c, _) = client(#"""
        [{"workspaceId":"w1","workspaceName":"alpha","sessionKey":"ws:w1/tab/p","claudeSessionId":"s1",
          "blocked":false,"work":null,"lastAction":null,"model":null,"contextTokens":null,
          "contextWindow":200000,"subagents":[]}]
        """#)
        let session = try #require(try await c.liveSessions().first)
        #expect(session.summary == "No activity reported yet")
        #expect(session.contextLabel == nil)
        #expect(session.terminalLabel == "Terminal tab")
    }

    @Test func aPermissionPromptComesBeforeTheKindOfWork() async throws {
        let (c, _) = client(full)
        var session = try #require(try await c.liveSessions().first)
        session.blocked = true
        #expect(session.status == "✋ waiting for permission")
    }
}

@Suite struct SessionsAPITests {
    @Test func listsProjectsAndTheirSessions() async throws {
        let (c, id) = client("""
        [{"dir":"-Users-me-app","path":"/Users/me/app","sessionCount":2,"updatedAt":"2026-11-24T09:00:00Z"}]
        """)
        let projects = try await c.ccProjects()
        #expect(projects == [CcProject(dir: "-Users-me-app", path: "/Users/me/app", sessionCount: 2,
                                       updatedAt: "2026-11-24T09:00:00Z")])
        #expect(StubProtocol.recorded(id)[0].0.url?.path == "/api/sidecar/api/cc/projects")
    }

    @Test func sessionsDecodeWithNullIds() async throws {
        let (c, id) = client("""
        [{"id":null,"title":null,"firstPrompt":"hello","lastPrompt":null,"messageCount":5,"cwd":null,
          "gitBranch":"main","startedAt":null,"updatedAt":null}]
        """)
        let sessions = try await c.ccSessions(projectDir: "a b")
        #expect(sessions == [CcSession(id: nil, firstPrompt: "hello", messageCount: 5, gitBranch: "main")])
        #expect(StubProtocol.recorded(id)[0].0.url?.absoluteString
            .hasSuffix("/api/sidecar/api/cc/projects/a%20b/sessions") == true)
    }

    @Test func readsATranscript() async throws {
        let (c, id) = client("""
        [{"role":"user","text":"hi","timestamp":"2026-11-24T09:00:00Z"},{"role":"assistant","text":"hello","timestamp":null}]
        """)
        let transcript = try await c.ccTranscript(projectDir: "-Users-me-app", sessionId: "s1")
        #expect(transcript.map(\.role) == ["user", "assistant"])
        #expect(StubProtocol.recorded(id)[0].0.url?.path == "/api/sidecar/api/cc/projects/-Users-me-app/sessions/s1")
    }

    @Test func listsAndReadsPlans() async throws {
        let (c, id) = client("""
        [{"name":"plan.md","title":"The plan","updatedAt":"2026-11-24T09:00:00Z","size":120}]
        """)
        #expect(try await c.ccPlans() == [CcPlan(name: "plan.md", title: "The plan",
                                                updatedAt: "2026-11-24T09:00:00Z", size: 120)])
        let (c2, id2) = client(##"{"name":"plan.md","content":"# The plan"}"##)
        #expect(try await c2.ccPlan(name: "plan.md") == "# The plan")
        #expect(StubProtocol.recorded(id)[0].0.url?.path == "/api/sidecar/api/cc/plans")
        #expect(StubProtocol.recorded(id2)[0].0.url?.path == "/api/sidecar/api/cc/plans/plan.md")
    }

    @Test func anInvalidSessionCarriesTheServersReason() async {
        let (c, _) = client(#"{"error":"invalid session"}"#, status: 400)
        await #expect(throws: YarvisError.http(status: 400, error: "invalid session", detail: nil)) {
            try await c.ccTranscript(projectDir: "x", sessionId: "y")
        }
    }
}

@Suite struct SessionRowsTests {
    @Test func rowsAreKeyedBySessionIdSoAReloadKeepsThem() {
        let before = ccSessionRows([CcSession(id: "a"), CcSession(id: "b")])
        let after = ccSessionRows([CcSession(id: "new"), CcSession(id: "a"), CcSession(id: "b")])
        #expect(before.map(\.id) == ["a", "b"])
        #expect(after.map(\.id) == ["new", "a", "b"])
    }

    @Test func aSessionWithNoIdStillGetsADistinctRow() {
        let rows = ccSessionRows([CcSession(id: nil, title: "x"), CcSession(id: "a"), CcSession(id: nil, title: "y")])
        #expect(Set(rows.map(\.id)).count == 3)
    }

    @Test func searchLooksAtTitlePromptsBranchAndDirectory() {
        let sessions = [
            CcSession(id: "a", title: "Fix the login bug", gitBranch: "main"),
            CcSession(id: "b", firstPrompt: "Write docs", lastPrompt: "ship it", cwd: "/Users/me/dev/app"),
        ]
        #expect(ccSessionRows(sessions, query: "LOGIN").map(\.id) == ["a"])
        #expect(ccSessionRows(sessions, query: "ship").map(\.id) == ["b"])
        #expect(ccSessionRows(sessions, query: "dev/app docs").map(\.id) == ["b"])
        #expect(ccSessionRows(sessions, query: "main").map(\.id) == ["a"])
        #expect(ccSessionRows(sessions, query: "nope").isEmpty)
    }
}

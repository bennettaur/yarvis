import Foundation
import Testing
@testable import YarvisClient

private func client(_ status: Int = 200, _ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func sent(_ id: String) throws -> (method: String?, url: String?, body: JSONValue?) {
    let (req, body) = try #require(StubProtocol.recorded(id).first)
    return (req.httpMethod, req.url?.absoluteString, bodyJSON(body))
}

private let sidecar = "https://yarvis.example.ts.net/api/sidecar"

@Suite struct MemoryAPITests {
    @Test func browsesAPageOfOneKind() async throws {
        let (c, id) = client(200, """
        {"items":[{"id":"m1","content":"Likes tea","kind":"preference","sourceRef":null,
          "metadata":{"source":"chat"},"createdAt":"2026-11-20T10:00:00.000Z","supersededAt":null,
          "validFrom":"2026-11-20T10:00:00.000Z","validUntil":null,"confirmedAt":"2026-11-20T10:00:00.000Z",
          "confirmCount":1,"validity":"current"}],"total":120,"limit":50,"offset":50}
        """)
        let page = try await c.memories(kinds: ["preference"], limit: 50, offset: 50)
        #expect(page.total == 120)
        #expect(page.items.first?.source == "chat")
        #expect(page.items.first?.matchPercent == nil)
        let r = try sent(id)
        #expect(r.method == "GET" && r.url == "\(sidecar)/api/memory?kind=preference&limit=50&offset=50")
    }

    @Test func searchesWithAnEncodedQueryAndReadsScores() async throws {
        let (c, id) = client(200, """
        [{"id":"m1","content":"x","kind":"fact","metadata":null,"createdAt":"","validFrom":"","validUntil":null,
          "validity":"current","score":0.875,"similarity":0.9,"strength":0.97}]
        """)
        let hits = try await c.searchMemories("tea & cake")
        #expect(hits.first?.matchPercent == "88% match")
        #expect(hits.first?.scoreBreakdown == "90% similar · 97% strength")
        #expect(try sent(id).url == "\(sidecar)/api/memory/search?q=tea%20%26%20cake")
    }

    @Test func addsANote() async throws {
        let (note, noteId) = client(201, #"{"id":"n","content":"hi","kind":"note","createdAt":"","validFrom":"","validity":"current"}"#)
        try await note.addMemoryNote("hi")
        let n = try sent(noteId)
        #expect(n.method == "POST" && n.url == "\(sidecar)/api/memory/notes")
        #expect(n.body == .object(["content": .string("hi")]))
    }

    @Test func deletesAMemoryWithAnEncodedId() async throws {
        let (del, delId) = client(200, #"{"deleted":true}"#)
        try await del.deleteMemory(id: "a/b")
        let d = try sent(delId)
        #expect(d.method == "DELETE" && d.url == "\(sidecar)/api/memory/a%2Fb")
    }

    @Test func ingestsAURL() async throws {
        let (ingest, ingestId) = client(201, #"{"source":"https://x.dev","chunks":3}"#)
        let result = try await ingest.ingestMemory(url: "https://x.dev")
        #expect(result == IngestResult(source: "https://x.dev", chunks: 3))
        #expect(try sent(ingestId).body == .object(["url": .string("https://x.dev")]))
    }

    @Test func ingestShowsTheServersError() async throws {
        let (c, _) = client(502, #"{"error":"fetch failed: 404"}"#)
        await #expect(throws: YarvisError.http(status: 502, error: "fetch failed: 404", detail: nil)) {
            try await c.ingestMemory(text: "x")
        }
    }

    @Test func recapSendsTheModelOnlyWhenThereIsOne() async throws {
        let answer = #"{"label":"Today","recap":"Done.","tasks":[{"id":"t","title":"T","scope":"day","notes":null}],"notes":[]}"#
        let (c, id) = client(200, answer)
        let recap = try await c.memoryRecap(.week, provider: "anthropic", model: "claude")
        #expect(recap.header == "Today · 1 task(s) done · 0 note(s)")
        #expect(try sent(id).body == .object([
            "range": .string("week"), "provider": .string("anthropic"), "model": .string("claude"),
        ]))
        let (bare, bareId) = client(200, answer)
        _ = try await bare.memoryRecap(.day, provider: nil, model: nil)
        #expect(try sent(bareId).body == .object(["range": .string("day")]))
    }

    @Test func listsEventsWithTypesSearchAndPage() async throws {
        let (c, id) = client(200, """
        {"items":[{"id":"e1","type":"chat.started","source":"ui","payload":{"z":1,"a":"b"},
          "occurredAt":"2026-11-20T10:00:00.000Z","processedAt":null,"createdAt":""}],
         "total":1,"limit":50,"offset":0}
        """)
        let page = try await c.events(types: ["chat.started", "chat.ended"], search: "x y", limit: 50, offset: 0)
        #expect(page.items.first?.processedAt == nil)
        #expect(page.items.first?.payload?["z"] == .number(1))
        #expect(try sent(id).url
            == "\(sidecar)/api/events?type=chat%2Estarted&type=chat%2Eended&q=x%20y&limit=50&offset=0")
        let (all, allId) = client(200, #"{"items":[],"total":0}"#)
        _ = try await all.events(types: nil, search: "", limit: 50, offset: 100)
        #expect(try sent(allId).url == "\(sidecar)/api/events?limit=50&offset=100")
    }

    @Test func asksForADateRangeInWholeMinutes() async throws {
        let (c, id) = client(200, #"{"items":[],"total":0}"#)
        // 2026-03-03T09:15:30Z: the seconds are not part of the choice.
        let at = Date(timeIntervalSince1970: 1_772_529_330)
        _ = try await c.events(types: nil, search: nil, range: EventRange(from: at, to: at), limit: 50, offset: 0)
        #expect(try sent(id).url == "\(sidecar)/api/events?since=2026%2D03%2D03T09%3A15%3A00Z"
            + "&before=2026%2D03%2D03T09%3A16%3A00Z&limit=50&offset=0")
    }

    @Test func readsEventTypes() async throws {
        let (c, _) = client(200, #"{"types":["chat.started","pr.viewed"]}"#)
        #expect(try await c.eventTypes() == ["chat.started", "pr.viewed"])
    }

    @Test func listsOpenTodosWithTheirLatestNotes() async throws {
        let (c, id) = client(200, """
        [{"id":"t1","title":"Chase CI","details":null,"status":"blocked","priority":"high","projectId":null,
          "dueAt":null,"notes":[{"at":"1","text":"a"},{"at":"2","text":"b"},{"at":"3","text":"c"},{"at":"4","text":"d"}],
          "createdAt":"","updatedAt":"","closedAt":null}]
        """)
        let todos = try await c.agentTodos(statuses: TodoStatus.open)
        #expect(todos.first?.status == .blocked)
        #expect(todos.first?.recentNotes.map(\.text) == ["b", "c", "d"])
        #expect(try sent(id).url == "\(sidecar)/api/todos?status=pending&status=in_progress&status=blocked")
    }

    @Test func closesATodo() async throws {
        let (patch, patchId) = client(200, "{}")
        try await patch.setAgentTodoStatus(id: "t1", .done)
        let p = try sent(patchId)
        #expect(p.method == "PATCH" && p.url == "\(sidecar)/api/todos/t1")
        #expect(p.body == .object(["status": .string("done")]))
    }

    @Test func deletesATodo() async throws {
        let (del, delId) = client(200, #"{"deleted":true}"#)
        try await del.deleteAgentTodo(id: "t1")
        #expect(try sent(delId).method == "DELETE")
    }

    @Test func listsAndDeletesArtifacts() async throws {
        let (c, _) = client(200, """
        [{"id":"a1","title":"Brief","format":"markdown","createdBy":"heads-down","untrusted":true,"length":10,
          "createdAt":"","updatedAt":"2026-11-20T10:00:00.000Z"}]
        """)
        let list = try await c.artifacts()
        #expect(list.first?.untrusted == true)
        #expect(artifactWriterLabel(list.first?.createdBy) == "Heads-down")

        let (bulk, bulkId) = client(200, #"{"deleted":2}"#)
        try await bulk.deleteArtifacts(ids: ["a1", "a2"])
        let b = try sent(bulkId)
        #expect(b.method == "POST" && b.url == "\(sidecar)/api/artifacts/delete")
        #expect(b.body == .object(["ids": .array([.string("a1"), .string("a2")])]))

        let (one, oneId) = client(200, #"{"deleted":true}"#)
        try await one.deleteArtifact(id: "a1")
        let o = try sent(oneId)
        #expect(o.method == "DELETE" && o.url == "\(sidecar)/api/artifacts/a1")
    }

    @Test func readsAndUpdatesProjects() async throws {
        let (c, _) = client(200, """
        {"project":{"id":"p1","name":"Yarvis","status":"active","summary":"An app","focus":null,"repoIds":[],
          "createdAt":"","updatedAt":""},
         "items":[{"id":"i1","projectId":"p1","kind":"jira","externalKey":"YAR-1","title":"Port","priority":"urgent",
           "note":null,"doneAt":null}],
         "openTasks":[{"id":"k1","title":"Write docs","scope":"week","targetDate":"2026-11-30"}]}
        """)
        let overview = try await c.project(id: "p1")
        #expect(overview.project.status == .active)
        #expect(overview.items.first?.label == "YAR-1 · Port")
        #expect(overview.openTasks.first?.detail == "week · 2026-11-30")

        let (status, statusId) = client(200, "{}")
        try await status.setProjectStatus(id: "p1", .paused)
        let s = try sent(statusId)
        #expect(s.method == "PATCH" && s.body == .object(["status": .string("paused")]))

        let (item, itemId) = client(200, "{}")
        try await item.finishProjectItem(id: "i1")
        let i = try sent(itemId)
        #expect(i.url == "\(sidecar)/api/projects/items/i1" && i.body == .object(["done": .bool(true)]))
    }
}

@Suite struct MemoryLogicTests {
    @Test func validityNoteNamesTheWindow() {
        let fmt: (String) -> String = { "<\($0)>" }
        #expect(memoryValidityNote(MemoryRecord(id: "", content: "", kind: "fact"), format: fmt) == "")
        #expect(memoryValidityNote(MemoryRecord(id: "", content: "", kind: "fact", validFrom: "f", validity: "upcoming"),
                                   format: fmt) == " · from <f>")
        #expect(memoryValidityNote(MemoryRecord(id: "", content: "", kind: "fact", validUntil: "u"),
                                   format: fmt) == " · until <u>")
        #expect(memoryValidityNote(MemoryRecord(id: "", content: "", kind: "fact", validUntil: "u", validity: "expired"),
                                   format: fmt) == " · expired <u>")
    }

    @Test func scoreBreakdownNeedsBothParts() {
        #expect(MemoryRecord(id: "", content: "", kind: "fact", score: 0.5, similarity: 0.5).scoreBreakdown == nil)
    }

    @Test func summarizesAPayloadLikeTheWeb() {
        #expect(summarizeEventPayload([
            ("pr", .number(12)), ("skip", .null), ("draft", .bool(false)), ("repo", .string("a/b")),
            ("labels", .array([.string("x")])), ("ratio", .number(0.5)),
        ]) == #"pr=12 draft=false repo=a/b labels=["x"] ratio=0.5"#)
        let long = summarizeEventPayload((0..<40).map { ("key\($0)", .string(String(repeating: "v", count: 20))) })
        // Stops at the first pair that takes it past 160 characters.
        #expect(long.count > 160 && long.count <= 200)
        #expect(!long.contains("key7="))
    }

    @Test func sortsThePayloadsKeys() throws {
        let data = json(#"{"id":"e","type":"t","occurredAt":"","payload":{"zeta":1,"alpha":2,"mid":3}}"#)
        let event = try JSONDecoder().decode(EventRecord.self, from: data)
        #expect(event.payloadSummary == "alpha=2 mid=3 zeta=1")
    }

    @Test func sortsANestedObjectsKeys() {
        let nested = JSONValue.object(["zeta": .number(1), "alpha": .string("a/b")])
        #expect(summarizeEventPayload([("pr", nested)]) == #"pr={"alpha":"a/b","zeta":1}"#)
    }

    @Test func groupsTypesByDomain() {
        #expect(eventDomain("chat.started") == "chat")
        #expect(eventDomain("plain") == "plain")
        #expect(eventDomains(["pr.viewed", "chat.started", "chat.ended"]) == ["chat", "pr"])
        #expect(eventRangeLabel(offset: 0, pageSize: 50, total: 0) == "no events")
        #expect(eventRangeLabel(offset: 50, pageSize: 50, total: 70) == "51–70 of 70")
    }

    @Test func coversWholeDaysInAQuickRange() throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = try #require(TimeZone(identifier: "America/Toronto"))
        func at(_ month: Int, _ day: Int, _ hour: Int = 0, _ minute: Int = 0) -> Date? {
            calendar.date(from: DateComponents(year: 2026, month: month, day: day, hour: hour, minute: minute))
        }
        // The clocks go forward on 8 March, inside the last seven days.
        let now = try #require(at(3, 10, 14, 30))
        func range(_ quick: EventQuickRange) -> EventRange { quick.range(now: now, calendar: calendar) }
        #expect(range(.today) == EventRange(from: at(3, 10), to: at(3, 10, 23, 59)))
        #expect(range(.yesterday) == EventRange(from: at(3, 9), to: at(3, 9, 23, 59)))
        #expect(range(.week) == EventRange(from: at(3, 4), to: at(3, 10, 23, 59)))
    }

    @Test func fillsAnUnsetEndWithoutReversingTheRange() {
        let now = Date(timeIntervalSince1970: 1_772_529_330)
        let week = 7 * 86_400.0
        let past = EventRange(to: now.addingTimeInterval(-week))
        #expect(!EventRange(from: past.starting(now: now), to: past.to).isReversed)
        let future = EventRange(from: now.addingTimeInterval(week))
        #expect(!EventRange(from: future.from, to: future.ending(now: now)).isReversed)
    }

    @Test func refusesOnlyAnEndBeforeTheStart() {
        let start = Date(timeIntervalSince1970: 600)
        #expect(!EventRange(from: start, to: start.addingTimeInterval(30)).isReversed)
        #expect(EventRange(from: start, to: start.addingTimeInterval(-60)).isReversed)
        #expect(!EventRange(from: start).isReversed)
    }

    @Test func closedStatuses() {
        #expect(TodoStatus.wontDo.isClosed && TodoStatus.done.isClosed && !TodoStatus.blocked.isClosed)
        #expect(TodoStatus.wontDo.label == "Won't do")
    }
}

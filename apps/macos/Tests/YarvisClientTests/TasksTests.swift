import Foundation
import Testing
@testable import YarvisClient

private func client(_ body: String, status: Int = 200) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func task(_ id: String, _ scope: UserTask.Scope, _ target: String?) -> UserTask {
    UserTask(id: id, title: id, scope: scope, targetDate: target)
}

private let toronto: Calendar = {
    var cal = Calendar(identifier: .gregorian)
    cal.timeZone = TimeZone(identifier: "America/Toronto")!
    return cal
}()

@Suite struct TaskGroupsTests {
    @Test func everyTaskLandsInExactlyOneGroup() {
        let tasks = [
            task("late-daily", .daily, "2026-11-20"),
            task("late-weekly", .weekly, "2026-11-26"),
            task("today", .daily, "2026-11-27"),
            task("friday", .daily, "2026-11-28"),
            task("weekly-dated", .weekly, "2026-11-30"),
            task("weekly", .weekly, nil),
            task("undated-daily", .daily, nil),
        ]
        let groups = TaskGroups(tasks, today: "2026-11-27")
        #expect(groups.overdue.map(\.id) == ["late-daily", "late-weekly"])
        #expect(groups.today.map(\.id) == ["today"])
        #expect(groups.upcoming.map(\.id) == ["friday"])
        #expect(groups.weekly.map(\.id) == ["weekly-dated", "weekly", "undated-daily"])
    }

    @Test func whatAnAgentAddedStaysOutOfTheUsersPlan() {
        let added = UserTask(id: "pr-2", title: "PR 2", scope: .daily, targetDate: "2026-11-20", reporter: .agent)
        let groups = TaskGroups([added, task("today", .daily, "2026-11-27")], today: "2026-11-27")
        #expect(groups.fromAgents.map(\.id) == ["pr-2"])
        #expect(groups.overdue.isEmpty)
        #expect(groups.today.map(\.id) == ["today"])
    }

    @Test func saysWhoAddedATask() {
        #expect(UserTask(id: "a", title: "a", scope: .daily).reporterLabel == nil)
        #expect(UserTask(id: "a", title: "a", scope: .daily, reporter: .yarvis).reporterLabel == "Added by Yarvis")
        #expect(UserTask(id: "a", title: "a", scope: .daily, reporter: .agent, reporterName: "claude-code")
            .reporterLabel == "Added by claude-code")
        #expect(UserTask(id: "a", title: "a", scope: .daily, reporter: .agent).reporterLabel
            == "Added by a coding agent")
        #expect(UserTask(id: "a", title: "a", scope: .daily, owner: .yarvis, reporter: .yarvis).reporterLabel == nil)
    }

    @Test func anAgentsTitleDoesntNameAWorkspace() {
        #expect(UserTask(id: "1a2b3c4d-5e6f", title: "t", scope: .daily, reporter: .agent).workspaceName
            == "Task 1a2b3c4d")
        #expect(UserTask(id: "1a2b3c4d-5e6f", title: "t", scope: .daily).workspaceName == "t")
    }

    @Test func overdueOnlyBeforeToday() {
        #expect(taskIsOverdue("2026-11-26", today: "2026-11-27"))
        #expect(!taskIsOverdue("2026-11-27", today: "2026-11-27"))
        #expect(!taskIsOverdue(nil, today: "2026-11-27"))
    }

    @Test func todayIsTheUsersOwnDay() {
        // 20:00 in Toronto on the 27th is already the 28th in UTC.
        let evening = toronto.date(from: DateComponents(year: 2026, month: 11, day: 27, hour: 20))!
        #expect(taskToday(now: evening, timeZone: toronto.timeZone) == "2026-11-27")
        #expect(taskToday(now: evening, timeZone: .gmt) == "2026-11-28")
    }

    @Test func datesReadRelativeToToday() {
        let en = Locale(identifier: "en_US")
        func label(_ target: String) -> String {
            describeTaskDate(target, today: "2026-11-27", calendar: toronto, locale: en)
        }
        #expect(label("2026-11-27") == "Today")
        #expect(label("2026-11-28") == "Tomorrow")
        #expect(label("2026-11-26") == "Yesterday")
        #expect(label("2026-11-30") == "Monday")
        #expect(label("2026-12-03") == "Thursday")
        // A week out is past the weekday range, so it reads as a date.
        #expect(label("2026-12-04") == "Dec 4")
        #expect(label("2026-11-24") == "3d ago")
        #expect(label("2026-11-20") == "7d ago")
        #expect(label("soon") == "soon")
        #expect(label("2026-11") == "2026-11")
        #expect(label("2026-xx-01") == "2026-xx-01")
    }

    @Test func aClockChangeStillCountsAsOneDay() {
        let en = Locale(identifier: "en_US")
        // Toronto falls back on 2026-11-01, a 25-hour day.
        #expect(describeTaskDate("2026-11-02", today: "2026-11-01", calendar: toronto, locale: en) == "Tomorrow")
        #expect(describeTaskDate("2026-11-01", today: "2026-11-02", calendar: toronto, locale: en) == "Yesterday")
    }
}

@Suite struct TasksAPITests {
    @Test func listsOpenTasks() async throws {
        let (c, id) = client("""
        [{"id":"t1","title":"Ship it","status":"open","scope":"daily","targetDate":"2026-11-27","notes":null,
          "sourceSessionId":null,"createdAt":"2026-11-27T10:00:00Z","completedAt":null},
         {"id":"t2","title":"Plan","status":"open","scope":"weekly","targetDate":null,"notes":"n",
          "sourceSessionId":null,"createdAt":"2026-11-27T10:00:00Z","completedAt":null}]
        """)
        let tasks = try await c.openTasks(owner: .user)
        #expect(tasks == [
            UserTask(id: "t1", title: "Ship it", scope: .daily, targetDate: "2026-11-27"),
            UserTask(id: "t2", title: "Plan", scope: .weekly, notes: "n"),
        ])
        let req = StubProtocol.recorded(id)[0].0
        #expect(req.url?.path == "/api/sidecar/api/tasks")
        #expect(req.url?.query == "status=open&owner=user")
    }

    @Test func readsYarvissOwnTasksWithTheirLatestNotes() async throws {
        let (c, id) = client("""
        [{"id":"t1","title":"Chase CI","status":"open","scope":"weekly","targetDate":null,"notes":null,
          "owner":"yarvis","reporter":"yarvis","reporterName":null,"stage":"blocked","priority":"high",
          "dueAt":null,"completedAt":null,
          "progress":[{"at":"1","text":"a"},{"at":"2","text":"b"},{"at":"3","text":"c"},{"at":"4","text":"d"}]}]
        """)
        let tasks = try await c.openTasks(owner: .yarvis)
        #expect(tasks.first?.owner == .yarvis)
        #expect(tasks.first?.stage == .blocked)
        #expect(tasks.first?.recentProgress.map(\.text) == ["b", "c", "d"])
        #expect(StubProtocol.recorded(id)[0].0.url?.query == "status=open&owner=yarvis")
    }

    @Test func listsDoneTasksAndReopensOne() async throws {
        let (c, id) = client("[]")
        _ = try await c.doneTasks(owner: .user, limit: 30)
        try await c.reopenUserTask(id: "t1")
        let sent = StubProtocol.recorded(id)
        #expect(sent[0].0.url?.query == "status=done&owner=user&limit=30")
        #expect(sent[1].0.httpMethod == "PATCH")
        #expect(sent[1].0.url?.path == "/api/sidecar/api/tasks/t1")
        #expect(bodyJSON(sent[1].1) == .object(["status": .string("open")]))
    }

    @Test func createsADailyTaskWithItsDateAndAWeeklyOneWithout() async throws {
        let answer = """
        {"id":"t","title":"x","status":"open","scope":"daily","targetDate":"2026-11-27","notes":null}
        """
        let (c, id) = client(answer, status: 201)
        try await c.createUserTask(title: "Write tests", scope: .daily, targetDate: "2026-11-27")
        try await c.createUserTask(title: "Plan", scope: .weekly, targetDate: nil)
        let sent = StubProtocol.recorded(id)
        #expect(sent[0].0.httpMethod == "POST")
        #expect(sent[0].0.url?.path == "/api/sidecar/api/tasks")
        #expect(bodyJSON(sent[0].1) == .object([
            "title": .string("Write tests"), "scope": .string("daily"), "targetDate": .string("2026-11-27"),
        ]))
        #expect(bodyJSON(sent[1].1) == .object([
            "title": .string("Plan"), "scope": .string("weekly"), "targetDate": .null,
        ]))
    }

    @Test func completesAndDeletesByEncodedId() async throws {
        let (c, id) = client("""
        {"id":"a/b","title":"x","status":"done","scope":"daily","targetDate":null,"notes":null}
        """)
        let done = try await c.completeUserTask(id: "a/b")
        #expect(done.status == .done)
        try await c.deleteUserTask(id: "a/b")
        let sent = StubProtocol.recorded(id)
        #expect(sent[0].0.httpMethod == "POST")
        #expect(sent[0].0.url?.absoluteString.hasSuffix("/api/sidecar/api/tasks/a%2Fb/complete") == true)
        #expect(sent[1].0.httpMethod == "DELETE")
        #expect(sent[1].0.url?.absoluteString.hasSuffix("/api/sidecar/api/tasks/a%2Fb") == true)
    }

    @Test func aMissingDatabaseSaysSo() async {
        let (c, _) = client(#"{"error":"database not configured"}"#, status: 503)
        await #expect(throws: YarvisError.http(status: 503, error: "database not configured", detail: nil)) {
            try await c.openTasks(owner: .user)
        }
    }
}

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

    @Test func overdueOnlyBeforeToday() {
        #expect(taskIsOverdue("2026-11-26", today: "2026-11-27"))
        #expect(!taskIsOverdue("2026-11-27", today: "2026-11-27"))
        #expect(!taskIsOverdue(nil, today: "2026-11-27"))
    }

    @Test func todayIsTheUTCDay() {
        // 20:00 in Toronto on the 27th is already the 28th in UTC.
        let evening = toronto.date(from: DateComponents(year: 2026, month: 11, day: 27, hour: 20))!
        #expect(taskToday(now: evening) == "2026-11-28")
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
        let tasks = try await c.openUserTasks()
        #expect(tasks == [
            UserTask(id: "t1", title: "Ship it", scope: .daily, targetDate: "2026-11-27"),
            UserTask(id: "t2", title: "Plan", scope: .weekly, notes: "n"),
        ])
        let req = StubProtocol.recorded(id)[0].0
        #expect(req.url?.path == "/api/sidecar/api/tasks")
        #expect(req.url?.query == "status=open")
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
            try await c.openUserTasks()
        }
    }
}

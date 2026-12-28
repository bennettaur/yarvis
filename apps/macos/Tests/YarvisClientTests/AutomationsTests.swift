import Foundation
import Testing
@testable import YarvisClient

private let calendar: Calendar = {
    var c = Calendar(identifier: .gregorian)
    c.timeZone = TimeZone(identifier: "America/New_York")!
    c.locale = Locale(identifier: "en_US")
    return c
}()

/// Monday, December 7, 2026, 10:00 PM.
private let now = calendar.date(from: DateComponents(year: 2026, month: 12, day: 7, hour: 22))!

/// `hours` from now.
private func at(_ hours: Double) -> String { (now + hours * 3600).formatted(.iso8601) }

private func job(_ name: String, enabled: Bool = true, next: String? = at(3), cronValid: Bool = true,
                 target: AgentJobTarget = .yarvis(specialist: nil)) -> ScheduledJobStatus {
    let saved = ScheduledJob(id: name, name: name, cron: "0 9 * * *", prompt: "p", enabled: enabled, target: target,
                             createdAt: at(-9), updatedAt: at(-9))
    return ScheduledJobStatus(job: saved, nextRunAt: next, cronValid: cronValid, lastRun: nil, running: false)
}

private func watch(_ id: String = "w1", title: String = "Release is out", wake: String? = nil, expires: String? = nil,
                   paused: String? = nil, finding: String? = nil,
                   kind: String = "watch") -> WorkStream {
    WorkStream(id: id, kind: kind, title: title, status: "active", priority: "medium", waitingOn: finding, wakeAt: wake,
               pausedAt: paused, expiresAt: expires, updatedAt: at(-9), links: [])
}

private func task(_ title: String = "Check CI", due: String = at(1), wakesPass: Bool = false) -> ScheduledTask {
    ScheduledTask(id: "t1", sessionId: "s", title: title, prompt: "p", dueAt: due, createdAt: at(-9), wakesPass: wakesPass)
}

private func headsDown(next: String? = at(2), paused: String? = nil, stop: String? = nil, today: Int = 0,
                       limit: Int? = nil, lastFinished: String? = nil) -> HeadsDownState {
    HeadsDownState(run: HeadsDownRun(id: "r", startedAt: at(-9), pausedAt: paused, stopAt: stop),
                   lastPass: lastFinished.map { HeadsDownPass(id: "p", runId: "r", startedAt: $0, finishedAt: $0) },
                   nextPassAt: next, passesToday: today, maxPassesPerDay: limit)
}

private let off = HeadsDownState(run: nil)

private func build(jobs: [ScheduledJobStatus] = [], routines: [HeadsDownRoutine] = [], perPass: Int = 2,
                   streams: [WorkStream] = [], tasks: [ScheduledTask] = [], names: [String: String] = [:],
                   state: HeadsDownState? = headsDown()) -> [Automation] {
    buildAutomations(AutomationLists(jobs: jobs, routines: routines, maxRoutinesPerPass: perPass, streams: streams,
                                     tasks: tasks, workspaceNames: names, headsDown: state),
                     now: now, calendar: calendar) { _ in "an hour ago" }
}

/// Times are written with a narrow space before AM and PM.
private func plain(_ text: String?) -> String? { text?.replacingOccurrences(of: "\u{202F}", with: " ") }

@Suite struct AutomationsTests {
    private func next(_ r: HeadsDownRoutine) -> String? { plain(build(routines: [r]).first?.next) }
    private func next(_ w: WorkStream, _ state: HeadsDownState?) -> String? { plain(build(streams: [w], state: state).first?.next) }

    @Test func putsEverythingInOneListSoonestFirst() {
        let rows = build(jobs: [job("sweep"), job("broken", next: nil, cronValid: false)],
                         routines: [.init(name: "inbox", nextPass: true, dueAt: at(-1))],
                         streams: [watch(wake: at(5)), watch("s1", title: "A ticket", kind: "work")], tasks: [task()])
        #expect(rows.map { "\($0.label): \($0.title)" } == [
            "Chat task: Check CI", "Routine: inbox", "Job, Yarvis: sweep", "Watch: Release is out", "Job, Yarvis: broken",
        ])
        #expect(rows.last?.next == "schedule not understood")
    }

    @Test func whatHeadsDownDoesRunsAtAPass() {
        #expect(next(.init(name: "a", nextPass: true, dueAt: at(-1))) == "tomorrow 12:00 AM")
        #expect(next(watch(), headsDown()) == "tomorrow 12:00 AM")
        #expect(next(watch(wake: at(4)), headsDown()) == "after tomorrow 2:00 AM")
        #expect(plain(build(tasks: [task(wakesPass: true)], state: headsDown(next: at(1))).first?.next) == "11:00 PM")
        // A chat task has its own runner, so heads down being off doesn't matter.
        #expect(plain(build(tasks: [task()], state: off).first?.next) == "11:00 PM")
        #expect(next(watch(wake: at(1)), nil) == "due 11:00 PM")
    }

    @Test func givesNoTimeWhenNoPassCanRunAndSaysWhy() {
        let waiting = build(streams: [watch()], state: off)
        #expect(waiting.first?.nextAt == nil && waiting.first?.next == "when heads down is on")
        #expect(next(watch(), headsDown(paused: at(-1))) == "when heads down resumes")
        #expect(next(watch(), headsDown(stop: at(1))) == "not before heads down stops")
        #expect(next(watch(), headsDown(next: nil, stop: at(1), lastFinished: at(-1))) == "not before heads down stops")
        #expect(build(routines: [.init(name: "a", dueAt: at(-1))], perPass: 0).first?.next == "never: routines per pass is 0")
    }

    @Test func aPassThatIsLateComesAfterNow() {
        for state in [headsDown(next: at(-1)), headsDown(next: nil)] {
            let row = build(streams: [watch(wake: at(-2))], state: state).first
            #expect(row?.nextAt == now && plain(row?.next) == "after 10:00 PM")
        }
    }

    @Test func rowsWithTheSameTimeSortByTitle() {
        #expect(build(jobs: [job("b"), job("a")]).map(\.title) == ["a", "b"])
    }

    @Test func waitsForMidnightOnceTheDaysPassesAreUsedUp() {
        #expect(next(watch(), headsDown(next: at(0.5), today: 3, limit: 3)) == "after tomorrow 12:00 AM")
    }

    @Test func saysWhatElseHoldsARoutineBack() {
        #expect(next(.init(name: "a", dueAt: at(-1), heldBy: "working-hours")) == "in working hours")
        #expect(next(.init(name: "a", dueAt: at(-1), heldBy: "night-shift")) == "after night shift")
        // Held now, but not due until later, when the hours may differ.
        #expect(next(.init(name: "a", dueAt: at(16), heldBy: "working-hours")) == "after tomorrow 2:00 PM")
        #expect(next(.init(name: "a", queued: true, dueAt: at(-1))) == "after tomorrow 12:00 AM, waiting for a later pass")
        #expect(next(.init(name: "a", workingHoursOnly: true, nightShift: "skip", dueAt: at(4)))
            == "after tomorrow 2:00 AM, in working hours, not in night shift")
        #expect(next(.init(name: "a")) == "done")
        #expect(build(routines: [.init(name: "a", dueAt: at(4), heldBy: "retry")]).first?.result
            == .init(text: "didn't finish", tone: .error))
    }

    @Test func aPassTakesOnlyTheWatchesItHasRoomForLongestWaitingFirst() {
        var streams = (1...6).map { watch("w\($0)", title: "watch \($0)", wake: at(-Double($0))) }
        // Neither takes a slot: one is paused, the other over before the pass.
        streams.append(watch("p", title: "paused", paused: at(-1)))
        streams.append(watch("e", title: "expired", expires: at(1)))
        let next = Dictionary(uniqueKeysWithValues: build(streams: streams).map { ($0.title, plain($0.next)) })
        #expect(next["watch 1"] == "after tomorrow 12:00 AM, waiting for a later pass")
        for n in 2...6 { #expect(next["watch \(n)"] == "tomorrow 12:00 AM") }
        #expect(next["expired"] == "ends before its next check")
    }

    @Test func anOffRowHasNoTimeAndSaysWhoTurnedItOff() {
        func reason(_ source: String, switchedTo: Bool? = nil) -> String? {
            build(routines: [.init(name: "a", enabled: false, enabledByDefault: false, switchedTo: switchedTo, source: source,
                                   dueAt: at(-1))]).first?.next
        }
        #expect(reason("user", switchedTo: false) == "you turned it off")
        #expect(reason("user") == "off in your file")
        #expect(reason("builtin") == "ships turned off")
        let rows = build(jobs: [job("a", enabled: false)], streams: [watch(paused: at(-1))])
        #expect(rows.allSatisfy { !$0.on && $0.nextAt == nil && $0.next.isEmpty })
    }

    @Test func onlyARoutineThatShipsOffIsNoted() {
        func ships(_ r: HeadsDownRoutine) -> Bool? { build(routines: [r]).first?.shipsOff }
        #expect(ships(.init(name: "a", enabled: false, enabledByDefault: false)) == true)
        #expect(ships(.init(name: "a", enabled: false, enabledByDefault: false, switchedTo: false)) == false)
        #expect(ships(.init(name: "a", enabled: false, enabledByDefault: false, source: "user")) == false)
        #expect(ships(.init(name: "a", enabledByDefault: false, switchedTo: true)) == false)
    }

    @Test func aJobSaysHowItLastWent() {
        func result(_ status: String, running: Bool = false) -> Automation.Result? {
            var s = job("a")
            s.running = running
            s.lastRun = ScheduledJobRun(id: "r", jobId: "a", trigger: "schedule", status: status, startedAt: at(-1), finishedAt: at(-1))
            return build(jobs: [s]).first?.result
        }
        #expect(result("ok") == .init(text: "ok an hour ago", tone: .ok))
        #expect(result("error") == .init(text: "failed an hour ago", tone: .error))
        #expect(result("ok", running: true) == .init(text: "running", tone: .running))
        // The run ended since the list was read.
        #expect(result("running") == nil)
        #expect(build(jobs: [job("a", target: .blank(.claudeCode))]).first?.label == "Job, Claude Code")
    }

    @Test func textAModelWroteShowsItsHiddenCharactersAndNamesWorkspaces() {
        let id = "11111111-1111-1111-1111-111111111111"
        #expect(build(streams: [watch(finding: "Still building \(id)")], names: [id: "Billing"]).first?.result?.text
            == "Still building Billing")
        #expect(build(tasks: [task("Check\u{202E}CI")]).first?.title == "Check⟦U+202E⟧CI")
    }

    @Test func eachKindIsRemovedInItsOwnWay() {
        let rows = build(jobs: [job("j")], routines: [.init(name: "mine", source: "user", path: "/r/mine.md"), .init(name: "shipped")],
                         streams: [watch()], tasks: [task()])
        let removal = Dictionary(uniqueKeysWithValues: rows.map { ($0.id, $0.removal) })
        #expect(removal["job:j"]??.label == "Delete" && removal["watch:w1"]??.label == "Drop" && removal["task:t1"]??.label == "Cancel")
        #expect(removal["routine:mine"]??.message.hasPrefix("This deletes /r/mine.md.") == true)
        #expect(removal["routine:shipped"] == .some(nil))
        #expect(rows.filter(\.needsPass).count == 3)
    }

    @Test func searchReadsTheNameKindAndDescription() {
        let row = build(routines: [.init(name: "inbox", description: "Sorts the morning mail")])[0]
        #expect(row.matches("") && row.matches("morning INBOX") && row.matches("routine"))
        #expect(!row.matches("release"))
    }

    @Test func namesTheDayOnlyWhenItIsntToday() {
        func when(_ hours: Double) -> String? { plain(formatWhen(now + hours * 3600, now: now, calendar: calendar)) }
        #expect(when(1) == "11:00 PM")
        #expect(when(3) == "tomorrow 1:00 AM")
        #expect(when(50) == "Thu, Dec 10, 12:00 AM")
    }

    @Test func theOverviewSaysWhatElseIsOn() {
        let routines = HeadsDownRoutines(routines: [.init(name: "a", nextPass: true), .init(name: "b", enabled: false), .init(name: "c")])
        #expect(alsoRunsLine(routines, streams: [watch(), watch("w2", paused: at(-1)), watch("s", kind: "work")])
            == "Also on: 2 routines and 1 watch. Next pass runs a.")
        #expect(alsoRunsLine(.init(routines: []), streams: []) == "Also on: 0 routines and 0 watches.")
    }

    @Test func builtInJobsSayWhenTheyRun() throws {
        func status(_ schedule: String, _ rest: String = #""due":false"#) throws -> JobStatus {
            try JSONDecoder().decode(JobStatus.self, from: json(
                #"{"name":"a","description":"","schedule":\#(schedule),"running":false,\#(rest)}"#))
        }
        func line(_ job: JobStatus) -> String? { plain(job.scheduleLine(now: now, calendar: calendar)) }
        let hours = #"{"kind":"interval","everyMs":7200000}"#
        #expect(line(try status(hours)) == "every 2h")
        #expect(line(try status(hours, #""due":true"#)) == "every 2h, due now")
        #expect(line(try status(#"{"kind":"daily","hour":3}"#, #""due":false,"nextRunAt":"\#(at(5))""#))
            == "daily around 03:00, next tomorrow 3:00 AM")
        #expect(line(try status(#"{"kind":"interval","everyMs":60000}"#, #""due":true"#)) == "every minute")
        #expect(try status(hours).lastRunLine { _ in "" } == "never run")
        #expect(try status(hours, #""due":false,"lastStatus":"error","lastFinishedAt":"\#(at(-1))""#)
            .lastRunLine { _ in "an hour ago" } == "error an hour ago")
    }
}

@MainActor @Suite struct AutomationRefreshTests {
    @Test func readsAgainWhenATimePassesAndOnceMoreAfterTheServersTick() {
        let refresh = DueRefresh()
        let due = now + 100
        #expect(refresh.next([due, now - 500], now: now) == due)
        refresh.fired(due)
        // The list no longer shows the time that passed.
        #expect(refresh.next([], now: due) == due + 60)
        refresh.fired(due + 60)
        #expect(refresh.next([], now: due + 60) == nil)
    }

    @Test func aFailedReadKeepsTheListAndSaysWhy() async {
        let answers = Answers([.success(1), .failure(YarvisError.http(status: 500, error: "nope", detail: nil)), .success(2)])
        let list = LoadedList { try await answers.next() }
        #expect(await list.refresh())
        #expect(list.value == 1 && list.error == nil && !list.loading)
        #expect(await !list.refresh())
        #expect(list.value == 1 && list.error == "nope")
        #expect(await list.refresh())
        #expect(list.value == 2 && list.error == nil)
    }

    @Test func aWritesAnswerBeatsAReadStillGoing() async {
        let (started, begin) = AsyncStream<Void>.makeStream()
        let (gate, open) = AsyncStream<Void>.makeStream()
        let list = LoadedList<Int> {
            begin.finish()
            for await _ in gate {}
            return 1
        }
        let read = Task { await list.refresh() }
        for await _ in started {}
        list.show(5)
        open.finish()
        #expect(await !read.value)
        #expect(list.value == 5 && !list.loading)
    }

    private actor Answers {
        private var left: [Result<Int, Error>]
        init(_ answers: [Result<Int, Error>]) { left = answers }
        func next() throws -> Int { try left.removeFirst().get() }
    }
}

@Suite struct AutomationRequestTests {
    @Test func eachChangeHitsItsRoute() async throws {
        let (session, id) = StubProtocol.session { req, _ in
            (200, json(req.httpMethod == "GET"
                ? #"{"tasks":[{"id":"t","sessionId":"s","title":"T","prompt":"P","dueAt":"d","createdAt":"c","wakesPass":true}]}"# : "{}"))
        }
        let c = YarvisClient(baseURL: base, token: "tok", session: session)
        #expect(try await c.scheduledTasks().first?.wakesPass == true)
        try await c.cancelScheduledTask(id: "a/b")
        try await c.setScheduledJobEnabled(id: "j", false)
        try await c.createWatch(title: "Out", condition: "It shipped")
        let sent = StubProtocol.recorded(id)
        #expect(sent.map { "\($0.0.httpMethod ?? "") \($0.0.url?.path(percentEncoded: true) ?? "")" } == [
            "GET /api/sidecar/api/scheduled-tasks", "DELETE /api/sidecar/api/scheduled-tasks/a%2Fb",
            "PUT /api/sidecar/api/jobs/agent-jobs/j/enabled", "POST /api/sidecar/api/work-streams/quick-task",
        ])
        #expect(bodyJSON(sent[2].1) == .object(["enabled": .bool(false)]))
        #expect(bodyJSON(sent[3].1) == .object(["kind": .string("watch"), "title": .string("Out"), "focus": .string("It shipped"),
                                                "priority": .string("medium"), "links": .array([])]))
    }
}

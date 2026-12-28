import Foundation
import Testing
@testable import YarvisClient

private func item(id: String = "i", source: String = "system", sessionKey: String?, kind: String = "permission",
                  payload: String? = nil) throws -> AttentionItem {
    AttentionItem(id: id, seq: 1, source: source, sessionKey: sessionKey, workspaceId: nil, kind: kind,
                  title: "t", body: nil, status: "pending", navTarget: nil,
                  payload: try payload.map { try JSONDecoder().decode(JSONValue.self, from: json($0)) },
                  createdAt: "", updatedAt: "")
}

private var utc: Calendar {
    var c = Calendar(identifier: .gregorian)
    c.timeZone = TimeZone(identifier: "UTC")!
    return c
}

@Suite struct HeadsDownDecodingTests {
    @Test func stateAndPassesDecode() throws {
        let state = try JSONDecoder().decode(HeadsDownState.self, from: json(#"""
        {"run":{"id":"r","focus":null,"status":"active","startedAt":"2026-11-24T09:00:00.000Z","stoppedAt":null,
                "pausedAt":null,"stopAt":"2026-11-24T17:00:00.000Z"},
         "lastPass":null,"nextPassAt":"2026-11-24T10:00:00.000Z","openQuestionCount":2}
        """#))
        #expect(state.run?.stopAt == "2026-11-24T17:00:00.000Z")
        #expect(state.openQuestionCount == 2)
        // A server from before the daily limit leaves both out.
        #expect(state.passesToday == 0 && state.maxPassesPerDay == nil)
        let limited = try JSONDecoder().decode(HeadsDownState.self, from: json(
            #"{"run":null,"openQuestionCount":0,"passesToday":7,"maxPassesPerDay":40}"#))
        #expect(limited.passesToday == 7 && limited.maxPassesPerDay == 40)

        let passes = try JSONDecoder().decode([HeadsDownPass].self, from: json(#"""
        [{"id":"p","runId":"r","chatSessionId":null,"startedAt":"x","finishedAt":"y","notes":"did it",
          "sleepMinutes":12,"sleepReason":null,"error":null,"callCount":3,
          "failedCalls":[{"name":"run","server":"gh","error":"boom"},{"name":"wait","server":null,"error":null,"noResult":true}]}]
        """#))
        #expect(passes.first?.failedCalls?.count == 2)
        #expect(passes.first?.sleepMinutes == 12)
    }

    @Test func theConversationDecodesAndLeavesOutTheLivePassesSavedReply() throws {
        let c = try JSONDecoder().decode(HeadsDownConversation.self, from: json(#"""
        {"run":{"id":"r","focus":null,"status":"active","startedAt":"x","stoppedAt":null,"pausedAt":null,"stopAt":null},
         "truncated":false,"entries":[
          {"type":"user-message","message":{"id":"m","body":"Did PR 12 merge?","createdAt":"x","seenAt":null}},
          {"type":"yarvis-message","message":{"id":"a","passId":"p","content":"Yes.","createdAt":"x","callCount":2,"failedCallCount":1,"noResultCallCount":0}},
          {"type":"question","question":{"id":"q","kind":"question","streamId":null,"question":"Which repo?",
            "situation":null,"options":[],"action":null,"toolArgs":null,"status":"answered","choice":"api",
            "answer":"the new one","answeredBy":"user","createdAt":"x","answeredAt":"y"}},
          {"type":"pass-end","pass":{"id":"p","runId":"r","startedAt":"x","finishedAt":"y"}},
          {"type":"user-message","message":{"id":"n","body":"Ask Sam","createdAt":"x","seenAt":null,"streamId":"s","streamTitle":"Ship billing"}},
          {"type":"something-new"}]}
        """#))
        #expect(c.entries.prefix(5).map(\.id) == ["m", "a", "q", "p", "n"])
        #expect(Set(c.entries.map(\.id)).count == 6)
        #expect(c.entries(besideLivePass: "p").count == 5)
        #expect(c.entries(besideLivePass: "other") == c.entries)
        guard case .yarvisMessage(let message) = c.entries[1], case .question(let question) = c.entries[2] else {
            Issue.record("got \(c.entries)")
            return
        }
        #expect(describeCalls(message) == "2 tool calls · 1 failed")
        #expect(describeQuestionAnswer(question) == "You answered: api (the new one)")
        let authors = c.entries.compactMap { entry in
            if case .userMessage(let message) = entry { messageAuthor(message) } else { nil }
        }
        #expect(authors == ["You", "You on Ship billing"])
        var unsettled = question
        unsettled.status = "open"
        #expect(describeQuestionAnswer(unsettled) == "Waiting for your answer under Needs you")
        unsettled.status = "dismissed"
        #expect(describeQuestionAnswer(unsettled) == "Dismissed")
        #expect(headsDownReplyHint(c).hasPrefix("The next pass reads this."))
        let off = HeadsDownConversation(run: nil, entries: [], truncated: false)
        #expect(headsDownReplyHint(off).hasPrefix("Heads-down mode is off"))
    }

    @Test func aQuestionWithNullArgsHasNone() throws {
        let q = try JSONDecoder().decode(HeadsDownQuestion.self, from: json(#"""
        {"id":"q","kind":"approval","streamId":null,"question":"Run it?","situation":null,"options":[],
         "action":"mcp:gh:merge","toolArgs":null,"toolHash":"v1","status":"open","choice":null,"answer":null,"answeredBy":null,
         "createdAt":"x","answeredAt":null}
        """#))
        #expect(q.toolArgs == nil)
        #expect(q.toolHash == "v1")
        #expect(q.mcpTool == "mcp:gh:merge")
        #expect(HeadsDownQuestion(id: "b", kind: "approval", question: "", action: "github_merge", createdAt: "").mcpTool == nil)
        #expect(HeadsDownQuestion(id: "c", question: "", action: "mcp:x:y", createdAt: "").mcpTool == nil)
    }

    @Test func streamLinksDecodeByKind() throws {
        let streams = try JSONDecoder().decode([WorkStream].self, from: json(#"""
        [{"id":"s","title":"Ship","summary":null,"status":"active","priority":"high","nextAction":null,
          "waitingOn":null,"wakeAt":null,"pausedAt":null,"updatedAt":"x","links":[
           {"id":"1","kind":"ticket","ref":{"kind":"ticket","provider":"jira","key":"AB-1","url":"https://j/AB-1"},
            "title":null,"state":"In progress","observedAt":null},
           {"id":"2","kind":"workspace","ref":{"kind":"workspace","workspaceId":"W"},"title":null,"state":null,"observedAt":null},
           {"id":"3","kind":"pr","ref":{"kind":"pr","provider":"github","url":"https://gh/pr/1"},"title":"Fix","state":null,"observedAt":null},
           {"id":"4","kind":"slack","ref":{"kind":"slack"},"title":null,"state":null,"observedAt":null}]}]
        """#))
        let refs = streams[0].links.map(\.ref)
        #expect(refs == [.ticket(key: "AB-1", url: "https://j/AB-1"), .workspace(id: "W"),
                         .pr(url: "https://gh/pr/1"), .other(kind: "slack")])
    }

    @Test func streamCommentsDecodeAndSayWhetherTheyWereRead() throws {
        let streams = try JSONDecoder().decode([WorkStream].self, from: json(#"""
        [{"id":"s","title":"t","status":"active","priority":"high","updatedAt":"x","links":[],
          "comments":[{"id":"a","body":"Ask Sam","createdAt":"x","seenAt":null,"streamId":"s"},
                      {"id":"b","body":"Not Alex","createdAt":"x","seenAt":"y","streamId":"s"}]},
         {"id":"old","title":"t","status":"active","priority":"high","updatedAt":"x","links":[]}]
        """#))
        let comments = try #require(streams[0].comments)
        #expect(comments.map { commentReadState($0, streamPaused: false) } == ["not read yet", "read"])
        #expect(comments.map { commentReadState($0, streamPaused: true) } == ["waits until you resume this", "read"])
        #expect(streams[1].comments == nil)
    }

    @Test func streamEventsDecodeTheirInnerPassEvent() throws {
        let e = try HeadsDownStreamEvent.decode(json(
            #"{"type":"pass-event","passId":"p","event":{"type":"tool_call","id":"t","name":"read","args":{"a":1}}}"#))
        guard case .passEvent("p", .toolCall(let call)) = e else {
            Issue.record("got \(e)")
            return
        }
        #expect(call.name == "read" && call.status == "pending")
        #expect(try HeadsDownStreamEvent.decode(json(#"{"type":"changed"}"#)) == .changed)
        #expect(try HeadsDownStreamEvent.decode(json(#"{"type":"nope"}"#)) == .unknown)
    }

    @Test func theConfigBodySendsNullsRatherThanLeavingThemOut() {
        let config = HeadsDownConfig(workingHours: nil, provider: nil, model: nil, guidance: nil)
        let body = config.body(saved: config)
        #expect(body["workingHours"] == .null)
        #expect(body["provider"] == .null)
        // The routine switches are the server's to keep; the form never sends them.
        #expect(body["routines"] == nil)
        #expect(body["guidance"] == .null)
        #expect(body["maxRoutinesPerPass"] == .number(2))
        // Null clears night shift and the pass limit; left out would keep them.
        #expect(body["nightShift"] == .null)
        #expect(body["maxPassesPerDay"] == .null)
    }

    @Test func theNewerSettingsRoundTrip() throws {
        let saved = try JSONDecoder().decode(HeadsDownConfig.self, from: json(#"""
        {"minSleepMinutes":5,"maxSleepMinutes":120,"idleSleepMinutes":60,"workingHours":null,
         "userAwayAfterMinutes":120,"passTimeoutMinutes":20,"provider":null,"model":null,"guidance":null,
         "maxRoutinesPerPass":2,"shipMonitorWindowMinutes":0,"shipCheckEveryMinutes":30,"alwaysOn":true,
         "nightShift":{"start":"22:30","end":"06:00"},"nightShiftMinSleepMinutes":90,"maxPassesPerDay":40,
         "routines":{"x":false}}
        """#))
        #expect(saved.alwaysOn && saved.nightShift == NightShift(start: "22:30", end: "06:00"))
        #expect(saved.maxPassesPerDay == 40 && saved.shipMonitorWindowMinutes == 0)
        let body = saved.body(saved: saved)
        #expect(body["nightShift"] == .object(["start": .string("22:30"), "end": .string("06:00")]))
        #expect(body["nightShiftMinSleepMinutes"] == .number(90))
        #expect(body["maxPassesPerDay"] == .number(40))
        #expect(body["shipMonitorWindowMinutes"] == .number(0))
        #expect(body["shipCheckEveryMinutes"] == .number(30))
    }

    @Test func aServerFromBeforeTheNewerSettingsStillDecodes() throws {
        let config = try JSONDecoder().decode(HeadsDownConfig.self, from: json(#"""
        {"minSleepMinutes":5,"maxSleepMinutes":120,"idleSleepMinutes":60,"workingHours":null,
         "userAwayAfterMinutes":120,"passTimeoutMinutes":20,"maxRoutinesPerPass":2}
        """#))
        #expect(config == HeadsDownConfig(workingHours: nil))
    }

    @Test func alwaysOnIsSentOnlyWhenTheFormChangedIt() {
        // Stop turned always-on off on the server while the form still held it on:
        // saving another setting must not turn it back on.
        let opened = HeadsDownConfig(alwaysOn: true)
        var draft = opened
        draft.minSleepMinutes = 10
        #expect(draft.body(saved: opened)["alwaysOn"] == nil)
        draft.alwaysOn = false
        #expect(draft.body(saved: opened)["alwaysOn"] == .bool(false))
        #expect(HeadsDownConfig(alwaysOn: true).body(saved: HeadsDownConfig())["alwaysOn"] == .bool(true))
    }

    @Test func reviewStreamDecodesAndLabelsItsSlots() throws {
        let stream = try JSONDecoder().decode(ReviewStream.self, from: json(#"""
        {"maxReady":2,"slots":[{"pr":"o/r#1","state":"needs-go-ahead","risk":"high"},
                               {"pr":"o/r#2","state":"queued","risk":null},
                               {"pr":"o/r#3","state":"ready","risk":"low"}],
         "backlog":[{"pr":"o/r#4","backloggedAt":"2026-11-24T09:00:00Z"},{"pr":"o/r#5","backloggedAt":null}]}
        """#))
        #expect(stream.summary == "3 of 2 prepared (a stack started past the limit) · 2 in the backlog")
        #expect(stream.slots.map(\.stateLabel) == ["needs your go-ahead", "waiting for a check slot", "ready for review"])
        #expect(stream.slots.map(\.riskLabel) == ["High risk", nil, "Low risk"])
        #expect(!stream.isEmpty && ReviewStream(maxReady: 2).isEmpty)
        #expect(ReviewStream(maxReady: 2).summary == "0 of 2 prepared · 0 in the backlog")
    }
}

@Suite struct LivePassTests {
    @Test func reasoningJoinsUntilSomethingElseHappens() {
        var live = LivePass(passId: "p")
        live.apply(.reasoning("a"))
        live.apply(.reasoning("b"))
        #expect(live.thought == "ab" && live.isThinking)
        live.apply(.delta("hi"))
        #expect(!live.isThinking && live.text == "hi")
        live.apply(.reasoning("c"))
        #expect(live.thought == "c")
    }

    @Test func workAfterAnErrorClearsIt() {
        var live = LivePass(passId: "p")
        live.apply(.error(message: "rate limited", detail: nil))
        live.retrying = true
        #expect(live.error == "rate limited")
        live.apply(.toolCall(ToolActivity(id: "t", name: "x", status: "pending")))
        #expect(live.error == nil && !live.retrying)
        live.apply(.toolResult(id: "t", status: "ok", result: "done", durationMs: 5))
        #expect(live.activity.first?.status == "ok" && live.activity.first?.result == "done")
    }

    @Test func theStreamFollowsOnlyThePassItStarted() {
        var live = HeadsDownLive()
        let started = live.apply(.passStarted(passId: "p"))
        #expect(!started)
        _ = live.apply(.passEvent(passId: "other", event: .delta("x")))
        _ = live.apply(.passEvent(passId: "p", event: .delta("y")))
        _ = live.apply(.passRetrying(passId: "p"))
        #expect(live.pass?.text == "y" && live.pass?.retrying == true)
        let finished = live.apply(.passFinished(passId: "p"))
        #expect(finished && live.pass == nil)
        let changed = live.apply(.changed)
        let ping = live.apply(.ping)
        #expect(changed && !ping)
    }

    @Test func aReconnectKeepsAPassStillRunningAndDropsOneThatFinished() {
        let run = HeadsDownRun(id: "r", startedAt: "x")
        var live = HeadsDownLive()
        _ = live.apply(.passStarted(passId: "p"))
        _ = live.apply(.passEvent(passId: "p", event: .delta("so far")))
        let running = HeadsDownPass(id: "p", runId: "r", startedAt: "x")
        live.reconcile(state: .init(run: run), passes: [running])
        #expect(live.pass?.text == "so far")
        // A failed read says nothing either way.
        live.reconcile(state: nil, passes: nil)
        #expect(live.pass != nil)
        // Nor does a list that doesn't have it.
        live.reconcile(state: .init(run: run), passes: [])
        #expect(live.pass != nil)
        var finished = running
        finished.finishedAt = "y"
        live.reconcile(state: .init(run: run), passes: [finished])
        #expect(live.pass == nil)

        _ = live.apply(.passStarted(passId: "q"))
        live.reconcile(state: .init(run: nil), passes: [])
        #expect(live.pass == nil)
    }
}

@Suite struct HeadsDownRunTests {
    private let run = HeadsDownRun(id: "r", startedAt: "2026-11-24T09:00:00Z")

    @Test func theNextPassLine() {
        let next = "2026-11-24T10:00:00.000Z"
        #expect(NextPass(state: .init(run: run, nextPassAt: next), run: run, working: false)
            == .sleepingUntil(parseISODate(next)!))
        #expect(NextPass(state: .init(run: run, nextPassAt: next), run: run, working: true) == .working)
        #expect(NextPass(state: .init(run: run, nextPassAt: next, passesToday: 3, maxPassesPerDay: 3), run: run,
                         working: false) == .limitReached)
        var paused = run
        paused.pausedAt = "x"
        #expect(NextPass(state: .init(run: paused), run: paused, working: true) == .paused)
        var stopping = run
        stopping.stopAt = "y"
        let last = HeadsDownPass(id: "p", runId: "r", startedAt: "x")
        #expect(NextPass(state: .init(run: stopping, lastPass: last), run: stopping, working: false) == .noneBeforeStop)
        #expect(NextPass(state: .init(run: run), run: run, working: false) == .starting)
    }

    @Test func theDailyLimitShowsInTheHeader() {
        let next = "2026-11-24T10:00:00.000Z"
        let capped = HeadsDownState(run: run, nextPassAt: next, passesToday: 40, maxPassesPerDay: 40)
        #expect(NextPass(state: capped, run: run, working: false) == .limitReached)
        #expect(NextPass(state: capped, run: run, working: false).text { _ in "" }
            == "Reached today's pass limit. It starts again after midnight.")
        // A pass already running finishes; one under the limit sleeps as usual.
        #expect(NextPass(state: capped, run: run, working: true) == .working)
        var paused = run
        paused.pausedAt = "x"
        #expect(NextPass(state: capped, run: paused, working: false) == .paused)
        let under = HeadsDownState(run: run, nextPassAt: next, passesToday: 39, maxPassesPerDay: 40)
        #expect(NextPass(state: under, run: run, working: false) == .sleepingUntil(parseISODate(next)!))
        #expect(capped.passesTodayLine == "Passes today: 40 of 40")
        #expect(HeadsDownState(run: run, passesToday: 3).passesTodayLine == "Passes today: 3")
        #expect(!HeadsDownState(run: run, passesToday: 3).dailyLimitReached)
    }

    @Test func theMarkWorksUntilANextPassIsScheduled() {
        #expect(HeadsDownAgentState(state: .init(run: nil), working: false) == .off)
        #expect(HeadsDownAgentState(state: .init(run: run), working: false) == .working)
        #expect(HeadsDownAgentState(state: .init(run: run, nextPassAt: "x"), working: false) == .sleeping)
        var paused = run
        paused.pausedAt = "x"
        #expect(HeadsDownAgentState(state: .init(run: paused), working: true) == .sleeping)
    }

    @Test func wakingIsOfferedOnlyWhenAPassCouldStart() {
        #expect(canWakeHeadsDown(state: .init(run: run), working: false))
        #expect(!canWakeHeadsDown(state: .init(run: run), working: true))
        #expect(!canWakeHeadsDown(state: .init(run: nil), working: false))
        var paused = run
        paused.pausedAt = "x"
        #expect(!canWakeHeadsDown(state: .init(run: paused), working: false))
        #expect(!canWakeHeadsDown(state: .init(run: run, passesToday: 3, maxPassesPerDay: 3), working: false))
        #expect(canWakeHeadsDown(state: .init(run: run, passesToday: 2, maxPassesPerDay: 3), working: false))
    }

    @Test func aStopTimeIsTodayOrTomorrow() {
        let now = parseISODate("2026-11-24T12:30:00Z")!
        #expect(nextOccurrence("19:00", now: now, calendar: utc) == "2026-11-24T19:00:00Z")
        #expect(nextOccurrence("12:30", now: now, calendar: utc) == "2026-11-25T12:30:00Z")
        #expect(nextOccurrence("9:5", now: now, calendar: utc) == "2026-11-25T09:05:00Z")
        #expect(nextOccurrence("25:00", now: now, calendar: utc) == nil)
        #expect(nextOccurrence("12:60", now: now, calendar: utc) == nil)
        #expect(nextOccurrence("12", now: now, calendar: utc) == nil)
        #expect(hhmm(now, calendar: utc) == "12:30")
    }
}

@Suite struct HeadsDownTextTests {
    @Test func sleepAndCalls() {
        #expect(describeSleep(HeadsDownPass(id: "p", runId: "r", startedAt: "", sleepMinutes: 12, sleepReason: "idle"))
            == "Then slept 12 min (idle)")
        #expect(describeSleep(HeadsDownPass(id: "p", runId: "r", startedAt: "", sleepMinutes: 5, sleepReason: "stopped by you"))
            == "Stopped by you")
        #expect(describeSleep(HeadsDownPass(id: "p", runId: "r", startedAt: "")) == nil)
        let calls = [HeadsDownFailedCall(name: "a", server: "gh", error: "boom"),
                     HeadsDownFailedCall(name: "b", server: nil, error: nil, noResult: true)]
        #expect(describeCalls(HeadsDownPass(id: "p", runId: "r", startedAt: "", callCount: 1)) == "1 tool call")
        #expect(describeCalls(HeadsDownPass(id: "p", runId: "r", startedAt: "", callCount: 4, failedCalls: calls))
            == "4 tool calls · 1 failed · 1 with no result")
        #expect(describeFailedCall(calls[0]) == "gh/a: boom")
        #expect(describeFailedCall(calls[1]) == "b: no result")
    }

    @Test func linkLabelsNameWhatTheyPointAt() {
        let date: (Date) -> String = { _ in "D" }
        let ws = WorkStreamLink(id: "1", ref: .workspace(id: "ABC"))
        #expect(workStreamLinkLabel(ws, workspaceNames: ["abc": "Billing"], date: date) == "workspace: Billing")
        #expect(workStreamLinkLabel(ws, workspaceNames: [:], date: date) == "workspace")
        let ticket = WorkStreamLink(id: "2", ref: .ticket(key: "AB-1", url: nil), state: "open")
        #expect(workStreamLinkLabel(ticket, workspaceNames: [:], date: date) == "ticket: AB-1 · open")
        let review = WorkStreamLink(id: "3", ref: .reviewRequest(conversation: "#eng", sentAt: "2026-11-24T09:00:00Z"))
        #expect(workStreamLinkLabel(review, workspaceNames: [:], date: date) == "review request, sent D: #eng")
        #expect(workStreamLinkTarget(ws) == .workspace("ABC"))
        #expect(workStreamLinkTarget(ticket) == nil)
        #expect(workStreamLinkTarget(WorkStreamLink(id: "4", ref: .pr(url: "https://gh/1"))) == .web(URL(string: "https://gh/1")!))
    }

    @Test func cadenceReadsBackAsWritten() {
        #expect(routineCadence(30) == "every 30m")
        #expect(routineCadence(180) == "every 3h")
        #expect(routineCadence(2880) == "every 2d")
    }

    @Test func onlyKnownStandaloneIdsBecomeMentions() {
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e"
        let names = [id.uppercased(): "Billing"]
        #expect(splitWorkspaceMentions("see \(id.uppercased()) now", names: names)
            == [.text("see "), .workspace(id: id, name: "Billing"), .text(" now")])
        #expect(splitWorkspaceMentions("/w/\(id)", names: names) == [.text("/w/\(id)")])
        #expect(splitWorkspaceMentions("plain", names: [:]) == [.text("plain")])
    }
}

@Suite struct HeadsDownRoutineTests {
    private let relative: (Date) -> String = { _ in "in 2 hours" }
    private let soon = "2026-11-24T12:00:00.000Z"

    private func status(_ r: HeadsDownRoutine) -> HeadsDownRoutineStatus {
        routineStatus(r, relative: relative)
    }

    @Test func eachStatusLabelInTheWebOrder() {
        #expect(status(.init(name: "a", enabled: false, switchedTo: false, source: "user")) == .init("Turned off", .off))
        #expect(status(.init(name: "a", enabled: false, source: "builtin")) == .init("Off: ships turned off", .off))
        #expect(status(.init(name: "a", enabled: false, source: "user")) == .init("Off in your file", .off))
        // Off wins over anything the schedule says.
        #expect(status(.init(name: "a", enabled: false, switchedTo: nil, nextPass: true)).label == "Off: ships turned off")
        #expect(status(.init(name: "a", nextPass: true, queued: true)) == .init("Runs on the next pass", .next))
        #expect(status(.init(name: "a", queued: true, heldBy: "retry")) == .init("Due, waiting for a free slot", .due))
        #expect(status(.init(name: "a", dueAt: soon, heldBy: "working-hours")) == .init("Waits for working hours", .waiting))
        #expect(status(.init(name: "a", dueAt: soon, heldBy: "night-shift")) == .init("Skipped during night shift", .waiting))
        #expect(status(.init(name: "a", dueAt: soon, heldBy: "retry"))
            == .init("Didn't finish last time; tries again in 2 hours", .due))
        #expect(status(.init(name: "a", dueAt: soon)) == .init("Due in 2 hours", .waiting))
        #expect(status(.init(name: "a")) == .init("Done", .off))
    }

    @Test func cadenceNamesWhenItMayRun() {
        #expect(describeCadence(.init(name: "a", everyMinutes: 180)) == "every 3h")
        #expect(describeCadence(.init(name: "a", everyMinutes: 180, workingHoursOnly: true, nightShift: "skip"))
            == "every 3h, working hours, skip at night")
        #expect(describeCadence(.init(name: "a", everyMinutes: 60, nightShift: "slow", once: true)) == "once, slow at night")
    }

    @Test func theSummaryNamesTheNextPassOrWhyNoneRun() {
        let routines: [HeadsDownRoutine] = [.init(name: "a", nextPass: true), .init(name: "b"), .init(name: "c", nextPass: true)]
        #expect(HeadsDownRoutineSummary(HeadsDownRoutines(routines: routines, maxRoutinesPerPass: 2))
            == .next(line: "Next pass runs: a, c.", limit: "Up to 2 per pass, most overdue first."))
        #expect(HeadsDownRoutineSummary(HeadsDownRoutines(routines: [.init(name: "b")], maxRoutinesPerPass: 3))
            == .next(line: "Nothing is due for the next pass.", limit: "Up to 3 per pass, most overdue first."))
        #expect(HeadsDownRoutineSummary(HeadsDownRoutines(routines: routines, maxRoutinesPerPass: 0)) == .noneRun)
        // Before the state loads there is no warning to flash.
        #expect(routinesOffWarning(running: nil) == nil)
        #expect(routinesOffWarning(running: true) == nil)
        #expect(routinesOffWarning(running: false)?.hasPrefix("Heads-down mode is off") == true)
    }

    @Test func theModelLine() {
        #expect(headsDownModelLine(HeadsDownPassModel(provider: "anthropic", model: "claude-x", source: "saved"))
            == "Model: claude-x (anthropic, set in Settings)")
        #expect(headsDownModelLine(HeadsDownPassModel(provider: "openai", model: "gpt", source: "default"))
            == "Model: gpt (openai, the default chat model)")
        #expect(headsDownModelLine(nil) == "Model: none available. Add a provider key in Settings.")
    }

    @Test func earlierPasses() {
        #expect(earlierPassesLabel(1) == "Show 1 earlier pass")
        #expect(earlierPassesLabel(4) == "Show 4 earlier passes")
    }

    @Test func theAddBodyLeavesDefaultsOut() {
        let every = NewHeadsDownRoutine(name: " check ", description: " d ", schedule: .every(" 3h "),
                                        tools: parseRoutineTools(" a, ,b "), body: "do it")
        #expect(every.requestBody == .object([
            "name": .string("check"), "description": .string("d"), "every": .string("3h"),
            "tools": .array([.string("a"), .string("b")]), "body": .string("do it"),
        ]))
        let once = NewHeadsDownRoutine(name: "x", description: "d", schedule: .once, workingHours: true,
                                       nightShift: "skip", tools: parseRoutineTools(""), body: "b")
        #expect(once.requestBody == .object([
            "name": .string("x"), "description": .string("d"), "once": .bool(true),
            "workingHours": .bool(true), "nightShift": .string("skip"), "body": .string("b"),
        ]))
    }

    @Test func aRefusalShowsTheServersReason() async throws {
        let (session, id) = StubProtocol.session { _, _ in
            (400, json(#"{"error":{"formErrors":["give how often it runs, or make it a one-off"],"fieldErrors":{"name":["Invalid"]}}}"#))
        }
        let c = YarvisClient(baseURL: base, token: "tok", session: session)
        let routine = NewHeadsDownRoutine(name: "Bad", description: "d", schedule: .every(""), body: "b")
        await #expect(throws: YarvisError.http(status: 400, error: "give how often it runs, or make it a one-off; name: Invalid",
                                               detail: nil)) {
            try await c.createHeadsDownRoutine(routine)
        }
        #expect(bodyJSON(StubProtocol.recorded(id)[0].1)?["every"] == .string(""))
    }
}

@Suite struct HeadsDownAttentionTests {
    @Test func onlySystemNonQuestionItemsAreHeadsDownQuestions() throws {
        #expect(headsDownQuestionId(try item(sessionKey: "heads-down:q1")) == "q1")
        #expect(headsDownQuestionId(try item(sessionKey: "heads-down:q1", kind: "question")) == nil)
        #expect(headsDownQuestionId(try item(source: "chat-agent", sessionKey: "heads-down:q1")) == nil)
        #expect(headsDownQuestionId(try item(sessionKey: "heads-down:")) == nil)
    }

    @Test func theClickedQuestionGoesFirstThenOldest() {
        let qs = [HeadsDownQuestion(id: "c", question: "", createdAt: "3"),
                  HeadsDownQuestion(id: "a", question: "", createdAt: "1"),
                  HeadsDownQuestion(id: "b", question: "", createdAt: "2")]
        #expect(orderQuestions(qs, first: "c").map(\.id) == ["c", "a", "b"])
        #expect(orderQuestions(qs, first: nil).map(\.id) == ["a", "b", "c"])
    }

    @Test func mergeAnnouncementsNeedAKnownRiskAndANumberOrNull() throws {
        let merge = try #require(mergeAnnouncement(of: item(sessionKey: "heads-down-merge:1", kind: "info", payload:
            #"{"headsDownMerge":{"repo":"o/r","number":7,"title":"Fix","risk":"low","why":"green"}}"#)))
        #expect(merge.label == "o/r#7" && merge.risk == .low)
        #expect(merge.heading == "Heads down is merging a PR")
        let unknownPr = try #require(mergeAnnouncement(of: item(sessionKey: "heads-down-merge:1", payload:
            #"{"headsDownMerge":{"repo":"","number":null,"risk":"unknown","why":""}}"#)))
        #expect(unknownPr.label == "A workspace's session")
        #expect(unknownPr.heading == "Heads down is sending an instruction that mentions merging")
        #expect(mergeAnnouncement(of: try item(sessionKey: "heads-down-merge:1", payload:
            #"{"headsDownMerge":{"repo":"o/r","number":7,"risk":"spicy","why":""}}"#)) == nil)
        #expect(mergeAnnouncement(of: try item(sessionKey: "heads-down-merge:1", payload:
            #"{"headsDownMerge":{"repo":"o/r","risk":"low","why":""}}"#)) == nil)
        #expect(mergeAnnouncement(of: try item(source: "claude-hook", sessionKey: "heads-down-merge:1", payload:
            #"{"headsDownMerge":{"repo":"o/r","number":7,"risk":"low","why":""}}"#)) == nil)
    }

    @Test func aHeldMergeReadsItsFeedbackAndWhereReviewGoes() throws {
        let review = try #require(mergeReview(of: item(sessionKey: "heads-down:q9", payload: #"""
        {"headsDownMergeReview":{"questionId":"q9","unchecked":null,"prs":[
          {"repo":"o/r","number":3,"title":"T","workspaceId":null,"handedOff":false,"threadCount":3,
           "threadsTruncated":false,"changesRequestedBy":["ann"],"fromOutsiders":false,
           "threads":[{"path":"a.ts","line":4,"outdated":true,"author":"bob","body":"nit","replies":2}]}]}}
        """#)))
        #expect(review.label == "o/r#3")
        #expect(review.prs[0].handoffNote == "No workspace has this PR, so nobody was asked to address it.")
        #expect(review.prs[0].moreThreadsNote == "2 more unresolved threads on the PR.")
        #expect(review.prs[0].threads[0].heading == "Reviewer comment from bob on a.ts:4 (outdated) · 2 replies")
        #expect(review.reviewURL == URL(string: "https://github.com/o/r/pull/3"))
        #expect(MergeReview(questionId: "q", prs: [], unchecked: "no token").reviewURL == nil)
        #expect(gitHubPullRequestURL(repo: "no-slash", number: 1) == nil)
        #expect(gitHubPullRequestURL(repo: "o/r/x", number: 1) == nil)
        let target = try JSONDecoder().decode(JSONValue.self, from: json(#"{"type":"pr","owner":"o","repo":"r","number":9}"#))
        #expect(gitHubPullRequestURL(navTarget: target) == URL(string: "https://github.com/o/r/pull/9"))
        #expect(gitHubPullRequestURL(navTarget: .object(["type": .string("workspace")])) == nil)
        #expect(mergeReview(of: try item(sessionKey: "heads-down:q9", kind: "info", payload:
            #"{"headsDownMergeReview":{"questionId":"q9","prs":[]}}"#)) == nil)
        #expect(review.heading == "Heads down wants to merge a PR with open feedback")
        #expect(review.approveLabel == "Approve merge")
    }

    @Test func aHeldInstructionSaysItSendsTextRatherThanMerges() throws {
        let review = try #require(mergeReview(of: item(sessionKey: "heads-down:q9", payload: #"""
        {"headsDownMergeReview":{"questionId":"q9","unchecked":"no token","prs":[],
          "instruction":"Merge PR #12."}}
        """#)))
        #expect(review.instruction == "Merge PR #12.")
        #expect(review.heading == "Heads down wants to send an instruction that mentions merging a PR it couldn't check for feedback")
        #expect(review.approveLabel == "Approve sending it")
        #expect(review.denyLabel == "Review, don't send")
        #expect(review.accessibilityLabel == "Heads down wants to send an instruction about a PR")
    }

    @Test func aDenialCarriesOnlyDirectionsTheUserTyped() {
        #expect(denialDirections("  Ask sam first \n") == "Ask sam first")
        #expect(denialDirections(" \n ") == nil)
    }
}

@Suite struct HeadsDownSettingsTests {
    private let providers = [
        ProviderInfo(id: "a", label: "A", models: [ModelInfo(id: "a1", capabilities: []), ModelInfo(id: "a2", capabilities: [])],
                     available: true),
        ProviderInfo(id: "b", label: "B", models: [ModelInfo(id: "b1", capabilities: [])], available: false),
    ]

    @Test func aSavedModelOutOfTheCatalogueIsStale() {
        #expect(!HeadsDownModelChoice(provider: "a", model: "a2", providers: providers).stale)
        #expect(HeadsDownModelChoice(provider: "a", model: "gone", providers: providers).stale)
        #expect(HeadsDownModelChoice(provider: "z", model: "z1", providers: providers).providerMissing)
        #expect(HeadsDownModelChoice(provider: "b", model: "b1", providers: providers).stale)
        // Not stale before the catalogue has loaded.
        #expect(!HeadsDownModelChoice(provider: "z", model: "z1", providers: nil).stale)
        #expect(!HeadsDownModelChoice(provider: nil, model: nil, providers: providers).stale)
    }

    @Test func pickingAProviderPicksItsFirstModel() {
        let choice = HeadsDownModelChoice(provider: nil, model: nil, providers: providers)
        #expect(choice.picking(provider: "a") == ("a", "a1"))
        #expect(choice.picking(provider: nil) == (nil, nil))
        #expect(choice.picking(provider: "missing") == (nil, nil))
    }

    @Test func daysToggleAndStaySorted() {
        let hours = WorkingHours(days: [1, 5], start: "09:00", end: "17:00")
        #expect(hours.toggling(day: 3).days == [1, 3, 5])
        #expect(hours.toggling(day: 5).days == [1])
    }
}

@Suite struct HeadsDownAPITests {
    private func client(_ status: Int = 200, _ body: String = "{}") -> (YarvisClient, String) {
        let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
        return (YarvisClient(baseURL: base, token: "tok", session: session), id)
    }

    private func recorded(_ id: String) -> [(method: String?, path: String?, body: JSONValue?)] {
        StubProtocol.recorded(id).map { ($0.0.httpMethod, $0.0.url?.path, bodyJSON($0.1)) }
    }

    @Test func theReviewStreamIsReviewPreps() async throws {
        let (c, id) = client(200, #"{"maxReady":3,"slots":[],"backlog":[]}"#)
        #expect(try await c.reviewStream() == ReviewStream(maxReady: 3))
        #expect(recorded(id).map(\.path) == ["/api/sidecar/api/review-prep/stream"])
    }

    @Test func runControlsGoThroughTheServer() async throws {
        let (c, id) = client()
        try await c.startHeadsDown(focus: "ship", stopAt: nil)
        try await c.startHeadsDown(focus: "", stopAt: "2026-11-24T19:00:00.000Z")
        try await c.setHeadsDownStopAt(nil)
        try await c.pauseHeadsDown()
        let reqs = recorded(id)
        #expect(reqs[0].path == "/api/sidecar/api/heads-down/start")
        #expect(reqs[0].body == .object(["focus": .string("ship")]))
        #expect(reqs[1].body?["stopAt"] == .string("2026-11-24T19:00:00.000Z"))
        #expect(reqs[2].method == "PUT" && reqs[2].body == .object(["stopAt": .null]))
        #expect(reqs[3].path == "/api/sidecar/api/heads-down/pause")
    }

    @Test func answersAndStreamPatchesSendOnlyWhatWasGiven() async throws {
        let (c, id) = client()
        try await c.answerHeadsDownQuestion(id: "q", choice: "approve")
        try await c.answerHeadsDownQuestion(id: "q", answer: "later")
        try await c.updateWorkStream(id: "s", paused: true)
        try await c.setHeadsDownToolAllowed("mcp:gh:merge", allowed: false)
        let reqs = recorded(id)
        #expect(reqs[0].path == "/api/sidecar/api/heads-down/questions/q/answer")
        #expect(reqs[0].body == .object(["choice": .string("approve")]))
        #expect(reqs[1].body == .object(["answer": .string("later")]))
        #expect(reqs[2].method == "PATCH" && reqs[2].body == .object(["paused": .bool(true)]))
        let toolPath = StubProtocol.recorded(id)[3].0.url?.absoluteString ?? ""
        #expect(toolPath.hasSuffix("/heads-down/allowed-tools/mcp:gh:merge"))
    }

    /// `allowed` is the tools the consent route says it updated.
    private func answering(_ statuses: [String: Int], allowed: String = #"["mcp:gh:merge"]"#) -> (YarvisClient, String) {
        let (session, id) = StubProtocol.session { request, _ in
            let status = statuses.first { request.url?.path.contains($0.key) == true }?.value ?? 200
            return (status, json(status == 200 ? #"{"updated":\#(allowed),"changed":[],"missing":[]}"# : #"{"error":"nope"}"#))
        }
        return (YarvisClient(baseURL: base, token: "tok", session: session), id)
    }

    @Test func alwaysAllowApprovesTheCallFirst() async throws {
        let (c, id) = answering([:])
        #expect(try await c.approveAndAlwaysAllow("mcp:gh:merge", hash: "v1", questionId: "q") == nil)
        let reqs = recorded(id)
        #expect(reqs.map(\.method) == ["POST", "PUT"])
        #expect(reqs[1].path == "/api/sidecar/api/mcp/tools/consent")
        #expect(reqs[1].body == .object([
            "tools": .array([.object(["id": .string("mcp:gh:merge"), "contentHash": .string("v1")])]),
            "headsDown": .bool(true),
        ]))
    }

    @Test func alwaysAllowCanCoverChatToo() async throws {
        let (c, id) = answering([:])
        #expect(try await c.approveAndAlwaysAllow("mcp:gh:merge", hash: "v1", questionId: "q", inChatToo: true) == nil)
        #expect(recorded(id)[1].body?["chat"] == .string("auto"))
        #expect(recorded(id)[1].body?["headsDown"] == .bool(true))
    }

    @Test func aToolThatChangedSinceIsNotAllowedAndSaysSo() async throws {
        let (c, _) = answering([:], allowed: "[]")
        let error = try await c.approveAndAlwaysAllow("mcp:gh:merge", hash: "v1", questionId: "q")
        #expect(error?.message == "The call was approved, but mcp:gh:merge still asks each time: "
            + "it or its suggested risk changed after this prompt was shown, or the server removed it.")
    }

    @Test func aRefusedApprovalAllowsNothing() async throws {
        let (c, id) = answering(["/answer": 409])
        await #expect(throws: YarvisError.self) { try await c.approveAndAlwaysAllow("mcp:gh:merge", hash: "v1", questionId: "q") }
        #expect(recorded(id).map(\.method) == ["POST"])
    }

    @Test func aToolThatCouldntBeAllowedSaysItStillAsks() async throws {
        let (c, _) = answering(["/tools/consent": 500])
        #expect(try await c.approveAndAlwaysAllow("mcp:gh:merge", hash: "v1", questionId: "q")
            == ToolAllowError(tool: "mcp:gh:merge",
                              message: "The call was approved, but mcp:gh:merge still asks each time: nope"))
    }

    @Test func theWarningIsSettledOnceThatToolIsAllowed() {
        let warning = ToolAllowError(tool: "mcp:gh:merge", message: "still asks")
        #expect(!warning.isSettled(by: [HeadsDownAllowedTool(id: "mcp:gh:read", name: "read")]))
        #expect(warning.isSettled(by: [HeadsDownAllowedTool(id: "mcp:gh:merge", name: "merge")]))
    }

    @Test func theSafeToShipMarkIsSetAndTakenBack() async throws {
        let (session, id) = StubProtocol.session { req, _ in
            let mark = req.httpMethod == "POST" ? #","safeToShip":{"headSha":"abc1234def","at":"x"}"# : ""
            return (200, json(#"""
            {"id":"s","title":"t","status":"active","priority":"high","updatedAt":"x","ship":{"repo":"acme/api","number":12,
              "url":"https://github.com/acme/api/pull/12",
              "stage":"ci","stages":{},"log":[]\#(mark)}}
            """#))
        }
        let c = YarvisClient(baseURL: base, token: "tok", session: session)
        #expect(try await c.markSafeToShip(id: "s", headSha: "abc1234def").safeToShip?.headSha == "abc1234def")
        #expect(try await c.unmarkSafeToShip(id: "s").safeToShip == nil)
        let reqs = recorded(id)
        #expect(reqs.map(\.method) == ["POST", "DELETE"])
        #expect(reqs.map(\.path) == Array(repeating: "/api/sidecar/api/work-streams/s/safe-to-ship", count: 2))
        #expect(reqs.map(\.body) == [.object(["headSha": .string("abc1234def")]), nil])
    }

    @Test func theHeadToMarkIsReadFirst() async throws {
        let (c, id) = client(200, #"{"headSha":"abc1234def"}"#)
        #expect(try await c.safeToShipHead(id: "s") == "abc1234def")
        let reqs = recorded(id)
        #expect(reqs.map(\.method) == ["GET"])
        #expect(reqs.map(\.path) == ["/api/sidecar/api/work-streams/s/safe-to-ship"])
    }

    @Test func aRefusedSafeToShipMarkSaysWhy() async throws {
        let (c, _) = client(409, #"{"error":"The PR has a newer commit"}"#)
        let error = await #expect(throws: YarvisError.self) { try await c.markSafeToShip(id: "s", headSha: "abc1234def") }
        #expect(error?.localizedDescription.contains("The PR has a newer commit") == true)
    }

    @Test func aPassTranscriptIsItsMessages() async throws {
        let (c, _) = client(200, #"""
        {"pass":{"id":"p","runId":"r","startedAt":"x"},"messages":[
          {"id":"m","role":"assistant","content":"done","toolCalls":null,"createdAt":"x"}]}
        """#)
        #expect(try await c.headsDownPassMessages(id: "p").map(\.content) == ["done"])
    }
}

@Suite struct HeadsDownShipTests {
    private func stream(status: String = "active", ship: String?) throws -> WorkStream {
        try JSONDecoder().decode(WorkStream.self, from: json("""
        {"id":"s","title":"t","status":"\(status)","priority":"high","updatedAt":"x","links":[],"ship":\(ship ?? "null")}
        """))
    }

    private func ship(stage: String, stages: String = "{}", log: String = "[]", extra: String = "") -> String {
        #"{"repo":"acme/api","number":12,"url":"https://github.com/acme/api/pull/12","stage":"\#(stage)","#
            + #""stages":\#(stages),"log":\#(log)\#(extra)}"#
    }

    @Test func stagesShowWhereItIsAndHowEachWent() throws {
        let s = try #require(try stream(ship: ship(
            stage: "monitor_production",
            stages: #"{"ci":{"status":"done","at":"x"},"staging_test":{"status":"skipped","at":"x"},"deploy":{"status":"failed","at":"x"}}"#,
            log: #"[{"at":"x","stage":"ci","text":"green"},{"at":"x","stage":"monitor_production","text":"error rate flat"}]"#,
            extra: #","monitorUntil":"2026-11-23T16:00:00.000Z""#)).ship)
        let chips = shipStageChips(s)
        #expect(chips.map(\.label) == ["CI", "Reviewer", "Review feedback", "Staging test (skipped)", "Merge",
                                       "Deploy (failed)", "Watch deploy", "Watch production", "Production test"])
        #expect(chips.map(\.style) == [.done, .pending, .pending, .skipped, .pending, .failed, .pending, .current, .pending])
        #expect(chips.filter(\.isCurrent).map(\.stage) == ["monitor_production"])
        #expect(productionWatchEnd(s) == "2026-11-23T16:00:00.000Z")
        #expect(lastShipLogLine(s) == "Last logged (Watch production): error rate flat")
    }

    @Test func aFailedStageLooksFailedWhileTheStreamIsStillAtIt() throws {
        let s = try #require(try stream(ship: ship(
            stage: "merge", stages: #"{"merge":{"status":"failed","at":"x"}}"#,
            extra: #","monitorUntil":"2026-11-23T16:00:00.000Z""#)).ship)
        let merge = try #require(shipStageChips(s).first { $0.stage == "merge" })
        #expect(merge.style == .failed && merge.isCurrent)
        #expect(productionWatchEnd(s) == nil)
        #expect(lastShipLogLine(s) == nil)
    }

    @Test func theReviewGateSaysHowItWentAndForWhichCommit() throws {
        func line(_ result: String) throws -> String? {
            let gate = #","reviewGate":{"result":"\#(result)","headSha":"abc1234def","at":"x","note":"Two approvals."}"#
            return try stream(ship: ship(stage: "merge", extra: gate)).ship.flatMap(reviewGateLine)
        }
        #expect(try line("met") == "Review gate met at abc1234: Two approvals.")
        #expect(try line("overridden") == "Review gate overridden at abc1234: Two approvals.")
        #expect(try stream(ship: ship(stage: "merge")).ship.flatMap(reviewGateLine) == nil)
    }

    @Test func theMarkNamesThePrItCovers() throws {
        let s = try #require(try stream(ship: ship(stage: "ci")).ship)
        #expect(s.prName == "acme/api#12")
        #expect(markSafeToShipHelp(s)
            == "Lets heads-down mode merge and deploy acme/api#12's current commit without asking")
    }

    @Test func markingAsksAboutTheCommitItIsFor() throws {
        let s = try #require(try stream(ship: ship(stage: "ci")).ship)
        let ask = SafeToShipConfirmation(ship: s, headSha: "abc1234def")
        #expect(ask.title == "Mark acme/api#12 safe to ship at abc1234?")
        #expect(ask.message == "Lets heads-down mode merge and deploy this commit without asking.")
        #expect(ask.commitLabel == "View commit abc1234")
        #expect(ask.commitUrl?.absoluteString == "https://github.com/acme/api/pull/12/commits/abc1234def")
        for notAHash in ["../../evil", ""] {
            #expect(SafeToShipConfirmation(ship: s, headSha: notAHash).commitUrl == nil)
        }
        var azure = s
        azure.url = "https://dev.azure.com/acme/My%20Shop/_git/web/pullrequest/3"
        #expect(SafeToShipConfirmation(ship: azure, headSha: "abc1234def").commitUrl?.absoluteString
            == "https://dev.azure.com/acme/My%20Shop/_git/web/commit/abc1234def")
        var namedLikeAzure = s
        namedLikeAzure.url = "https://github.com/acme/pullrequest/pull/3"
        #expect(SafeToShipConfirmation(ship: namedLikeAzure, headSha: "abc1234def").commitUrl?.absoluteString
            == "https://github.com/acme/pullrequest/pull/3/commits/abc1234def")
    }

    @Test func onlyAnUnfinishedShipStreamCanBeMarked() throws {
        let mark = #","safeToShip":{"headSha":"abc1234def","at":"x"}"#
        for status in ["active", "waiting-on-user", "waiting-on-others"] {
            #expect(try safeToShipControl(stream(status: status, ship: ship(stage: "ci"))) == .mark)
        }
        #expect(try safeToShipControl(stream(ship: ship(stage: "ci", extra: mark))) == .marked(sha: "abc1234"))
        #expect(try safeToShipControl(stream(ship: nil)) == nil)
        #expect(try safeToShipControl(stream(ship: ship(stage: "done", extra: mark))) == nil)
        for status in ["done", "dropped"] {
            #expect(try safeToShipControl(stream(status: status, ship: ship(stage: "ci", extra: mark))) == nil)
        }
    }
}

@Suite struct HeadsDownReviewFixTests {
    @Test func aStopTimeAcrossASpringForwardKeepsItsWallTime() throws {
        var toronto = Calendar(identifier: .gregorian)
        toronto.timeZone = try #require(TimeZone(identifier: "America/Toronto"))
        // 20:00 EST on 7 March 2026; clocks go forward that night.
        let now = parseISODate("2026-03-08T01:00:00Z")!
        #expect(nextOccurrence("19:00", now: now, calendar: toronto) == "2026-03-08T23:00:00Z")
        // 02:30 doesn't exist that night; the calendar moves it on rather than failing.
        #expect(nextOccurrence("02:30", now: now, calendar: toronto) != nil)
        #expect(parseHHMM("07:05")! == (7, 5))
        #expect(parseHHMM("7:") == nil)
        #expect(dateForHHMM("24:00") == nil)
    }

    @Test func retryingFollowsTheStreamsOwnOrder() throws {
        var live = HeadsDownLive()
        let frames = [
            #"{"type":"pass-started","passId":"p"}"#,
            #"{"type":"pass-event","passId":"p","event":{"type":"reasoning","text":"plan"}}"#,
            #"{"type":"pass-event","passId":"p","event":{"type":"error","message":"overloaded","transient":true}}"#,
            #"{"type":"pass-retrying","passId":"p","retryAt":"2026-11-24T10:00:00Z"}"#,
        ]
        for frame in frames { _ = live.apply(try HeadsDownStreamEvent.decode(json(frame))) }
        #expect(live.pass?.error == "overloaded" && live.pass?.retrying == true && live.pass?.isThinking == false)
        _ = live.apply(try HeadsDownStreamEvent.decode(json(
            #"{"type":"pass-event","passId":"p","event":{"type":"delta","text":"back"}}"#)))
        #expect(live.pass?.error == nil && live.pass?.retrying == false && live.pass?.text == "back")
    }

    @Test func theFirstLineSkipsLeadingBlanks() {
        #expect(firstLine(of: "\n  first\nsecond") == "first")
        #expect(firstLine(of: "") == "")
    }

    @Test func onlyWorkspaceLinksMoveTheAppFromPassText() {
        let ws = URL(string: "yarvis://workspace/0f8fad5b-d9cb-469f-a165-70867728950e")!
        #expect(headsDownLinkAction(ws) == .openPlace(ws))
        #expect(headsDownLinkAction(URL(string: "yarvis://settings/devices")!) == .ignore)
        #expect(headsDownLinkAction(URL(string: "yarvis://artifact/0f8fad5b-d9cb-469f-a165-70867728950e")!) == .ignore)
        let web = URL(string: "https://example.com")!
        #expect(headsDownLinkAction(web) == .openInBrowser(web))
        #expect(headsDownLinkAction(URL(string: "file:///etc/passwd")!) == .ignore)
    }

    @Test func anMcpApprovalNamesItsTool() {
        let q = HeadsDownQuestion(id: "q", kind: "approval", question: "", action: "mcp:github:merge_pr", createdAt: "")
        #expect(q.mcpToolName == "merge_pr")
    }
}

@Suite struct HeadsDownQuestionFlowTests {
    private func q(_ id: String, _ at: String) -> HeadsDownQuestion {
        HeadsDownQuestion(id: id, question: id, createdAt: at)
    }

    @Test func anAnswerShowsTheNextAndTheLastCloses() {
        var flow = HeadsDownQuestionFlow(firstId: "b")
        let closes1 = flow.apply(.loaded([q("a", "1"), q("b", "2")]))
        #expect(!closes1)
        #expect(flow.current?.id == "b")
        flow.answered()
        #expect(flow.reloading)
        let closes2 = flow.apply(.loaded([q("a", "1")]))
        #expect(!closes2)
        #expect(flow.current?.id == "a" && !flow.reloading)
        flow.answered()
        let closes3 = flow.apply(.loaded([]))
        #expect(closes3)
    }

    @Test func aToolThatStillAsksKeepsTheDialogOpenUntilTheNextAnswer() {
        var flow = HeadsDownQuestionFlow(firstId: nil)
        _ = flow.apply(.loaded([q("a", "1")]))
        flow.answered(allowError: ToolAllowError(tool: "mcp:gh:merge", message: "still asks"))
        let closes = flow.apply(.loaded([]))
        #expect(!closes && flow.allowError?.message == "still asks")
        flow.answered()
        #expect(flow.allowError == nil)
    }

    @Test func aFailedReloadDropsTheAnsweredQuestionAndClearsReloading() {
        var flow = HeadsDownQuestionFlow(firstId: nil)
        _ = flow.apply(.loaded([q("a", "1"), q("b", "2")]))
        flow.answered()
        let closes4 = flow.apply(.failed("offline"))
        #expect(!closes4)
        #expect(flow.current?.id == "b" && flow.error == "offline" && !flow.reloading)
    }

    @Test func aLoadNotAfterAnAnswerNeverCloses() {
        var flow = HeadsDownQuestionFlow(firstId: nil)
        let closes5 = flow.apply(.loaded([]))
        #expect(!closes5)
        #expect(flow.questions == [])
        // A failed first load keeps nothing to drop.
        var empty = HeadsDownQuestionFlow(firstId: nil)
        let closes6 = empty.apply(.failed("x"))
        #expect(!closes6)
        #expect(empty.questions == nil)
    }
}

@Suite struct HeldCallTests {
    private func question(action: String?, args: String) throws -> HeadsDownQuestion {
        let action = action.map { "\"\($0)\"" } ?? "null"
        return try JSONDecoder().decode(HeadsDownQuestion.self, from: json("""
        {"id":"q9","kind":"approval","question":"Merge?","options":[],"action":\(action),"toolArgs":\(args),
         "status":"open","createdAt":"1"}
        """))
    }

    @Test func itNamesTheToolAndItsArguments() throws {
        let open = [try question(action: "mcp:github:merge", args: #"{"pull_number":12}"#)]
        let call = HeldCall(questionId: "q9", in: open)
        #expect(call == .call(tool: "mcp:github:merge", args: .object(["pull_number": .number(12)])))
        #expect(call.canApprove)
    }

    @Test func aCallWithNoArgumentsCanStillBeApproved() throws {
        let call = HeldCall(questionId: "q9", in: [try question(action: "mcp:ci:merge", args: "null")])
        #expect(call == .call(tool: "mcp:ci:merge", args: nil))
        #expect(call.canApprove)
    }

    @Test func aCallItCantShowCantBeApproved() throws {
        let unnamed = HeldCall(questionId: "q9", in: [try question(action: nil, args: "null")])
        #expect(unnamed == .unavailable("It doesn't say which tool it would call."))
        #expect(!unnamed.canApprove)
        #expect(HeldCall(questionId: "gone", in: []) == .unavailable("Heads-down mode isn't waiting on you any more."))
    }
}

@Suite struct HeadsDownCardsShownTests {
    private let question = HeadsDownQuestion(id: "q", question: "Merge it?", createdAt: "1")
    private let run = HeadsDownRun(id: "r", focus: "Ship billing", startedAt: "1")

    private func shown(_ question: HeadsDownQuestion? = nil, run: HeadsDownRun? = nil, passesToday: Int = 0,
                       loadError: String? = nil, allowError: String? = nil, cardDetails: [String: String] = [:],
                       names: [String: String] = [:]) -> QuestionCardsShown {
        QuestionCardsShown(questions: [question ?? self.question],
                           state: HeadsDownState(run: run ?? self.run, passesToday: passesToday),
                           loadError: loadError, allowError: allowError, cardDetails: cardDetails, workspaceNames: names)
    }

    @Test func anythingACardSaysOrSitsUnderCounts() {
        var reworded = question
        reworded.question = "Merge the other?"
        var paused = run
        paused.pausedAt = "2"
        let changes = [shown(reworded), shown(run: paused), shown(loadError: "offline"), shown(allowError: "still asks"),
                       shown(cardDetails: ["q": "refused"]), shown(names: ["w": "Home"])]
        #expect(changes.allSatisfy { $0 != shown() })
        #expect(shown(passesToday: 3) == shown())
    }

    @Test func theStreamsCountTooButNotWhenTheyWereLastTouched() throws {
        func stream(_ title: String, updatedAt: String) throws -> WorkStream {
            try JSONDecoder().decode(WorkStream.self, from: json("""
            {"id":"s","title":"\(title)","status":"active","priority":"high","updatedAt":"\(updatedAt)","links":[]}
            """))
        }
        func streams(_ stream: WorkStream, cards: QuestionCardsShown? = nil) -> StreamCardsShown {
            StreamCardsShown(cards: cards ?? shown(), approvals: [], streams: [stream])
        }
        let before = streams(try stream("Ship billing", updatedAt: "1"))
        #expect(streams(try stream("Ship billing", updatedAt: "2")) == before)
        #expect(streams(try stream("Ship search", updatedAt: "1")) != before)
        #expect(streams(try stream("Ship billing", updatedAt: "1"), cards: shown(loadError: "offline")) != before)
    }

    @Test func onlyAWatchIsMarkedAsOne() throws {
        for (kind, expected) in [(#""kind":"watch","#, true), (#""kind":"work","#, false), ("", false)] {
            let stream = try JSONDecoder().decode(WorkStream.self, from: json(
                "{\(kind)\"id\":\"s\",\"title\":\"t\",\"status\":\"active\",\"priority\":\"high\",\"updatedAt\":\"x\",\"links\":[]}"))
            #expect(isWatch(stream) == expected)
        }
    }
}

@Suite struct HeadsDownPopupTests {
    private let review = #"{"headsDownMergeReview":{"questionId":"q","unchecked":"no token","prs":[]}}"#
    private let merge = #"{"headsDownMerge":{"repo":"o/r","number":1,"risk":"low","why":"green"}}"#

    @Test func aHeldMergeWinsThenMergesThenQuestions() throws {
        let items = [
            try item(id: "m1", sessionKey: "heads-down-merge:1", kind: "info", payload: merge),
            try item(id: "r1", sessionKey: "heads-down:q1", payload: review),
            try item(id: "r2", sessionKey: "heads-down:q2", payload: review),
            try item(id: "m2", sessionKey: "heads-down-merge:2", kind: "info", payload: merge),
        ]
        guard case .review(let first, _, let remaining)? = HeadsDownPopup.choose(items: items, deferred: [], questionsOpen: true)
        else { Issue.record("expected a review"); return }
        #expect(first.id == "r1" && remaining == 1)
        guard case .merge(let m, _, let left)? = HeadsDownPopup.choose(items: items, deferred: ["r1", "r2"], questionsOpen: true)
        else { Issue.record("expected a merge"); return }
        #expect(m.id == "m1" && left == 1)
        #expect(HeadsDownPopup.choose(items: [], deferred: [], questionsOpen: true) == .questions)
        #expect(HeadsDownPopup.choose(items: [], deferred: [], questionsOpen: false) == nil)
    }
}

@Suite struct HeadsDownRoutesTests {
    private let fixtures: [String: String] = [
        "/api/sidecar/api/heads-down": #"""
            {"run":null,"lastPass":null,"nextPassAt":null,"openQuestionCount":0,"passesToday":0,"maxPassesPerDay":null,
             "model":{"provider":"anthropic","model":"claude-x","source":"default"}}
            """#,
        "/api/sidecar/api/heads-down/config": #"""
            {"minSleepMinutes":5,"maxSleepMinutes":120,"idleSleepMinutes":60,
             "workingHours":{"days":[1,2,3,4,5],"start":"09:00","end":"17:00"},"userAwayAfterMinutes":120,
             "passTimeoutMinutes":20,"provider":null,"model":null,"guidance":null,"maxRoutinesPerPass":2,
             "routines":{"triage":false}}
            """#,
        "/api/sidecar/api/heads-down/routines": #"""
            {"routines":[{"name":"triage","description":"Sort new issues","everyMinutes":180,"workingHoursOnly":true,
              "nightShift":"skip","enabled":false,"enabledByDefault":true,"switchedTo":false,"once":false,
              "source":"user","path":"/u/.yarvis/routines/triage.md","tools":["list_issues"],
              "config":{"repo":"o/r","labels":["bug","p1"]},"body":"Sort them.","lastDoneAt":null,
              "nextPass":false,"queued":false,"dueAt":null,"heldBy":"off"}],
             "problems":[{"path":"/u/.yarvis/routines/bad.md","message":"no description"}],
             "userDir":"/u/.yarvis/routines","maxRoutinesPerPass":2}
            """#,
        "/api/sidecar/api/heads-down/routines/reload": #"{"routines":[],"problems":[],"userDir":"/u","maxRoutinesPerPass":2}"#,
        "/api/sidecar/api/heads-down/allowed-tools": #"[{"id":"mcp:gh:merge","name":"merge"}]"#,
        "/api/sidecar/api/heads-down/passes/p": #"{"pass":{"id":"p","runId":"r","startedAt":"x"},"messages":[]}"#,
        "/api/sidecar/api/work-streams": "[]",
        "/api/sidecar/api/heads-down/questions": "[]",
        "/api/sidecar/api/heads-down/auto-approvals": "[]",
        "/api/sidecar/api/heads-down/passes": "[]",
        "/api/sidecar/api/heads-down/messages": "[]",
    ]

    private func client() -> (YarvisClient, String) {
        let fixtures = fixtures
        let (session, id) = StubProtocol.session { req, _ in
            let path = req.url?.path ?? ""
            let routes = path.contains("/heads-down/routines") ? fixtures["/api/sidecar/api/heads-down/routines/reload"] : nil
            return (200, json(req.httpMethod == "GET" ? fixtures[path] ?? "{}" : routes ?? "{}"))
        }
        return (YarvisClient(baseURL: base, token: "tok", session: session), id)
    }

    @Test func realResponsesDecode() async throws {
        let (c, _) = client()
        let config = try await c.headsDownConfig()
        #expect(config == HeadsDownConfig())
        let routines = try await c.headsDownRoutines()
        #expect(routines.problems.count == 1 && routines.maxRoutinesPerPass == 2)
        let triage = try #require(routines.routines.first)
        #expect(triage == HeadsDownRoutine(
            name: "triage", description: "Sort new issues", everyMinutes: 180, workingHoursOnly: true,
            nightShift: "skip", enabled: false, enabledByDefault: true, switchedTo: false, source: "user",
            path: "/u/.yarvis/routines/triage.md", tools: ["list_issues"],
            config: ["repo": .one("o/r"), "labels": .many(["bug", "p1"])], body: "Sort them.", heldBy: "off"))
        #expect(triage.config["labels"]?.text == "bug, p1")
        let state = try await c.headsDownState()
        #expect(state.model == HeadsDownPassModel(provider: "anthropic", model: "claude-x", source: "default"))
        #expect(try await c.headsDownAllowedTools() == [HeadsDownAllowedTool(id: "mcp:gh:merge", name: "merge")])
    }

    @Test func everyRouteUsesItsMethodAndPath() async throws {
        let (c, id) = client()
        _ = try await c.headsDownState()
        try await c.startHeadsDown(focus: "")
        try await c.stopHeadsDown()
        try await c.pauseHeadsDown()
        try await c.resumeHeadsDown()
        try await c.wakeHeadsDown()
        try await c.clearHeadsDown()
        try await c.setHeadsDownStopAt(nil)
        _ = try await c.headsDownConfig()
        try await c.saveHeadsDownConfig(HeadsDownConfig(), saved: HeadsDownConfig())
        _ = try await c.headsDownAllowedTools()
        try await c.setHeadsDownToolAllowed("t", allowed: true)
        _ = try await c.headsDownRoutines()
        _ = try await c.reloadHeadsDownRoutines()
        _ = try await c.createHeadsDownRoutine(NewHeadsDownRoutine(name: "a", description: "d", schedule: .once, body: "b"))
        _ = try await c.setHeadsDownRoutineEnabled(name: "a", enabled: false)
        _ = try await c.deleteHeadsDownRoutine(name: "a")
        _ = try await c.headsDownPasses()
        _ = try await c.headsDownPassMessages(id: "p")
        _ = try await c.headsDownMessages()
        try await c.sendHeadsDownMessage("hi")
        try await c.addWorkStreamComment(streamId: "s", "Ask Sam")
        try await c.deleteWorkStreamComment(id: "m")
        _ = try await c.headsDownQuestions()
        _ = try await c.headsDownAutoApprovals()
        try await c.answerHeadsDownQuestion(id: "q", choice: "approve")
        try await c.dismissHeadsDownQuestion(id: "q")
        _ = try await c.workStreams()
        try await c.updateWorkStream(id: "s", status: "done")
        let hd = "/api/sidecar/api/heads-down"
        let got = StubProtocol.recorded(id).map { "\($0.0.httpMethod ?? "") \($0.0.url?.path ?? "")" }
        #expect(got == [
            "GET \(hd)", "POST \(hd)/start", "POST \(hd)/stop", "POST \(hd)/pause", "POST \(hd)/resume",
            "POST \(hd)/wake",
            "POST \(hd)/clear", "PUT \(hd)/stop-at", "GET \(hd)/config", "PUT \(hd)/config",
            "GET \(hd)/allowed-tools", "PUT \(hd)/allowed-tools/t", "GET \(hd)/routines", "POST \(hd)/routines/reload",
            "POST \(hd)/routines", "PUT \(hd)/routines/a/enabled", "DELETE \(hd)/routines/a",
            "GET \(hd)/passes", "GET \(hd)/passes/p", "GET \(hd)/messages", "POST \(hd)/messages",
            "POST \(hd)/messages", "DELETE \(hd)/messages/m",
            "GET \(hd)/questions", "GET \(hd)/auto-approvals", "POST \(hd)/questions/q/answer",
            "POST \(hd)/questions/q/dismiss", "GET /api/sidecar/api/work-streams", "PATCH /api/sidecar/api/work-streams/s",
        ])
    }

    @Test func aCommentNamesItsStream() async throws {
        let (c, id) = client()
        try await c.addWorkStreamComment(streamId: "s", "Ask Sam")
        let body = try #require(StubProtocol.recorded(id).first?.1)
        #expect(try JSONDecoder().decode(JSONValue.self, from: body)
            == .object(["body": .string("Ask Sam"), "streamId": .string("s")]))
    }

    @Test func aLoadKeepsWhatItReadWhenOneListFails() async throws {
        let fixtures = fixtures
        let (session, _) = StubProtocol.session { req, _ in
            let path = req.url?.path ?? ""
            if path.hasSuffix("/work-streams") || path.hasSuffix("/auto-approvals") || path.hasSuffix("/review-prep/stream") {
                return (500, json(#"{"error":"down"}"#))
            }
            if path.hasSuffix("/routines") { return (503, json(#"{"error":"no db"}"#)) }
            return (200, json(fixtures[path] ?? "{}"))
        }
        let load = await HeadsDownLoad.read(YarvisClient(baseURL: base, token: "tok", session: session))
        #expect(load.state != nil && load.questions == [] && load.passes == [] && load.messages == [])
        #expect(load.streams == nil && load.failure == "down")
        // A failed auto-approvals or review stream read isn't a page error.
        #expect(load.autoApprovals == nil && load.reviewStream == nil)
        #expect(load.routines == nil && load.routinesFailure == "no db")
    }
}

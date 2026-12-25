import Foundation
import Testing
@testable import YarvisClient

private let jobJSON = """
{"id":"j1","name":"Morning sweep","description":null,"cron":"0 9 * * 1-5","prompt":"Sweep","enabled":true,
 "target":{"kind":"claude-code","cwd":"/Users/me/dev/x","model":null,"permissionMode":"plan"},
 "createdAt":"2026-11-01T00:00:00.000Z","updatedAt":"2026-11-01T00:00:00.000Z"}
"""

private func stub(_ handler: @escaping StubProtocol.Handler) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session(handler)
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func status(enabled: Bool = true, cronValid: Bool = true, next: String? = nil) throws -> ScheduledJobStatus {
    var job = try JSONDecoder().decode(ScheduledJob.self, from: json(jobJSON))
    job.enabled = enabled
    return ScheduledJobStatus(job: job, nextRunAt: next, cronValid: cronValid, lastRun: nil, running: false)
}

private func run(_ started: String, _ finished: String?) -> ScheduledJobRun {
    ScheduledJobRun(id: "r", jobId: "j1", trigger: "manual", status: "ok", startedAt: started, finishedAt: finished)
}

@Suite struct ScheduledJobRulesTests {
    @Test func nextRunNamesWhyThereIsNone() throws {
        #expect(describeNextRun(try status(cronValid: false, next: "2026-11-30T14:00:00.000Z")) == "schedule not understood")
        #expect(describeNextRun(try status(enabled: false)) == "paused")
        #expect(describeNextRun(try status()) == "no further runs")
        let next = try status(next: "2026-11-30T14:00:00.000Z")
        #expect(describeNextRun(next, format: { "\(Int($0.timeIntervalSince1970))" }) == "next 1796047200")
    }

    @Test func durationsReadAsTheWebShowsThem() {
        #expect(describeRunDuration(run("2026-11-30T14:00:00.000Z", nil)) == "running")
        #expect(describeRunDuration(run("2026-11-30T14:00:00.000Z", "2026-11-30T14:00:00.250Z")) == "250ms")
        #expect(describeRunDuration(run("2026-11-30T14:00:00.000Z", "2026-11-30T14:00:12.340Z")) == "12.3s")
        #expect(describeRunDuration(run("2026-11-30T14:00:00.000Z", "2026-11-30T14:00:59.940Z")) == "59.9s")
        #expect(describeRunDuration(run("2026-11-30T14:00:00.000Z", "2026-11-30T14:00:59.950Z")) == "1m")
        #expect(describeRunDuration(run("2026-11-30T14:00:00.000Z", "2026-11-30T14:02:40Z")) == "3m")
    }

    @Test func aRunShowsItsErrorBeforeItsOutput() {
        var r = run("2026-11-30T14:00:00Z", nil)
        #expect(r.body == "")
        r.output = "done"
        #expect(r.body == "done")
        r.error = "boom"
        #expect(r.body == "boom")
    }

    @Test func aJobNeedsANameScheduleAndPrompt() {
        var input = ScheduledJobInput()
        #expect(input.cron == "0 9 * * 1-5" && input.enabled && input.target == .yarvis(specialist: nil))
        #expect(!input.canSave)
        input.name = "Sweep"
        input.prompt = "  \n"
        #expect(!input.canSave)
        input.prompt = "Do it"
        #expect(input.canSave)
        input.cron = " "
        #expect(!input.canSave)
    }

    @Test func switchingAgentStartsItsFieldsBlank() {
        #expect(AgentJobTarget.blank(.claudeCode) == .claudeCode(cwd: "", model: nil, permissionMode: nil))
        #expect(AgentJobTarget.blank(.yarvis) == .yarvis(specialist: nil))
    }

    @Test func targetsDecodeByKind() throws {
        func target(_ body: String) throws -> AgentJobTarget {
            try JSONDecoder().decode(AgentJobTarget.self, from: json(body))
        }
        #expect(try target(#"{"kind":"yarvis","specialist":"researcher"}"#) == .yarvis(specialist: "researcher"))
        #expect(try target(#"{"kind":"yarvis","specialist":null}"#) == .yarvis(specialist: nil))
        #expect(try target(#"{"kind":"claude-code","model":null,"permissionMode":null}"#)
            == .claudeCode(cwd: "", model: nil, permissionMode: nil))
        #expect(throws: DecodingError.self) { try target(#"{"kind":"codex","specialist":null}"#) }
    }

    @Test func runOutcomesBecomeTheWebsNotices() {
        #expect(JobRunOutcome(ran: false, status: "busy").notice == "Already running.")
        #expect(JobRunOutcome(ran: true, status: "error", detail: "exit 1").notice == "Failed: exit 1")
        #expect(JobRunOutcome(ran: true, status: "error").notice == "Failed: no detail")
        #expect(JobRunOutcome(ran: true, status: "ok").notice == "Finished.")
    }
}

@Suite struct ScheduledJobsAPITests {
    @Test func listsJobsWithTheirTargets() async throws {
        let (c, id) = stub { _, _ in
            (200, json(#"{"jobs":[{"job":\#(jobJSON),"nextRunAt":null,"cronValid":true,"lastRun":null,"running":true}]}"#))
        }
        let jobs = try await c.scheduledJobs()
        #expect(jobs.first?.job.target == .claudeCode(cwd: "/Users/me/dev/x", model: nil, permissionMode: "plan"))
        #expect(jobs.first?.running == true)
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/sidecar/api/jobs/agent-jobs")
    }

    @Test func createSendsTheEditorsFieldsAndUpdatePuts() async throws {
        let (c, id) = stub { _, _ in (200, json(#"{"job":\#(jobJSON)}"#)) }
        var input = ScheduledJobInput(name: "Sweep", prompt: "Do it")
        input.target = .yarvis(specialist: "researcher")
        _ = try await c.createScheduledJob(input)
        input.target = .claudeCode(cwd: "/x", model: "opus", permissionMode: nil)
        let saved = try await c.updateScheduledJob(id: "j1", input)
        #expect(saved.id == "j1")

        let sent = StubProtocol.recorded(id)
        #expect(sent.map(\.0.httpMethod) == ["POST", "PUT"])
        #expect(sent[1].0.url?.path == "/api/sidecar/api/jobs/agent-jobs/j1")
        #expect(bodyJSON(sent[0].1) == .object([
            "name": .string("Sweep"), "description": .null, "cron": .string("0 9 * * 1-5"),
            "prompt": .string("Do it"), "enabled": .bool(true),
            "target": .object(["kind": .string("yarvis"), "specialist": .string("researcher")]),
        ]))
        #expect(bodyJSON(sent[1].1)?["target"] == .object([
            "kind": .string("claude-code"), "cwd": .string("/x"), "model": .string("opus"), "permissionMode": .null,
        ]))
    }

    @Test func aRefusedJobSaysWhy() async throws {
        let (c, _) = stub { _, _ in (409, json(#"{"error":"a job with that name already exists"}"#)) }
        await #expect(throws: YarvisError.http(status: 409, error: "a job with that name already exists", detail: nil)) {
            _ = try await c.createScheduledJob(ScheduledJobInput(name: "a", prompt: "b"))
        }
    }

    @Test func runsAndDeleteHitTheJobsRoutes() async throws {
        let (c, id) = stub { req, _ in
            req.httpMethod == "DELETE"
                ? (200, json(#"{"deleted":true}"#))
                : (200, json(#"{"runs":[{"id":"r1","jobId":"j1","trigger":"schedule","status":"error","output":null,"error":"boom","startedAt":"2026-11-30T14:00:00.000Z","finishedAt":null}]}"#))
        }
        let runs = try await c.scheduledJobRuns(id: "j1")
        #expect(runs.first?.body == "boom")
        try await c.deleteScheduledJob(id: "j1")
        #expect(StubProtocol.recorded(id).map { $0.0.url?.path } == [
            "/api/sidecar/api/jobs/agent-jobs/j1/runs", "/api/sidecar/api/jobs/agent-jobs/j1",
        ])
    }

    @Test func runNowWaitsForTheRunAndReadsBusyAsAnOutcome() async throws {
        let (c, id) = stub { _, _ in (409, json(#"{"ran":false,"status":"busy"}"#)) }
        #expect(try await c.runScheduledJob(id: "j1").notice == "Already running.")
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.url?.path == "/api/sidecar/api/jobs/agent-jobs/j1/run")
        #expect(req.timeoutInterval > 15 * 60)
        #expect(bodyJSON(body) == .object([:]))

        let (ok, _) = stub { _, _ in (200, json(#"{"ran":true,"status":"ok"}"#)) }
        #expect(try await ok.runScheduledJob(id: "j1").status == "ok")

        let (missing, _) = stub { _, _ in (404, json(#"{"error":"unknown job"}"#)) }
        await #expect(throws: YarvisError.http(status: 404, error: "unknown job", detail: nil)) {
            _ = try await missing.runScheduledJob(id: "j1")
        }

        // A 409 that isn't a run outcome is an ordinary refusal.
        let (refused, _) = stub { _, _ in (409, json(#"{"error":"job is disabled"}"#)) }
        await #expect(throws: YarvisError.http(status: 409, error: "job is disabled", detail: nil)) {
            _ = try await refused.runScheduledJob(id: "j1")
        }
    }

    @Test func runNowSignsOutOnA401() async throws {
        let (session, _) = StubProtocol.session { _, _ in (401, json(#"{"error":"sign in first"}"#)) }
        let lost = Counter()
        let client = YarvisClient(baseURL: base, token: "t", session: session, onUnauthorized: { lost.bump() })
        await #expect(throws: YarvisError.unauthorized) { _ = try await client.runScheduledJob(id: "j1") }
        #expect(lost.value == 1)
    }

    @Test func aDescriptionAndPermissionModeAreSent() {
        let input = ScheduledJobInput(name: "n", description: "why", prompt: "p",
                                      target: .claudeCode(cwd: "/x", model: nil, permissionMode: "plan"))
        #expect(input.json["description"] == .string("why"))
        #expect(input.json["target"]?["permissionMode"] == .string("plan"))
    }

    @Test func offersOnlyEnabledTaskSpecialists() async throws {
        // Each entry in the server's full shape, as the web's `Specialist`.
        func specialist(_ name: String, kind: String, enabled: Bool) -> String {
            """
            {"name":"\(name)","description":"","kind":"\(kind)","prompt":"p","choices":[],"tools":[],\
            "unattended":[],"provider":null,"model":null,"complexityTier":null,"maxSteps":8,\
            "enabled":\(enabled),"source":"builtin","path":"/agents/\(name).md","extends":null,"addedTools":[]}
            """
        }
        let catalog = """
            {"specialists":[\(specialist("researcher", kind: "task", enabled: true)),
              \(specialist("picker", kind: "decision", enabled: true)),\(specialist("off", kind: "task", enabled: false))],
             "problems":[],"userDir":"/x"}
            """
        let (c, id) = stub { _, _ in (200, json(catalog)) }
        #expect(try await c.jobSpecialists().map(\.name) == ["researcher"])
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/sidecar/api/specialists")
    }
}

@Suite struct DashboardTests {
    @Test func readsHealthStatusAndDatabase() async {
        let (c, _) = stub { req, _ in
            switch req.url?.path {
            case "/api/sidecar/health": return (200, json(#"{"status":"ok","ready":true}"#))
            case "/api/sidecar/api/status":
                return (200, json(#"{"service":"s","databaseConfigured":true,"providers":{"anthropic":true,"gemini":false,"cerebras":false,"huggingface":true}}"#))
            default: return (200, json(#"{"configured":true,"reachable":false}"#))
            }
        }
        let system = await c.systemStatus()
        #expect(system.health == .ok)
        #expect(system.status?.providers == .init(anthropic: true, gemini: false, cerebras: false, huggingface: true))
        #expect(system.databaseText == "unreachable")
    }

    @Test func aFailedReadShowsDownAndUnknown() async {
        let (c, _) = stub { req, _ in
            req.url?.path == "/api/sidecar/api/status" ? (200, json(#"{"databaseConfigured":false,"providers":{"anthropic":true,"gemini":true,"cerebras":true,"huggingface":true}}"#))
                : (502, json(#"{"error":"server not ready"}"#))
        }
        let system = await c.systemStatus()
        #expect(system.health == .down)
        // A failed database read blanks the status too.
        #expect(system.status == nil)
        #expect(system.databaseText == "unknown")
    }

    @Test func databaseAndKeyWords() {
        #expect(SystemStatus(db: DbHealth(configured: false, reachable: false)).databaseText == "not configured")
        #expect(SystemStatus(db: DbHealth(configured: true, reachable: true)).databaseText == "reachable")
        #expect(providerKeyLabel(nil) == "Checking key")
        #expect(providerKeyLabel(true) == "Key set")
        #expect(providerKeyLabel(false) == "Key missing")
    }
}

@Suite struct JobEditorRulesTests {
    @Test func aDraftIsDirtyOnlyWhenItDiffersFromWhatItOpenedWith() throws {
        let saved = ScheduledJobInput(try status().job)
        #expect(!jobDraftIsDirty(nil, baseline: saved))
        #expect(!jobDraftIsDirty(saved, baseline: saved))
        var edited = saved
        edited.prompt += " again"
        #expect(jobDraftIsDirty(edited, baseline: saved))
        // Typing and then undoing it leaves nothing to lose.
        edited.prompt = saved.prompt
        #expect(!jobDraftIsDirty(edited, baseline: saved))
    }

    @Test func aBlankNewJobIsNotDirtyUntilTypedIn() {
        #expect(!jobDraftIsDirty(ScheduledJobInput(), baseline: ScheduledJobInput()))
        #expect(jobDraftIsDirty(ScheduledJobInput(name: "Sweep"), baseline: ScheduledJobInput()))
    }

    @Test func aDraftWithNoBaselineCountsAsEdited() {
        #expect(jobDraftIsDirty(ScheduledJobInput(), baseline: nil))
    }

    @Test func aSaveKeepsWhatWasTypedWhileItRan() throws {
        let before = ScheduledJobInput(try status().job)
        let saved = ScheduledJobInput(name: "saved", description: "saved", cron: "0 2 * * *", prompt: "saved",
                                      enabled: before.enabled,
                                      target: .claudeCode(cwd: "/saved", model: nil, permissionMode: nil))
        #expect(keepJobEdits(before, before: before, saved: saved) == saved)
        // `enabled` has only two values, so its save is checked on its own.
        var toggled = before
        toggled.enabled.toggle()
        #expect(keepJobEdits(before, before: before, saved: toggled) == toggled)

        // Each field alone keeps its edit and takes the rest from the save.
        let edits: [(inout ScheduledJobInput) -> Void] = [
            { $0.name = "edited" },
            { $0.description = "edited" },
            { $0.cron = "0 1 * * *" },
            { $0.prompt = "edited" },
            { $0.enabled = !before.enabled },
            { $0.target = .claudeCode(cwd: "/edited", model: nil, permissionMode: "plan") },
        ]
        for edit in edits {
            var current = before
            edit(&current)
            var expected = saved
            edit(&expected)
            let kept = keepJobEdits(current, before: before, saved: saved)
            #expect(kept == expected)
            #expect(jobDraftIsDirty(kept, baseline: saved))
        }
    }

    @Test func runNowWaitsForARunAlreadyGoing() throws {
        var idle = try status()
        #expect(!jobIsRunning(idle, startedHere: []))
        #expect(jobIsRunning(idle, startedHere: ["j1"]))
        #expect(canRunJobNow(idle, startedHere: []))
        #expect(!canRunJobNow(idle, startedHere: ["j1"]))
        idle.running = true
        #expect(!canRunJobNow(idle, startedHere: []))
        #expect(!canRunJobNow(nil, startedHere: []))
    }

    @Test func searchMatchesEveryWordInTheNameOrDescription() throws {
        var other = try status()
        other.job.id = "j2"
        other.job.name = "Inbox triage"
        other.job.description = "Reads the morning mail"
        let jobs = [try status(), other]
        #expect(filterJobs(jobs, query: "").map(\.id) == ["j1", "j2"])
        #expect(filterJobs(jobs, query: "  SWEEP ").map(\.id) == ["j1"])
        #expect(filterJobs(jobs, query: "morning").map(\.id) == ["j1", "j2"])
        #expect(filterJobs(jobs, query: "morning mail").map(\.id) == ["j2"])
        #expect(filterJobs(jobs, query: "nothing").isEmpty)
    }
}

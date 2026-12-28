import Foundation
import Observation

// One list out of everything that runs without the user: their scheduled jobs,
// heads-down routines and watches, and what the assistant scheduled in a chat.
// Each keeps its own store and engine; this only lines them up by next run, as
// the web's `lib/automations.ts`.

/// A prompt the assistant scheduled for itself in a chat. A model wrote the
/// title and prompt, so they are shown as plain text.
public struct ScheduledTask: Codable, Sendable, Identifiable, Equatable {
    public var id: String
    public var sessionId: String
    public var title: String
    public var prompt: String
    public var dueAt: String
    public var createdAt: String
    /// Goes to the next heads-down pass after `dueAt` instead of running in its chat.
    public var wakesPass: Bool
}

public struct Automation: Sendable, Identifiable, Equatable {
    public enum Source: Sendable, Equatable {
        case job(ScheduledJobStatus)
        case routine(HeadsDownRoutine)
        case watch(WorkStream)
        case task(ScheduledTask)
    }

    public struct Result: Sendable, Equatable {
        public enum Tone: Sendable, Equatable { case ok, error, running, plain }

        public var text: String
        public var tone: Tone
    }

    public var id: String
    /// What it is, in a word or two.
    public var label: String
    public var title: String
    public var on: Bool
    /// When it can next run, for the order. Nil when nothing says when.
    public var nextAt: Date?
    /// The same in words, or why there is no time.
    public var next: String
    /// How it last went. Nil when it has nothing to say.
    public var result: Result?
    public var source: Source

    /// Whether this row can only run inside a heads-down pass.
    public var needsPass: Bool {
        switch source {
        case .routine, .watch: return true
        case .task(let task): return task.wakesPass
        case .job: return false
        }
    }

    /// A shipped routine that starts off, which the user should read before turning on.
    public var shipsOff: Bool {
        guard case .routine(let r) = source else { return false }
        return !r.enabled && r.source == "builtin" && r.enabledByDefault != true && r.switchedTo != false
    }

    /// What the ✕ on the row does. Nil for a shipped routine, which can only be turned off.
    public var removal: Removal? {
        switch source {
        case .job: return Removal(label: "Delete", message: "This can't be undone.", keep: "Cancel")
        case .routine(let r):
            return r.path.map {
                Removal(label: "Delete", message: "This deletes \($0). If it replaced a shipped routine, the shipped one comes back.",
                        keep: "Cancel")
            }
        case .watch: return Removal(label: "Drop", message: "It won't be checked again.", keep: "Keep")
        case .task: return Removal(label: "Cancel", message: "It won't run.", keep: "Keep")
        }
    }

    public struct Removal: Sendable, Equatable {
        public var label: String
        public var message: String
        public var keep: String
    }

    public func matches(_ query: String) -> Bool {
        let description: String? = switch source {
        case .job(let status): status.job.description
        case .routine(let r): r.description
        case .watch, .task: nil
        }
        return searchMatches(query, [title, label, description])
    }
}

/// Why a routine is off: the user's switch, their file, or how it ships.
public func routineOffReason(_ r: HeadsDownRoutine) -> String {
    if r.switchedTo == false { return "you turned it off" }
    return r.source == "builtin" ? "ships turned off" : "off in your file"
}

/// Whether today's passes are used up, so none runs before midnight.
public func dailyLimitReached(_ state: HeadsDownState) -> Bool {
    state.maxPassesPerDay.map { state.passesToday >= $0 } ?? false
}

/// A time as short as it can be while still naming the day: "2:00 AM", "tomorrow 2:00 AM".
public func formatWhen(_ date: Date, now: Date = Date(), calendar: Calendar = .current) -> String {
    let style = Date.FormatStyle(locale: calendar.locale ?? .current, calendar: calendar, timeZone: calendar.timeZone)
    let time = date.formatted(style.hour().minute())
    if calendar.isDate(date, inSameDayAs: now) { return time }
    if let tomorrow = calendar.date(byAdding: .day, value: 1, to: now), calendar.isDate(date, inSameDayAs: tomorrow) {
        return "tomorrow \(time)"
    }
    return "\(date.formatted(style.weekday(.abbreviated).month(.abbreviated).day())), \(time)"
}

/// Everything `buildAutomations` lines up. A list that couldn't be read is empty.
public struct AutomationLists: Sendable {
    public var jobs: [ScheduledJobStatus]
    /// Jobs whose Run now is waiting on its run here.
    public var startedHere: Set<String>
    public var routines: [HeadsDownRoutine]
    public var maxRoutinesPerPass: Int
    public var streams: [WorkStream]
    public var tasks: [ScheduledTask]
    public var workspaceNames: [String: String]
    /// Nil when it couldn't be read; what a pass runs then shows only when it is due.
    public var headsDown: HeadsDownState?

    public init(jobs: [ScheduledJobStatus] = [], startedHere: Set<String> = [], routines: [HeadsDownRoutine] = [],
                maxRoutinesPerPass: Int = 0, streams: [WorkStream] = [], tasks: [ScheduledTask] = [],
                workspaceNames: [String: String] = [:], headsDown: HeadsDownState? = nil) {
        self.jobs = jobs
        self.startedHere = startedHere
        self.routines = routines
        self.maxRoutinesPerPass = maxRoutinesPerPass
        self.streams = streams
        self.tasks = tasks
        self.workspaceNames = workspaceNames
        self.headsDown = headsDown
    }
}

/// Soonest first, then what has no time, then by name. `relative` words a time as "3 days ago".
public func buildAutomations(_ lists: AutomationLists, now: Date = Date(), calendar: Calendar = .current,
                             relative: @escaping (Date) -> String) -> [Automation] {
    AutomationBuilder(lists: lists, now: now, calendar: calendar, relative: relative).rows()
}

private struct AutomationBuilder {
    typealias Next = (at: Date?, text: String)

    /// How many watches a pass checks. Mirrors `MAX_WATCHES_PER_PASS` in the server's `watches.rs`.
    static let maxWatchesPerPass = 5

    let lists: AutomationLists
    let now: Date
    let calendar: Calendar
    let relative: (Date) -> String

    private var state: HeadsDownState? { lists.headsDown }

    func rows() -> [Automation] {
        let watches = lists.streams.filter(isWatch)
        let pastLimit = watchesPastLimit(watches)
        let all = lists.jobs.map(jobRow) + lists.routines.map(routineRow)
            + watches.map { watchRow($0, pastLimit: pastLimit.contains($0.id)) } + lists.tasks.map(taskRow)
        return all.map { row in
            guard !row.on else { return row }
            var off = row
            off.nextAt = nil
            if case .routine(let r) = row.source { off.next = routineOffReason(r) } else { off.next = "" }
            return off
        }
        .sorted { a, b in
            let (first, second) = (a.nextAt ?? .distantFuture, b.nextAt ?? .distantFuture)
            return first == second ? a.title.localizedStandardCompare(b.title) == .orderedAscending : first < second
        }
    }

    private func when(_ date: Date) -> String { formatWhen(date, now: now, calendar: calendar) }

    private func ago(_ iso: String?) -> String { iso.flatMap(parseISODate).map(relative) ?? "" }

    /// The next pass, or why there won't be one.
    private func nextPass(_ state: HeadsDownState) -> (next: Next, exact: Bool) {
        guard let run = state.run else { return ((nil, "when heads down is on"), false) }
        if run.pausedAt != nil { return ((nil, "when heads down resumes"), false) }
        if dailyLimitReached(state) {
            return ((calendar.nextDate(after: now, matching: DateComponents(hour: 0, minute: 0), matchingPolicy: .nextTime), ""),
                    false)
        }
        let nextPassAt = state.nextPassAt.flatMap(parseISODate)
        if let nextPassAt, nextPassAt > now { return ((nextPassAt, ""), true) }
        // The server leaves out a next pass that would come after the stop time.
        if nextPassAt == nil, state.lastPass?.finishedAt != nil, run.stopAt != nil {
            return ((nil, "not before heads down stops"), false)
        }
        return ((now, ""), false)
    }

    /// When a pass can take on something due at `dueAt`, since only a pass runs it.
    private func nextInPass(_ dueAt: String?) -> Next {
        let due = dueAt.flatMap(parseISODate) ?? now
        guard let state else { return (due, "due \(when(due))") }
        let pass = nextPass(state)
        guard let passAt = pass.next.at else { return pass.next }
        let waits = due > passAt
        let at = waits ? due : passAt
        if let stopAt = state.run?.stopAt.flatMap(parseISODate), at >= stopAt { return (nil, "not before heads down stops") }
        return (at, pass.exact && !waits ? when(at) : "after \(when(at))")
    }

    /// Due, but the next pass has no room left for it.
    private func waitsForALaterPass(_ next: Next) -> Next {
        next.at.map { ($0, "after \(when($0)), waiting for a later pass") } ?? next
    }

    private func routineNext(_ r: HeadsDownRoutine) -> Next {
        if lists.maxRoutinesPerPass == 0 { return (nil, "never: routines per pass is 0") }
        guard let dueAt = r.dueAt.flatMap(parseISODate) else { return (nil, "done") }
        let next = nextInPass(r.dueAt)
        guard let at = next.at else { return next }
        // The server says what holds a routine whether or not it is due.
        if dueAt <= now {
            if r.heldBy == "working-hours" { return (nil, "in working hours") }
            if r.heldBy == "night-shift" { return (nil, "after night shift") }
        }
        if r.queued { return waitsForALaterPass(next) }
        // `heldBy` only speaks for now, and these hours can start before it is due.
        if r.nextPass { return next }
        var parts = [next.text]
        if r.workingHoursOnly { parts.append("in working hours") }
        if r.nightShift == "skip" { parts.append("not in night shift") }
        return (at, parts.joined(separator: ", "))
    }

    /// The due watches past the ones the next pass has room for. It takes those waiting longest.
    private func watchesPastLimit(_ watches: [WorkStream]) -> Set<String> {
        guard let state, let pass = nextPass(state).next.at else { return [] }
        // One never checked has no time and goes first.
        func wake(_ w: WorkStream) -> Date { w.wakeAt.flatMap(parseISODate) ?? .distantPast }
        let due = watches
            .filter { $0.pausedAt == nil && wake($0) <= pass && ($0.expiresAt.flatMap(parseISODate) ?? .distantFuture) > pass }
            .sorted { wake($0) == wake($1) ? ($0.createdAt ?? "") < ($1.createdAt ?? "") : wake($0) < wake($1) }
        return Set(due.dropFirst(Self.maxWatchesPerPass).map(\.id))
    }

    private func jobRow(_ status: ScheduledJobStatus) -> Automation {
        let nextAt = status.nextRunAt.flatMap(parseISODate)
        var result: Automation.Result?
        if jobIsRunning(status, startedHere: lists.startedHere) {
            result = .init(text: "running", tone: .running)
        } else if let last = status.lastRun, last.status != "running" {
            let ago = ago(last.finishedAt ?? last.startedAt)
            result = last.status == "ok" ? .init(text: "ok \(ago)", tone: .ok) : .init(text: "failed \(ago)", tone: .error)
        }
        return Automation(id: "job:\(status.id)", label: "Job, \(status.job.target.kind.title)", title: status.job.name,
                          on: status.job.enabled, nextAt: nextAt,
                          next: !status.cronValid ? "schedule not understood" : nextAt.map(when) ?? "no further runs",
                          result: result, source: .job(status))
    }

    private func routineRow(_ r: HeadsDownRoutine) -> Automation {
        let next = routineNext(r)
        let result: Automation.Result? = r.heldBy == "retry" ? .init(text: "didn't finish", tone: .error)
            : r.lastDoneAt.map { .init(text: "done \(ago($0))", tone: .ok) }
        return Automation(id: "routine:\(r.name)", label: "Routine", title: r.name, on: r.enabled, nextAt: next.at,
                          next: next.text, result: result, source: .routine(r))
    }

    private func watchRow(_ stream: WorkStream, pastLimit: Bool) -> Automation {
        var next = nextInPass(stream.wakeAt)
        if let at = next.at, let expires = stream.expiresAt.flatMap(parseISODate), at >= expires {
            next = (nil, "ends before its next check")
        } else if pastLimit {
            next = waitsForALaterPass(next)
        }
        // A pass writes what its last check saw here, naming workspaces by id.
        let finding = splitWorkspaceMentions(showInvisible(stream.waitingOn ?? ""), names: lists.workspaceNames)
            .map { part in
                switch part {
                case .text(let text): return text
                case .workspace(_, let name): return name
                }
            }
            .joined()
        return Automation(id: "watch:\(stream.id)", label: "Watch", title: showInvisible(stream.title),
                          on: stream.pausedAt == nil, nextAt: next.at, next: next.text,
                          result: finding.isEmpty ? nil : .init(text: finding, tone: .plain), source: .watch(stream))
    }

    private func taskRow(_ task: ScheduledTask) -> Automation {
        let due = parseISODate(task.dueAt)
        let next: Next = task.wakesPass ? nextInPass(task.dueAt)
            : (due, due.map { $0 <= now ? "due now" : when($0) } ?? "")
        return Automation(id: "task:\(task.id)", label: task.wakesPass ? "Wake-up" : "Chat task",
                          title: showInvisible(task.title), on: true, nextAt: next.at, next: next.text,
                          result: nil, source: .task(task))
    }
}

/// What passes do beside the work streams: "Also on: 2 routines and 1 watch. Next pass runs inbox."
public func alsoRunsLine(_ routines: HeadsDownRoutines, streams: [WorkStream]) -> String {
    func count(_ n: Int, _ one: String, _ many: String) -> String { "\(n) \(n == 1 ? one : many)" }
    let on = routines.routines.filter(\.enabled)
    let watches = streams.filter { isWatch($0) && $0.pausedAt == nil }.count
    let next = on.filter(\.nextPass).map(\.name)
    return "Also on: \(count(on.count, "routine", "routines")) and \(count(watches, "watch", "watches"))."
        + (next.isEmpty ? "" : " Next pass runs \(next.joined(separator: ", ")).")
}

// MARK: - Keeping the lists current

/// Reads lists again when a time they show passes, so none is left in the
/// past, and once more after the server has started what came due then.
@MainActor
public final class DueRefresh {
    /// The server starts what came due once a minute, so what ran shows up to this much later.
    static let tick: TimeInterval = 60

    /// Kept here because the times that led to it are gone once the lists are read again.
    private(set) var followUp: Date?

    public init() {}

    func next(_ times: [Date], now: Date) -> Date? {
        (times.flatMap { [$0, $0 + Self.tick] }.filter { $0 > now } + [followUp].compactMap(\.self)).min()
    }

    func fired(_ at: Date) {
        followUp = followUp == at ? nil : at + Self.tick
    }

    /// Runs until cancelled or until no time is left to wait for.
    public func run(times: () -> [Date], refresh: () -> Void) async {
        while !Task.isCancelled, let next = next(times(), now: Date()) {
            do { try await Task.sleep(for: .seconds(max(0, next.timeIntervalSinceNow))) } catch { return }
            fired(next)
            refresh()
        }
    }
}

/// One list the page reads on its own, so one that fails says so beside the rest.
@MainActor @Observable
public final class LoadedList<Value: Sendable> {
    public private(set) var value: Value?
    public private(set) var error: String?
    public private(set) var loading = false
    @ObservationIgnored private let read: @Sendable () async throws -> Value
    /// The latest read, so an older one that lands late is dropped.
    @ObservationIgnored private var generation = 0

    public init(_ read: @escaping @Sendable () async throws -> Value) {
        self.read = read
    }

    public func refresh() async {
        generation += 1
        let mine = generation
        loading = true
        let result: Result<Value, Error>
        do { result = .success(try await read()) } catch { result = .failure(error) }
        guard mine == generation else { return }
        loading = false
        switch result {
        case .success(let fresh):
            value = fresh
            error = nil
        case .failure(let failure):
            // A read dropped as its page closes isn't a failure.
            if !Task.isCancelled { error = failure.localizedDescription }
        }
    }

    /// Shows a list a write answered with, in place of any read still going.
    public func show(_ fresh: Value) {
        generation += 1
        loading = false
        value = fresh
        error = nil
    }
}

// MARK: - Built-in jobs

extension JobStatus {
    /// The scheduler looks once a minute, so nothing runs more often than that.
    public var runsEveryMinute: Bool { schedule.kind == "interval" && (schedule.everyMs ?? 0) <= 60_000 }

    /// How often it runs and when next. No time for one that runs every minute, which is always about to.
    public func scheduleLine(now: Date = Date(), calendar: Calendar = .current) -> String {
        if runsEveryMinute { return "every minute" }
        let schedule = schedule.kind == "daily" ? "daily around \(String(format: "%02d", schedule.hour ?? 0)):00"
            : routineCadence(Int(((schedule.everyMs ?? 0) / 60_000).rounded()))
        if due { return "\(schedule), due now" }
        return nextRunAt.flatMap(parseISODate).map { "\(schedule), next \(formatWhen($0, now: now, calendar: calendar))" } ?? schedule
    }

    /// How it last went. `relative` words a time as "3 days ago".
    public func lastRunLine(relative: (Date) -> String) -> String {
        if running { return "running" }
        guard let finished = lastFinishedAt.flatMap(parseISODate) else { return "never run" }
        return "\(lastStatus ?? "") \(relative(finished))"
    }
}

// MARK: - Requests

extension YarvisClient {
    /// The tasks of every chat that haven't run yet, soonest first.
    public func scheduledTasks() async throws -> [ScheduledTask] {
        struct List: Decodable { var tasks: [ScheduledTask] }
        return try await get(List.self, Self.sidecar("/api/scheduled-tasks")).tasks
    }

    public func cancelScheduledTask(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/scheduled-tasks/\(encodePathSegment(id))"))
    }

    /// Turns a job on or off, leaving its other fields alone.
    public func setScheduledJobEnabled(id: String, _ enabled: Bool) async throws {
        try await send("PUT", Self.sidecar("/api/jobs/agent-jobs/\(encodePathSegment(id))/enabled"),
                       body: .object(["enabled": .bool(enabled)]))
    }

    /// Has heads-down mode look for `condition` and say so once, saved as Omni Chat saves a watch.
    public func createWatch(title: String, condition: String) async throws {
        try await send("POST", Self.sidecar("/api/work-streams/quick-task"), body: .object([
            "kind": .string("watch"), "title": .string(title), "focus": .string(condition),
            "priority": .string("medium"), "links": .array([]),
        ]))
    }
}

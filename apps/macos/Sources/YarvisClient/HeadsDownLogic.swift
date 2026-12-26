import Foundation

// MARK: - The pass in flight

/// What the pass in flight has done so far, built from its streamed events.
public struct LivePass: Sendable, Equatable {
    public var passId: String
    public var activity: [ToolActivity] = []
    /// The latest stretch of reasoning: what it thought before its last call or reply.
    public var thought = ""
    /// Reasoning is still streaming into `thought`; the next stretch replaces it.
    public var isThinking = false
    public var text = ""
    /// The error the turn just ended on.
    public var error: String?
    /// The server said it will try the pass again after `error`.
    public var retrying = false

    public init(passId: String) {
        self.passId = passId
    }

    /// Folds one streamed event into the pass.
    public mutating func apply(_ event: ChatStreamEvent) {
        switch event {
        case .delta(let s):
            clearError()
            text += s
            isThinking = false
        case .reasoning(let s):
            clearError()
            thought = isThinking ? thought + s : s
            isThinking = true
        case .error(let message, _):
            // Whether it tries again is the server's call; it says so with pass-retrying.
            isThinking = false
            error = message
            retrying = false
        case .toolCall(let call):
            clearError()
            isThinking = false
            activity.append(call)
        case .toolResult(let id, let status, let result, let durationMs):
            guard let i = activity.firstIndex(where: { $0.id == id }) else { return }
            activity[i].status = status
            activity[i].result = result
            activity[i].durationMs = durationMs
        default:
            break
        }
    }

    /// Work has carried on, so the last error and its retry are behind it.
    private mutating func clearError() {
        error = nil
        retrying = false
    }
}

/// The first non-blank line, without reading past it: a thought can run long
/// and is folded on every streamed token.
public func firstLine(of text: String) -> Substring {
    let start = text.drop(while: \.isWhitespace)
    return start.prefix(while: { !$0.isNewline })
}

/// Follows the page's stream: the pass in flight, and whether the lists need reading again.
public struct HeadsDownLive: Sendable, Equatable {
    public private(set) var pass: LivePass?

    public init() {}

    /// Applies one event. True when something the page lists may have changed.
    public mutating func apply(_ event: HeadsDownStreamEvent) -> Bool {
        switch event {
        case .passStarted(let id):
            pass = LivePass(passId: id)
        case .passEvent(let id, let inner):
            if pass?.passId == id { pass?.apply(inner) }
        case .passRetrying(let id):
            if pass?.passId == id { pass?.retrying = true }
        case .passFinished:
            pass = nil
            return true
        case .changed:
            return true
        case .ping, .unknown:
            break
        }
        return false
    }

    /// Forgets the pass in flight.
    public mutating func reset() {
        pass = nil
    }

    /// Checks the pass in flight against a fresh read of the lists, after the
    /// stream reconnects. A pass that finished while the stream was down sent
    /// its pass-finished to nobody, so it is dropped once the pass list shows
    /// it finished or the run is gone. One still running keeps what it has
    /// streamed so far, rather than blanking on every drop.
    public mutating func reconcile(state: HeadsDownState?, passes: [HeadsDownPass]?) {
        guard let id = pass?.passId else { return }
        if let state, state.run == nil {
            pass = nil
        } else if let row = passes?.first(where: { $0.id == id }), row.finishedAt != nil {
            pass = nil
        }
    }
}

// MARK: - The run header

/// What heads-down mode is doing right now, for the logo in the header.
public enum HeadsDownAgentState: Sendable, Equatable {
    case working, sleeping, off

    public var label: String {
        switch self {
        case .working: return "Heads down is working"
        case .sleeping: return "Heads down is sleeping"
        case .off: return "Heads down is off"
        }
    }

    /// With no next pass scheduled yet, the first one is starting; a paused run sleeps.
    public init(state: HeadsDownState, working: Bool) {
        guard let run = state.run else {
            self = .off
            return
        }
        self = run.pausedAt == nil && (working || state.nextPassAt == nil) ? .working : .sleeping
    }
}

/// Whether asking for a pass now could start one: not during a pass, while
/// paused, or past the daily limit.
public func canWakeHeadsDown(state: HeadsDownState, working: Bool) -> Bool {
    guard let run = state.run, run.pausedAt == nil, !working else { return false }
    return !state.dailyLimitReached
}

/// The header's line about what happens next.
public enum NextPass: Sendable, Equatable {
    case paused
    case working
    case limitReached
    case sleepingUntil(Date)
    case noneBeforeStop
    case starting

    public init(state: HeadsDownState, run: HeadsDownRun, working: Bool) {
        if run.pausedAt != nil {
            self = .paused
        } else if working {
            self = .working
        } else if state.dailyLimitReached {
            self = .limitReached
        } else if let next = state.nextPassAt.flatMap(parseISODate) {
            self = .sleepingUntil(next)
        } else if state.lastPass != nil, run.stopAt != nil {
            // The server leaves out a next pass that would come after the stop time.
            self = .noneBeforeStop
        } else {
            self = .starting
        }
    }

    public func text(time: (Date) -> String) -> String {
        switch self {
        case .paused: return "No passes until you resume it. Its streams and questions are kept."
        case .working: return "Working now"
        case .limitReached: return "Reached today's pass limit. It starts again after midnight."
        case .sleepingUntil(let at): return "Sleeping until \(time(at))"
        case .noneBeforeStop: return "No more passes before it stops"
        case .starting: return "Starting its first pass"
        }
    }
}

extension HeadsDownState {
    /// No pass runs until midnight once today's limit is reached.
    public var dailyLimitReached: Bool {
        maxPassesPerDay.map { passesToday >= $0 } ?? false
    }

    /// The header's count of today's passes, with the limit when there is one.
    public var passesTodayLine: String {
        "Passes today: \(passesToday)" + (maxPassesPerDay.map { " of \($0)" } ?? "")
    }
}

/// Hour and minute from "HH:MM" (one-digit parts allowed). Nil when malformed or out of range.
public func parseHHMM(_ value: String) -> (hour: Int, minute: Int)? {
    let parts = value.split(separator: ":", omittingEmptySubsequences: false)
    guard parts.count == 2, let hour = Int(parts[0]), let minute = Int(parts[1]),
          (0..<24).contains(hour), (0..<60).contains(minute) else { return nil }
    return (hour, minute)
}

/// The next time the clock reads `hhmm` ("19:00"), as an ISO timestamp:
/// today, or tomorrow once today's has passed. Nil for a malformed time.
/// Tomorrow is a calendar day, so a DST change overnight keeps the wall time.
public func nextOccurrence(_ hhmm: String, now: Date = Date(), calendar: Calendar = .current) -> String? {
    guard let time = parseHHMM(hhmm),
          var at = calendar.date(bySettingHour: time.hour, minute: time.minute, second: 0, of: now)
    else { return nil }
    if at <= now {
        guard let tomorrow = calendar.date(byAdding: .day, value: 1, to: calendar.startOfDay(for: now)),
              let next = calendar.date(bySettingHour: time.hour, minute: time.minute, second: 0, of: tomorrow)
        else { return nil }
        at = next
    }
    return ISO8601DateFormatter().string(from: at)
}

/// "HH:MM" for a time of day, as the stop-time and working-hours fields send it.
public func hhmm(_ date: Date, calendar: Calendar = .current) -> String {
    let c = calendar.dateComponents([.hour, .minute], from: date)
    return String(format: "%02d:%02d", c.hour ?? 0, c.minute ?? 0)
}

/// A date on `reference`'s day at "HH:MM", for a time picker. Nil when malformed.
public func dateForHHMM(_ value: String, on reference: Date = Date(), calendar: Calendar = .current) -> Date? {
    guard let time = parseHHMM(value) else { return nil }
    return calendar.date(bySettingHour: time.hour, minute: time.minute, second: 0, of: reference)
}

// MARK: - Passes

/// The sleep reasons the server records for a pass cut short on purpose (`heads_down/pass.rs`).
private let stoppedByUser = "stopped by you"
private let reachedStopTime = "reached the stop time"

public func describeSleep(_ pass: HeadsDownPass) -> String? {
    if pass.sleepReason == stoppedByUser { return "Stopped by you" }
    if pass.sleepReason == reachedStopTime { return "Stopped at the stop time" }
    guard let minutes = pass.sleepMinutes else { return nil }
    let reason = pass.sleepReason.map { " (\($0))" } ?? ""
    return "Then slept \(formatMinutes(minutes)) min\(reason)"
}

private func formatMinutes(_ m: Double) -> String {
    m == m.rounded() ? String(Int(m)) : String(m)
}

public func describeCalls(_ pass: HeadsDownPass) -> String? {
    guard let count = pass.callCount, count > 0 else { return nil }
    let calls = pass.failedCalls ?? []
    let noResult = calls.filter { $0.noResult == true }.count
    return callTally(count, failed: calls.count - noResult, noResult: noResult)
}

private func callTally(_ count: Int, failed: Int, noResult: Int) -> String {
    [
        "\(count) tool call\(count == 1 ? "" : "s")",
        failed > 0 ? "\(failed) failed" : nil,
        noResult > 0 ? "\(noResult) with no result" : nil,
    ].compactMap { $0 }.joined(separator: " · ")
}

/// A failed call's line: its server and name, and why.
public func describeFailedCall(_ call: HeadsDownFailedCall) -> String {
    let name = (call.server.map { "\($0)/" } ?? "") + call.name
    if call.noResult == true { return "\(name): no result" }
    return call.error.map { "\(name): \($0)" } ?? name
}

/// The folded tool calls behind something Yarvis said.
public func describeCalls(_ message: HeadsDownYarvisMessage) -> String {
    callTally(message.callCount, failed: message.failedCallCount, noResult: message.noResultCallCount)
}

/// How a question in the conversation was settled, or where to answer it.
public func describeQuestionAnswer(_ q: HeadsDownQuestion) -> String {
    switch q.status {
    case "open": return "Waiting for your answer under Needs you"
    case "dismissed": return "Dismissed"
    default:
        if let choice = q.choice, let answer = q.answer, !answer.isEmpty, answer != choice {
            return "You answered: \(choice) (\(answer))"
        }
        return "You answered: \(q.choice ?? q.answer ?? "")"
    }
}

/// What happens to a reply once it is sent, shown under the reply box.
public func headsDownReplyHint(_ conversation: HeadsDownConversation?) -> String {
    let off = conversation.map { $0.run?.status != "active" } ?? false
    let when = off ? "Heads-down mode is off, so this waits for the next run." : "The next pass reads this."
    return "\(when) A reply doesn't approve anything waiting for you: answer that under Needs you."
}

/// The passes that have finished; the one in flight shows live instead.
public func finishedPasses(_ passes: [HeadsDownPass]) -> [HeadsDownPass] {
    passes.filter { $0.finishedAt != nil }
}

/// The link under the Overview's recent passes to the rest, on History.
public func earlierPassesLabel(_ hidden: Int) -> String {
    "Show \(hidden) earlier pass\(hidden == 1 ? "" : "es")"
}

// MARK: - Work streams

public func workStreamStatusLabel(_ status: String) -> String {
    switch status {
    case "active": return "Moving"
    case "waiting-on-user": return "Waiting on you"
    case "waiting-on-others": return "Waiting on others"
    case "done": return "Done"
    case "dropped": return "Dropped"
    default: return status
    }
}

/// A watch waits for a condition the user asked to hear about, rather than work to push.
public func isWatch(_ stream: WorkStream) -> Bool { stream.kind == "watch" }

/// The stages a ship stream goes through, in order. Mirrors the server's `ShipStage`.
public let shipStages = ["ci", "reviewer", "feedback", "staging_test", "merge", "deploy", "monitor_deploy",
                         "monitor_production", "test_production", "done"]

/// Mirrors `stage_label` in the server's `features/work_streams/ship.rs`, which titles its attention items.
public func shipStageLabel(_ stage: String) -> String {
    switch stage {
    case "ci": return "CI"
    case "reviewer": return "Reviewer"
    case "feedback": return "Review feedback"
    case "staging_test": return "Staging test"
    case "merge": return "Merge"
    case "deploy": return "Deploy"
    case "monitor_deploy": return "Watch deploy"
    case "monitor_production": return "Watch production"
    case "test_production": return "Production test"
    case "done": return "Done"
    default: return stage
    }
}

/// One stage as a ship stream's card shows it.
public struct ShipStageChip: Sendable, Equatable, Identifiable {
    public enum Style: Sendable, Equatable {
        case failed, current, done, skipped, pending
    }

    public var stage: String
    /// `done`, `skipped`, `failed`, `current` or `pending`.
    public var status: String
    public var isCurrent: Bool

    public var id: String { stage }

    public var label: String {
        let name = shipStageLabel(stage)
        return status == "skipped" || status == "failed" ? "\(name) (\(status))" : name
    }

    /// A failed stage looks failed even while the stream is still at it.
    public var style: Style {
        if status == "failed" { return .failed }
        if isCurrent { return .current }
        switch status {
        case "done": return .done
        case "skipped": return .skipped
        default: return .pending
        }
    }
}

/// A ship stream's stages in order: where it is, and how each finished one went.
public func shipStageChips(_ ship: WorkStreamShip) -> [ShipStageChip] {
    shipStages.filter { $0 != "done" }.map { stage in
        let isCurrent = ship.stage == stage
        return ShipStageChip(stage: stage, status: ship.stages[stage]?.status ?? (isCurrent ? "current" : "pending"),
                             isCurrent: isCurrent)
    }
}

public func reviewGateLine(_ ship: WorkStreamShip) -> String? {
    ship.reviewGate.map {
        "Review gate \($0.result == "met" ? "met" : "overridden") at \($0.headSha.prefix(7)): \($0.note)"
    }
}

/// When the production watch ends, only while the stream is at that stage.
public func productionWatchEnd(_ ship: WorkStreamShip) -> String? {
    ship.stage == "monitor_production" ? ship.monitorUntil : nil
}

public func lastShipLogLine(_ ship: WorkStreamShip) -> String? {
    ship.log.last.map { "Last logged (\(shipStageLabel($0.stage))): \($0.text)" }
}

/// What a stream's card offers for its PR's safe-to-ship mark.
public enum SafeToShipControl: Sendable, Equatable {
    case mark
    /// Marked at this commit, shortened.
    case marked(sha: String)
}

/// What marking a PR safe to ship does. Names the PR, since a stream's title may not match it.
public func markSafeToShipHelp(_ ship: WorkStreamShip) -> String {
    "Lets heads-down mode merge and deploy \(ship.prName)'s current commit without asking"
}

/// What the user is asked before a PR is marked safe to ship at `headSha`.
public struct SafeToShipConfirmation: Sendable, Equatable, Identifiable {
    public let title: String
    public let message = "Lets heads-down mode merge and deploy this commit without asking."
    public let headSha: String
    public let commitLabel: String
    /// The commit's page. Nil when `headSha` isn't a commit's hash.
    public let commitUrl: URL?

    public var id: String { headSha }

    public init(ship: WorkStreamShip, headSha: String) {
        let short = headSha.prefix(7)
        title = "Mark \(ship.prName) safe to ship at \(short)?"
        self.headSha = headSha
        commitLabel = "View commit \(short)"
        let isHash = !headSha.isEmpty && headSha.allSatisfy { $0.isASCII && $0.isHexDigit }
        // Azure DevOps shows a commit under its repo, not under the PR.
        let azurePr = ship.url.range(of: #"/pullrequest/\d+$"#, options: .regularExpression)
        let page = azurePr.map { "\(ship.url[..<$0.lowerBound])/commit" } ?? "\(ship.url)/commits"
        commitUrl = isHash ? URL(string: "\(page)/\(headSha)") : nil
    }
}

/// Nil when the stream ships no PR, or has finished.
public func safeToShipControl(_ stream: WorkStream) -> SafeToShipControl? {
    guard let ship = stream.ship, ship.stage != "done", !["done", "dropped"].contains(stream.status) else { return nil }
    return ship.safeToShip.map { .marked(sha: String($0.headSha.prefix(7))) } ?? .mark
}

/// Who a message in the conversation is from, naming the stream a comment was left on.
public func messageAuthor(_ message: HeadsDownMessage) -> String {
    message.streamTitle.map { "You on \($0)" } ?? "You"
}

/// Where a comment stands: read by a pass, or what it is still waiting for.
public func commentReadState(_ comment: HeadsDownMessage, streamPaused: Bool) -> String {
    if comment.seenAt != nil { return "read" }
    return streamPaused ? "waits until you resume this" : "not read yet"
}

/// A link's one-line label: what it is and what was last seen of it. A
/// workspace with no title of its own goes by its current name.
public func workStreamLinkLabel(_ link: WorkStreamLink, workspaceNames: [String: String],
                                date: (Date) -> String) -> String {
    let kind: String
    let fallback: String?
    switch link.ref {
    case .ticket(let key, _):
        kind = "ticket"
        fallback = key
    case .workspace(let id):
        kind = "workspace"
        fallback = workspaceNames[id.lowercased()]
    case .pr(let url):
        kind = "pr"
        fallback = url
    case .message(let conversation):
        kind = "message"
        fallback = conversation
    case .reviewRequest(let conversation, let sentAt):
        kind = "review request, sent \(parseISODate(sentAt).map(date) ?? sentAt)"
        fallback = conversation
    case .other(let k):
        kind = k
        fallback = nil
    }
    let name = link.title ?? fallback
    let head = name.map { "\(kind): \($0)" } ?? kind
    return head + (link.state.map { " · \($0)" } ?? "")
}

/// Where clicking a link goes, when it goes anywhere.
public enum WorkStreamLinkTarget: Equatable, Sendable {
    case workspace(String)
    case web(URL)
}

public func workStreamLinkTarget(_ link: WorkStreamLink) -> WorkStreamLinkTarget? {
    switch link.ref {
    case .workspace(let id): return .workspace(id)
    case .pr(let url): return URL(string: url).map(WorkStreamLinkTarget.web)
    case .ticket(_, let url): return url.flatMap(URL.init(string:)).map(WorkStreamLinkTarget.web)
    default: return nil
    }
}

/// True while a stream's "not before" time is still ahead.
public func isSnoozed(_ stream: WorkStream, now: Date = Date()) -> Bool {
    stream.wakeAt.flatMap(parseISODate).map { $0 > now } ?? false
}

// MARK: - Routines

/// `everyMinutes` back in the `30m`/`3h`/`1d` form the file was written in.
public func routineCadence(_ minutes: Int) -> String {
    if minutes > 0, minutes % (24 * 60) == 0 { return "every \(minutes / (24 * 60))d" }
    if minutes > 0, minutes % 60 == 0 { return "every \(minutes / 60)h" }
    return "every \(minutes)m"
}

/// How often it runs, and when it is allowed to: "every 3h, working hours, skip at night".
public func describeCadence(_ r: HeadsDownRoutine) -> String {
    var parts = [r.once ? "once" : routineCadence(r.everyMinutes)]
    if r.workingHoursOnly { parts.append("working hours") }
    if r.nightShift != "run" { parts.append("\(r.nightShift) at night") }
    return parts.joined(separator: ", ")
}

/// Where a routine stands, in words, and the chip's colour.
public struct HeadsDownRoutineStatus: Sendable, Equatable {
    public enum Tone: Sendable, Equatable { case next, due, waiting, off }

    public var label: String
    public var tone: Tone

    public init(_ label: String, _ tone: Tone) {
        self.label = label
        self.tone = tone
    }
}

/// On the next pass, waiting and why, or off and why. `relative` words a
/// time as "in 2 hours". The checks run in the web page's order.
public func routineStatus(_ r: HeadsDownRoutine, relative: (Date) -> String) -> HeadsDownRoutineStatus {
    if !r.enabled {
        if r.switchedTo == false { return .init("Turned off", .off) }
        return r.source == "builtin" ? .init("Off: ships turned off", .off) : .init("Off in your file", .off)
    }
    let due = r.dueAt.flatMap(parseISODate).map(relative)
    if r.nextPass { return .init("Runs on the next pass", .next) }
    if r.queued { return .init("Due, waiting for a free slot", .due) }
    if r.heldBy == "working-hours" { return .init("Waits for working hours", .waiting) }
    if r.heldBy == "night-shift" { return .init("Skipped during night shift", .waiting) }
    if r.heldBy == "retry" { return .init("Didn't finish last time; tries again \(due ?? "")", .due) }
    if r.dueAt != nil { return .init("Due \(due ?? "")", .waiting) }
    return .init("Done", .off)
}

/// The line over the routine list: what the next pass runs, or why none do.
public enum HeadsDownRoutineSummary: Sendable, Equatable {
    /// Routines per pass is 0.
    case noneRun
    case next(line: String, limit: String)

    public init(_ data: HeadsDownRoutines) {
        guard data.maxRoutinesPerPass > 0 else {
            self = .noneRun
            return
        }
        let next = data.routines.filter(\.nextPass).map(\.name)
        self = .next(
            line: next.isEmpty ? "Nothing is due for the next pass." : "Next pass runs: \(next.joined(separator: ", ")).",
            limit: "Up to \(data.maxRoutinesPerPass) per pass, most overdue first.")
    }

    public static let noneRunWarning = "Routines per pass is 0 in Settings, so none of them run."
}

/// The warning that no routine runs while heads-down mode is off. `running`
/// is nil until the state loads, so the warning doesn't flash meanwhile.
public func routinesOffWarning(running: Bool?) -> String? {
    running == false
        ? "Heads-down mode is off, so no routine runs until you start it or tick Always on in the web app's Settings."
        : nil
}

/// The add form's comma-separated tool names.
public func parseRoutineTools(_ text: String) -> [String] {
    text.split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
}

// MARK: - The model line

/// Which model passes run on, and whether that is the saved choice or the default chat model.
public func headsDownModelLine(_ model: HeadsDownPassModel?) -> String {
    guard let model else { return "Model: none available. Add a provider key in Settings." }
    let source = model.source == "saved" ? "set in Settings" : "the default chat model"
    return "Model: \(model.model) (\(model.provider), \(source))"
}

// MARK: - Questions

private let headsDownQuestionPrefix = "heads-down:"

/// The heads-down question an attention item stands for, or nil for any other
/// item. A coding agent's `ask_user` can pick its own session key, so its
/// `question` items never count, however their key reads.
public func headsDownQuestionId(_ item: AttentionItem) -> String? {
    guard item.isHeadsDown, let key = item.sessionKey else { return nil }
    let id = String(key.dropFirst(headsDownQuestionPrefix.count))
    return id.isEmpty ? nil : id
}

/// The dialog's order: the question the user clicked first, the rest oldest first.
public func orderQuestions(_ open: [HeadsDownQuestion], first: String?) -> [HeadsDownQuestion] {
    let oldestFirst = open.sorted { $0.createdAt < $1.createdAt }
    return oldestFirst.filter { $0.id == first } + oldestFirst.filter { $0.id != first }
}

/// An approved call whose tool couldn't be allowed for good.
public struct ToolAllowError: Equatable, Sendable {
    /// `mcp:<server>:<tool>`.
    public var tool: String
    /// Says the tool still asks, and why.
    public var message: String

    /// The tool was allowed since, from a later approval or another client, so it no longer asks.
    public func isSettled(by allowed: [HeadsDownAllowedTool]) -> Bool {
        allowed.contains { $0.id == tool }
    }
}

// MARK: - What the cards show

/// Everything that decides what the question cards say and where they sit. A
/// click counts only once this has stayed the same for a moment. Text the user
/// is typing is left out, since waiting again on every keystroke would keep
/// the buttons off.
public struct QuestionCardsShown: Equatable, Sendable {
    var questions: [HeadsDownQuestion]
    /// The header above the cards; its focus, pause and stop time set its height.
    var stateLoaded: Bool
    var run: HeadsDownRun?
    var model: HeadsDownPassModel?
    var loadError: String?
    var allowError: String?
    /// What the header and the cards show beyond the lists, such as an error or
    /// an open comment box, by what it is on.
    var cardDetails: [String: String]
    var workspaceNames: [String: String]

    public init(questions: [HeadsDownQuestion], state: HeadsDownState?, loadError: String?, allowError: String?,
                cardDetails: [String: String], workspaceNames: [String: String]) {
        self.questions = questions
        stateLoaded = state != nil
        run = state?.run
        model = state?.model
        self.loadError = loadError
        self.allowError = allowError
        self.cardDetails = cardDetails
        self.workspaceNames = workspaceNames
    }
}

/// The same for the work streams, which sit under the question cards and the auto-approvals.
public struct StreamCardsShown: Equatable, Sendable {
    var cards: QuestionCardsShown
    var approvals: [HeadsDownQuestion]
    var streams: [WorkStream]

    public init(cards: QuestionCardsShown, approvals: [HeadsDownQuestion], streams: [WorkStream]) {
        self.cards = cards
        self.approvals = approvals
        // `updatedAt` isn't on the card, and a pass moves it without changing what the card says.
        self.streams = streams.map { stream in
            var shown = stream
            shown.updatedAt = ""
            return shown
        }
    }
}

// MARK: - Merges

/// The merge an attention item announces, if it is a heads-down merge alert.
public func mergeAnnouncement(of item: AttentionItem) -> MergeAnnouncement? {
    guard item.source == "system", item.sessionKey?.hasPrefix("heads-down-merge:") == true,
          let merge = item.payload?["headsDownMerge"],
          let risk = merge["risk"]?.stringValue.flatMap(MergeRisk.init(rawValue:))
    else { return nil }
    let number: Int?
    switch merge["number"] {
    case .number(let n)?: number = Int(n)
    case .null?: number = nil
    default: return nil
    }
    return MergeAnnouncement(repo: merge["repo"]?.stringValue ?? "", number: number,
                             title: merge["title"]?.stringValue, risk: risk,
                             why: merge["why"]?.stringValue ?? "")
}

/// The held merge an attention item asks about, if it is one.
public func mergeReview(of item: AttentionItem) -> MergeReview? {
    guard item.source == "system", item.kind == "permission",
          item.sessionKey?.hasPrefix(headsDownQuestionPrefix) == true,
          let review = item.payload?["headsDownMergeReview"],
          let data = try? JSONEncoder().encode(review)
    else { return nil }
    return try? JSONDecoder().decode(MergeReview.self, from: data)
}

/// The exact call approving a held merge would let run, read from its open
/// question, since the attention item doesn't carry it.
public enum HeldCall: Equatable, Sendable {
    /// `args` is nil when the tool is called with no arguments.
    case call(tool: String, args: JSONValue?)
    /// It can't be shown, so it can't be approved either; says why.
    case unavailable(String)

    public init(questionId: String, in open: [HeadsDownQuestion]) {
        guard let question = open.first(where: { $0.id == questionId }) else {
            self = .unavailable("Heads-down mode isn't waiting on you any more.")
            return
        }
        guard let tool = question.action, !tool.isEmpty else {
            self = .unavailable("It doesn't say which tool it would call.")
            return
        }
        self = .call(tool: tool, args: question.toolArgs)
    }

    public var canApprove: Bool {
        if case .call = self { return true }
        return false
    }
}

extension MergeAnnouncement {
    /// What the alert is about: the PR, or the session an instruction goes to.
    public var label: String {
        guard let number else { return "A workspace's session" }
        return repo.isEmpty ? "#\(number)" : "\(repo)#\(number)"
    }

    /// What the alert says heads-down mode is doing. An instruction that
    /// mentions merging may not ask for a merge.
    public var heading: String {
        number == nil ? "Heads down is sending an instruction that mentions merging" : "Heads down is merging a PR"
    }
}

extension MergeRisk {
    /// The pass's own judgment, so the badge says whose it is.
    public var label: String {
        switch self {
        case .high: return "Heads down rates it high risk"
        case .medium: return "Heads down rates it medium risk"
        case .low: return "Heads down rates it low risk"
        case .unknown: return "Risk not assessed"
        }
    }
}

extension PrFeedback {
    /// Why the PR's workspace did or didn't act on the feedback.
    public var handoffNote: String {
        if handedOff { return "Its workspace was asked to address this feedback, and some is still open." }
        if workspaceId == nil { return "No workspace has this PR, so nobody was asked to address it." }
        if fromOutsiders {
            return "Some of it may be from people outside the repo, so its workspace wasn't asked to act on it."
        }
        return "Its workspace couldn't be asked to address this."
    }

    /// The note under the threads when there are more than the payload carries.
    public var moreThreadsNote: String? {
        let hidden = threadCount - threads.count
        if hidden > 0 { return "\(hidden) more unresolved thread\(hidden > 1 ? "s" : "") on the PR." }
        return threadsTruncated ? "The PR may have more threads that couldn't be loaded." : nil
    }
}

extension MergeReview {
    public var sendsInstruction: Bool { instruction != nil }

    public var heading: String {
        let whichPr = unchecked != nil ? "a PR it couldn't check for feedback" : "a PR with open feedback"
        return sendsInstruction
            ? "Heads down wants to send an instruction that mentions merging \(whichPr)"
            : "Heads down wants to merge \(whichPr)"
    }

    public var approveLabel: String { sendsInstruction ? "Approve sending it" : "Approve merge" }
    public var denyLabel: String { sendsInstruction ? "Review, don't send" : "Review, don't merge" }

    public var accessibilityLabel: String {
        sendsInstruction
            ? "Heads down wants to send an instruction about \(label)"
            : "Heads down wants to merge \(label)"
    }

    public var label: String {
        prs.first.map { "\($0.repo)#\($0.number)" } ?? "a PR"
    }

    /// The PR Review opens after denying, or nil when there is none it can
    /// name; the Heads down page has the merge then.
    public var reviewURL: URL? {
        prs.first.flatMap { gitHubPullRequestURL(repo: $0.repo, number: $0.number) }
    }
}

/// A GitHub PR's page. Merge feedback is only read for GitHub PRs
/// (`heads_down/merge_feedback.rs`), so a PR it names lives there.
public func gitHubPullRequestURL(repo: String, number: Int) -> URL? {
    let parts = repo.split(separator: "/", omittingEmptySubsequences: false)
    guard parts.count == 2, parts.allSatisfy({ !$0.isEmpty }),
          let owner = parts.first.map({ encodePathSegment(String($0)) }),
          let name = parts.last.map({ encodePathSegment(String($0)) })
    else { return nil }
    return URL(string: "https://github.com/\(owner)/\(name)/pull/\(number)")
}

/// The page of an attention item's `{"type":"pr"}` target.
public func gitHubPullRequestURL(navTarget: JSONValue?) -> URL? {
    guard navTarget?["type"]?.stringValue == "pr", let owner = navTarget?["owner"]?.stringValue,
          let repo = navTarget?["repo"]?.stringValue, case .number(let n)? = navTarget?["number"]
    else { return nil }
    return gitHubPullRequestURL(repo: "\(owner)/\(repo)", number: Int(n))
}

extension FeedbackThread {
    /// The thread's header line: who, where, and how much followed.
    public var heading: String {
        var s = "Reviewer comment from \(author)"
        if let path { s += " on \(path)" + (line.map { ":\($0)" } ?? "") }
        if outdated { s += " (outdated)" }
        if replies > 0 { s += " · \(replies) repl\(replies == 1 ? "y" : "ies")" }
        return s
    }
}

// MARK: - Workspace mentions in plain text

public enum MentionSegment: Equatable, Sendable {
    case text(String)
    case workspace(id: String, name: String)
}

/// Splits plain text around the ids of known workspaces.
public func splitWorkspaceMentions(_ text: String, names: [String: String]) -> [MentionSegment] {
    let ns = text as NSString
    var segments: [MentionSegment] = []
    var last = 0
    for mention in WorkspaceMentionMatcher.plain.mentions(in: text, names: names) {
        if mention.range.location > last {
            segments.append(.text(ns.substring(with: NSRange(location: last, length: mention.range.location - last))))
        }
        segments.append(.workspace(id: mention.id, name: mention.name))
        last = mention.range.location + mention.range.length
    }
    if last < ns.length { segments.append(.text(ns.substring(from: last))) }
    return segments
}

// MARK: - Links in pass text

/// What a link in agent-written text does. The text can quote what a pass read
/// (an issue, a PR comment), so it doesn't get to move the app around: only
/// workspace links, which the app writes for ids it knows and which only
/// navigate, open in the app. http(s) opens in the browser; anything else is inert.
public func headsDownLinkAction(_ url: URL) -> ChatLinkAction {
    if case .workspace? = YarvisPlace(url) { return .openPlace(url) }
    return chatLinkAction(url, fromUntrusted: true)
}

// MARK: - Pop-ups

/// What heads-down mode shows over the current page. A held merge goes first,
/// since it waits on the user's answer; then merges it made, newest first;
/// then the questions dialog the user opened.
public enum HeadsDownPopup: Identifiable, Equatable, Sendable {
    case review(AttentionItem, MergeReview, remaining: Int)
    case merge(AttentionItem, MergeAnnouncement, remaining: Int)
    case questions

    public var id: String {
        switch self {
        case .review(let item, _, _): return "review:\(item.id)"
        case .merge(let item, _, _): return "merge:\(item.id)"
        case .questions: return "questions"
        }
    }

    /// `items` are the bell's pending items, newest first. Held merges the
    /// user put away (`deferred`) are skipped.
    public static func choose(items: [AttentionItem], deferred: Set<String>, questionsOpen: Bool) -> HeadsDownPopup? {
        let reviews = items.compactMap { item in
            deferred.contains(item.id) ? nil : mergeReview(of: item).map { (item, $0) }
        }
        if let (item, review) = reviews.first { return .review(item, review, remaining: reviews.count - 1) }
        let merges = items.compactMap { item in mergeAnnouncement(of: item).map { (item, $0) } }
        if let (item, merge) = merges.first { return .merge(item, merge, remaining: merges.count - 1) }
        return questionsOpen ? .questions : nil
    }
}

// MARK: - The question dialog

/// The question dialog's list: the clicked question first, then each other
/// open one, until none are left.
public struct HeadsDownQuestionFlow: Equatable, Sendable {
    /// The question the user clicked.
    public let firstId: String?
    /// Nil until the first load lands.
    public private(set) var questions: [HeadsDownQuestion]?
    public private(set) var error: String?
    /// The front question was answered and the list is being read again; its
    /// card stays on screen, inert, until then.
    public private(set) var reloading = false
    /// Why a tool the user just allowed still asks. Its question is gone by then, so the dialog says it.
    public private(set) var allowError: ToolAllowError?

    public enum Load: Equatable, Sendable {
        case loaded([HeadsDownQuestion])
        case failed(String)
    }

    public init(firstId: String?) {
        self.firstId = firstId
    }

    public var current: HeadsDownQuestion? { questions?.first }

    public mutating func answered(allowError: ToolAllowError? = nil) {
        reloading = true
        self.allowError = allowError
    }

    /// Applies a load. True when an answer left nothing open or to say, so the dialog closes.
    public mutating func apply(_ load: Load) -> Bool {
        let afterAnswer = reloading
        reloading = false
        switch load {
        case .loaded(let open):
            questions = orderQuestions(open, first: firstId)
            error = nil
            return afterAnswer && open.isEmpty && allowError == nil
        case .failed(let message):
            error = message
            // At least stop offering the question just answered.
            if afterAnswer, questions?.isEmpty == false { questions?.removeFirst() }
            return false
        }
    }
}

// MARK: - Settings

/// Which provider and model passes run on, checked against the chat catalogue.
public struct HeadsDownModelChoice: Sendable, Equatable {
    public var provider: String?
    public var model: String?
    /// Nil until the catalogue loads, so a saved model isn't called unavailable meanwhile.
    public var providers: [ProviderInfo]?

    public init(provider: String?, model: String?, providers: [ProviderInfo]?) {
        self.provider = provider
        self.model = model
        self.providers = providers
    }

    public func models(for provider: String?) -> [ModelInfo] {
        providers?.first { $0.id == provider }?.models ?? []
    }

    /// A saved provider the catalogue no longer lists, kept in the picker so
    /// it doesn't claim a different one than passes are set to use.
    public var providerMissing: Bool {
        provider != nil && !(providers?.contains { $0.id == provider } ?? false)
    }

    public var modelMissing: Bool {
        model != nil && !models(for: provider).contains { $0.id == model }
    }

    /// A pass on a model it can't resolve fails rather than falling back to the default.
    public var stale: Bool {
        guard let providers else { return false }
        return providerMissing || modelMissing || providers.contains { $0.id == provider && !$0.available }
    }

    /// Picking a provider picks its first model; one with no models means the default.
    public func picking(provider newProvider: String?) -> (provider: String?, model: String?) {
        guard let newProvider, let first = models(for: newProvider).first else { return (nil, nil) }
        return (newProvider, first.id)
    }
}

extension WorkingHours {
    /// Adds or removes a day, keeping the list sorted.
    public func toggling(day: Int) -> WorkingHours {
        var next = self
        next.days = days.contains(day) ? days.filter { $0 != day } : (days + [day]).sorted()
        return next
    }
}

/// The words a denial carries to the next pass as the user's directions, or
/// nil when they typed none.
public func denialDirections(_ text: String) -> String? {
    let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? nil : trimmed
}

// MARK: - Review stream

extension ReviewStream.Slot {
    /// What review prep is doing with the PR, as `ReviewStream.tsx` words it.
    public var stateLabel: String {
        switch state {
        case "queued": return "waiting for a check slot"
        case "verifying": return "being verified"
        case "ready": return "ready for review"
        case "needs-go-ahead": return "needs your go-ahead"
        default: return state
        }
    }

    /// The verification report's risk, in words as the web's `RiskBadge` has it.
    public var riskLabel: String? {
        switch risk {
        case "high": return "High risk"
        case "medium": return "Medium risk"
        case "low": return "Low risk"
        default: return nil
        }
    }
}

extension ReviewStream {
    /// The Overview shows the stream only when something is in it.
    public var isEmpty: Bool { slots.isEmpty && backlog.isEmpty }

    /// The stream's first line: how full the slots are and what waits behind them.
    public var summary: String {
        "\(slots.count) of \(maxReady) prepared"
            + (slots.count > maxReady ? " (a stack started past the limit)" : "")
            + " · \(backlog.count) in the backlog"
    }
}

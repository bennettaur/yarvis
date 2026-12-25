import Foundation

// Where a run stands and what it waits on, as the web's `factory/board.ts`.

/// The Factory board's columns, in the order a run moves through them.
public enum FactoryColumn: String, CaseIterable, Sendable, Identifiable {
    case queued, refine, criteriaReview, gateA, breakdown, gateB, building, prReview, fixing, shipping, integration
    case gateC, finished

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .queued: return "Queued"
        case .refine: return "Refine"
        case .criteriaReview: return "Criteria review"
        case .gateA: return "Gate A"
        case .breakdown: return "Breakdown"
        case .gateB: return "Gate B"
        case .building: return "Building"
        case .prReview: return "PR review"
        case .fixing: return "Fix rounds"
        case .shipping: return "Shipping"
        case .integration: return "Final check"
        case .gateC: return "Gate C"
        case .finished: return "Done or failed"
        }
    }
}

/// How a status is coloured; the view picks the colour.
public enum FactoryTone: Sendable, Equatable {
    case waiting, working, good, bad, over
}

extension FactoryRunStatus {
    public var label: String {
        switch self {
        case .queued: return "Queued"
        case .building: return "Building"
        case .prOpen: return "Shipping"
        case .merged: return "Merged"
        case .closed: return "PR closed"
        case .handedOff: return "Handed to you"
        case .failed: return "Failed"
        case .cancelled: return "Cancelled"
        case .unknown: return "Unknown"
        }
    }

    public var tone: FactoryTone {
        switch self {
        case .queued, .handedOff, .unknown: return .waiting
        case .building: return .working
        case .prOpen, .merged: return .good
        case .failed: return .bad
        case .closed, .cancelled: return .over
        }
    }
}

extension FactoryStage {
    /// A building run's label says where it is.
    public var label: String {
        switch self {
        case .refine: return "Refining"
        case .criteriaReview: return "Checking criteria"
        case .gateA: return "Criteria to approve"
        case .breakdown: return "Splitting into tickets"
        case .breakdownReview: return "Checking tickets"
        case .gateB: return "Tickets to approve"
        case .buildQueued: return "Starting build"
        case .build, .unknown: return "Building"
        case .prReview: return "Reviewing the PR"
        case .integration: return "Final check"
        case .gateC: return "Ready to sign off"
        }
    }
}

extension FactoryRequestPurpose {
    /// How a request reads on a card, before ": you".
    var shortLabel: String {
        switch self {
        case .question: return "Question"
        case .blocked: return "Blocked"
        case .unreported: return "No report"
        case .gate: return "Gate A"
        case .gateB: return "Gate B"
        case .gateC: return "Gate C"
        case .vagueRefine: return "Vague ticket"
        case .reviewFailed: return "Plan check failed"
        case .publishFailed: return "Publish failed"
        case .prReviewUnresolved: return "PR review"
        case .prReviewFailed: return "PR review failed"
        case .shipStalled: return "Ship stream stalled"
        case .prClosed: return "PR closed"
        case .streamDropped: return "Ship stream gone"
        case .prHeadChanged: return "PR changed"
        case .fedConfirm: return "Start fed ticket"
        case .approvePr: return "Approve the PR"
        case .appPrUnpublished: return "PR has commits the factory didn't publish"
        case .appChecksFailed: return "CI failed"
        case .appHeadMoved: return "PR moved after your approval"
        case .appMergeRefused: return "GitHub refused the merge"
        case .appMergeBlocked: return "Merge stuck"
        case .unknown: return "Request"
        }
    }

    /// What an `app` run with an open PR is waiting on.
    var appPrLabel: String? {
        switch self {
        case .approvePr: return "Waiting for your approval"
        case .prClosed: return "PR closed on GitHub"
        case .prHeadChanged: return "PR changed after review"
        case .appPrUnpublished, .appChecksFailed, .appHeadMoved, .appMergeRefused, .appMergeBlocked: return shortLabel
        default: return nil
        }
    }
}

/// An `app` PR has no ship stream: Yarvis merges it once the user approves and
/// CI passes, so its label says which of those it waits on.
private func appPrState(_ open: FactoryRequestPurpose?, approved: Bool, markedReady: Bool) -> String {
    if let asked = open?.appPrLabel { return asked }
    if !approved { return "Waiting for your approval" }
    return markedReady ? "Approved, merging once CI passes" : "Approved, marking ready"
}

extension FactoryTicket {
    /// Where one ticket of a run with several is, given its open requests and
    /// all the run's tickets.
    public func label(open: [FactoryRequest] = [], in tickets: [FactoryTicket] = []) -> String {
        if replaced { return "\((status == .closed ? FactoryRunStatus.closed : .failed).label), replaced" }
        switch status {
        case .waiting: return "Waiting for the plan"
        case .buildQueued:
            let waits = unmerged(in: tickets)
            if !waits.isEmpty { return "Waiting for ticket \(waits.map(String.init).joined(separator: ", ")) to merge" }
            return number == nil ? FactoryStage.buildQueued.label : "Waiting to build"
        case .build: return FactoryStage.build.label
        case .prReview: return FactoryStage.prReview.label
        case .prOpen:
            if githubIdentity == "app" {
                return appPrState(open.first?.purpose, approved: approved, markedReady: markedReady)
            }
            return shipStage.map { "Shipping (\(shipStageLabel($0)))" } ?? FactoryRunStatus.prOpen.label
        case .merged, .closed, .handedOff, .failed, .cancelled, .unknown: return runStatus.label
        }
    }

    /// Numbers of the tickets a queued ticket still waits for. One that ended
    /// any way frees it: the server fails what waits for one that didn't merge,
    /// unless the user built it again since.
    func unmerged(in tickets: [FactoryTicket]) -> [Int] {
        let ended: [FactoryTicketStatus] = [.merged, .closed, .handedOff, .failed, .cancelled]
        let live = tickets.filter { !$0.replaced && !ended.contains($0.status) }.compactMap(\.number)
        return (dependsOn ?? []).filter(live.contains)
    }

    public var tone: FactoryTone {
        switch status {
        case .waiting: return .waiting
        case .buildQueued, .build, .prReview: return .working
        default: return runStatus.tone
        }
    }

    /// The statuses a ticket shares with a run have the same raw values.
    private var runStatus: FactoryRunStatus { FactoryRunStatus(rawValue: status.rawValue) ?? .unknown }
}

extension FactoryRun {
    /// False for a run with several tickets, which may each wait on
    /// something else.
    private var isAppPr: Bool { !hasManyTickets && status == .prOpen && githubIdentity == "app" }

    private var appPrLabel: String {
        appPrState(openRequestPurpose, approved: approvalReviewId != nil, markedReady: prReadyAt != nil)
    }

    public var statusLabel: String {
        if status == .building, let stage { return stage.label }
        if isAppPr { return appPrLabel }
        if status == .prOpen, let shipStage, !hasManyTickets { return "Shipping (\(shipStageLabel(shipStage)))" }
        return status.label
    }

    /// The PR reviewer's latest round, once it has sent the PR back. A run with
    /// several tickets has one only when every ticket still building is being fixed.
    private var fixRound: Int? {
        guard hasManyTickets else { return prReviews.map(\.round).max() }
        let rounds = currentTickets.filter { $0.status == .build }.map { ticket in
            prReviews.filter { $0.ticketId == ticket.id }.map(\.round).max() ?? 0
        }
        return rounds.allSatisfy { $0 > 0 } ? rounds.max() : nil
    }

    public var column: FactoryColumn {
        switch status {
        case .queued: return .queued
        case .prOpen: return .shipping
        case .building:
            switch stage {
            case .refine: return .refine
            case .criteriaReview: return .criteriaReview
            case .gateA: return .gateA
            case .breakdown, .breakdownReview: return .breakdown
            case .gateB: return .gateB
            case .prReview: return .prReview
            case .integration: return .integration
            case .gateC: return .gateC
            // A build after a PR review is the builder fixing what it found.
            case .build: return fixRound == nil ? .building : .fixing
            default: return .building
            }
        default: return .finished
        }
    }

    /// What a run waits on, in one line: the user when it has an open
    /// request, else whoever has it now.
    public func waitingOn(_ open: [FactoryRequest]) -> String {
        if isPaused {
            var running = self
            running.pausedAt = nil
            return open.isEmpty ? "Run paused" : "Run paused · \(running.waitingOn(open))"
        }
        if let first = open.first {
            let you = "\(first.purpose.shortLabel): you"
            return open.count > 1 ? "\(you) (+\(open.count - 1) more)" : you
        }
        switch column {
        // Read off the run, so it shows even before its Start request is filed.
        case .queued: return awaitingConfirm ? "Waiting for you to start" : "Waiting for a slot"
        case .refine: return "Planner writing criteria"
        case .criteriaReview: return "Checker reviewing criteria"
        case .gateA, .gateB, .gateC: return column.label
        case .breakdown: return stage == .breakdownReview ? "Checker reviewing tickets" : "Planner splitting the work"
        case .integration: return "Checker reading the merged code"
        case .building:
            if stage != .buildQueued { return "Builder working" }
            return currentTickets.contains { !$0.unmerged(in: tickets).isEmpty }
                ? "Tickets waiting for others to merge" : "Starting the build"
        case .prReview: return "Reviewer reading the PR"
        case .fixing: return "Builder fixing, round \(fixRound ?? 0)"
        case .shipping:
            if isAppPr { return appPrLabel }
            if let shipStage, !hasManyTickets { return "Ship stream: \(shipStageLabel(shipStage))" }
            return "Shipping"
        case .finished: return status.label
        }
    }
}

/// One swimlane of the board: a line and its runs.
public struct FactoryLane: Sendable, Equatable, Identifiable {
    /// The line's id, or empty for runs queued before lines.
    public var id: String
    public var name: String
    public var runs: [FactoryRun]
}

/// Runs grouped by line, in Settings' order. A run whose line was since
/// deleted keeps a lane under the name it was queued with.
public func factoryLanes(_ runs: [FactoryRun], lines: [FactoryLine]) -> [FactoryLane] {
    var lanes = lines.map { FactoryLane(id: $0.id, name: $0.name, runs: []) }
    for run in runs {
        let key = run.lineId ?? ""
        if let i = lanes.firstIndex(where: { $0.id == key }) {
            lanes[i].runs.append(run)
        } else {
            lanes.append(FactoryLane(id: key, name: run.lineName ?? "No line", runs: [run]))
        }
    }
    return lanes.filter { !$0.runs.isEmpty }
}

/// Which way a queued run can move. The server only swaps a run with a
/// neighbour of the same priority. Nil for a run that isn't queued.
public func factoryMoves(_ run: FactoryRun, in runs: [FactoryRun]) -> (up: Bool, down: Bool)? {
    guard run.status == .queued else { return nil }
    let peers = runs.filter { $0.status == .queued && $0.priority == run.priority }.map(\.id)
    guard let place = peers.firstIndex(of: run.id) else { return (false, false) }
    return (place > 0, place < peers.count - 1)
}

/// The counts above the board: runs building in all, and on each line.
public struct FactoryInFlightSummary: Sendable, Equatable {
    public struct LineCount: Sendable, Equatable, Identifiable {
        public var id: String
        public var text: String
        public var isOver: Bool
    }

    public var text: String
    public var isOver: Bool
    public var lines: [LineCount]

    public init(runs: [FactoryRun], lines: [FactoryLine], warningAt: Int?) {
        let building = runs.filter { $0.status == .building && $0.stage?.isPastBuilds != true }
        text = "\(building.count) building" + (warningAt.map { " (warning past \($0))" } ?? "")
        isOver = warningAt.map { building.count > $0 } ?? false
        self.lines = lines.map { line in
            let count = building.filter { $0.lineId == line.id }.count
            let warn = line.inFlight.mode == "warn" ? " (warn)" : ""
            return LineCount(id: line.id, text: "\(line.name): \(count)/\(line.inFlight.limit)\(warn)",
                             isOver: count > line.inFlight.limit)
        }
    }
}

/// Cuts text to a server limit, which counts Unicode scalars. A Swift
/// `Character` can hold several.
func clipScalars(_ text: String, to limit: Int) -> String {
    String(String.UnicodeScalarView(text.unicodeScalars.prefix(limit)))
}

/// The form that queues a ticket. Until the user picks, it queues on the
/// first line, for the first of that line's repos.
public struct FactoryQueueForm: Sendable, Equatable {
    public enum Kind: String, Sendable, CaseIterable {
        case issue, description
        public var label: String { self == .issue ? "GitHub issue" : "Description" }
    }

    /// The server's limits.
    public static let maxTitle = 256
    public static let maxDescription = 65_536

    public var lineId = ""
    public var repoId = ""
    public var kind = Kind.issue
    public var number = "" { didSet { number = number.filter { $0.isASCII && $0.isNumber } } }
    public var title = "" { didSet { title = clipScalars(title, to: Self.maxTitle) } }
    public var description = "" { didSet { description = clipScalars(description, to: Self.maxDescription) } }

    public init() {}

    public func line(_ lines: [FactoryLine]) -> FactoryLine? {
        lines.first { $0.id == lineId } ?? lines.first
    }

    /// A line only builds in its own repos, so the repo list follows the line.
    public func repos(_ lines: [FactoryLine], _ repos: [Repo]) -> [Repo] {
        guard let line = line(lines) else { return [] }
        return repos.filter { line.repos.contains($0.id) }
    }

    public func repo(_ lines: [FactoryLine], _ all: [Repo]) -> Repo? {
        let choices = repos(lines, all)
        return choices.first { $0.id == repoId } ?? choices.first
    }

    /// What Queue sends, or nil while there isn't enough to send.
    public var source: FactorySource? {
        switch kind {
        case .issue: return Int(number).map(FactorySource.issue)
        case .description:
            return title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? nil : .description(title: title, text: description)
        }
    }

    /// Empties what was queued and keeps the line, repo and kind for the next one.
    public mutating func clear() {
        number = ""
        title = ""
        description = ""
    }
}

/// The build time limit typed into the header, in minutes, or nil when there's
/// nothing valid to save. The server sets the 5 minute minimum. The 24 hour
/// maximum is the web form's.
func factoryTimeLimit(_ text: String, saved: Int) -> Int? {
    guard let minutes = Int(text.trimmingCharacters(in: .whitespaces)), (5...24 * 60).contains(minutes),
          minutes != saved else { return nil }
    return minutes
}

/// The time limit field in the header. A limit entered while something else
/// is saving waits its turn, and a save never replaces what was typed since.
public struct FactoryTimeLimitField: Sendable, Equatable {
    public var text = ""
    private var saved: Int?
    /// What was entered, while its save runs.
    private var saving: String?
    /// What was entered during another action.
    private var waiting: String?

    public init() {}

    /// What the field holds when nothing was typed since the last limit shown or entered.
    private var untouched: String? { saving ?? saved.map(String.init) }

    /// Takes the server's limit. Something typed over the last one stays, and
    /// so does the text while a limit saves, since a read may show the one
    /// before it. `finish` settles that.
    public mutating func show(saved minutes: Int) {
        if saved == nil || (saving == nil && text == untouched) { text = String(minutes) }
        saved = minutes
    }

    /// The user entered what's in the field. Returns the minutes to save now, if any.
    public mutating func submit(busy: Bool) -> Int? {
        guard !busy else {
            // Leaving an untouched field isn't entering a limit, and the
            // server's may have changed by the time this one is saved.
            waiting = text == untouched ? nil : text
            return nil
        }
        return start(text)
    }

    /// Another action ended. Returns the minutes that waited for it, if any.
    public mutating func submitWaiting() -> Int? {
        guard let entered = waiting else { return nil }
        waiting = nil
        return start(entered)
    }

    /// The save ended, whether or not it worked.
    public mutating func finish() {
        if let saving { settle(saving) }
        saving = nil
    }

    private mutating func start(_ entered: String) -> Int? {
        guard let saved, let minutes = factoryTimeLimit(entered, saved: saved) else {
            settle(entered)
            return nil
        }
        saving = entered
        return minutes
    }

    /// Shows the saved limit in place of `entered`, unless something else was typed since.
    private mutating func settle(_ entered: String) {
        if let saved, text == entered { text = String(saved) }
    }
}

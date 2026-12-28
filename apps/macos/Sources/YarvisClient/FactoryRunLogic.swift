import Foundation

// The wording and rules of the Factory page's requests and of a run's page,
// as the web's `FactoryRequests.tsx` and `FactoryRunPage.tsx`.

// MARK: Requests

extension FactoryRequest {
    /// The options the server knows by name. They mean something only with
    /// the purpose beside them: a session may offer a button of any name.
    static let approveOption = "Approve"
    private static let endingOptions = ["Fail the run", "Stop the run", "Leave the PR to me"]

    /// Shown when ending one ticket leaves the run's others going. The same
    /// words as `ENDS_ONE_TICKET` in the server's `factory/requests.rs`.
    public static let endsOneTicketText =
        "Ending it here ends only this ticket. The run's other tickets carry on, unless they build on it."

    /// Shown in place of an approval that a security key has to sign.
    public static let needsSignatureText =
        "This repo's factory PRs are approved with a security key. Security keys work in a browser, not in this app. Open Yarvis in your browser to approve it."

    public var isQuestion: Bool { kind == "question" }

    /// Gates A and B, where the user approves what the planner wrote.
    private var isPlanGate: Bool { purpose == .gate || purpose == .gateB }

    /// Whether the server refuses this option without the user's own words.
    public func needsText(_ option: String) -> Bool {
        switch purpose {
        case .gate, .gateB: return option == "Send back"
        case .vagueRefine: return option == "Answer and refine again"
        case .prReviewUnresolved: return option == "Fix again"
        default: return false
        }
    }

    /// Whose words the notes are.
    public var notesSpeaker: String? {
        switch purpose {
        case .gate, .gateB, .vagueRefine, .reviewFailed: return "The criteria checker says:"
        case .gateC: return "The final check says:"
        case .prReviewUnresolved, .prReviewFailed: return "The PR reviewer says:"
        default: return nil
        }
    }

    /// Who wrote the body. The title is always the app's.
    public var bodyLabel: String? {
        let speaker: String
        switch bodySource {
        case "builder": speaker = "The builder"
        case "planner": speaker = "The planner"
        default: return nil
        }
        if isQuestion { return "\(speaker) asks:" }
        return isPlanGate ? "\(speaker) wrote:" : "\(speaker) says:"
    }

    public var notePlaceholder: String {
        switch purpose {
        case .question: return "Write your own answer"
        case .gate, .gateB: return "What the planner should change (needed to send back)"
        case .gateC: return "Optional note, sent to whoever builds a fix"
        case .vagueRefine: return "What the ticket is missing (needed to refine again)"
        case .prReviewUnresolved: return "What the builder should fix (needed to fix again)"
        default: return "Optional note, sent with your choice"
        }
    }

    /// The ending options speak of the run, so with several tickets the card
    /// says what else they leave alone.
    public var endsOneTicket: Bool {
        ticketId != nil && (runTickets ?? 1) > 1 && options.contains { Self.endingOptions.contains($0.label) }
    }

    /// Shown when more than one ticket waits on the answer.
    public var holdsUpText: String? { holdsUp.flatMap { $0 > 1 ? "Holds up \($0) tickets" : nil } }

    /// Whether picking `option` approves the bot's PR, which some repos want signed.
    public func approvesPr(_ option: String?) -> Bool { purpose == .approvePr && option == Self.approveOption }

    /// Whether the request's repo takes an approval only with a security key's signature.
    public func needsSignature(_ repos: [Repo]) -> Bool {
        repos.contains {
            $0.requireSignedApproval == true
                && $0.owner.lowercased() == repoOwner.lowercased() && $0.repo.lowercased() == repoName.lowercased()
        }
    }
}

/// What a request's card says under its buttons after a click that didn't answer it.
public enum FactoryCardOutcome: Equatable, Sendable {
    case needsSignature
    case failed(String)
}

/// Everything that decides what the request cards say and where they sit. A
/// click counts only once this has stayed the same for a moment. Text the user
/// is typing is left out, since waiting again on every keystroke would keep
/// the buttons off.
public struct FactoryCardsShown: Equatable, Sendable {
    var requests: [FactoryRequest]
    /// By request id.
    var outcomes: [String: FactoryCardOutcome]
    /// The run whose page the cards are on, since its header and tickets sit above them.
    var run: FactoryRun?
    /// Anything else above the cards that can change height on its own.
    var above: [String?]

    /// The cards on a run's page, under its header and errors.
    public init(requests: [FactoryRequest], outcomes: [String: FactoryCardOutcome], run: FactoryRun, errors: [String?]) {
        self.requests = requests
        self.outcomes = outcomes
        self.run = run
        above = errors
    }

    /// The cards on the board page, under the header, the shaping section, the
    /// intro, the counts and the form.
    public init(requests: [FactoryRequest], outcomes: [String: FactoryCardOutcome], paused: Bool?,
                inFlight: FactoryInFlightSummary?, noLines: Bool, unreadableLines: Int, form: FactoryQueueForm,
                shapingRuns: [ShapingRun], shapingForm: ShapingForm, shapingErrors: [String?]) {
        self.requests = requests
        self.outcomes = outcomes
        // Queueing or starting empties a text, which can shrink its editor.
        above = [paused.map(String.init), noLines ? "no lines" : nil, String(unreadableLines), form.kind.rawValue,
                 form.description.isEmpty ? nil : "description", inFlight?.text]
        above += inFlight?.lines.map(\.text) ?? []
        above.append(shapingForm.pitch.isEmpty ? nil : "pitch")
        above += shapingErrors
        above += shapingRuns.map(\.id)
    }
}

/// Going through the open requests one at a time, in the server's order.
public struct FactoryRequestWalk: Sendable, Equatable {
    /// The request on screen, held so a re-read that puts another first
    /// doesn't swap it out while the user is answering it.
    private var heldId: String?
    private var skipped: Set<String> = []

    public init() {}

    /// The request to show. Nil once each has been answered or skipped.
    public func current(in requests: [FactoryRequest]) -> FactoryRequest? {
        let left = requests.filter { !skipped.contains($0.id) }
        return left.first { $0.id == heldId } ?? left.first
    }

    /// The walk after a re-read, or nil when it is over and the whole list comes back.
    public func following(_ requests: [FactoryRequest]) -> FactoryRequestWalk? {
        guard let current = current(in: requests) else { return nil }
        var next = self
        next.heldId = current.id
        return next
    }

    public func skipping(_ request: FactoryRequest, in requests: [FactoryRequest]) -> FactoryRequestWalk? {
        var next = self
        next.skipped.insert(request.id)
        return next.following(requests)
    }
}

// MARK: Problems

/// The form that reports a problem with work that has merged.
public struct FactoryProblemForm: Sendable, Equatable {
    /// The longest title the web's form takes.
    public static let maxTitle = 256

    public var title = "" { didSet { title = clipScalars(title, to: Self.maxTitle) } }
    public var details = ""
    /// The ticket picked, on a run with several.
    public var ticketId: String?

    public init() {}

    public var isReady: Bool { !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    /// The ticket the report is about: the one picked, or the first.
    public func ticket(_ merged: [FactoryTicket]) -> FactoryTicket? {
        merged.first { $0.id == ticketId } ?? merged.first
    }

    /// Settles on a ticket, so one that merges later can't take over a report being typed.
    public mutating func settle(on merged: [FactoryTicket]) {
        ticketId = ticket(merged)?.id
    }

    /// Empties what was sent and keeps the ticket picked.
    public mutating func clear() {
        title = ""
        details = ""
    }

    public static let queued = "Queued a new run to fix it, with this work's PR and criteria in its ticket."
}

extension FactoryRun {
    /// The tickets a problem can be reported on.
    public var mergedTickets: [FactoryTicket] { currentTickets.filter { $0.status == .merged } }
}

// MARK: Notes

public enum FactoryNote {
    /// The server's `MAX_NOTE_CHARS`.
    public static let maxChars = 2000

    public static func clip(_ text: String) -> String { clipScalars(text, to: maxChars) }

    static let sent = "Sent to the running session, and saved on the run."
    /// The same words as `NOTE_SAVED` in the server's `factory/notes.rs`.
    static let saved =
        "Saved on the run. The next step that talks to the planner's or builder's session will read it. If no such step comes (say, the PR passes review and ships), the note is never delivered, and the run's page marks it undelivered."

    public static func outcome(delivered: Bool) -> String { delivered ? sent : saved }
}

// MARK: Criteria

/// Some of a run's criteria, numbered from `start`. A run with several tickets
/// numbers them through from the first ticket, as the criteria checker does.
public struct FactoryCriteriaGroup: Sendable, Equatable {
    /// The ticket's name; nil on a run with one.
    public var name: String?
    public var criteria: [String]
    public var start: Int
}

extension FactoryRun {
    public var criteriaGroups: [FactoryCriteriaGroup] {
        guard hasManyTickets else { return [FactoryCriteriaGroup(criteria: criteria ?? [], start: 1)] }
        var start = 1
        return currentTickets.map { ticket in
            defer { start += ticket.criteria.count }
            return FactoryCriteriaGroup(name: ticket.name, criteria: ticket.criteria, start: start)
        }
    }

    public var hasCriteriaToShow: Bool {
        !criteriaGroups.allSatisfy(\.criteria.isEmpty) || !(refineNotes ?? "").isEmpty || gateAPassedBy != nil
    }

    /// How many of the page's criteria come before a ticket's own, since a
    /// reviewer numbers only that ticket's. A replaced ticket shares its name
    /// with the one that stands in for it.
    public func criteriaBefore(_ ticket: FactoryTicket) -> Int {
        guard hasManyTickets else { return 0 }
        return (criteriaGroups.first { $0.name == ticket.name }?.start ?? 1) - 1
    }

    /// What to check once everything has merged, in the planner's words. Empty
    /// until its split into tickets is approved.
    public var checksAfterMerge: [String] { gateBPassedBy == nil ? [] : breakdown?.checks ?? [] }

    public var criteriaHeading: String {
        let who: String
        if gateBPassedBy != nil {
            who = "Acceptance criteria, as the planner split them between tickets"
        } else if criteriaAccepted == true {
            who = "Acceptance criteria, as you accepted them with the plan"
        } else {
            who = "Acceptance criteria, as the planner wrote them"
        }
        guard let refineVerdict else { return "\(who):" }
        let verdict: String
        switch refineVerdict {
        case "gaps": verdict = "had gaps"
        case "vague": verdict = "too vague"
        case "too_big": verdict = "too big for one PR"
        default: verdict = refineVerdict
        }
        return "\(who) (it judged the ticket \(verdict)):"
    }

    /// Who let the criteria through gate A.
    public var gateALabel: String? { gateAPassedBy.map(passedLabel) }

    /// Who let the tickets through gate B.
    public var gateBLabel: String? { gateBPassedBy.map { "Split into tickets. \(passedLabel($0))" } }

    private func passedLabel(_ by: String) -> String {
        switch by {
        case "user": return "Approved by you"
        case "auto_after_checker": return "Let through by the line after the checker passed them"
        default: return "Let through by the line"
        }
    }

    /// Whether the run's tickets are the ones to build: a run that ended while
    /// its work was being split still has those from before.
    private var planApproved: Bool {
        gateBPassedBy != nil || (gateAPassedBy != nil && !steps.contains { $0.kind == .breakdown })
    }

    /// Whether a failed or closed ticket can be built again.
    public func canRetry(_ ticket: FactoryTicket) -> Bool {
        planApproved && status != .cancelled && !ticket.replaced
            && (ticket.status == .failed || ticket.status == .closed)
    }
}

extension FactoryTicket {
    /// `FIX_TITLE` in the server's `factory/store.rs`, which the app writes itself.
    private static let fixTitle = "Fix what the final check found"

    /// The title, labelled when it is the planner's words.
    public var titleLine: String? {
        guard let title, !title.isEmpty else { return nil }
        return title == Self.fixTitle ? title : "The planner calls it: \(title)"
    }
}

// MARK: Reviews

extension CriteriaReview {
    public var title: String {
        switch subject {
        case .breakdown: return "Ticket check"
        case .integration: return "Final check"
        case nil, .criteria, .unknown: return "Criteria check"
        }
    }

    public var outcome: String {
        switch verdict {
        case "pass": return subject == .integration ? "no problems in the merged code" : "the checker passed them"
        case "revise":
            return subject == .integration ? "it found problems in the merged code" : "the checker asked for changes"
        default: return error == nil ? "checking" : "the check failed"
        }
    }

    /// What one of the numbered things it judged is called.
    private var item: String {
        switch subject {
        case .breakdown: return "ticket"
        case .integration: return "item"
        case nil, .criteria, .unknown: return "criterion"
        }
    }

    public var evidenceHeading: String { "The checker's evidence, \(item) by \(item):" }

    /// `Ticket 2: right — evidence`. The final check also quotes the item,
    /// since its numbers aren't the page's.
    public func line(_ entry: CriterionEvidence) -> String {
        let verdict: String
        if subject == .breakdown {
            verdict = entry.ok ? "right" : "not right"
        } else {
            verdict = entry.ok ? "met" : "not met"
        }
        var quoted = ""
        if subject == .integration, let criteria, criteria.indices.contains(entry.n - 1) {
            quoted = " (\(criteria[entry.n - 1]))"
        }
        return "\(item.capitalized) \(entry.n): \(verdict)\(quoted) — \(entry.evidence)"
    }

    /// Whose words a problem's `detail` is, and what it is about.
    public func lead(_ problem: CriteriaProblem) -> String {
        let label: String
        switch problem.kind {
        case "untestable" where subject == .breakdown: label = "can't merge by itself"
        case "contradicts_ticket": label = "contradicts the ticket"
        case "beyond_ticket": label = "beyond the ticket"
        default: label = problem.kind
        }
        let about = problem.criterion.map { ", \(item) \($0)" } ?? ""
        let place = problem.repo.map { ", in \($0)" } ?? ""
        return "The checker says (\(label)\(about)\(place)):"
    }
}

extension FactoryPrReview {
    public var outcome: String {
        switch verdict {
        case "pass": return "the reviewer passed it"
        case "fix": return "the reviewer asked for fixes"
        default: return error == nil ? "reviewing" : "the review failed"
        }
    }

    /// Shown after the outcome.
    public var costText: String? {
        costUsd.map { "$" + String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), $0) }
    }

    /// The small things nobody asked for, which don't hold the PR up. The rest
    /// of `uncovered` is among the findings.
    public var minorExtras: [String] { (uncovered ?? []).filter { $0.minor == true }.map(\.seenAt) }

    public var minorExtrasTitle: String {
        "\(minorExtras.count) minor change\(minorExtras.count == 1 ? "" : "s") nobody asked for"
    }

    /// What asks for each thing the change does, so a wrong match can be seen.
    /// `offset` is `FactoryRun.criteriaBefore` for the reviewed ticket.
    public func askedFor(offset: Int) -> [String] {
        (covered ?? []).map { item in
            if let quote = item.quote, !quote.isEmpty { return "\(item.seenAt): “\(quote)”" }
            let numbers = (item.criteria ?? []).map { String($0 + offset) }.joined(separator: ", ")
            return "\(item.seenAt): criterion \(numbers)"
        }
    }

    public var askedForTitle: String {
        let count = covered?.count ?? 0
        return count == 1 ? "1 change matched to what asked for it" : "\(count) changes matched to what asked for them"
    }
}

extension SeenBehaviour {
    /// `Retries the call (src/a.ts:3)`.
    var seenAt: String { "\(behaviour) (\(path)\(line.map { ":\($0)" } ?? ""))" }
}

extension PrFinding {
    /// Whose words `detail` is, and what it is about. `offset` is
    /// `FactoryRun.criteriaBefore` for the reviewed ticket.
    public func lead(offset: Int) -> String {
        let label: String
        switch kind {
        case "unmet": label = "criterion not met"
        case "out_of_scope": label = "out of scope"
        default: label = kind
        }
        let about = criterion.map { ", criterion \($0 + offset)" } ?? ""
        let place = location.flatMap { $0.isEmpty ? nil : ", \($0)" } ?? ""
        return "The reviewer says (\(label)\(about)\(place)):"
    }
}

/// `Criterion 2: met — evidence`.
public func criterionLine(_ n: Int, met: Bool, evidence: String) -> String {
    "Criterion \(n): \(met ? "met" : "not met") — \(evidence)"
}

// MARK: Steps

extension FactoryStep {
    public var title: String {
        switch kind {
        case .refine: return "Refine"
        case .criteriaReview: return "Criteria check"
        case .breakdown: return "Breakdown"
        case .breakdownReview: return "Ticket check"
        case .integration: return "Final check"
        case .prReview: return "PR review"
        case .build: return "Build"
        case .unknown: return "Step"
        }
    }

    public var statusLabel: String { status == "waiting" ? "waiting on you" : status }

    /// What the session reported, when it differs from where the step ended:
    /// "done" and "failed" share their status's name.
    public var reported: String? {
        guard let outcome, outcome != status else { return nil }
        return "reported \(outcome.replacingOccurrences(of: "_", with: " "))"
    }

    /// The summary, labelled when it is a session's words. The reviews have no
    /// session, so their summary is always the app's.
    public var summaryLine: String? {
        guard let summary, !summary.isEmpty else { return nil }
        switch kind {
        case .refine where outcome != nil, .breakdown where outcome != nil: return "the planner says \(summary)"
        case .build where outcome != nil: return "the builder says \(summary)"
        default: return summary
        }
    }
}

// MARK: Timeline

public struct FactoryTimelineEntry: Sendable, Equatable, Identifiable {
    public var id: String
    public var at: String
    public var text: String
    public var detail: String?
    /// A note no session has been given yet.
    public var undelivered = false
}

/// What each of a run's events means, in the app's words.
private let eventLabels: [String: String] = [
    "queued": "Queued",
    "refining": "Planner started",
    "refined": "Planner wrote the criteria",
    "checker_sent_back": "Checker sent the criteria back",
    "breaking_down": "Planner asked to split the work",
    "broken_down": "Planner split the work into tickets",
    "checker_sent_tickets_back": "Checker sent the tickets back",
    "tickets_sent_back": "You sent the tickets back",
    "building": "Build started",
    "pr_review": "PR sent to the reviewer",
    "pr_sent_back": "Reviewer sent the PR back",
    "pr_review_again": "PR goes back to the reviewer",
    "pr_open": "PR passed review",
    "shipping": "Ship stream took the PR",
    "pr_head_moved": "The PR changed after review",
    "pr_change_shipped": "You chose to ship the changed PR",
    "step_reported": "A step reported",
    "answer_sent": "Your answer was sent",
    "reminded": "The session was reminded to report",
    "escalated": "Asked you to step in",
    "requeue_refused": "Couldn't queue the ticket again",
    "problem_reported": "You reported a problem",
    "follows_up": "Queued for a problem with",
    "failed": "Failed",
    "cancelled": "Cancelled",
    "ticket_queued_again": "You built it again",
    "final_check": "The final check finished",
    "fix_queued": "You asked for a fix",
    "issue_closed": "Closed the issue",
    "marked_ready": "Marked the PR ready",
    "auto_merged": "Merged the PR",
    "auto_merge_waiting": "Couldn't merge the PR yet",
    "tracker_filed": "Filed in the tracker",
    "tracker_failed": "Couldn't file it in the tracker",
    "user_note": "You left a note",
    "note_delivered": "Your note went to the running session",
    "paused": "You paused the run",
    "resumed": "You resumed the run",
]

extension FactoryRunDetail {
    /// The run's events and requests, oldest first. With several tickets, each
    /// event names the one it is about. A request's title already does.
    public var timeline: [FactoryTimelineEntry] {
        let unread = Set(unreadNoteIds)
        let names = run.hasManyTickets
            ? Dictionary(run.tickets.map { ($0.id, $0.shortName) }, uniquingKeysWith: { a, _ in a }) : [:]
        var entries = events.map { e in
            let about = e.ticketId.flatMap { names[$0] }.map { "\($0): " } ?? ""
            return FactoryTimelineEntry(
                id: "e:\(e.id)", at: e.createdAt,
                text: about + (eventLabels[e.kind] ?? e.kind.replacingOccurrences(of: "_", with: " ")),
                detail: e.detail, undelivered: unread.contains(e.id))
        }
        for r in requests {
            entries.append(FactoryTimelineEntry(id: "q:\(r.id)", at: r.createdAt, text: "Asked you: \(r.title)"))
            if r.status == "answered", let at = r.answeredAt {
                let what = [r.choice, r.answer].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " — ")
                let via = r.answeredVia == "chat" ? " (through the assistant)" : ""
                entries.append(FactoryTimelineEntry(id: "a:\(r.id)", at: at, text: "You answered\(via): \(r.title)",
                                                    detail: what.isEmpty ? nil : what))
            }
        }
        // `sorted` keeps the order of entries with the same time.
        return entries.map { ($0, parseISODate($0.at) ?? .distantPast) }.sorted { $0.1 < $1.1 }.map(\.0)
    }

    public var openRequests: [FactoryRequest] { requests.filter { $0.status == "open" } }

    /// The open requests shown at the top of the page: all of them, or with
    /// several tickets, those no ticket's section shows.
    public var openRequestsForRun: [FactoryRequest] {
        guard run.hasManyTickets else { return openRequests }
        let shown = Set(run.tickets.map(\.id))
        return openRequests.filter { !shown.contains($0.ticketId ?? "") }
    }

    public func openRequests(for ticket: FactoryTicket) -> [FactoryRequest] {
        openRequests.filter { $0.ticketId == ticket.id }
    }
}

// MARK: Metrics

/// "42s", "7m" or "2h 5m".
func factoryDuration(_ seconds: Int) -> String {
    if seconds < 60 { return "\(seconds)s" }
    let minutes = Int((Double(seconds) / 60).rounded())
    return minutes < 60 ? "\(minutes)m" : "\(minutes / 60)h \(minutes % 60)m"
}

extension FactoryRunMetrics {
    /// The metrics block's rows. "not recorded" stands for a missing number:
    /// no transcript was found, or it doesn't apply to this run.
    public func rows(locale: Locale = .current) -> [(label: String, value: String)] {
        let none = "not recorded"
        let number = { (n: Int) in n.formatted(.number.locale(locale)) }
        let count = { (n: Int?) in n.map(number) ?? none }
        let time = { (s: Int?) in s.map(factoryDuration) ?? none }
        let tokens = inputTokens == nil ? none
            : [inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens].map { number($0 ?? 0) }.joined(separator: " / ")
        return [
            ("Isolation", builderIsolation ?? none),
            ("PR reviewer fix rounds", count(reviewerFixRounds)),
            ("CI fix rounds", count(ciFixRounds)),
            ("Build time", time(buildSeconds)),
            ("To first commit", time(firstCommitSeconds)),
            ("To merge", time(mergeSeconds)),
            ("Tokens (in / out / cache read / cache write)", tokens),
            ("Sandbox denials", count(sandboxDenials)),
            ("Commands not found", count(missingToolCommands)),
            ("Questions from the builder", count(bellItems)),
        ]
    }

    public var footnote: String {
        "Read from \(transcripts) Claude Code transcript\(transcripts == 1 ? "" : "s"). Sandbox denials and missing commands are counted from the builder's command output, so they are rough."
    }
}

import Foundation

// The wording and rules of the Factory page's requests and of a run's page,
// as the web's `FactoryRequests.tsx` and `FactoryRunPage.tsx`.

// MARK: Requests

extension FactoryRequest {
    /// The options the server knows by name. They mean something only with
    /// the purpose beside them: a session may offer a button of any name.
    static let approveOption = "Approve"
    private static let endingOptions = ["Fail the run", "Stop the run", "Leave the PR to me"]

    /// Shown when ending one ticket leaves the run's other repos going.
    public static let endsOneRepoText =
        "Ending it here ends only this repo's part of the run. The other repos carry on."

    /// Shown in place of an approval that a security key has to sign.
    public static let needsSignatureText =
        "This repo's factory PRs are approved with a security key. Security keys work in a browser, not in this app. Open Yarvis in your browser to approve it."

    /// Changes whenever the cards for `requests` may have moved or say
    /// something else. The server can add to an open request's body.
    public static func armingKey(_ requests: [FactoryRequest]) -> String {
        requests.map { r in
            [r.id, r.title, r.sourceTitle, r.body ?? "", r.checkerNotes ?? ""] + r.options.map(\.label)
        }.description
    }

    public var isQuestion: Bool { kind == "question" }

    /// Whether the server refuses this option without the user's own words.
    public func needsText(_ option: String) -> Bool {
        switch purpose {
        case .gate: return option == "Send back"
        case .vagueRefine: return option == "Answer and refine again"
        case .prReviewUnresolved: return option == "Fix again"
        default: return false
        }
    }

    /// Whose words the notes are.
    public var notesSpeaker: String? {
        switch purpose {
        case .gate, .vagueRefine, .reviewFailed: return "The criteria checker says:"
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
        return purpose == .gate ? "\(speaker) wrote:" : "\(speaker) says:"
    }

    public var notePlaceholder: String {
        switch purpose {
        case .question: return "Write your own answer"
        case .gate: return "What the planner should change (needed to send back)"
        case .vagueRefine: return "What the ticket is missing (needed to refine again)"
        case .prReviewUnresolved: return "What the builder should fix (needed to fix again)"
        default: return "Optional note, sent with your choice"
        }
    }

    /// The ending options speak of the run, so with several repos the card
    /// says what else they leave alone.
    public var endsOneRepo: Bool {
        ticketId != nil && (runTickets ?? 1) > 1 && options.contains { Self.endingOptions.contains($0.label) }
    }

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

// MARK: Notes

public enum FactoryNote {
    /// The server's `MAX_NOTE_CHARS`.
    public static let maxChars = 2000
    static let sent = "Sent to the running session, and saved on the run."
    /// The same words as `NOTE_SAVED` in the server's `factory/notes.rs`.
    static let saved =
        "Saved on the run. The next step that talks to the planner's or builder's session will read it. If no such step comes (say, the PR passes review and ships), the note is never delivered, and the run's page marks it undelivered."

    public static func outcome(delivered: Bool) -> String { delivered ? sent : saved }
}

// MARK: Criteria

/// Some of a run's criteria, numbered from `start`. A run in several repos
/// numbers them through from the first repo, as the criteria checker does.
public struct FactoryCriteriaGroup: Sendable, Equatable {
    public var repoId: String?
    /// Nil on a run in one repo.
    public var repo: String?
    public var criteria: [String]
    public var start: Int
}

extension FactoryRun {
    public var criteriaGroups: [FactoryCriteriaGroup] {
        guard hasManyTickets else { return [FactoryCriteriaGroup(criteria: criteria ?? [], start: 1)] }
        var start = 1
        return currentTickets.map { ticket in
            defer { start += ticket.criteria.count }
            return FactoryCriteriaGroup(repoId: ticket.repoId, repo: ticket.repoFullName, criteria: ticket.criteria, start: start)
        }
    }

    public var hasCriteriaToShow: Bool {
        !criteriaGroups.allSatisfy(\.criteria.isEmpty) || !(refineNotes ?? "").isEmpty || gateAPassedBy != nil
    }

    /// How many of the page's criteria come before a ticket's own, since a
    /// reviewer numbers only that repo's.
    public func criteriaBefore(_ ticket: FactoryTicket) -> Int {
        guard hasManyTickets else { return 0 }
        return (criteriaGroups.first { $0.repoId == ticket.repoId }?.start ?? 1) - 1
    }

    public var criteriaHeading: String {
        let who = criteriaAccepted == true
            ? "Acceptance criteria, as you accepted them with the plan"
            : "Acceptance criteria, as the planner wrote them"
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
    public var gateALabel: String? {
        switch gateAPassedBy {
        case nil: return nil
        case "user": return "Approved by you"
        case "auto_after_checker": return "Let through by the line after the checker passed them"
        default: return "Let through by the line"
        }
    }

    /// Whether a failed or closed ticket can be built again.
    public func canRetry(_ ticket: FactoryTicket) -> Bool {
        gateAPassedBy != nil && status != .cancelled && !ticket.replaced
            && (ticket.status == .failed || ticket.status == .closed)
    }
}

// MARK: Reviews

extension CriteriaReview {
    public var outcome: String {
        switch verdict {
        case "pass": return "the checker passed them"
        case "revise": return "the checker asked for changes"
        default: return error == nil ? "checking" : "the check failed"
        }
    }
}

extension CriteriaProblem {
    /// Whose words `detail` is, and what it is about.
    public var lead: String {
        let label: String
        switch kind {
        case "contradicts_ticket": label = "contradicts the ticket"
        case "beyond_ticket": label = "beyond the ticket"
        default: label = kind
        }
        return "The checker says (\(label)\(criterion.map { ", criterion \($0)" } ?? "")):"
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

    /// The summary, labelled when it is a session's words. The two reviews
    /// have no session, so their summary is always the app's.
    public var summaryLine: String? {
        guard let summary, !summary.isEmpty else { return nil }
        switch kind {
        case .refine where outcome != nil: return "the planner says \(summary)"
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
    "failed": "Failed",
    "cancelled": "Cancelled",
    "ticket_queued_again": "You built it again",
    "user_note": "You left a note",
    "note_delivered": "Your note went to the running session",
    "paused": "You paused the run",
    "resumed": "You resumed the run",
]

extension FactoryRunDetail {
    /// The run's events and requests, oldest first. With several repos, each
    /// event names the one it is about. A request's title already does.
    public var timeline: [FactoryTimelineEntry] {
        let unread = Set(unreadNoteIds)
        let repos = run.hasManyTickets
            ? Dictionary(run.tickets.map { ($0.id, $0.repoName) }, uniquingKeysWith: { a, _ in a }) : [:]
        var entries = events.map { e in
            let about = e.ticketId.flatMap { repos[$0] }.map { "\($0): " } ?? ""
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
}

// MARK: Metrics

/// "42s", "7m" or "2h 5m".
func factoryDuration(_ seconds: Int) -> String {
    if seconds < 60 { return "\(seconds)s" }
    let minutes = Int((Double(seconds) / 60).rounded())
    return minutes < 60 ? "\(minutes)m" : "\(minutes / 60)h \(minutes % 60)m"
}

extension FactoryRunMetrics {
    /// The metrics block's rows. "Not recorded" stands for a missing number:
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

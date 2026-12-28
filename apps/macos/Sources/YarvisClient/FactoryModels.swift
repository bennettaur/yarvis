import Foundation

// The factory's rows as `/api/factory` serves them, typed after the web's
// `lib/factory.ts`.

/// A string enum that reads a value this app doesn't know as `unknown`, so a
/// newer server's stage or purpose doesn't fail the whole board.
public protocol OpenEnum: RawRepresentable, Codable, Sendable, Hashable where RawValue == String {
    static var unknown: Self { get }
}

extension OpenEnum {
    public init(from decoder: Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .unknown
    }
}

/// `prOpen` is shipping. `merged`, `closed` (the PR closed and the user
/// accepted it) and `handedOff` (the user took the PR over) end a shipped run.
public enum FactoryRunStatus: String, OpenEnum {
    case queued, building
    case prOpen = "pr_open"
    case merged, closed
    case handedOff = "handed_off"
    case failed, cancelled, unknown
}

/// Where a building run is.
public enum FactoryStage: String, OpenEnum {
    case refine
    case criteriaReview = "criteria_review"
    case gateA = "gate_a"
    // The planner splits the work into tickets, the checker reviews them, and
    // gate B is where the user approves them.
    case breakdown
    case breakdownReview = "breakdown_review"
    case gateB = "gate_b"
    case buildQueued = "build_queued"
    case build
    case prReview = "pr_review"
    // Every ticket has merged: a checker reads the result, then the user signs
    // the run off at gate C.
    case integration
    case gateC = "gate_c"
    case unknown

    /// Whether the run's builds are done, so it no longer counts toward a limit.
    public var isPastBuilds: Bool { self == .integration || self == .gateC }
}

/// Where one ticket of a run is: `waiting` until the run's plan is approved.
public enum FactoryTicketStatus: String, OpenEnum {
    case waiting
    case buildQueued = "build_queued"
    case build
    case prReview = "pr_review"
    case prOpen = "pr_open"
    case merged, closed
    case handedOff = "handed_off"
    case failed, cancelled, unknown
}

/// Why the app made a request. Set only by the app, never by a session, so
/// it is what to key behaviour on, not an option's label.
public enum FactoryRequestPurpose: String, OpenEnum, CaseIterable {
    case question, blocked, unreported, gate
    case gateB = "gate_b"
    case gateC = "gate_c"
    case vagueRefine = "vague_refine"
    case reviewFailed = "review_failed"
    case publishFailed = "publish_failed"
    case prReviewUnresolved = "pr_review_unresolved"
    case prReviewFailed = "pr_review_failed"
    case shipStalled = "ship_stalled"
    case prClosed = "pr_closed"
    case streamDropped = "stream_dropped"
    case prHeadChanged = "pr_head_changed"
    case fedConfirm = "fed_confirm"
    case approvePr = "approve_pr"
    case appPrUnpublished = "app_pr_unpublished"
    case appChecksFailed = "app_checks_failed"
    case appHeadMoved = "app_head_moved"
    case appMergeRefused = "app_merge_refused"
    case appMergeBlocked = "app_merge_blocked"
    case unknown
}

public enum FactoryStepKind: String, OpenEnum {
    case refine
    case criteriaReview = "criteria_review"
    case breakdown
    case breakdownReview = "breakdown_review"
    case build
    case prReview = "pr_review"
    case integration
    case unknown
}

/// One agent session, or one reviewer, doing one job for a run.
public struct FactoryStep: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    /// Nil for planning, which is the run's.
    public var ticketId: String?
    public var kind: FactoryStepKind
    /// `running`, `waiting`, `done`, `failed` or `cancelled`.
    public var status: String
    /// Nil until the session reports, and on a step the app settled.
    public var outcome: String?
    /// The session's own words when `outcome` is set, else the app's.
    public var summary: String?
    public var workspaceId: String?
}

/// What the criteria checker reviewed: the criteria, the run's tickets, or the
/// merged code (the final check).
public enum CriteriaReviewSubject: String, OpenEnum {
    case criteria, breakdown, integration, unknown
}

/// One reviewed criterion, or ticket, as the criteria checker judged it.
public struct CriterionEvidence: Codable, Sendable, Equatable {
    public var n: Int
    public var ok: Bool
    public var evidence: String
}

/// One thing the criteria checker found, in its words.
public struct CriteriaProblem: Codable, Sendable, Equatable {
    public var kind: String
    /// The 1-based criterion, or ticket on a review of the tickets; nil for them all.
    public var criterion: Int?
    /// The `owner/name` to fix it in, on the final check only.
    public var repo: String?
    public var detail: String
}

/// One attempt by the criteria checker at reviewing a run's criteria, its
/// tickets or its merged code.
public struct CriteriaReview: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    /// Nil means the criteria.
    public var subject: CriteriaReviewSubject?
    /// What it reviewed: the criteria, or the tickets' titles. The final check
    /// adds the planner's checks.
    public var criteria: [String]?
    public var round: Int
    /// `pass` or `revise`; nil while it runs and when it failed.
    public var verdict: String?
    public var problems: [CriteriaProblem]?
    public var needsHuman: Bool?
    public var needsHumanReason: String?
    public var evidence: [CriterionEvidence]?
    /// The planner's checkout had uncommitted changes; nil if unknown.
    public var checkoutDirty: Bool?
    public var error: String?
}

/// One criterion as the PR reviewer judged it.
public struct CriterionResult: Codable, Sendable, Equatable {
    public var n: Int
    public var met: Bool
    public var evidence: String
}

/// One thing the PR reviewer found, in its words.
public struct PrFinding: Codable, Sendable, Equatable {
    public var kind: String
    /// 1-based; nil for the change as a whole.
    public var criterion: Int?
    /// A file and line, as the reviewer wrote it.
    public var location: String?
    public var detail: String
}

/// One attempt by the PR reviewer at reviewing a run's PR.
public struct FactoryPrReview: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var ticketId: String?
    /// Counts the reviews since the user last chose Fix again.
    public var round: Int
    public var prNumber: Int
    /// `pass` or `fix`; nil while it runs and when it failed.
    public var verdict: String?
    public var findings: [PrFinding]?
    public var criteriaResults: [CriterionResult]?
    public var needsHuman: Bool?
    public var needsHumanReason: String?
    /// The diff the reviewer saw was cut short; nil if unknown.
    public var diffTruncated: Bool?
    /// App-written reason a person must look, such as a change to CI config.
    public var appFlag: String?
    public var error: String?
    /// What the change does that nothing asks for.
    public var uncovered: [SeenBehaviour]?
    /// What the change does that something asks for, with what that is.
    public var covered: [SeenBehaviour]?
    /// The app's words on what it couldn't check about those lists.
    public var ledgerNotes: [String]?
    /// The app's words on comments the change made that disagree with its code.
    public var commentsNote: String?
    /// What the review's model calls cost, in dollars.
    public var costUsd: Double?
}

/// One thing a PR's code does, as readers who weren't told what it is for saw it.
public struct SeenBehaviour: Codable, Sendable, Equatable, Hashable {
    public var behaviour: String
    public var path: String
    public var line: Int?
    /// Too small to hold the PR up.
    public var minor: Bool?
    /// Numbers of the ticket's criteria that ask for it, in a factory review.
    public var criteria: [Int]?
    /// The words of the ticket or the user that ask for it.
    public var quote: String?
}

/// One pull request's worth of a run's work.
public struct FactoryTicket: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var repoId: String
    public var repoOwner: String
    public var repoName: String
    /// Its number in the run's breakdown; nil when the run wasn't split.
    public var number: Int?
    /// The planner's name for it and what it said the ticket covers, or the
    /// app's title on a fix for the final check. `titleLine` says which.
    public var title: String?
    public var scope: String?
    /// Numbers of the run's tickets that have to merge before it is built.
    public var dependsOn: [Int]?
    public var status: FactoryTicketStatus
    /// The criteria this ticket's PR has to meet.
    public var criteria: [String] = []
    public var prNumber: Int?
    public var prUrl: String?
    /// The issue or work item it is filed as in its line's tracker.
    public var trackerUrl: String?
    public var shipStage: String?
    /// `host`, `locked` or `container`, once the build starts.
    public var builderIsolation: String?
    /// `user` or `app`.
    public var githubIdentity: String?
    public var shippedHeadSha: String?
    /// Yarvis holds the user's approval of an `app` ticket's PR.
    public var approved = false
    /// Yarvis took an approved `app` ticket's PR out of draft.
    public var markedReady = false
    public var error: String?
    /// The user built it again, so a later ticket stands in for it.
    public var replaced = false

    public var repoFullName: String { "\(repoOwner)/\(repoName)" }

    /// What it is called among its run's tickets: its repo, and its number when
    /// the run was split.
    public var name: String { numbered(repoFullName) }
    /// `name` without the repo's owner.
    public var shortName: String { numbered(repoName) }

    private func numbered(_ repo: String) -> String { number.map { "\(repo) ticket \($0)" } ?? repo }
}

/// The part of the planner's split into tickets that a run's page shows.
public struct FactoryBreakdown: Codable, Sendable, Equatable {
    /// How to check the finished whole once every ticket has merged.
    public var checks: [String]
}

public struct FactoryRun: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var repoOwner: String
    public var repoName: String
    /// `github_issue`, or `description` for a ticket written in Yarvis.
    public var sourceKind: String
    public var sourceNumber: Int?
    public var sourceTitle: String
    public var sourceUrl: String?
    public var lineId: String?
    /// The line's name when the run was queued, kept after a rename or delete.
    public var lineName: String?
    public var status: FactoryRunStatus
    /// Nil outside `building`.
    public var stage: FactoryStage?
    /// The planner's words.
    public var criteria: [String]?
    /// `complete`, `gaps`, `vague` or `too_big`.
    public var refineVerdict: String?
    public var refineNotes: String?
    /// `user`, `auto` or `auto_after_checker`; nil before gate A.
    public var gateAPassedBy: String?
    /// As `gateAPassedBy`; nil on a run that wasn't split.
    public var gateBPassedBy: String?
    /// The split into tickets the planner last proposed.
    public var breakdown: FactoryBreakdown?
    /// The criteria came with a shaped plan the user accepted.
    public var criteriaAccepted: Bool?
    public var tooBig = false
    public var priority = 0
    public var prNumber: Int?
    public var prUrl: String?
    /// The ship stream carrying the PR, once review passed it.
    public var workStreamId: String?
    public var shipStage: String?
    public var shippedHeadSha: String?
    /// `app` runs are published, approved and merged by Yarvis, with no ship stream.
    public var githubIdentity: String?
    /// The GitHub approval Yarvis submitted for the user on an `app` run.
    public var approvalReviewId: Int?
    /// When Yarvis took an approved `app` run's PR out of draft.
    public var prReadyAt: String?
    public var builderIsolation: String?
    /// What the run is waiting on, if it has an open request.
    public var openRequestPurpose: FactoryRequestPurpose?
    public var pausedAt: String?
    /// A fed ticket waiting for the user to start it.
    public var awaitingConfirm = false
    public var error: String?
    /// Oldest first, as are the reviews.
    public var steps: [FactoryStep] = []
    public var criteriaReviews: [CriteriaReview] = []
    public var prReviews: [FactoryPrReview] = []
    /// One per repo, or per ticket once the run is split, and any that were
    /// built again. The run's own PR and build fields are its first ticket's.
    public var tickets: [FactoryTicket] = []

    /// The run's tickets, without those a later one stands in for.
    public var currentTickets: [FactoryTicket] { tickets.filter { !$0.replaced } }

    /// Whether the run opens several PRs, so what it shows is per ticket.
    public var hasManyTickets: Bool { currentTickets.count > 1 }

    /// Still queued, building or shipping, so it can be cancelled or told something.
    public var isLive: Bool { [.queued, .building, .prOpen].contains(status) }

    /// Runs that ended under an older server may still have a `pausedAt`, and
    /// have nothing left to hold.
    public var isPaused: Bool { pausedAt != nil && isLive }

    /// A run that is only shipping can't be paused, but one paused while it
    /// built stays paused until it is resumed.
    public var canPauseOrResume: Bool { isPaused || status == .queued || status == .building }

    /// `widget#7`, or `widget description 1a2b3c4d` when it has no issue. A
    /// run with no issue in several repos names each.
    public var ticketRef: String { ref(repoName, \.repoName) }

    /// `ticketRef` with each repo's owner, as the run's page names it.
    public var fullTicketRef: String { ref("\(repoOwner)/\(repoName)", \.repoFullName) }

    private func ref(_ repo: String, _ ticketRepo: (FactoryTicket) -> String) -> String {
        guard sourceKind == "description" else { return "\(repo)#\(sourceNumber.map(String.init) ?? "")" }
        var repos: [String] = []
        for name in hasManyTickets ? currentTickets.map(ticketRepo) : [repo] where !repos.contains(name) {
            repos.append(name)
        }
        return "\(repos.joined(separator: " + ")) description \(id.prefix(8))"
    }
}

public struct FactoryRequestOption: Codable, Sendable, Equatable {
    public var label: String
    public var recommended: Bool
}

/// Something a run is waiting on the user for.
public struct FactoryRequest: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var runId: String
    /// Nil for one about the whole run.
    public var ticketId: String?
    /// `question`, `escalation` or `gate`.
    public var kind: String
    /// `open`, `answered` or `cancelled`.
    public var status: String
    /// Written by the app.
    public var title: String
    /// Written by whoever `bodySource` names: `builder`, `planner` or `app`.
    public var body: String?
    public var bodySource: String
    public var purpose: FactoryRequestPurpose
    /// The criteria checker's or the PR reviewer's words, apart from the body.
    public var checkerNotes: String?
    public var options: [FactoryRequestOption] = []
    public var answer: String?
    public var choice: String?
    public var createdAt: String
    public var answeredAt: String?
    /// `factory-page` or `chat` (the assistant recorded the user's answer).
    public var answeredVia: String?
    public var repoOwner: String
    public var repoName: String
    public var sourceTitle: String
    /// How many tickets the run has.
    public var runTickets: Int?
    /// How many unfinished tickets wait on the answer. The server lists the
    /// request holding up the most first.
    public var holdsUp: Int?
}

public struct FactoryEvent: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var ticketId: String?
    public var kind: String
    public var detail: String?
    public var createdAt: String
}

/// An ended run's numbers. A count read from Claude Code transcripts is nil
/// when none was found.
public struct FactoryRunMetrics: Codable, Sendable, Equatable {
    public var builderIsolation: String?
    public var reviewerFixRounds: Int
    /// Nil on a run that builds as the user, whose CI the ship stream follows.
    public var ciFixRounds: Int?
    public var buildSeconds: Int?
    public var firstCommitSeconds: Int?
    public var mergeSeconds: Int?
    public var inputTokens: Int?
    public var outputTokens: Int?
    public var cacheReadTokens: Int?
    public var cacheWriteTokens: Int?
    public var transcripts: Int
    public var sandboxDenials: Int?
    public var missingToolCommands: Int?
    public var bellItems: Int
}

/// One run as its page shows it.
public struct FactoryRunDetail: Codable, Sendable, Equatable {
    public var run: FactoryRun
    /// Oldest first.
    public var events: [FactoryEvent]
    /// Every request it made, answered ones included.
    public var requests: [FactoryRequest]
    /// The `user_note` events no session has been given yet.
    public var unreadNoteIds: [String]
    /// Recorded shortly after the run ends.
    public var metrics: FactoryRunMetrics?
}

/// How many build at once is each line's own rule, in Settings.
public struct FactoryConfig: Codable, Sendable, Equatable {
    public var paused: Bool
    /// A build with no linked PR after this long fails.
    public var buildTimeoutMinutes: Int

    public init(paused: Bool, buildTimeoutMinutes: Int) {
        self.paused = paused
        self.buildTimeoutMinutes = buildTimeoutMinutes
    }
}

/// An issue a line's feeder last passed over, and why.
public struct FactoryFeedSkip: Codable, Sendable, Equatable, Identifiable {
    public var lineId: String
    public var repoId: String
    public var number: Int
    public var title: String
    public var reason: String

    public var id: String { "\(lineId)/\(repoId)#\(number)" }
}

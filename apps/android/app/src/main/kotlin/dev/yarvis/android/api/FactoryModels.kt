package dev.yarvis.android.api

import kotlinx.serialization.Serializable

// The Factory page's JSON, from the server's `features/factory` and the web's
// `src/lib/factory.ts` and `src/lib/factoryShaping.ts`. Statuses, stages and
// purposes stay strings, so a run in a state this build doesn't know still loads.

/** One agent session or review doing one job for a run. */
@Serializable
data class FactoryStep(
    val id: String,
    /** The ticket it builds or reviews; null for planning, which is the run's. */
    val ticketId: String? = null,
    /** `refine`, `criteria_review`, `build` or `pr_review`. */
    val kind: String,
    /** `running`, `waiting`, `done`, `failed` or `cancelled`. */
    val status: String,
    /** What the session reported. Null until it does, and on a step the app settled. */
    val outcome: String? = null,
    /** The session's own words when [outcome] is set, else the app's. */
    val summary: String? = null,
    val workspaceId: String? = null,
)

/** One thing the criteria checker found, in its words. */
@Serializable
data class CriteriaProblem(
    /** `missing`, `untestable`, `contradicts_ticket`, `beyond_ticket` or `other`. */
    val kind: String,
    /** The 1-based criterion it is about; null for the criteria as a whole. */
    val criterion: Int? = null,
    val detail: String,
)

@Serializable
data class CriterionEvidence(val n: Int, val ok: Boolean, val evidence: String)

/** One attempt by the criteria checker at reviewing a run's criteria. */
@Serializable
data class CriteriaReview(
    val id: String,
    val round: Int,
    /** `pass` or `revise`. Null while it runs and when it failed. */
    val verdict: String? = null,
    val problems: List<CriteriaProblem>? = null,
    val needsHuman: Boolean? = null,
    val needsHumanReason: String? = null,
    val evidence: List<CriterionEvidence>? = null,
    /** Whether the planner's checkout had uncommitted changes; null if unknown. */
    val checkoutDirty: Boolean? = null,
    val error: String? = null,
)

/** One thing the PR reviewer found, in its words. */
@Serializable
data class PrFinding(
    /** `unmet`, `bug`, `out_of_scope`, `safety` or `other`. */
    val kind: String,
    /** The 1-based criterion of the reviewed repo it is about; null for the change as a whole. */
    val criterion: Int? = null,
    /** A file and line, as the reviewer wrote it. */
    val location: String? = null,
    val detail: String,
)

@Serializable
data class CriterionResult(val n: Int, val met: Boolean, val evidence: String)

/** One attempt by the PR reviewer at reviewing a PR. */
@Serializable
data class FactoryPrReview(
    val id: String,
    val ticketId: String? = null,
    /** Counts the reviews since the user last chose Fix again. */
    val round: Int,
    val prNumber: Int,
    /** `pass` or `fix`. Null while it runs and when it failed. */
    val verdict: String? = null,
    val findings: List<PrFinding>? = null,
    val criteriaResults: List<CriterionResult>? = null,
    val needsHuman: Boolean? = null,
    val needsHumanReason: String? = null,
    /** The diff the reviewer saw was cut short; null if unknown. */
    val diffTruncated: Boolean? = null,
    /** The app's own reason a person must look, such as a change to CI config. */
    val appFlag: String? = null,
    val error: String? = null,
)

@Serializable
data class FactoryRequestOption(val label: String, val recommended: Boolean = false)

/** Something a run is waiting on the user for. */
@Serializable
data class FactoryRequest(
    val id: String,
    val runId: String,
    /** The ticket it is about; null for one about the whole run. */
    val ticketId: String? = null,
    /** `question`, `escalation` or `gate`. */
    val kind: String,
    /** `open`, `answered` or `cancelled`. */
    val status: String,
    /** Written by the app. */
    val title: String,
    /** Written by whoever [bodySource] names. */
    val body: String? = null,
    /** `builder` or `planner` when a session wrote the body, `app` when Yarvis did. */
    val bodySource: String = "app",
    /** Why the app made it. Set by the app only, so it is what to key behaviour on, not an option's label. */
    val purpose: String,
    /** The criteria checker's or the PR reviewer's words, apart from the body. */
    val checkerNotes: String? = null,
    val options: List<FactoryRequestOption> = emptyList(),
    val answer: String? = null,
    val choice: String? = null,
    val createdAt: String,
    val answeredAt: String? = null,
    /** `factory-page`, or `chat` when the assistant recorded the user's answer. */
    val answeredVia: String? = null,
    val repoOwner: String,
    val repoName: String,
    val sourceTitle: String,
    /** How many repos the run builds in. */
    val runTickets: Int = 1,
)

/** One pull request's worth of a run's work. */
@Serializable
data class FactoryTicket(
    val id: String,
    val repoId: String,
    val repoOwner: String,
    val repoName: String,
    /**
     * `waiting` until the criteria pass gate A, then `build_queued`, `build`,
     * `pr_review` and `pr_open`, and last how it ended, in a run's words.
     */
    val status: String,
    /** The criteria this repo's PR has to meet. */
    val criteria: List<String> = emptyList(),
    val prNumber: Int? = null,
    val prUrl: String? = null,
    val shipStage: String? = null,
    val builderIsolation: String? = null,
    /** Who the build pushes as: `user`, or `app` for the GitHub App. */
    val githubIdentity: String? = null,
    /** The PR head the ticket ships. */
    val shippedHeadSha: String? = null,
    /** Yarvis holds the user's approval of an `app` ticket's PR. */
    val approved: Boolean = false,
    /** Yarvis took an approved `app` ticket's PR out of draft. */
    val markedReady: Boolean = false,
    /** Why it failed, or why it couldn't be queued again. */
    val error: String? = null,
    /** The user built this repo's part again, so a later ticket stands in for it. */
    val replaced: Boolean = false,
) {
    val fullName: String get() = "$repoOwner/$repoName"
}

@Serializable
data class FactoryRun(
    val id: String,
    val repoOwner: String,
    val repoName: String,
    /** `github_issue`, or `description` for a ticket written in Yarvis. */
    val sourceKind: String,
    /** The issue's number; null for a description. */
    val sourceNumber: Int? = null,
    val sourceTitle: String,
    val sourceUrl: String? = null,
    /** The line it was queued on; null only for runs queued before lines. */
    val lineId: String? = null,
    /** The line's name when the run was queued, kept after a rename or delete. */
    val lineName: String? = null,
    /** `queued`, `building`, `pr_open` (shipping), `merged`, `closed`, `handed_off`, `failed` or `cancelled`. */
    val status: String,
    /** Where a building run is: `refine`, `criteria_review`, `gate_a`, `build_queued`, `build` or `pr_review`. */
    val stage: String? = null,
    val criteria: List<String>? = null,
    /** `complete`, `gaps`, `vague` or `too_big`. */
    val refineVerdict: String? = null,
    /** The planner's notes beside its criteria. */
    val refineNotes: String? = null,
    /** Who let the criteria through gate A: `user`, `auto` or `auto_after_checker`. Null before it. */
    val gateAPassedBy: String? = null,
    /** The criteria came with a shaped plan the user accepted. */
    val criteriaAccepted: Boolean = false,
    /** Refine said the ticket is too big for one PR. */
    val tooBig: Boolean = false,
    val priority: Int = 0,
    val prNumber: Int? = null,
    val prUrl: String? = null,
    /** The ship stream carrying the PR, once review passed it. */
    val workStreamId: String? = null,
    val shipStage: String? = null,
    /** The PR head the run ships. */
    val shippedHeadSha: String? = null,
    val githubIdentity: String? = null,
    /** The GitHub approval Yarvis submitted for the user on an `app` run. */
    val approvalReviewId: Long? = null,
    /** When Yarvis took an approved `app` run's PR out of draft. */
    val prReadyAt: String? = null,
    /** `host`, `locked` or `container`. Null before the build starts. */
    val builderIsolation: String? = null,
    val openRequestPurpose: String? = null,
    val pausedAt: String? = null,
    /** A fed ticket waiting for the user to start it. */
    val awaitingConfirm: Boolean = false,
    val error: String? = null,
    /** Oldest first, as are the reviews. */
    val steps: List<FactoryStep> = emptyList(),
    val criteriaReviews: List<CriteriaReview> = emptyList(),
    val prReviews: List<FactoryPrReview> = emptyList(),
    /** One per repo of the run, and any that were built again. */
    val tickets: List<FactoryTicket> = emptyList(),
)

@Serializable
data class FactoryEvent(
    val id: String,
    /** The ticket it is about; null for one about the whole run. */
    val ticketId: String? = null,
    val kind: String,
    val detail: String? = null,
    val createdAt: String,
)

/** An ended run's numbers. A count read from Claude Code transcripts is null when none was found. */
@Serializable
data class FactoryRunMetrics(
    val builderIsolation: String? = null,
    val reviewerFixRounds: Long = 0,
    /** Null on a run that builds as the user, whose CI the ship stream follows. */
    val ciFixRounds: Long? = null,
    val buildSeconds: Long? = null,
    val firstCommitSeconds: Long? = null,
    val mergeSeconds: Long? = null,
    val inputTokens: Long? = null,
    val outputTokens: Long? = null,
    val cacheReadTokens: Long? = null,
    val cacheWriteTokens: Long? = null,
    val transcripts: Long = 0,
    val sandboxDenials: Long? = null,
    val missingToolCommands: Long? = null,
    val bellItems: Long = 0,
)

/** One run as its page shows it, with every request it made, answered ones included. */
@Serializable
data class FactoryRunDetail(
    val run: FactoryRun,
    /** Oldest first. */
    val events: List<FactoryEvent> = emptyList(),
    val requests: List<FactoryRequest> = emptyList(),
    /** The `user_note` events no session has been given yet. */
    val unreadNoteIds: List<String> = emptyList(),
    /** Null until shortly after the run ends. */
    val metrics: FactoryRunMetrics? = null,
)

@Serializable
data class FactoryConfig(
    val paused: Boolean,
    /** A build with no linked PR after this long fails. */
    val buildTimeoutMinutes: Int,
)

/** An issue a line's feeder last passed over, and why. */
@Serializable
data class FactoryFeedSkip(val lineId: String, val repoId: String, val number: Int, val title: String, val reason: String)

/** How many of a line's tickets build at once: `hold` waits at [limit], `warn` starts anyway. */
@Serializable
data class FactoryInFlight(val limit: Int, val mode: String)

@Serializable
data class FactoryFeeder(val repo: String)

/** The part of a factory line this app shows. Lines are edited in Settings, on the web or the Mac. */
@Serializable
data class FactoryLine(
    val id: String,
    val name: String,
    /** Registered repo ids the line builds in. */
    val repos: List<String> = emptyList(),
    val inFlight: FactoryInFlight,
    val feeder: FactoryFeeder? = null,
)

/** The factory's part of the server's settings (`get_settings`). */
@Serializable
data class FactorySettings(
    /** Null when the user has no lines. */
    val factoryLines: List<FactoryLine>? = null,
    /** Runs building across every line past which the page warns; null for no warning. */
    val factoryInFlightWarning: Int? = null,
)

/** What to queue: an open GitHub issue by [number], or a description of work by [title] and [description]. */
@Serializable
data class NewFactoryRun(
    val lineId: String,
    val repoId: String,
    val number: Long? = null,
    val title: String? = null,
    val description: String? = null,
)

/** One of a request's options, the user's own words, or both. */
@Serializable
data class FactoryAnswer(val choice: String? = null, val answer: String? = null)

@Serializable
internal class FactoryRunList(val runs: List<FactoryRun>)

@Serializable
internal class FactoryRequestList(val requests: List<FactoryRequest>)

@Serializable
internal class FactoryFeedSkipList(val skips: List<FactoryFeedSkip>)

@Serializable
internal class FactoryMove(val direction: String)

@Serializable
internal class FactoryNoteText(val text: String)

@Serializable
internal class FactoryNoteSent(val delivered: Boolean)

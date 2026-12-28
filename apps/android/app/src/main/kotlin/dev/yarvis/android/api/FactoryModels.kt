package dev.yarvis.android.api

import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonTransformingSerializer

// The Factory page's JSON, from the server's `features/factory` and the web's
// `src/lib/factory.ts` and `src/lib/factoryShaping.ts`. Statuses, stages and
// purposes stay strings, so a run in a state this build doesn't know still loads.

/** One agent session or review doing one job for a run. */
@Serializable
data class FactoryStep(
    val id: String,
    /** The ticket it builds or reviews; null for planning, which is the run's. */
    val ticketId: String? = null,
    /** `refine`, `criteria_review`, `breakdown`, `breakdown_review`, `build`, `pr_review` or `integration` (the final check). */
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
    /** The 1-based criterion it is about, or ticket on a review of the tickets; null for them all. */
    val criterion: Int? = null,
    /** The `owner/name` to fix it in, on the final check only. */
    val repo: String? = null,
    val detail: String,
)

@Serializable
data class CriterionEvidence(val n: Int, val ok: Boolean, val evidence: String)

/** One attempt by the criteria checker at reviewing a run's criteria, its tickets or its merged code. */
@Serializable
data class CriteriaReview(
    val id: String,
    /** `criteria`, `breakdown` for the run's tickets, or `integration` for the final check. */
    val subject: String? = null,
    val round: Int,
    /** `pass` or `revise`. Null while it runs and when it failed. */
    val verdict: String? = null,
    val problems: List<CriteriaProblem>? = null,
    /** What it reviewed, as it was then: the criteria, or the tickets' titles. The final check adds the planner's checks. */
    val criteria: List<String> = emptyList(),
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

/** Something a change does, as the reviewer's readers saw it in the code. */
@Serializable
data class SeenBehaviour(val behaviour: String, val path: String, val line: Int? = null, val minor: Boolean = false)

/** Something a change does, with the numbers of the criteria it belongs to, or the user's sentence that asks for it. */
@Serializable
data class CoveredBehaviour(
    val behaviour: String,
    val path: String,
    val line: Int? = null,
    val criteria: List<Int> = emptyList(),
    val quote: String? = null,
)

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
    /** What the change does that nobody asked for. Any that isn't minor is a finding too. */
    val uncovered: List<SeenBehaviour>? = null,
    /** The rest of what it does, with what asks for each. */
    val covered: List<CoveredBehaviour>? = null,
    /** App-written notes on what that check left out. */
    val ledgerNotes: List<String>? = null,
    /** App-written: the files whose comments that check couldn't leave out. */
    val commentsNote: String? = null,
    val costUsd: Double? = null,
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
    /** How many pull requests the run makes. */
    val runTickets: Int = 1,
    /** How many unfinished tickets wait on the answer. The list comes with the one holding up the most first. */
    val holdsUp: Int = 1,
)

/** One pull request's worth of a run's work. */
@Serializable
data class FactoryTicket(
    val id: String,
    val repoOwner: String,
    val repoName: String,
    /** Its number in the run's breakdown; null when the run wasn't split. Two tickets may share a repo. */
    val number: Int? = null,
    /** The planner's name for it, and what it said the ticket covers. */
    val title: String? = null,
    val scope: String? = null,
    /** Numbers of the tickets that have to merge before this one is built. */
    val dependsOn: List<Int> = emptyList(),
    /** The issue or work item it is filed as in its line's tracker. */
    val trackerUrl: String? = null,
    /**
     * `waiting` until the run's plan is approved, then `build_queued`, `build`,
     * `pr_review` and `pr_open`, and last how it ended, in a run's words.
     */
    val status: String,
    /** The criteria this ticket's PR has to meet. */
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
    /** The user built it again, so a later ticket stands in for it. */
    val replaced: Boolean = false,
)

/** The split into tickets the planner last proposed. */
@Serializable
data class FactoryBreakdown(
    /** What the planner says to check once everything has merged. */
    val checks: List<String> = emptyList(),
)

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
    /**
     * Where a building run is: `refine`, `criteria_review`, `gate_a`,
     * `breakdown`, `breakdown_review`, `gate_b`, `build_queued`, `build`,
     * `pr_review`, `integration` (the final check) or `gate_c`.
     */
    val stage: String? = null,
    val criteria: List<String>? = null,
    /** `complete`, `gaps`, `vague` or `too_big`. */
    val refineVerdict: String? = null,
    /** The planner's notes beside its criteria. */
    val refineNotes: String? = null,
    /** Who let the criteria through gate A: `user`, `auto` or `auto_after_checker`. Null before it. */
    val gateAPassedBy: String? = null,
    /** Who let the tickets through gate B, as [gateAPassedBy]. Null on a run that wasn't split. */
    val gateBPassedBy: String? = null,
    val breakdown: FactoryBreakdown? = null,
    /** The criteria came with a shaped plan the user accepted. */
    val criteriaAccepted: Boolean = false,
    /** Refine said the ticket is too big for one PR, so it is split into several. */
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
    /** One per pull request, and any that were built again. */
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
data class FactoryFeedSkip(val lineId: String, val number: Int, val title: String, val reason: String)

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

/** Leaves out a line this build can't read, so the others still show. */
internal object FactoryLinesSerializer : JsonTransformingSerializer<List<FactoryLine>>(ListSerializer(FactoryLine.serializer())) {
    override fun transformDeserialize(element: JsonElement): JsonElement =
        if (element is JsonArray) JsonArray(element.filter(::isReadable)) else element

    private fun isReadable(line: JsonElement): Boolean =
        runCatching { YarvisJson.decodeFromJsonElement(FactoryLine.serializer(), line) }.isSuccess
}

/** The factory's part of the server's settings (`get_settings`). */
@Serializable
data class FactorySettings(
    /** Null when the user has no lines. */
    @Serializable(with = FactoryLinesSerializer::class)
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

/** A problem with what a merged ticket delivered. */
@Serializable
data class FactoryProblem(val title: String, val details: String)

/** How long one line's work took in one stage, over the last 30 days. */
@Serializable
data class StageTime(
    val lineId: String,
    val lineName: String? = null,
    val stage: String,
    /** How many times work left the stage. */
    val stays: Int,
    val medianSeconds: Double,
    val longestSeconds: Double,
)

/** Live work that has been in its stage longer than any before it. */
@Serializable
data class SlowStay(
    val runId: String,
    val ticketId: String? = null,
    val stage: String,
    val since: String,
    val longestSeconds: Double,
)

@Serializable
data class FactoryTiming(val stages: List<StageTime> = emptyList(), val slow: List<SlowStay> = emptyList())

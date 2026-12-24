package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.FactoryLine
import dev.yarvis.android.api.FactoryRequest
import dev.yarvis.android.api.FactoryRun
import dev.yarvis.android.api.FactoryTicket

// Where a run stands and what it waits on, as the web has it
// (`src/components/factory/board.ts` and `src/lib/factory.ts`).

/** A PR's link. The server can know a PR's address before its number. */
fun prLabel(number: Int?): String = if (number == null) "PR" else "PR #$number"

/** The board's columns, in the order a run moves through them. */
enum class FactoryColumn(val label: String) {
    Queued("Queued"),
    Refine("Refine"),
    CriteriaReview("Criteria review"),
    GateA("Gate A"),
    Building("Building"),
    PrReview("PR review"),
    Fixing("Fix rounds"),
    Shipping("Shipping"),
    Finished("Done or failed"),
}

/** How a status is coloured; the screen picks the colour. */
enum class FactoryTone { Waiting, Working, Good, Bad, Over }

/** The run's tickets, without those a later one stands in for. */
fun currentTickets(run: FactoryRun): List<FactoryTicket> = run.tickets.filterNot { it.replaced }

/** Whether the run builds in several repos, so what it shows is per ticket. */
fun hasManyTickets(run: FactoryRun): Boolean = currentTickets(run).size > 1

fun isLive(run: FactoryRun): Boolean = run.status in setOf("queued", "building", "pr_open")

/**
 * Whether a run is paused. One paused while it built stays paused when it goes
 * on to ship. Runs that ended under an older server may still have a pause time.
 */
fun isPaused(run: FactoryRun): Boolean = run.pausedAt != null && isLive(run)

/** A run that is only shipping can't be paused, but a paused one can always be resumed. */
fun canPauseOrResume(run: FactoryRun): Boolean = isPaused(run) || run.status == "queued" || run.status == "building"

/**
 * A run's ticket in a few words: `widget#7`, or `widget description 1a2b3c4d`
 * (the run's short id, as bell items name it) when it has no issue. A run in
 * several repos names each.
 */
fun ticketRef(run: FactoryRun): String = when {
    hasManyTickets(run) -> "${currentTickets(run).joinToString(" + ") { it.repoName }} description ${run.id.take(8)}"
    run.sourceKind == "description" -> "${run.repoName} description ${run.id.take(8)}"
    else -> "${run.repoName}#${run.sourceNumber}"
}

/** [ticketRef] with each repo's owner, for the run's own page. */
fun fullTicketRef(run: FactoryRun): String =
    if (hasManyTickets(run)) {
        "${currentTickets(run).joinToString(" + ") { it.fullName }} description ${run.id.take(8)}"
    } else {
        "${run.repoOwner}/${ticketRef(run)}"
    }

fun shipStageLabel(stage: String): String = when (stage) {
    "ci" -> "CI"
    "reviewer" -> "Reviewer"
    "feedback" -> "Review feedback"
    "staging_test" -> "Staging test"
    "merge" -> "Merge"
    "deploy" -> "Deploy"
    "monitor_deploy" -> "Watch deploy"
    "monitor_production" -> "Watch production"
    "test_production" -> "Production test"
    "done" -> "Done"
    else -> stage
}

/** A ticket that has shipped or ended shares its status's name with a run. */
private fun runStatusLabel(status: String): String = when (status) {
    "queued" -> "Queued"
    "building" -> "Building"
    "pr_open" -> "Shipping"
    "merged" -> "Merged"
    "closed" -> "PR closed"
    "handed_off" -> "Handed to you"
    "failed" -> "Failed"
    "cancelled" -> "Cancelled"
    else -> words(status)
}

private fun runStatusTone(status: String): FactoryTone = when (status) {
    "building" -> FactoryTone.Working
    "pr_open", "merged" -> FactoryTone.Good
    "failed" -> FactoryTone.Bad
    "closed", "cancelled" -> FactoryTone.Over
    else -> FactoryTone.Waiting
}

private fun stageLabel(stage: String): String = when (stage) {
    "refine" -> "Refining"
    "criteria_review" -> "Checking criteria"
    "gate_a" -> "Criteria to approve"
    "build_queued" -> "Starting build"
    "build" -> "Building"
    "pr_review" -> "Reviewing the PR"
    else -> words(stage)
}

/** A server value this build has no label for, such as `ship_stalled`, as words. */
internal fun words(value: String): String = value.replace('_', ' ')

/** How a request reads on a card, before ": you". */
private fun requestShort(purpose: String): String = when (purpose) {
    "question" -> "Question"
    "blocked" -> "Blocked"
    "unreported" -> "No report"
    "gate" -> "Gate A"
    "vague_refine" -> "Vague ticket"
    "review_failed" -> "Criteria check failed"
    "pr_review_unresolved" -> "PR review"
    "pr_review_failed" -> "PR review failed"
    "ship_stalled" -> "Ship stream stalled"
    "pr_closed" -> "PR closed"
    "stream_dropped" -> "Ship stream gone"
    "pr_head_changed" -> "PR changed"
    "fed_confirm" -> "Start fed ticket"
    "approve_pr" -> "Approve the PR"
    "app_pr_unpublished" -> "PR has commits the factory didn't publish"
    "app_checks_failed" -> "CI failed"
    "app_head_moved" -> "PR moved after your approval"
    "app_merge_refused" -> "GitHub refused the merge"
    "app_merge_blocked" -> "Merge stuck"
    else -> "Request"
}

/**
 * An `app` PR has no ship stream: Yarvis merges it once the user approves and
 * CI passes, so its label says which of those it waits on.
 */
private fun appPrLabel(openPurpose: String?, approved: Boolean, markedReady: Boolean): String = when (openPurpose) {
    "approve_pr" -> "Waiting for your approval"
    "pr_closed" -> "PR closed on GitHub"
    "pr_head_changed" -> "PR changed after review"
    "app_pr_unpublished", "app_checks_failed", "app_head_moved", "app_merge_refused", "app_merge_blocked" -> requestShort(openPurpose)
    else -> when {
        !approved -> "Waiting for your approval"
        markedReady -> "Approved, merging once CI passes"
        else -> "Approved, marking ready"
    }
}

/** False for a run in several repos, whose tickets may each wait on something else. */
private fun isAppPr(run: FactoryRun) = !hasManyTickets(run) && run.status == "pr_open" && run.githubIdentity == "app"

private fun appPrLabel(run: FactoryRun) =
    appPrLabel(run.openRequestPurpose, approved = run.approvalReviewId != null, markedReady = run.prReadyAt != null)

fun statusLabel(run: FactoryRun): String = when {
    run.status == "building" && run.stage != null -> stageLabel(run.stage)
    isAppPr(run) -> appPrLabel(run)
    run.status == "pr_open" && run.shipStage != null && !hasManyTickets(run) -> "Shipping (${shipStageLabel(run.shipStage)})"
    else -> runStatusLabel(run.status)
}

fun tone(run: FactoryRun): FactoryTone = runStatusTone(run.status)

/** Where one ticket of a run with several repos is, given its open requests. */
fun ticketLabel(ticket: FactoryTicket, open: List<FactoryRequest> = emptyList()): String = when {
    ticket.replaced -> "${runStatusLabel(if (ticket.status == "closed") "closed" else "failed")}, replaced"
    ticket.status == "waiting" -> "Waiting for the criteria"
    ticket.status in BUILDING_TICKET -> stageLabel(ticket.status)
    ticket.status == "pr_open" && ticket.githubIdentity == "app" ->
        appPrLabel(open.firstOrNull()?.purpose, ticket.approved, ticket.markedReady)
    ticket.status == "pr_open" && ticket.shipStage != null -> "Shipping (${shipStageLabel(ticket.shipStage)})"
    else -> runStatusLabel(ticket.status)
}

fun tone(ticket: FactoryTicket): FactoryTone =
    if (ticket.status in BUILDING_TICKET) FactoryTone.Working else runStatusTone(ticket.status)

private val BUILDING_TICKET = setOf("build_queued", "build", "pr_review")

/**
 * The PR reviewer's latest round, once it has sent the PR back. A run in
 * several repos has one only when every ticket still building is being fixed.
 */
private fun fixRound(run: FactoryRun): Int? {
    if (!hasManyTickets(run)) return run.prReviews.maxOfOrNull { it.round }
    val rounds = currentTickets(run).filter { it.status == "build" }.map { ticket ->
        run.prReviews.filter { it.ticketId == ticket.id }.maxOfOrNull { it.round } ?: 0
    }
    return if (rounds.all { it > 0 }) rounds.maxOrNull() else null
}

fun columnOf(run: FactoryRun): FactoryColumn = when (run.status) {
    "queued" -> FactoryColumn.Queued
    "pr_open" -> FactoryColumn.Shipping
    "building" -> when (run.stage) {
        "refine" -> FactoryColumn.Refine
        "criteria_review" -> FactoryColumn.CriteriaReview
        "gate_a" -> FactoryColumn.GateA
        "pr_review" -> FactoryColumn.PrReview
        // A build after a PR review is the builder fixing what it found.
        "build" -> if (fixRound(run) == null) FactoryColumn.Building else FactoryColumn.Fixing
        else -> FactoryColumn.Building
    }
    else -> FactoryColumn.Finished
}

/** What a run waits on, in one line: the user when it has an open request, else whoever has it now. */
fun waitingOn(run: FactoryRun, open: List<FactoryRequest>): String {
    if (isPaused(run)) {
        return if (open.isEmpty()) "Run paused" else "Run paused · ${waitingOn(run.copy(pausedAt = null), open)}"
    }
    open.firstOrNull()?.let { first ->
        val you = "${requestShort(first.purpose)}: you"
        return if (open.size > 1) "$you (+${open.size - 1} more)" else you
    }
    return when (columnOf(run)) {
        // Read off the run, so it shows even before its Start request is filed.
        FactoryColumn.Queued -> if (run.awaitingConfirm) "Waiting for you to start" else "Waiting for a slot"
        FactoryColumn.Refine -> "Planner writing criteria"
        FactoryColumn.CriteriaReview -> "Checker reviewing criteria"
        FactoryColumn.GateA -> "Gate A"
        FactoryColumn.Building -> if (run.stage == "build_queued") "Starting the build" else "Builder working"
        FactoryColumn.PrReview -> "Reviewer reading the PR"
        FactoryColumn.Fixing -> "Builder fixing, round ${fixRound(run)}"
        FactoryColumn.Shipping -> when {
            isAppPr(run) -> appPrLabel(run)
            run.shipStage != null && !hasManyTickets(run) -> "Ship stream: ${shipStageLabel(run.shipStage)}"
            else -> "Shipping"
        }
        FactoryColumn.Finished -> runStatusLabel(run.status)
    }
}

/** One lane of the board: a line and its runs. */
data class FactoryLane(val key: String, val name: String, val runs: List<FactoryRun>) {
    /** The columns that hold a run, in board order. A phone has no room for the empty ones. */
    val columns: List<Pair<FactoryColumn, List<FactoryRun>>>
        get() = FactoryColumn.entries.mapNotNull { column ->
            runs.filter { columnOf(it) == column }.takeIf { it.isNotEmpty() }?.let { column to it }
        }
}

/**
 * Runs grouped by line, in Settings' order. A run whose line was since deleted
 * keeps a lane under the name it was queued with.
 */
fun boardLanes(runs: List<FactoryRun>, lines: List<FactoryLine>): List<FactoryLane> {
    val lanes = LinkedHashMap<String, FactoryLane>()
    for (line in lines) lanes[line.id] = FactoryLane(line.id, line.name, emptyList())
    for (run in runs) {
        val key = run.lineId.orEmpty()
        val lane = lanes[key] ?: FactoryLane(key, run.lineName ?: "No line", emptyList())
        lanes[key] = lane.copy(runs = lane.runs + run)
    }
    return lanes.values.filter { it.runs.isNotEmpty() }
}

data class QueueMoves(val up: Boolean, val down: Boolean)

/**
 * Which way a queued run can move, or null for one that isn't queued. The
 * server only swaps a run with a neighbour of the same priority.
 */
fun queueMoves(run: FactoryRun, runs: List<FactoryRun>): QueueMoves? {
    if (run.status != "queued") return null
    val peers = runs.filter { it.status == "queued" && it.priority == run.priority }.map { it.id }
    val place = peers.indexOf(run.id)
    return QueueMoves(up = place > 0, down = place >= 0 && place < peers.lastIndex)
}

/** One count above the board. [over] when it is past its limit. */
data class InFlightCount(val text: String, val over: Boolean)

/** The runs building in all, then on each line against its limit. */
fun inFlightCounts(runs: List<FactoryRun>, lines: List<FactoryLine>, warningAt: Int?): List<InFlightCount> {
    val building = runs.filter { it.status == "building" }
    val total = InFlightCount(
        "${building.size} building" + (warningAt?.let { " (warning past $it)" } ?: ""),
        over = warningAt != null && building.size > warningAt,
    )
    return listOf(total) + lines.map { line ->
        val count = building.count { it.lineId == line.id }
        InFlightCount(
            "${line.name}: $count/${line.inFlight.limit}" + if (line.inFlight.mode == "warn") " (warn)" else "",
            over = count > line.inFlight.limit,
        )
    }
}

/** The time limit as typed, or null when it isn't one the server takes. */
fun parseTimeLimit(text: String): Int? = text.trim().toIntOrNull()?.takeIf { it in 5..24 * 60 }

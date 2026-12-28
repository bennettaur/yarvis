package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.CriteriaProblem
import dev.yarvis.android.api.CriteriaReview
import dev.yarvis.android.api.CriterionEvidence
import dev.yarvis.android.api.FactoryPrReview
import dev.yarvis.android.api.FactoryRequest
import dev.yarvis.android.api.FactoryRun
import dev.yarvis.android.api.FactoryRunDetail
import dev.yarvis.android.api.FactoryRunMetrics
import dev.yarvis.android.api.FactoryStep
import dev.yarvis.android.api.FactoryTicket
import dev.yarvis.android.api.PrFinding
import java.text.NumberFormat
import java.time.DateTimeException
import java.time.Instant
import java.time.OffsetDateTime
import java.util.Locale
import kotlin.math.roundToLong

// The wording and rules of a run's page, as the web has them
// (`src/components/factory/FactoryRunPage.tsx`).

/** The server's limit on a note. */
const val MAX_NOTE_CHARS = 2000

private const val NOTE_SENT = "Sent to the running session, and saved on the run."

/** The same words as `NOTE_SAVED` in the server's `factory/notes.rs`. */
private const val NOTE_SAVED =
    "Saved on the run. The next step that talks to the planner's or builder's session will read it. If no such step " +
        "comes (say, the PR passes review and ships), the note is never delivered, and the run's page marks it undelivered."

fun noteOutcome(delivered: Boolean): String = if (delivered) NOTE_SENT else NOTE_SAVED

// ---- criteria ----

/**
 * Some of a run's criteria, numbered from [start]. A run with several tickets
 * numbers them through from the first, as the criteria checker does.
 */
data class CriteriaGroup(
    /** The ticket's name; null on a run with one. */
    val name: String?,
    val criteria: List<String>,
    val start: Int,
)

fun criteriaGroups(run: FactoryRun): List<CriteriaGroup> {
    if (!hasManyTickets(run)) return listOf(CriteriaGroup(null, run.criteria.orEmpty(), start = 1))
    var start = 1
    return currentTickets(run).map { ticket ->
        CriteriaGroup(ticketName(ticket), ticket.criteria, start).also { start += ticket.criteria.size }
    }
}

fun hasCriteriaToShow(run: FactoryRun): Boolean =
    criteriaGroups(run).any { it.criteria.isNotEmpty() } || !run.refineNotes.isNullOrEmpty() || run.gateAPassedBy != null

/** How many of the page's criteria come before a ticket's own, since a reviewer numbers only that ticket's. */
fun criteriaBefore(run: FactoryRun, ticket: FactoryTicket): Int =
    (criteriaGroups(run).find { it.name == ticketName(ticket) }?.start ?: 1) - 1

fun criteriaHeading(run: FactoryRun): String {
    val who = when {
        run.gateBPassedBy != null -> "Acceptance criteria, as the planner split them between tickets"
        run.criteriaAccepted -> "Acceptance criteria, as you accepted them with the plan"
        else -> "Acceptance criteria, as the planner wrote them"
    }
    val verdict = when (run.refineVerdict) {
        null -> return "$who:"
        "gaps" -> "had gaps"
        "vague" -> "too vague"
        "too_big" -> "too big for one PR"
        else -> run.refineVerdict
    }
    return "$who (it judged the ticket $verdict):"
}

private fun passedBy(who: String): String = when (who) {
    "user" -> "Approved by you"
    "auto_after_checker" -> "Let through by the line after the checker passed them"
    else -> "Let through by the line"
}

/** Who let the criteria through gate A. */
fun gateALabel(run: FactoryRun): String? = run.gateAPassedBy?.let(::passedBy)

/** Who let the split into tickets through gate B. */
fun gateBLabel(run: FactoryRun): String? = run.gateBPassedBy?.let { "Split into tickets. ${passedBy(it)}" }

/** What the planner says to check once everything has merged, on a run it split. */
fun checksAfterMerge(run: FactoryRun): List<String> =
    if (run.gateBPassedBy == null) emptyList() else run.breakdown?.checks.orEmpty()

/**
 * Whether the run's tickets are the ones to build: a run that ended while its
 * work was being split still has those from before.
 */
private fun planApproved(run: FactoryRun): Boolean =
    run.gateBPassedBy != null || (run.gateAPassedBy != null && run.steps.none { it.kind == "breakdown" })

/** Whether a failed or closed ticket can be built again. */
fun canRetry(run: FactoryRun, ticket: FactoryTicket): Boolean =
    planApproved(run) && run.status != "cancelled" && !ticket.replaced && ticket.status in setOf("failed", "closed")

/** Whose words a ticket's title is. The app names the one it adds for what the final check found. */
fun ticketTitleLead(title: String): String? = "The planner calls it:".takeUnless { title == "Fix what the final check found" }

// ---- reviews ----

/** How a kind of review is worded: its name, one of the numbered things it judges, and its verdicts on one. */
private class ReviewWords(val title: String, val item: String, val ok: String, val notOk: String)

private fun wordsFor(subject: String?): ReviewWords = when (subject) {
    null, "criteria" -> ReviewWords("Criteria check", "criterion", "met", "not met")
    "breakdown" -> ReviewWords("Ticket check", "ticket", "right", "not right")
    "integration" -> ReviewWords("Final check", "item", "met", "not met")
    else -> ReviewWords("Check", "item", "met", "not met")
}

fun reviewTitle(review: CriteriaReview): String = "${wordsFor(review.subject).title}, round ${review.round}"

fun evidenceHeading(review: CriteriaReview): String =
    wordsFor(review.subject).item.let { "The checker's evidence, $it by $it:" }

fun evidenceLine(review: CriteriaReview, entry: CriterionEvidence): String {
    val words = wordsFor(review.subject)
    // The final check's items aren't numbered anywhere else on the page.
    val about = review.criteria.getOrNull(entry.n - 1)?.takeIf { review.subject == "integration" }?.let { " ($it)" }.orEmpty()
    val item = words.item.replaceFirstChar(Char::uppercase)
    return "$item ${entry.n}: ${if (entry.ok) words.ok else words.notOk}$about — ${entry.evidence}"
}

fun outcome(review: CriteriaReview): String = when {
    review.subject == "integration" && review.verdict == "pass" -> "no problems in the merged code"
    review.subject == "integration" && review.verdict != null -> "it found problems in the merged code"
    review.verdict == "pass" -> "the checker passed them"
    review.verdict == "revise" -> "the checker asked for changes"
    review.error != null -> "the check failed"
    else -> "checking"
}

fun outcome(review: FactoryPrReview): String = when {
    review.verdict == "pass" -> "the reviewer passed it"
    review.verdict == "fix" -> "the reviewer asked for fixes"
    review.error != null -> "the review failed"
    else -> "reviewing"
}

/** What the review cost, to follow [outcome]. */
fun reviewCost(review: FactoryPrReview): String = review.costUsd?.let { " · $%.2f".format(Locale.ROOT, it) }.orEmpty()

private fun behaviour(what: String, path: String, line: Int?) = "$what ($path${line?.let { ":$it" }.orEmpty()})"

/** What a change does that nobody asked for, leaving out what is already a finding. */
fun minorExtras(review: FactoryPrReview): List<String> =
    review.uncovered.orEmpty().filter { it.minor }.map { behaviour(it.behaviour, it.path, it.line) }

fun minorExtrasLabel(count: Int): String = "$count minor change${if (count == 1) "" else "s"} nobody asked for"

/** Each thing a change does with what asks for it, so a wrong match can be seen. [offset] is as in [findingLead]. */
fun askedFor(review: FactoryPrReview, offset: Int): List<String> = review.covered.orEmpty().map { item ->
    val why = item.quote?.takeIf { it.isNotEmpty() }?.let { "“$it”" } ?: "criterion ${item.criteria.joinToString(", ") { "${it + offset}" }}"
    "${behaviour(item.behaviour, item.path, item.line)}: $why"
}

fun askedForLabel(count: Int): String =
    if (count == 1) "1 change matched to what asked for it" else "$count changes matched to what asked for them"

/** The tickets the user can report a problem with. */
fun mergedTickets(run: FactoryRun): List<FactoryTicket> = currentTickets(run).filter { it.status == "merged" }

/** The server's limit on a problem's title, which becomes the new ticket's. */
const val MAX_PROBLEM_TITLE_CHARS = 256

const val PROBLEM_QUEUED = "Queued a new run to fix it, with this work's PR and criteria in its ticket."

/** Says whose words a problem's detail is, and what it is about. [subject] is its review's. */
fun problemLead(problem: CriteriaProblem, subject: String? = null): String {
    val label = when {
        subject == "breakdown" && problem.kind == "untestable" -> "can't merge by itself"
        problem.kind == "contradicts_ticket" -> "contradicts the ticket"
        problem.kind == "beyond_ticket" -> "beyond the ticket"
        else -> words(problem.kind)
    }
    val item = problem.criterion?.let { ", ${wordsFor(subject).item} $it" }.orEmpty()
    val repo = problem.repo?.takeIf { it.isNotEmpty() }?.let { ", in $it" }.orEmpty()
    return "The checker says ($label$item$repo):"
}

/** Says whose words a finding's detail is, and what it is about. [offset] is the ticket's [criteriaBefore]. */
fun findingLead(finding: PrFinding, offset: Int): String {
    val label = when (finding.kind) {
        "unmet" -> "criterion not met"
        "out_of_scope" -> "out of scope"
        else -> words(finding.kind)
    }
    val criterion = finding.criterion?.let { ", criterion ${it + offset}" }.orEmpty()
    val location = finding.location?.takeIf { it.isNotEmpty() }?.let { ", $it" }.orEmpty()
    return "The reviewer says ($label$criterion$location):"
}

fun criterionLine(n: Int, met: Boolean, evidence: String): String = "Criterion $n: ${if (met) "met" else "not met"} — $evidence"

// ---- steps ----

/** A step in one line: what it is, where it stands, and its summary, labelled when it is a session's words. */
fun stepLine(step: FactoryStep): String {
    val kind = when (step.kind) {
        "refine" -> "Refine"
        "criteria_review" -> "Criteria check"
        "breakdown" -> "Breakdown"
        "breakdown_review" -> "Ticket check"
        "pr_review" -> "PR review"
        "integration" -> "Final check"
        "build" -> "Build"
        else -> words(step.kind)
    }
    val status = if (step.status == "waiting") "waiting on you" else step.status
    // "done" and "failed" share their status's name, so only a report that
    // differs from where the step ended says something new.
    val reported = step.outcome?.takeIf { it != step.status }?.let { " (reported ${words(it)})" }.orEmpty()
    // The reviews have no session, so their summary is always the app's.
    val speaker = when {
        step.outcome == null -> ""
        step.kind == "refine" || step.kind == "breakdown" -> "the planner says "
        step.kind == "build" -> "the builder says "
        else -> ""
    }
    val summary = step.summary?.takeIf { it.isNotEmpty() }?.let { ": $speaker$it" }.orEmpty()
    return "$kind $status$reported$summary"
}

// ---- requests ----

fun openRequests(detail: FactoryRunDetail): List<FactoryRequest> = detail.requests.filter { it.status == "open" }

/** With several tickets, a ticket's own steps and requests show under it instead. */
fun isForWholeRun(run: FactoryRun, ticketId: String?): Boolean = ticketId == null || !hasManyTickets(run)

// ---- timeline ----

data class TimelineEntry(
    val key: String,
    val at: String,
    val text: String,
    val detail: String? = null,
    /** A note no session has been given yet. */
    val undelivered: Boolean = false,
)

/** What each of the run's events means, in the app's words. */
private val EVENT_LABELS = mapOf(
    "queued" to "Queued",
    "refining" to "Planner started",
    "refined" to "Planner wrote the criteria",
    "checker_sent_back" to "Checker sent the criteria back",
    "breaking_down" to "Planner asked to split the work",
    "broken_down" to "Planner split the work into tickets",
    "checker_sent_tickets_back" to "Checker sent the tickets back",
    "tickets_sent_back" to "You sent the tickets back",
    "building" to "Build started",
    "pr_review" to "PR sent to the reviewer",
    "pr_sent_back" to "Reviewer sent the PR back",
    "pr_review_again" to "PR goes back to the reviewer",
    "pr_open" to "PR passed review",
    "shipping" to "Ship stream took the PR",
    "pr_head_moved" to "The PR changed after review",
    "pr_change_shipped" to "You chose to ship the changed PR",
    "step_reported" to "A step reported",
    "answer_sent" to "Your answer was sent",
    "reminded" to "The session was reminded to report",
    "escalated" to "Asked you to step in",
    "requeue_refused" to "Couldn't queue the ticket again",
    "problem_reported" to "You reported a problem",
    "follows_up" to "Queued for a problem with",
    "failed" to "Failed",
    "cancelled" to "Cancelled",
    "ticket_queued_again" to "You built it again",
    "final_check" to "The final check finished",
    "fix_queued" to "You asked for a fix",
    "issue_closed" to "Closed the issue",
    "marked_ready" to "Marked the PR ready",
    "auto_merged" to "Merged the PR",
    "auto_merge_waiting" to "Couldn't merge the PR yet",
    "tracker_filed" to "Filed in the tracker",
    "tracker_failed" to "Couldn't file it in the tracker",
    "user_note" to "You left a note",
    "note_delivered" to "Your note went to the running session",
    "paused" to "You paused the run",
    "resumed" to "You resumed the run",
)

/**
 * The run's events and requests, oldest first. With several tickets, each event
 * names the one it is about. A request's title already does.
 */
fun timeline(detail: FactoryRunDetail): List<TimelineEntry> {
    val names = if (hasManyTickets(detail.run)) detail.run.tickets.associate { it.id to shortTicketName(it) } else emptyMap()
    val entries = detail.events.map { event ->
        val about = names[event.ticketId]?.let { "$it: " }.orEmpty()
        TimelineEntry(
            key = "e:${event.id}",
            at = event.createdAt,
            text = about + (EVENT_LABELS[event.kind] ?: words(event.kind)),
            detail = event.detail,
            undelivered = event.id in detail.unreadNoteIds,
        )
    } + detail.requests.flatMap { request ->
        listOfNotNull(
            TimelineEntry("q:${request.id}", request.createdAt, "Asked you: ${request.title}"),
            request.answeredAt?.takeIf { request.status == "answered" }?.let { at ->
                val via = if (request.answeredVia == "chat") " (through the assistant)" else ""
                val what = listOf(request.choice, request.answer).filterNot { it.isNullOrEmpty() }.joinToString(" — ")
                TimelineEntry("a:${request.id}", at, "You answered$via: ${request.title}", what.ifEmpty { null })
            },
        )
    }
    // Each date is parsed once, not on every comparison: a run can have hundreds of events.
    return entries.map { instant(it.at) to it }.sortedBy { it.first }.map { it.second }
}

private fun instant(iso: String): Instant = try {
    OffsetDateTime.parse(iso).toInstant()
} catch (_: DateTimeException) {
    Instant.MIN
}

// ---- metrics ----

/** "42s", "7m" or "2h 5m". */
internal fun formatDuration(seconds: Long): String {
    if (seconds < 60) return "${seconds}s"
    val minutes = (seconds / 60.0).roundToLong()
    return if (minutes < 60) "${minutes}m" else "${minutes / 60}h ${minutes % 60}m"
}

/** The metrics block's rows. "Not recorded" stands for a missing number: no transcript was found, or it doesn't apply. */
fun metricRows(metrics: FactoryRunMetrics, locale: Locale = Locale.getDefault()): List<Pair<String, String>> {
    val none = "not recorded"
    val numbers = NumberFormat.getIntegerInstance(locale)
    fun count(n: Long?) = n?.let(numbers::format) ?: none
    fun time(seconds: Long?) = seconds?.let(::formatDuration) ?: none
    val tokens = if (metrics.inputTokens == null) {
        none
    } else {
        listOf(metrics.inputTokens, metrics.outputTokens, metrics.cacheReadTokens, metrics.cacheWriteTokens)
            .joinToString(" / ") { count(it ?: 0) }
    }
    return listOf(
        "Isolation" to (metrics.builderIsolation ?: none),
        "PR reviewer fix rounds" to count(metrics.reviewerFixRounds),
        "CI fix rounds" to count(metrics.ciFixRounds),
        "Build time" to time(metrics.buildSeconds),
        "To first commit" to time(metrics.firstCommitSeconds),
        "To merge" to time(metrics.mergeSeconds),
        "Tokens (in / out / cache read / cache write)" to tokens,
        "Sandbox denials" to count(metrics.sandboxDenials),
        "Commands not found" to count(metrics.missingToolCommands),
        "Questions from the builder" to count(metrics.bellItems),
    )
}

fun metricsFootnote(metrics: FactoryRunMetrics): String =
    "Read from ${metrics.transcripts} Claude Code transcript${if (metrics.transcripts == 1L) "" else "s"}. Sandbox denials " +
        "and missing commands are counted from the builder's command output, so they are rough."

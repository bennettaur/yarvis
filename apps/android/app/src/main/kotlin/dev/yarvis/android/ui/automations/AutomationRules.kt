package dev.yarvis.android.ui.automations

import dev.yarvis.android.api.BuiltInJob
import dev.yarvis.android.api.ChatTask
import dev.yarvis.android.api.HeadsDownRoutine
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.JobRunOutcome
import dev.yarvis.android.api.JobSchedule
import dev.yarvis.android.api.ScheduledJobRun
import dev.yarvis.android.api.ScheduledJobStatus
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.ui.factory.showInvisible
import dev.yarvis.android.ui.headsdown.dateAndTime
import dev.yarvis.android.ui.headsdown.everyLabel
import dev.yarvis.android.ui.headsdown.parseInstant
import dev.yarvis.android.ui.headsdown.relativeToNow
import dev.yarvis.android.ui.headsdown.splitWorkspaceMentions
import dev.yarvis.android.ui.headsdown.timeOfDay
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale

// One list out of everything that runs without the user: their scheduled jobs,
// heads-down routines and watches, and what the assistant scheduled in a chat.
// Each keeps its own store and engine; this only lines them up by next run.

sealed interface AutomationSource {
    data class Job(val status: ScheduledJobStatus) : AutomationSource

    data class Routine(val routine: HeadsDownRoutine) : AutomationSource

    data class Watch(val stream: WorkStream) : AutomationSource

    data class Task(val task: ChatTask) : AutomationSource
}

enum class ResultTone { Ok, Error, Running, Plain }

/** How an automation last went. */
data class RowResult(val text: String, val tone: ResultTone)

data class AutomationRow(
    val key: String,
    /** What it is, in a word or two. */
    val label: String,
    val title: String,
    val on: Boolean,
    /** When it can next run, for the order. Null when nothing says when. */
    val nextAt: Instant?,
    /** The same in words, or why there is no time. */
    val next: String,
    val result: RowResult?,
    val source: AutomationSource,
)

fun jobKey(id: String) = "job:$id"

/** A time as short as it can be while still naming the day: "2:00 AM", "tomorrow 2:00 AM". */
fun formatWhen(at: Instant, now: Instant = Instant.now()): String {
    val zone = ZoneId.systemDefault()
    val day = at.atZone(zone).toLocalDate()
    val today = now.atZone(zone).toLocalDate()
    val time = timeOfDay(at.toString())
    return when (day) {
        today -> time
        today.plusDays(1) -> "tomorrow $time"
        else -> "${DateTimeFormatter.ofPattern("EEE, MMM d").format(day)}, $time"
    }
}

private data class Next(val at: Instant?, val text: String)

private fun noTime(text: String) = Next(null, text)

/** How many watches a pass checks. Mirrors `MAX_WATCHES_PER_PASS` in the server's `watches.rs`. */
private const val MAX_WATCHES_PER_PASS = 5

/** The next pass, or in [none] why there won't be one. [exact] when the server said when. */
private class NextPass(val at: Instant?, val none: String = "", val exact: Boolean = false)

private fun nextPass(status: HeadsDownStatus, now: Instant): NextPass {
    val run = status.run ?: return NextPass(null, "when heads down is on")
    if (run.pausedAt != null) return NextPass(null, "when heads down resumes")
    if (status.maxPassesPerDay != null && status.passesToday >= status.maxPassesPerDay) {
        val zone = ZoneId.systemDefault()
        return NextPass(now.atZone(zone).toLocalDate().plusDays(1).atStartOfDay(zone).toInstant())
    }
    val planned = status.nextPassAt?.let(::parseInstant)
    if (planned != null && planned.isAfter(now)) return NextPass(planned, exact = true)
    // The server leaves out a next pass that would come after the stop time.
    if (planned == null && status.lastPass?.finishedAt != null && run.stopAt != null) return NextPass(null, "not before heads down stops")
    return NextPass(now)
}

/** When a pass can take on something due at [dueAt], since only a pass runs it. */
private fun nextInPass(dueAt: String?, status: HeadsDownStatus?, now: Instant): Next {
    val due = dueAt?.let(::parseInstant) ?: now
    if (status == null) return Next(due, "due ${formatWhen(due, now)}")
    val pass = nextPass(status, now)
    if (pass.at == null) return noTime(pass.none)
    val waits = due.isAfter(pass.at)
    val at = if (waits) due else pass.at
    val stopAt = status.run?.stopAt?.let(::parseInstant)
    if (stopAt != null && !at.isBefore(stopAt)) return noTime("not before heads down stops")
    val time = formatWhen(at, now)
    return Next(at, if (pass.exact && !waits) time else "after $time")
}

/** Due, but the next pass has no room left for it. */
private fun waitsForALaterPass(next: Next, now: Instant): Next =
    if (next.at == null) next else next.copy(text = "after ${formatWhen(next.at, now)}, waiting for a later pass")

/** Why a routine is off: the user's switch, their file, or how it ships. */
fun routineOffReason(routine: HeadsDownRoutine): String = when {
    routine.switchedTo == false -> "you turned it off"
    routine.source == "builtin" -> "ships turned off"
    else -> "off in your file"
}

/** Whether a routine is off because Yarvis ships it that way. */
fun shipsOff(routine: HeadsDownRoutine): Boolean =
    !routine.enabled && routine.source == "builtin" && !routine.enabledByDefault && routine.switchedTo != false

private fun routineNext(routine: HeadsDownRoutine, status: HeadsDownStatus?, maxPerPass: Int, now: Instant): Next {
    if (maxPerPass == 0) return noTime("never: routines per pass is 0")
    if (routine.dueAt == null) return noTime("done")
    val next = nextInPass(routine.dueAt, status, now)
    if (next.at == null) return next
    // The server says what holds a routine whether or not it is due.
    if (parseInstant(routine.dueAt)?.isAfter(now) != true) {
        if (routine.heldBy == "working-hours") return noTime("in working hours")
        if (routine.heldBy == "night-shift") return noTime("after night shift")
    }
    if (routine.queued) return waitsForALaterPass(next, now)
    // `heldBy` only speaks for now, and these hours can start before it is due.
    if (routine.nextPass) return next
    val limits = listOfNotNull(
        "in working hours".takeIf { routine.workingHoursOnly },
        "not in night shift".takeIf { routine.nightShift == "skip" },
    )
    return next.copy(text = (listOf(next.text) + limits).joinToString(", "))
}

/** The due watches past the ones the next pass has room for. It takes those waiting longest. */
private fun watchesPastLimit(watches: List<WorkStream>, status: HeadsDownStatus?, now: Instant): Set<String> {
    val pass = status?.let { nextPass(it, now).at } ?: return emptySet()
    // One never checked has no time and goes first.
    fun wake(watch: WorkStream) = watch.wakeAt?.let(::parseInstant) ?: Instant.EPOCH
    return watches
        .filter { it.pausedAt == null && !wake(it).isAfter(pass) && it.expiresAt?.let(::parseInstant)?.isAfter(pass) != false }
        .sortedWith(compareBy(::wake, WorkStream::createdAt))
        .drop(MAX_WATCHES_PER_PASS)
        .mapTo(mutableSetOf()) { it.id }
}

private fun watchNext(stream: WorkStream, status: HeadsDownStatus?, pastLimit: Boolean, now: Instant): Next {
    val next = nextInPass(stream.wakeAt, status, now)
    val expiresAt = stream.expiresAt?.let(::parseInstant)
    if (next.at != null && expiresAt != null && !next.at.isBefore(expiresAt)) return noTime("ends before its next check")
    return if (pastLimit) waitsForALaterPass(next, now) else next
}

private fun jobResult(status: ScheduledJobStatus, running: Boolean, now: Instant): RowResult? {
    val last = status.lastRun
    val ago = relativeToNow(last?.finishedAt ?: last?.startedAt, now)
    return when {
        running -> RowResult("running", ResultTone.Running)
        last == null || last.status == "running" -> null
        last.status == "ok" -> RowResult("ok $ago", ResultTone.Ok)
        else -> RowResult("failed $ago", ResultTone.Error)
    }
}

private fun jobRow(status: ScheduledJobStatus, running: Boolean, now: Instant): AutomationRow {
    val nextAt = status.nextRunAt?.let(::parseInstant)
    val next = when {
        !status.cronValid -> "schedule not understood"
        nextAt != null -> formatWhen(nextAt, now)
        else -> "no further runs"
    }
    return AutomationRow(
        key = jobKey(status.job.id),
        label = if (status.job.target.kind == "claude-code") "Job, Claude Code" else "Job, Yarvis",
        title = status.job.name,
        on = status.job.enabled,
        nextAt = nextAt,
        next = next,
        result = jobResult(status, running, now),
        source = AutomationSource.Job(status),
    )
}

private fun routineRow(routine: HeadsDownRoutine, status: HeadsDownStatus?, maxPerPass: Int, now: Instant): AutomationRow {
    val next = routineNext(routine, status, maxPerPass, now)
    return AutomationRow(
        key = "routine:${routine.name}",
        label = "Routine",
        title = routine.name,
        on = routine.enabled,
        nextAt = next.at,
        next = next.text,
        result = when {
            routine.heldBy == "retry" -> RowResult("didn't finish", ResultTone.Error)
            routine.lastDoneAt != null -> RowResult("done ${relativeToNow(routine.lastDoneAt, now)}", ResultTone.Ok)
            else -> null
        },
        source = AutomationSource.Routine(routine),
    )
}

private fun watchRow(
    stream: WorkStream,
    status: HeadsDownStatus?,
    pastLimit: Boolean,
    names: Map<String, String>,
    now: Instant,
): AutomationRow {
    // A pass writes what its last check saw here, naming workspaces by id.
    val finding = splitWorkspaceMentions(showInvisible(stream.waitingOn.orEmpty()), names).joinToString("") { it.text }
    val next = watchNext(stream, status, pastLimit, now)
    return AutomationRow(
        key = "watch:${stream.id}",
        label = "Watch",
        title = showInvisible(stream.title),
        on = stream.pausedAt == null,
        nextAt = next.at,
        next = next.text,
        result = finding.ifEmpty { null }?.let { RowResult(it, ResultTone.Plain) },
        source = AutomationSource.Watch(stream),
    )
}

private fun taskRow(task: ChatTask, status: HeadsDownStatus?, now: Instant): AutomationRow {
    val due = parseInstant(task.dueAt)
    val next = when {
        task.wakesPass -> nextInPass(task.dueAt, status, now)
        due == null || !due.isAfter(now) -> Next(due, "due now")
        else -> Next(due, formatWhen(due, now))
    }
    return AutomationRow(
        key = "task:${task.id}",
        label = if (task.wakesPass) "Wake-up" else "Chat task",
        title = showInvisible(task.title),
        on = true,
        nextAt = next.at,
        next = next.text,
        result = null,
        source = AutomationSource.Task(task),
    )
}

/** An off row says why in place of a time. Only a routine can be off for more than one reason. */
private fun withoutTime(row: AutomationRow): AutomationRow =
    row.copy(nextAt = null, next = (row.source as? AutomationSource.Routine)?.let { routineOffReason(it.routine) }.orEmpty())

/** Whether this row can only run inside a heads-down pass. */
fun needsPass(row: AutomationRow): Boolean = when (val source = row.source) {
    is AutomationSource.Routine, is AutomationSource.Watch -> true
    is AutomationSource.Task -> source.task.wakesPass
    is AutomationSource.Job -> false
}

/** Soonest first, then what has no time, then by name. */
fun buildAutomations(page: AutomationsPage, now: Instant = Instant.now()): List<AutomationRow> {
    val status = page.headsDown
    val watches = page.streams.orEmpty().filter { it.kind == "watch" }
    val pastLimit = watchesPastLimit(watches, status, now)
    val maxPerPass = page.routines?.maxRoutinesPerPass ?: 0
    val rows = page.jobs.orEmpty().map { jobRow(it, page.isRunning(it), now) } +
        page.routines?.routines.orEmpty().map { routineRow(it, status, maxPerPass, now) } +
        watches.map { watchRow(it, status, it.id in pastLimit, page.workspaceNames, now) } +
        page.tasks.orEmpty().map { taskRow(it, status, now) }
    return rows
        .map { if (it.on) it else withoutTime(it) }
        .sortedWith(compareBy<AutomationRow> { it.nextAt ?: Instant.MAX }.thenBy(String.CASE_INSENSITIVE_ORDER) { it.title })
}

/** Whether every word of [query] appears, in any case, in what [row] is, is called or is for. */
fun matchesSearch(row: AutomationRow, query: String): Boolean {
    val description = when (val source = row.source) {
        is AutomationSource.Job -> source.status.job.description
        is AutomationSource.Routine -> source.routine.description
        else -> null
    }
    val fields = listOfNotNull(row.title, row.label, description)
    return query.split(WHITESPACE).all { word -> fields.any { it.contains(word, ignoreCase = true) } }
}

private val WHITESPACE = Regex("\\s+")

/** What removing a row does. [keep] is the button that leaves it alone. */
data class CancelAction(val label: String, val body: String, val keep: String)

/** Null for a shipped routine, which can only be turned off. */
fun cancelActionOf(source: AutomationSource): CancelAction? = when (source) {
    is AutomationSource.Job -> CancelAction("Delete", "This can't be undone.", "Cancel")
    is AutomationSource.Routine -> source.routine.path?.let {
        CancelAction("Delete", "This deletes $it. If it replaced a shipped routine, the shipped one comes back.", "Cancel")
    }
    is AutomationSource.Watch -> CancelAction("Drop", "It won't be checked again.", "Keep")
    is AutomationSource.Task -> CancelAction("Cancel", "It won't run.", "Keep")
}

// ---- details ----

/** How often a routine runs, when it is allowed to, and how it last went. */
fun describeRoutine(routine: HeadsDownRoutine, now: Instant = Instant.now()): String = listOfNotNull(
    if (routine.once) "once" else "every ${everyLabel(routine.everyMinutes)}",
    "working hours".takeIf { routine.workingHoursOnly },
    "${routine.nightShift} at night".takeIf { routine.nightShift != "run" },
    routine.lastDoneAt?.let { "done ${relativeToNow(it, now)}" } ?: "not done in the last 30 days".takeIf { routine.enabled },
    routineOffReason(routine).takeIf { !routine.enabled },
).joinToString(", ")

/** How often a watch is checked and when it gives up. */
fun describeWatch(stream: WorkStream, time: (String) -> String = ::dateAndTime): String = listOfNotNull(
    stream.watchEveryMinutes?.let { "every ${everyLabel(it)}" },
    stream.expiresAt?.let { "until ${time(it)}" },
).joinToString(" ")

fun describeTask(task: ChatTask, time: (String) -> String = ::dateAndTime): String =
    "Scheduled by the assistant on ${time(task.createdAt)}, to run ${if (task.wakesPass) "in a heads-down pass" else "in the chat it came from"}."

/** What Run now said once the run ended. */
fun runNotice(outcome: JobRunOutcome): String = when (outcome.status) {
    "busy" -> "Already running."
    "error" -> "Failed: ${outcome.detail ?: "no detail"}"
    else -> "Finished."
}

/** How a run went, when it started, what started it and how long it took. */
fun describeRun(run: ScheduledJobRun, time: (String) -> String = ::dateAndTime): String {
    val started = parseInstant(run.startedAt)
    val finished = run.finishedAt?.let(::parseInstant)
    val took = if (started != null && finished != null) duration(Duration.between(started, finished).toMillis()) else null
    return listOfNotNull(run.status, time(run.startedAt), run.trigger, took).joinToString(", ")
}

private fun duration(ms: Long): String = when {
    ms < 1_000 -> "${ms}ms"
    ms < 60_000 -> "%.1fs".format(Locale.US, ms / 1_000.0)
    else -> "${(ms + 30_000) / 60_000}m"
}

// ---- built-in jobs ----

/** The scheduler looks once a minute, so nothing runs more often than that. */
private fun runsEveryMinute(schedule: JobSchedule) = schedule.kind == "interval" && schedule.everyMs <= 60_000

/** How often a built-in job runs, and when next: "every 1h, next 2:00 AM". */
fun describeBuiltIn(job: BuiltInJob, now: Instant = Instant.now()): String {
    val schedule = job.schedule
    // Always about to run, so there is no next time worth giving.
    if (runsEveryMinute(schedule)) return "every minute"
    val cadence = if (schedule.kind == "daily") {
        "daily around ${schedule.hour.toString().padStart(2, '0')}:00"
    } else {
        "every ${everyLabel((schedule.everyMs / 60_000).toInt())}"
    }
    val next = job.nextRunAt?.let(::parseInstant)
    return cadence + when {
        job.due -> ", due now"
        next != null -> ", next ${formatWhen(next, now)}"
        else -> ""
    }
}

fun builtInResult(job: BuiltInJob, now: Instant = Instant.now()): String = when {
    job.running -> "running"
    job.lastFinishedAt != null -> "${job.lastStatus} ${relativeToNow(job.lastFinishedAt, now)}"
    else -> "never run"
}

/** "Built-in jobs (12), 1 failed". */
fun builtInHeading(jobs: List<BuiltInJob>): String {
    val failed = jobs.count { it.lastStatus == "error" }
    return "Built-in jobs (${jobs.size})" + if (failed > 0) ", $failed failed" else ""
}

/** The heads-down page's line about what passes do beside the work streams. */
fun alsoRunsLine(routines: List<HeadsDownRoutine>, streams: List<WorkStream>): String {
    fun count(n: Int, one: String, many: String) = "$n ${if (n == 1) one else many}"
    val on = routines.filter { it.enabled }
    val watches = streams.count { it.kind == "watch" && it.pausedAt == null }
    val next = on.filter { it.nextPass }.joinToString(", ") { it.name }
    return "Also on: ${count(on.size, "routine", "routines")} and ${count(watches, "watch", "watches")}." +
        if (next.isEmpty()) "" else " Next pass runs $next."
}

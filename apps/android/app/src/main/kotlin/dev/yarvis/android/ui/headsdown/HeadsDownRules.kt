package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.ConversationEntry
import dev.yarvis.android.api.ConversationMessage
import dev.yarvis.android.api.FailedCall
import dev.yarvis.android.api.HeadsDownAnswer
import dev.yarvis.android.api.HeadsDownConversation
import dev.yarvis.android.api.HeadsDownMessage
import dev.yarvis.android.api.HeadsDownPass
import dev.yarvis.android.api.HeadsDownPassModel
import dev.yarvis.android.api.HeadsDownQuestion
import dev.yarvis.android.api.HeadsDownRoutine
import dev.yarvis.android.api.HeadsDownRoutines
import dev.yarvis.android.api.HeadsDownRun
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.NewHeadsDownRoutine
import dev.yarvis.android.api.RatedTool
import dev.yarvis.android.api.ReviewStream
import dev.yarvis.android.api.SeenTool
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.api.WorkStreamLink
import dev.yarvis.android.api.WorkStreamShip
import java.time.Duration
import java.time.Instant
import java.time.LocalTime
import java.time.ZoneId
import java.time.ZonedDateTime
import java.time.format.DateTimeFormatter
import java.time.format.DateTimeParseException
import java.time.format.FormatStyle
import kotlin.math.abs
import kotlin.math.roundToLong
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/** The server's limit on an answer, in `heads_down/routes.rs`. */
const val MAX_ANSWER_CHARS = 4000

/** How many passes the Overview shows before pointing at History. */
const val RECENT_PASSES = 3

/** How many sent messages the page lists. */
const val RECENT_MESSAGES = 10

// ---- times ----

private fun parseInstant(iso: String): Instant? = try {
    Instant.parse(iso)
} catch (_: DateTimeParseException) {
    null
}

/** A timestamp as a date and time, or as it came when it can't be read. */
fun dateAndTime(iso: String): String = parseInstant(iso)
    ?.let { DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT).withZone(ZoneId.systemDefault()).format(it) }
    ?: iso

/** A timestamp as a time of day. */
fun timeOfDay(iso: String): String = parseInstant(iso)
    ?.let { DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT).withZone(ZoneId.systemDefault()).format(it) }
    ?: iso

private class TimeUnitStep(val size: Double, val name: String, val previous: String? = null, val next: String? = null)

// Sizes say how many of a unit make the next one up. The names for one step
// away are what the web's Intl.RelativeTimeFormat gives.
private val RELATIVE_STEPS = listOf(
    TimeUnitStep(60.0, "second"),
    TimeUnitStep(60.0, "minute"),
    TimeUnitStep(24.0, "hour"),
    TimeUnitStep(7.0, "day", previous = "yesterday", next = "tomorrow"),
    TimeUnitStep(4.34524, "week", previous = "last week", next = "next week"),
    TimeUnitStep(12.0, "month", previous = "last month", next = "next month"),
    TimeUnitStep(Double.POSITIVE_INFINITY, "year", previous = "last year", next = "next year"),
)

/** "in 2 hours", "3 days ago", "tomorrow". Empty for a missing or unreadable time. */
fun relativeToNow(iso: String?, now: Instant = Instant.now()): String {
    val at = iso?.let(::parseInstant) ?: return ""
    var amount = Duration.between(now, at).toMillis() / 1000.0
    for (step in RELATIVE_STEPS) {
        if (abs(amount) < step.size) {
            val n = amount.roundToLong()
            return when {
                n == 0L -> "now"
                n == 1L && step.next != null -> step.next
                n == -1L && step.previous != null -> step.previous
                n > 0 -> "in $n ${step.name}${if (n == 1L) "" else "s"}"
                else -> "${-n} ${step.name}${if (n == -1L) "" else "s"} ago"
            }
        }
        amount /= step.size
    }
    return ""
}

/** The next time the clock reads [time], as an ISO timestamp: today, or tomorrow once today's has passed. */
fun nextOccurrence(time: LocalTime, now: ZonedDateTime = ZonedDateTime.now()): String {
    val today = now.toLocalDate().atTime(time).atZone(now.zone)
    // Built from tomorrow's date rather than 24 hours on, so a clock change overnight keeps the time.
    val at = if (today.isAfter(now)) today else now.toLocalDate().plusDays(1).atTime(time).atZone(now.zone)
    return at.toInstant().toString()
}

private val HHMM = DateTimeFormatter.ofPattern("HH:mm")

/** "HH:MM", as the settings store a time of day. */
fun hhmm(time: LocalTime): String = HHMM.format(time)

/** Null for anything but "HH:MM". */
fun parseHhmm(value: String): LocalTime? = runCatching { LocalTime.parse(value, HHMM) }.getOrNull()

// ---- the run header ----

val HeadsDownStatus.dailyLimitReached: Boolean get() = maxPassesPerDay != null && passesToday >= maxPassesPerDay

fun passesTodayLine(status: HeadsDownStatus): String =
    "Passes today: ${status.passesToday}" + (status.maxPassesPerDay?.let { " of $it" } ?: "") +
        (status.usageToday?.let { " · ${describeUsage(it)}" } ?: "")

/** What happens next: paused, working, or when it looks again. */
fun nextPassLine(status: HeadsDownStatus, run: HeadsDownRun, working: Boolean, time: (String) -> String = ::timeOfDay): String = when {
    run.pausedAt != null -> "No passes until you resume it. Its streams and questions are kept."
    working -> "Working now"
    status.dailyLimitReached -> "Reached today's pass limit. It starts again after midnight."
    status.nextPassAt != null -> "Sleeping until ${time(status.nextPassAt)}"
    // The server leaves out a next pass that would come after the stop time.
    status.lastPass != null && run.stopAt != null -> "No more passes before it stops"
    else -> "Starting its first pass"
}

/** Whether asking for a pass now could start one: not during a pass, while paused, or past the daily limit. */
fun canWake(status: HeadsDownStatus, working: Boolean): Boolean =
    status.run != null && status.run.pausedAt == null && !working && !status.dailyLimitReached

fun modelLine(model: HeadsDownPassModel?): String {
    if (model == null) return "Model: none available. Add a provider key in Settings."
    val source = if (model.source == "saved") "set in Settings" else "the default chat model"
    return "Model: ${model.model} (${model.provider}, $source)"
}

// ---- questions ----

/**
 * Whether allowing [tool] would do nothing: a high-risk one always asks, and
 * one that changed or is gone isn't the one the user was asked about.
 */
fun alwaysAsks(tool: SeenTool, listed: RatedTool?): Boolean =
    listed == null || listed.contentHash != tool.contentHash || listed.risk == "high"

/**
 * The tool an approval could allow from now on. Only an MCP tool can be
 * allowed, and only when it is known which definition the user is asked about.
 */
fun allowableTool(question: HeadsDownQuestion): SeenTool? = ratedTool(question)?.takeIf { question.toolHash != null }

private val PrettyJson = Json { prettyPrint = true }

/** What the web's hiddenText.ts lists, and the line separators, which would look like a line break of our own. */
private val INVISIBLE = Regex(
    "[\\p{Cf}\\x{7f}-\\x{9f}\\x{34f}\\x{115f}\\x{1160}\\x{17b4}\\x{17b5}\\x{180b}-\\x{180f}\\x{2028}\\x{2029}\\x{2060}-\\x{206f}\\x{2800}" +
        "\\x{3164}\\x{fe00}-\\x{fe0e}\\x{ffa0}\\x{e0000}-\\x{e0fff}]",
)

/**
 * A call's arguments as indented JSON. Invisible characters, such as ones that
 * reverse the text, show as their escapes, so the user sees what would be sent.
 */
fun argumentsText(args: JsonElement): String =
    PrettyJson.encodeToString(JsonElement.serializer(), args).replace(INVISIBLE) { match ->
        match.value.map { "\\u%04x".format(it.code) }.joinToString("")
    }

/** The MCP tool an approval's call is to, whose rating its card shows. */
fun ratedTool(question: HeadsDownQuestion): SeenTool? =
    question.action?.takeIf { question.kind == "approval" && it.startsWith("mcp:") }?.let { SeenTool(it, question.toolHash.orEmpty()) }

/** Whether the card offers to allow its tool. [alwaysAsking] holds the tools that can't be. */
fun canAlwaysAllow(question: HeadsDownQuestion, alwaysAsking: Set<SeenTool>): Boolean =
    allowableTool(question).let { it != null && it !in alwaysAsking }

/** A denial, with the user's directions for the next pass when they gave any. */
fun denial(directions: String): HeadsDownAnswer = HeadsDownAnswer(choice = "deny", answer = directions.trim().ifEmpty { null })

/** How a question in the conversation was settled, or where to answer it. */
fun describeAnswer(question: HeadsDownQuestion): String {
    val (choice, answer) = question.choice to question.answer
    return when {
        question.status == "open" -> "Waiting for your answer under Needs you"
        question.status == "dismissed" -> "Dismissed"
        !choice.isNullOrEmpty() && !answer.isNullOrEmpty() && answer != choice -> "You answered: $choice ($answer)"
        else -> "You answered: ${choice ?: answer.orEmpty()}"
    }
}

// ---- passes ----

// The sleep reasons the server records for a pass cut short on purpose (`heads_down/pass.rs`).
private const val STOPPED_BY_USER = "stopped by you"
private const val REACHED_STOP_TIME = "reached the stop time"

fun describeSleep(pass: HeadsDownPass): String? = when {
    pass.sleepReason == STOPPED_BY_USER -> "Stopped by you"
    pass.sleepReason == REACHED_STOP_TIME -> "Stopped at the stop time"
    pass.sleepMinutes == null -> null
    else -> "Then slept ${pass.sleepMinutes} min" + (pass.sleepReason?.takeIf { it.isNotEmpty() }?.let { " ($it)" } ?: "")
}

fun toolCallCount(count: Int): String = "$count tool call${if (count == 1) "" else "s"}"

private fun callTally(count: Int, failed: Int, noResult: Int): String = listOfNotNull(
    toolCallCount(count),
    "$failed failed".takeIf { failed > 0 },
    "$noResult with no result".takeIf { noResult > 0 },
).joinToString(" · ")

fun describeCalls(pass: HeadsDownPass): String? {
    if (pass.callCount == 0) return null
    val (noResult, failed) = pass.failedCalls.partition { it.noResult }
    return callTally(pass.callCount, failed.size, noResult.size)
}

/** The folded tool calls behind something Yarvis said. */
fun describeCalls(message: ConversationMessage): String =
    callTally(message.callCount, message.failedCallCount, message.noResultCallCount)

/** A failed call's server, name and why. */
fun describeFailedCall(call: FailedCall): String {
    val name = (call.server?.let { "$it/" } ?: "") + (call.name ?: "tool")
    return when {
        call.noResult -> "$name: no result"
        !call.error.isNullOrEmpty() -> "$name: ${call.error}"
        else -> name
    }
}

fun finishedPasses(passes: List<HeadsDownPass>): List<HeadsDownPass> = passes.filter { it.finishedAt != null }

fun earlierPassesLabel(hidden: Int): String = "Show $hidden earlier pass${if (hidden == 1) "" else "es"}"

// ---- the conversation ----

/** Whether the live card already shows [entry]: a pass that is retrying has saved what its first try said. */
fun shownLive(entry: ConversationEntry, livePassId: String?): Boolean =
    entry.type == "yarvis-message" && livePassId != null && entry.message?.passId == livePassId

/** What happens to a reply once it is sent, shown under the reply box. */
fun replyHint(conversation: HeadsDownConversation?): String {
    val off = conversation != null && conversation.run?.status != "active"
    val whenRead = if (off) "Heads-down mode is off, so this waits for the next run." else "The next pass reads this."
    return "$whenRead A reply doesn't approve anything waiting for you: answer that under Needs you."
}

fun messageReadState(seenAt: String?): String = if (seenAt != null) "read" else "not read yet"

// ---- work streams ----

fun streamStatusLabel(status: String): String = when (status) {
    "active" -> "Moving"
    "waiting-on-user" -> "Waiting on you"
    "waiting-on-others" -> "Waiting on others"
    "done" -> "Done"
    "dropped" -> "Dropped"
    else -> status
}

/** Where a comment stands: read by a pass, or what it is still waiting for. */
fun commentReadState(comment: HeadsDownMessage, streamPaused: Boolean): String =
    if (comment.seenAt == null && streamPaused) "waits until you resume this" else messageReadState(comment.seenAt)

/** Minutes in the form a routine or watch is written in: 30m, 3h, 1d. */
fun everyLabel(minutes: Int): String = when {
    minutes > 0 && minutes % (24 * 60) == 0 -> "${minutes / (24 * 60)}d"
    minutes > 0 && minutes % 60 == 0 -> "${minutes / 60}h"
    else -> "${minutes}m"
}

/** A watch's condition, how often it is checked and when it gives up. Null for other streams. */
fun watchLine(stream: WorkStream, time: (String) -> String = ::dateAndTime): String? {
    if (stream.kind != "watch" || stream.watchCondition.isNullOrEmpty()) return null
    return "Watching for: ${stream.watchCondition}" +
        (stream.watchEveryMinutes?.takeIf { it > 0 }?.let { " · checks every ${everyLabel(it)}" } ?: "") +
        (stream.expiresAt?.let { " · until ${time(it)}" } ?: "")
}

fun isSnoozed(stream: WorkStream, now: Instant = Instant.now()): Boolean = stream.wakeAt?.let(::parseInstant)?.isAfter(now) == true

/** The stages a ship stream goes through, in order, leaving out the last, "done". The labels match the server's. */
private val SHIP_STAGES = linkedMapOf(
    "ci" to "CI",
    "reviewer" to "Reviewer",
    "feedback" to "Review feedback",
    "staging_test" to "Staging test",
    "merge" to "Merge",
    "deploy" to "Deploy",
    "monitor_deploy" to "Watch deploy",
    "monitor_production" to "Watch production",
    "test_production" to "Production test",
)

fun shipStageLabel(stage: String): String = if (stage == "done") "Done" else SHIP_STAGES[stage] ?: stage

enum class ShipTone { Failed, Current, Done, Skipped, Pending }

data class ShipStageChip(val label: String, val tone: ShipTone)

/** Every stage with where it stands. */
fun shipStageChips(ship: WorkStreamShip): List<ShipStageChip> = SHIP_STAGES.map { (stage, label) ->
    val result = ship.stages[stage]?.status
    val tone = when {
        result == "failed" -> ShipTone.Failed
        ship.stage == stage -> ShipTone.Current
        result == "done" -> ShipTone.Done
        result == "skipped" -> ShipTone.Skipped
        else -> ShipTone.Pending
    }
    val note = if (result == "skipped" || result == "failed") " ($result)" else ""
    ShipStageChip(label + note, tone)
}

/** The lines under a ship stream's stages: its review gate, its production watch and its last log entry. */
fun shipNotes(ship: WorkStreamShip, time: (String) -> String = ::dateAndTime): List<String> = listOfNotNull(
    ship.reviewGate?.let {
        "Review gate ${if (it.result == "met") "met" else "overridden"} at ${it.headSha.take(7)}: ${it.note}"
    },
    ship.monitorUntil?.takeIf { ship.stage == "monitor_production" }?.let { "Watching production until ${time(it)}" },
    ship.log.lastOrNull()?.let { "Last logged (${shipStageLabel(it.stage)}): ${it.text}" },
)

/** Whether the stream still ships a PR, so the user can mark that PR safe to ship. */
fun isShipping(stream: WorkStream): Boolean =
    stream.ship != null && stream.ship.stage != "done" && stream.status !in setOf("done", "dropped")

/**
 * A link's one-line label: what it is and what was last seen of it. A pass
 * writes the title, so a workspace goes by its real name or none.
 */
fun linkLabel(link: WorkStreamLink, workspaceNames: Map<String, String>, time: (String) -> String = ::dateAndTime): String {
    val ref = link.ref
    val kind = if (ref.kind == "review-request" && ref.sentAt != null) "review request, sent ${time(ref.sentAt)}" else ref.kind
    val name = when {
        ref.kind == "workspace" -> workspaceNames[ref.workspaceId?.lowercase()]
        !link.title.isNullOrEmpty() -> link.title
        ref.kind == "ticket" -> ref.key
        ref.kind == "pr" -> ref.url
        else -> ref.conversation
    }
    return (if (name.isNullOrEmpty()) kind else "$kind: $name") + (link.state?.ifEmpty { null }?.let { " · $it" } ?: "")
}

// ---- routines ----

/** How often it runs, and when it is allowed to: "every 3h, working hours, skip at night". */
fun describeCadence(routine: HeadsDownRoutine): String = listOfNotNull(
    if (routine.once) "once" else "every ${everyLabel(routine.everyMinutes)}",
    "working hours".takeIf { routine.workingHoursOnly },
    "${routine.nightShift} at night".takeIf { routine.nightShift != "run" },
).joinToString(", ")

enum class RoutineTone { Next, Due, Waiting, Off }

data class RoutineStatus(val label: String, val tone: RoutineTone)

/** Where a routine stands, in words: on the next pass, waiting and why, or off and why. */
fun routineStatus(routine: HeadsDownRoutine, now: Instant = Instant.now()): RoutineStatus = when {
    !routine.enabled && routine.switchedTo == false -> RoutineStatus("Turned off", RoutineTone.Off)
    !routine.enabled && routine.source == "builtin" -> RoutineStatus("Off: ships turned off", RoutineTone.Off)
    !routine.enabled -> RoutineStatus("Off in your file", RoutineTone.Off)
    routine.nextPass -> RoutineStatus("Runs on the next pass", RoutineTone.Next)
    routine.queued -> RoutineStatus("Due, waiting for a free slot", RoutineTone.Due)
    routine.heldBy == "working-hours" -> RoutineStatus("Waits for working hours", RoutineTone.Waiting)
    routine.heldBy == "night-shift" -> RoutineStatus("Skipped during night shift", RoutineTone.Waiting)
    routine.heldBy == "retry" ->
        RoutineStatus("Didn't finish last time; tries again ${relativeToNow(routine.dueAt, now)}".trimEnd(), RoutineTone.Due)
    routine.dueAt != null -> RoutineStatus("Due ${relativeToNow(routine.dueAt, now)}".trimEnd(), RoutineTone.Waiting)
    else -> RoutineStatus("Done", RoutineTone.Off)
}

/** The line over the routine list: what the next pass runs. Null when routines per pass is 0. */
fun nextRoutinesLine(data: HeadsDownRoutines): String? {
    if (data.maxRoutinesPerPass == 0) return null
    val next = data.routines.filter { it.nextPass }.joinToString(", ") { it.name }
    val runs = if (next.isEmpty()) "Nothing is due for the next pass." else "Next pass runs: $next."
    return "$runs Up to ${data.maxRoutinesPerPass} per pass, most overdue first."
}

/** A `config:` value, which is a string or a list of them. */
fun routineConfigValue(value: JsonElement): String = when (value) {
    is JsonArray -> value.joinToString(", ", transform = ::routineConfigValue)
    is JsonPrimitive -> value.contentOrNull.orEmpty()
    else -> value.toString()
}

/** What the Add routine form holds while the user fills it in. */
data class RoutineForm(
    val name: String = "",
    val description: String = "",
    val once: Boolean = false,
    val every: String = "1d",
    val workingHours: Boolean = false,
    val nightShift: String = "run",
    /** Comma-separated tool names. */
    val tools: String = "",
    val body: String = "",
) {
    val ready: Boolean get() = name.isNotBlank() && description.isNotBlank() && body.isNotBlank()

    fun toRoutine() = NewHeadsDownRoutine(
        name = name.trim(),
        description = description.trim(),
        every = if (once) null else every.trim(),
        once = true.takeIf { once },
        workingHours = true.takeIf { workingHours },
        nightShift = nightShift.takeIf { it != "run" },
        tools = tools.split(',').map { it.trim() }.filter { it.isNotEmpty() }.ifEmpty { null },
        body = body,
    )
}

// ---- the review stream ----

fun reviewSummary(stream: ReviewStream): String = "${stream.slots.size} of ${stream.maxReady} prepared" +
    (if (stream.slots.size > stream.maxReady) " (a stack started past the limit)" else "") +
    " · ${stream.backlog.size} in the backlog"

fun reviewSlotLabel(state: String): String = when (state) {
    "queued" -> "waiting for a check slot"
    "verifying" -> "being verified"
    "ready" -> "ready for review"
    "needs-go-ahead" -> "needs your go-ahead"
    else -> state
}

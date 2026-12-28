package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.SlowStay
import dev.yarvis.android.api.StageTime
import java.time.Duration
import java.time.Instant
import java.time.format.DateTimeParseException
import kotlin.math.roundToLong

private val TIMED_STAGES = mapOf(
    "refine" to "Refine",
    "criteria_review" to "Criteria review",
    "gate_a" to "Gate A",
    "breakdown" to "Breakdown",
    "breakdown_review" to "Ticket review",
    "gate_b" to "Gate B",
    "build" to "Building",
    "pr_review" to "PR review",
    "shipping" to "Shipping",
    "integration" to "Final check",
    "gate_c" to "Gate C",
    "your_answer" to "Waiting for your answer",
)

fun timedStageLabel(stage: String): String = TIMED_STAGES[stage] ?: words(stage)

/** Such as "Building for 3h 5m, longest before was 2h 0m". */
fun slowNote(stay: SlowStay, now: Instant = Instant.now()): String {
    val since = try {
        Instant.parse(stay.since)
    } catch (_: DateTimeParseException) {
        null
    }
    val took = since?.let { " for ${formatDuration(Duration.between(it, now).seconds)}" }.orEmpty()
    return "${timedStageLabel(stay.stage)}$took, longest before was ${formatDuration(stay.longestSeconds.roundToLong())}"
}

data class LineTimes(val name: String, val stages: List<StageTime>)

/** One table per line, in the order the server lists them. */
fun timesByLine(stages: List<StageTime>): List<LineTimes> =
    stages.groupBy { it.lineId }.map { (id, rows) -> LineTimes(rows.first().lineName ?: id, rows) }

package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.Scorecard
import dev.yarvis.android.api.TokenUsage
import dev.yarvis.android.api.ToolDenials
import dev.yarvis.android.api.WeekScore
import dev.yarvis.android.ui.factory.formatDuration
import java.math.BigDecimal
import java.math.RoundingMode
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.roundToInt
import kotlin.math.roundToLong

private val COMPACT_UNITS = listOf("K", "M", "B")

/** "950", "12.3K", "1.2M", as the web writes them. */
fun compactNumber(n: Long): String {
    if (n < 1_000) return n.toString()
    var size = BigDecimal(1_000)
    for (unit in COMPACT_UNITS) {
        val shown = BigDecimal(n).divide(size, 1, RoundingMode.HALF_UP)
        // Rounded before it is compared, so 999,999 reads "1M" rather than "1000K".
        if (shown < BigDecimal(1_000) || unit == COMPACT_UNITS.last()) return shown.stripTrailingZeros().toPlainString() + unit
        size *= BigDecimal(1_000)
    }
    return n.toString()
}

/** Such as "1.2M tokens · ~$0.84". */
fun describeUsage(usage: TokenUsage): String {
    val tokens = "${compactNumber(usage.inputTokens + usage.outputTokens)} tokens"
    val cost = usage.costUsd ?: return tokens
    return "$tokens · " + if (cost < 0.01) "under $0.01" else "~$%.2f".format(Locale.ROOT, cost)
}

/** The model and token counts behind [describeUsage]. */
fun usageDetail(usage: TokenUsage): List<String> = listOf(
    "${compactNumber(usage.inputTokens)} in (${compactNumber(usage.cacheReadTokens)} from cache), ${compactNumber(usage.outputTokens)} out",
    "${usage.models.joinToString(", ")}: ${usage.steps} step${if (usage.steps == 1) "" else "s"}, up to ${usage.toolsOffered} tools offered" +
        (usage.firstTokenMs?.let { ", first token within %.1fs".format(Locale.ROOT, it / 1000.0) } ?: ""),
)

/** "3 of 12 (25%)", or a dash when there was nothing to count. */
private fun share(count: Int, total: Int): String = if (total == 0) "–" else "$count of $total (${(count * 100.0 / total).roundToInt()}%)"

/** One measure, with its value for each week. */
data class ScoreRow(val label: String, val values: List<String>, val hint: String? = null)

private class Measure(val label: String, val hint: String? = null, val value: (WeekScore) -> String)

private val MEASURES = listOf(
    Measure("Passes") { "${it.passes}" },
    Measure("Failed") { share(it.failedPasses, it.passes) },
    Measure(
        "Changed nothing",
        "Finished, but only looked things up or its actions were refused. An MCP call that reported an error may still count as a change.",
    ) { share(it.idlePasses, it.passes) },
    Measure("Invalid tool calls", "A tool it didn't have, or arguments the tool doesn't take") { share(it.invalidCalls, it.calls) },
    Measure("Asked you again", "Questions and approvals it had already put to you") { share(it.repeatQuestions, it.questions) },
    Measure("Your usual time to answer", "Half your answers came sooner") { week ->
        week.medianAnswerSeconds?.let { "${formatDuration(it.roundToLong())} (${week.answers} answered)" } ?: "–"
    },
    Measure(
        "Decision model approved",
        "With auto mode on trial or on, of the calls that still asked you. It left the rest to you.",
    ) { share(it.modelApproved, it.modelApproved + it.modelAsked) },
    Measure("You denied those", "Of the calls it approved, counting only the ones you've answered") {
        share(it.modelApprovedDenied, it.modelApprovedAnswered)
    },
    Measure("Work streams done") { week ->
        val tokens = week.tokens?.takeIf { it > 0 }
        "${week.streamsClosed}" + (tokens?.let { " (%.1f per 1M tokens)".format(Locale.ROOT, week.streamsClosed / (it / 1_000_000.0)) } ?: "")
    },
)

fun scoreRows(scorecard: Scorecard): List<ScoreRow> =
    MEASURES.map { measure -> ScoreRow(measure.label, scorecard.weeks.map(measure.value), measure.hint) }

/** Each tool's denied approvals, one value per week. */
fun denialRows(tools: List<ToolDenials>): List<ScoreRow> =
    tools.map { row -> ScoreRow(toolName(row.tool), row.weeks.map { share(it.denied, it.answered) }) }

/** The tool's own name, out of a registry id such as `mcp:<server>:<tool>`. */
private fun toolName(id: String) = if (id.startsWith("mcp:")) id.split(":").drop(2).joinToString(":") else id

/** The weeks' column headings, each by its Monday but the last, which is the week so far. */
fun weekHeadings(weeks: List<WeekScore>, locale: Locale = Locale.getDefault()): List<String> = weeks.mapIndexed { i, week ->
    if (i == weeks.lastIndex) {
        "This week"
    } else {
        runCatching { LocalDate.parse(week.start).format(DateTimeFormatter.ofPattern("MMM d", locale)) }.getOrDefault(week.start)
    }
}

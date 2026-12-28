package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.Scorecard
import dev.yarvis.android.api.TokenUsage
import dev.yarvis.android.api.ToolDenials
import dev.yarvis.android.api.WeekOfAnswers
import dev.yarvis.android.api.WeekScore
import java.util.Locale
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ScorecardRulesTest {
    private val usage = TokenUsage(
        inputTokens = 1_200_000, outputTokens = 3_000, cacheReadTokens = 900_000, costUsd = 0.84,
        models = listOf("sonnet", "haiku"), steps = 7, firstTokenMs = 1_530, toolsOffered = 31,
    )

    @Test
    fun `numbers shorten the way the web shortens them`() {
        val expected = mapOf(0L to "0", 950L to "950", 1_000L to "1K", 12_345L to "12.3K", 999_949L to "999.9K", 950_000L to "950K", 999_999L to "1M", 1_250_000L to "1.3M")
        for ((n, text) in expected) assertEquals(text, compactNumber(n))
    }

    @Test
    fun `usage shows a cost only when every model has a price`() {
        assertEquals("1.2M tokens · ~$0.84", describeUsage(usage))
        assertEquals("1.2M tokens · under $0.01", describeUsage(usage.copy(costUsd = 0.004)))
        assertEquals("1.2M tokens", describeUsage(usage.copy(costUsd = null)))
        assertEquals("Passes today: 2 of 5 · 1.2M tokens · ~$0.84", passesTodayLine(HeadsDownStatus(passesToday = 2, maxPassesPerDay = 5, usageToday = usage)))
        assertEquals("Passes today: 2", passesTodayLine(HeadsDownStatus(passesToday = 2)))
    }

    @Test
    fun `the detail names the models, steps and first token`() {
        assertEquals(
            listOf("1.2M in (900K from cache), 3K out", "sonnet, haiku: 7 steps, up to 31 tools offered, first token within 1.5s"),
            usageDetail(usage),
        )
        assertEquals("sonnet: 1 step, up to 31 tools offered", usageDetail(usage.copy(models = listOf("sonnet"), steps = 1, firstTokenMs = null))[1])
    }

    @Test
    fun `each measure is a share of its own total, or a dash with nothing to count`() {
        val busy = WeekScore(
            "2026-12-14", passes = 12, failedPasses = 3, idlePasses = 1, calls = 40, invalidCalls = 2, questions = 5, repeatQuestions = 1,
            answers = 4, medianAnswerSeconds = 125.4, modelApproved = 3, modelAsked = 1, modelApprovedAnswered = 2, modelApprovedDenied = 1,
            streamsClosed = 6, tokens = 3_000_000,
        )
        val rows = scoreRows(Scorecard(listOf(busy, WeekScore("2026-12-21")))).associate { it.label to it.values }

        assertEquals(listOf("12", "0"), rows["Passes"])
        assertEquals(listOf("3 of 12 (25%)", "–"), rows["Failed"])
        assertEquals(listOf("1 of 5 (20%)", "–"), rows["Asked you again"])
        assertEquals(listOf("2m (4 answered)", "–"), rows["Your usual time to answer"])
        assertEquals(listOf("3 of 4 (75%)", "–"), rows["Decision model approved"])
        assertEquals(listOf("1 of 2 (50%)", "–"), rows["You denied those"])
        assertEquals(listOf("6 (2.0 per 1M tokens)", "0"), rows["Work streams done"])
    }

    @Test
    fun `weeks are named by their Monday, and denied tools by their own name`() {
        val weeks = listOf(WeekScore("2026-12-14"), WeekScore("odd"), WeekScore("2026-12-21"))
        assertEquals(listOf("Dec 14", "odd", "This week"), weekHeadings(weeks, Locale.US))

        val row = denialRows(listOf(ToolDenials("mcp:slack:send:now", listOf(WeekOfAnswers(4, 3))))).single()
        assertEquals("send:now" to listOf("3 of 4 (75%)"), row.label to row.values)
        assertTrue(denialRows(emptyList()).isEmpty())
    }
}

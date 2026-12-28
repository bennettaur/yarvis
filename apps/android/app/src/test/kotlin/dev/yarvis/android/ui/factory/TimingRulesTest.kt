package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.SlowStay
import dev.yarvis.android.api.StageTime
import java.time.Instant
import org.junit.Assert.assertEquals
import org.junit.Test

class TimingRulesTest {
    @Test
    fun `a slow stay says how long it has been and the longest before it`() {
        val stay = SlowStay("f1", stage = "your_answer", since = "2026-12-13T10:00:00Z", longestSeconds = 7_199.6)
        assertEquals("Waiting for your answer for 3h 5m, longest before was 2h 0m", slowNote(stay, Instant.parse("2026-12-13T13:05:00Z")))
    }

    @Test
    fun `times are grouped by line in the server's order`() {
        fun time(line: String, name: String?, stage: String) = StageTime(line, name, stage, 1, 1.0, 1.0)
        val lines = timesByLine(listOf(time("b", "Beta", "build"), time("a", null, "refine"), time("b", "Beta", "gate_a")))
        assertEquals(listOf("Beta" to listOf("build", "gate_a"), "a" to listOf("refine")), lines.map { it.name to it.stages.map { s -> s.stage } })
    }
}

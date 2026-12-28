package dev.yarvis.android.ui

import dev.yarvis.android.api.ToolActivity
import dev.yarvis.android.ui.chat.isNearBottom
import dev.yarvis.android.ui.chat.isOlderChat
import dev.yarvis.android.ui.chat.jumpsToEnd
import dev.yarvis.android.ui.chat.pageFlag
import dev.yarvis.android.ui.chat.relativeTime
import dev.yarvis.android.ui.chat.waitingLabel
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant
import java.time.ZoneOffset

class ChatFormatTest {
    @Test
    fun `a page the decision model warned about is flagged`() {
        fun page(result: String, server: String? = null) = ToolActivity("p", "read_web_page", server, status = "ok", result = result)
        assertEquals("Possible prompt injection", pageFlag(page("""{"check":"injection","checkReason":"<web-pa…""")))
        assertEquals("Possibly malicious page", pageFlag(page("""{"check":"malicious"}""")))
        assertNull(pageFlag(page("""{"check":"clean","content":"{\"check\":\"injection\""}""")))
        assertNull(pageFlag(page("""{"check":"injection"}""", server = "Fetcher")))
    }

    @Test
    fun `the waiting line says what the turn is doing`() {
        assertEquals("Thinking… 12s", waitingLabel(runningTool = null, hasText = false, seconds = 12))
        assertEquals("Writing… 12s", waitingLabel(runningTool = null, hasText = true, seconds = 12))
        assertEquals("Running recall… 4s", waitingLabel(runningTool = "recall", hasText = true, seconds = 4))
    }

    @Test
    fun `only a list already at the bottom follows new content`() {
        assertTrue(isNearBottom(itemCount = 0, lastVisibleIndex = -1, lastItemEnd = 0, viewportEnd = 800, slack = 48))
        assertTrue(isNearBottom(itemCount = 5, lastVisibleIndex = 4, lastItemEnd = 820, viewportEnd = 800, slack = 48))
        // Scrolled back up a few messages.
        assertFalse(isNearBottom(itemCount = 5, lastVisibleIndex = 2, lastItemEnd = 790, viewportEnd = 800, slack = 48))
        // The last reply is long and only its top shows.
        assertFalse(isNearBottom(itemCount = 5, lastVisibleIndex = 4, lastItemEnd = 3000, viewportEnd = 800, slack = 48))
    }

    @Test
    fun `a reply stays at its end while it streams and when it finishes`() {
        assertTrue(jumpsToEnd(streaming = true, itemCount = 3, lastVisibleIndex = 1))
        // The waiting line at index 2 has just gone.
        assertTrue(jumpsToEnd(streaming = false, itemCount = 2, lastVisibleIndex = 2))
        // A thread that has just loaded.
        assertFalse(jumpsToEnd(streaming = false, itemCount = 2, lastVisibleIndex = -1))
    }

    @Test
    fun `a chat is older after two weeks with no activity`() {
        val now = Instant.parse("2026-06-15T12:00:00Z")
        assertFalse(isOlderChat("2026-06-01T12:00:01Z", now))
        assertTrue(isOlderChat("2026-06-01T12:00:00Z", now))
        assertFalse(isOlderChat("not a time", now))
    }

    @Test
    fun `chat times read relative to now`() {
        val now = Instant.parse("2026-11-27T12:00:00Z")
        assertEquals("just now", relativeTime("2026-11-27T11:59:40Z", now))
        assertEquals("5 min ago", relativeTime("2026-11-27T11:55:00Z", now))
        assertEquals("3 h ago", relativeTime("2026-11-27T09:00:00Z", now))
        assertEquals("yesterday", relativeTime("2026-11-26T08:00:00Z", now))
        assertEquals("4 days ago", relativeTime("2026-11-23T12:00:00Z", now))
        assertEquals("2 Nov", relativeTime("2026-11-02T12:00:00Z", now, ZoneOffset.UTC))
        assertEquals("not a time", relativeTime("not a time", now))
    }
}

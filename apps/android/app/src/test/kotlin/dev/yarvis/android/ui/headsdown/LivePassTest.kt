package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.ChatEvent
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.HeadsDownStreamEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LivePassTest {
    private fun follow(vararg events: HeadsDownStreamEvent) = events.fold(null as LivePass?, ::followPass)
    private fun event(event: ChatEvent, passId: String = "p1") = HeadsDownStreamEvent("pass-event", passId, event)
    private val started = HeadsDownStreamEvent("pass-started", "p1")

    @Test
    fun `text and tool calls build up`() {
        val live = follow(
            started,
            event(ChatEvent("delta", text = "Look")),
            event(ChatEvent("delta", text = "ing")),
            event(ChatEvent("tool_call", id = "c1", name = "list_prs")),
            event(ChatEvent("tool_call", id = "c2", name = "merge")),
            event(ChatEvent("tool_result", id = "c1", status = "error", result = "nope")),
        )!!

        assertEquals("Looking", live.text)
        assertEquals(listOf("list_prs", "merge"), live.activity.map { it.name })
        assertEquals("error", live.activity[0].status)
        assertEquals("nope", live.activity[0].result)
    }

    @Test
    fun `a new stretch of reasoning replaces the last`() {
        val thinking = follow(started, event(ChatEvent("reasoning", text = "First\nmore")), event(ChatEvent("reasoning", text = "!")))!!
        assertEquals("First\nmore!", thinking.thought)
        assertEquals("First", thinking.thoughtLine)
        assertTrue(thinking.isThinking)

        val next = thinking.apply(ChatEvent("delta", text = "Hi"))
        assertFalse(next.isThinking)
        assertEquals("Second", next.apply(ChatEvent("reasoning", text = "Second")).thought)
    }

    @Test
    fun `an error says whether it retries, and work clears it`() {
        val failed = follow(started, event(ChatEvent("error", message = "Overloaded.")))!!
        assertEquals("Overloaded.", failed.errorLine)

        val retrying = followPass(failed, HeadsDownStreamEvent("pass-retrying", "p1"))!!
        assertEquals("Overloaded. Trying again shortly.", retrying.errorLine)
        assertNull(retrying.apply(ChatEvent("delta", text = "Hi")).errorLine)
    }

    @Test
    fun `events from another pass are ignored, and a finish clears it`() {
        assertEquals("", follow(started, event(ChatEvent("delta", text = "x"), passId = "p2"))!!.text)
        assertNull(follow(event(ChatEvent("delta", text = "x"))))
        assertNull(follow(started, HeadsDownStreamEvent("pass-finished", "p1")))
        assertTrue(changesLists(HeadsDownStreamEvent("changed")))
        assertFalse(changesLists(HeadsDownStreamEvent("ping")))
    }

    @Test
    fun `a pass is over once it is listed finished or nothing runs`() {
        val running = HeadsDownStatus(run = run())
        assertFalse(passIsOver("p1", running, listOf(pass("p1", finishedAt = null))))
        assertFalse(passIsOver("p1", null, null))
        assertTrue(passIsOver("p1", running, listOf(pass("p1"))))
        assertTrue(passIsOver("p1", HeadsDownStatus(run = null), null))
    }
}

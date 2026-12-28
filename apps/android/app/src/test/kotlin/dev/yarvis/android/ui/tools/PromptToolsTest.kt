package dev.yarvis.android.ui.tools

import dev.yarvis.android.api.McpServer
import dev.yarvis.android.api.RatedTool
import dev.yarvis.android.api.SeenTool
import dev.yarvis.android.ui.headsdown.FakeHeadsDownApi
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PromptToolsTest {
    private val api = FakeHeadsDownApi()
    private val send = SeenTool("mcp:slack:send", "h1")
    private val list = SeenTool("mcp:slack:list", "h2")
    private val server = McpServer("s1", "Slack", url = "https://slack.example/mcp", endpointHash = "e1")

    @Test
    fun `a rating is saved with the hash and suggestion the user was shown, then read again`() = runTest {
        val tools = PromptTools(api, this, this)
        tools.show(setOf(send))
        advanceUntilIdle()

        tools.setRisk(send, ToolRisk.Read)
        assertTrue(tools.state.value.getValue(send).busy)
        tools.setRisk(send, ToolRisk.High)
        advanceUntilIdle()

        assertEquals(listOf("rate:mcp:slack:send@h1:write->read"), api.calls)
        val shown = tools.state.value.getValue(send)
        assertFalse(shown.busy)
        assertEquals("read", shown.tool!!.confirmedRisk)
    }

    @Test
    fun `a tool that changed since the call can't be rated from its prompt`() = runTest {
        api.ratedTools = mapOf(send.id to RatedTool("h9", suggestedRisk = "write"))
        val tools = PromptTools(api, this, this)
        tools.show(setOf(send))
        advanceUntilIdle()

        val shown = tools.state.value.getValue(send)
        assertFalse(shown.current)
        assertFalse(shown.canRemember)
        tools.setRisk(send, ToolRisk.Read)
        advanceUntilIdle()
        assertTrue(api.calls.isEmpty())
    }

    @Test
    fun `a refused rating says so after the tool is read again`() = runTest {
        val tools = PromptTools(api, this, this)
        tools.show(setOf(send))
        advanceUntilIdle()
        api.toolChanged = true
        api.ratedTools = mapOf(send.id to RatedTool("h9", name = "send"))

        tools.setRisk(send, ToolRisk.Read)
        advanceUntilIdle()

        val shown = tools.state.value.getValue(send)
        assertFalse(shown.current)
        assertTrue(shown.saveError!!.startsWith("Nothing was saved"))
    }

    @Test
    fun `trusting a server shows on every prompt about it`() = runTest {
        api.ratedTools = mapOf(
            send.id to RatedTool("h1", suggestedRisk = "write", server = server),
            list.id to RatedTool("h2", suggestedRisk = "read", server = server),
        )
        val tools = PromptTools(api, this, this)
        tools.show(setOf(send, list))
        advanceUntilIdle()

        tools.setTrusted(send, true)
        advanceUntilIdle()

        assertEquals(listOf("trust:s1@e1:true"), api.calls)
        assertTrue(tools.state.value.values.all { it.tool!!.server!!.trusted })
    }

    @Test
    fun `a failed read keeps the last answer and says why`() = runTest {
        val tools = PromptTools(api, this, this)
        tools.show(setOf(send))
        advanceUntilIdle()
        api.sideError = IOException("timeout")
        tools.reload()
        advanceUntilIdle()

        val shown = tools.state.value.getValue(send)
        assertEquals("write", shown.tool!!.risk)
        assertEquals("Couldn't read this tool's risk: timeout", shown.loadError)
    }

    @Test
    fun `a tool gone from its server is loaded with nothing to show`() = runTest {
        api.ratedTools = emptyMap()
        val tools = PromptTools(api, this, this)
        tools.show(setOf(send))
        assertTrue(tools.state.value.getValue(send).canRemember)
        advanceUntilIdle()

        val shown = tools.state.value.getValue(send)
        assertTrue(shown.loaded)
        assertNull(shown.tool)
        assertFalse(shown.canRemember)
    }

    @Test
    fun `a slow read that began before a change doesn't bring the old rating back`() = runTest {
        val tools = PromptTools(api, this, this)
        tools.show(setOf(send))
        advanceUntilIdle()
        val slow = CompletableDeferred<Unit>().also { api.ratingGate = it }
        tools.reload()
        testScheduler.runCurrent()
        api.ratingGate = null

        tools.setRisk(send, ToolRisk.Read)
        testScheduler.runCurrent()
        slow.complete(Unit)
        advanceUntilIdle()

        assertEquals("read", tools.state.value.getValue(send).tool!!.confirmedRisk)
    }

    @Test
    fun `a prompt answered while its tool is read doesn't come back`() = runTest {
        val gate = CompletableDeferred<Unit>().also { api.ratingGate = it }
        val tools = PromptTools(api, this, this)
        tools.show(setOf(send))
        testScheduler.runCurrent()
        tools.show(emptySet())
        gate.complete(Unit)
        advanceUntilIdle()

        assertTrue(tools.state.value.isEmpty())
    }

    @Test
    fun `nothing is saved once the user signs out`() = runTest {
        val writes = CoroutineScope(SupervisorJob()).also { it.cancel() }
        val tools = PromptTools(api, this, writes)
        tools.show(setOf(send))
        advanceUntilIdle()
        tools.setRisk(send, ToolRisk.Read)
        advanceUntilIdle()
        assertTrue(api.calls.isEmpty())
    }

    @Test
    fun `the effect line follows the rating and the trust`() {
        val read = RatedTool("h", suggestedRisk = "write", confirmedRisk = "read", server = server)
        assertTrue(ratingEffect(read).startsWith("Asks each time"))
        assertTrue(ratingEffect(read.copy(server = server.copy(trusted = true))).startsWith("Later calls run without asking"))
        assertTrue(ratingEffect(read.copy(confirmedRisk = null, suggestedRisk = "read", server = server.copy(trusted = true))).startsWith("Asks each time"))
        assertTrue(ratingEffect(read.copy(confirmedRisk = "high")).startsWith("High risk"))
    }

    @Test
    fun `only a suggestion riskier than the user's rating is pointed out`() {
        assertEquals(ToolRisk.High, riskierSuggestion(RatedTool("h", suggestedRisk = "high", confirmedRisk = "write")))
        assertNull(riskierSuggestion(RatedTool("h", suggestedRisk = "read", confirmedRisk = "write")))
        assertNull(riskierSuggestion(RatedTool("h", suggestedRisk = "high")))
    }

    @Test
    fun `a server's address is its URL or its command line`() {
        assertEquals("https://slack.example/mcp", server.address)
        assertEquals("npx -y slack", server.copy(url = null, command = "npx", args = listOf("-y", "slack")).address)
    }
}

package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.FactoryRun
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RequestRulesTest {
    private val gate = request(purpose = "gate", kind = "gate", options = listOf("Approve", "Send back", "Fail the run"))

    @Test
    fun `sending back needs the user's words, and only on the app's own request`() {
        assertTrue(needsText(gate, "Send back"))
        assertFalse(needsText(gate, "Approve"))
        assertTrue(needsText(request(purpose = "vague_refine"), "Answer and refine again"))
        assertTrue(needsText(request(purpose = "pr_review_unresolved"), "Fix again"))
        assertFalse(needsText(request(purpose = "question"), "Send back"))
        assertFalse(needsText(request(purpose = "app_checks_failed"), "Fix again"))
    }

    @Test
    fun `an answer is an option the request offers, or a question's own words`() {
        assertTrue(canSend(gate, "Approve", ""))
        assertFalse(canSend(gate, "Send back", "  "))
        assertTrue(canSend(gate, "Send back", "Cover errors"))
        assertFalse(canSend(gate, null, "Looks good"))
        assertFalse(canSend(gate, "Ship it as is", ""))
        assertTrue(canSend(request(), null, "Use v2"))
        assertFalse(canSend(request(), null, " "))
    }

    @Test
    fun `text a session or reviewer wrote is labelled as theirs`() {
        assertEquals("The planner wrote:", bodyLabel(gate.copy(bodySource = "planner")))
        assertEquals("The builder asks:", bodyLabel(request().copy(bodySource = "builder")))
        assertEquals("The builder says:", bodyLabel(request(purpose = "blocked", kind = "escalation").copy(bodySource = "builder")))
        assertNull(bodyLabel(gate))
        assertEquals("The criteria checker says:", notesSpeaker(gate))
        assertEquals("The PR reviewer says:", notesSpeaker(request(purpose = "pr_review_failed")))
        assertNull(notesSpeaker(request()))
        assertEquals("What the planner should change (needed to send back)", notePlaceholder(gate))
        assertEquals("Optional note, sent with your choice", notePlaceholder(request(purpose = "approve_pr")))
    }

    @Test
    fun `gate B reads as gate A does, and gate C takes an optional note`() {
        val gateB = request(purpose = "gate_b", kind = "gate").copy(bodySource = "planner")
        assertTrue(needsText(gateB, "Send back"))
        assertEquals("The planner wrote:", bodyLabel(gateB))
        assertEquals("The criteria checker says:", notesSpeaker(gateB))
        assertEquals("What the planner should change (needed to send back)", notePlaceholder(gateB))

        val gateC = request(purpose = "gate_c", kind = "gate")
        assertFalse(needsText(gateC, "Send back"))
        assertEquals("The final check says:", notesSpeaker(gateC))
        assertEquals("Optional note, sent to whoever builds a fix", notePlaceholder(gateC))
    }

    @Test
    fun `ending one ticket of several says so`() {
        val request = request(options = listOf("Fail the run"), ticketId = "t1").copy(runTickets = 2)
        assertTrue(endsOneTicket(request))
        assertFalse(endsOneTicket(request.copy(runTickets = 1)))
        assertFalse(endsOneTicket(request.copy(ticketId = null)))
        assertFalse(endsOneTicket(request.copy(options = emptyList())))
    }

    @Test
    fun `only Approve on the bot's PR may need a signature, whatever the repo name's case`() {
        val approve = request(purpose = "approve_pr", kind = "gate", options = listOf("Approve"))
        assertTrue(approvesPr(approve, "Approve"))
        assertFalse(approvesPr(approve, "Fail the run"))
        assertFalse(approvesPr(gate, "Approve"))

        val signed = repo("r1", "Widget").copy(owner = "Acme", requireSignedApproval = true)
        assertTrue(needsSignature(approve, listOf(repo("r0"), signed)))
        assertFalse(needsSignature(approve, listOf(signed.copy(requireSignedApproval = false))))
        assertFalse(needsSignature(approve, listOf(signed.copy(repo = "other"))))
    }

    @Test
    fun `the buttons wait again when a request comes or goes, or its body or commit changes`() {
        val approve = ShownRequest(request("a", purpose = "approve_pr").copy(body = "PR #4"), commit = "abc")
        val gate = ShownRequest(request("g", purpose = "gate"))
        val key = armingKey(listOf(approve, gate), emptyList(), emptyMap())

        assertEquals(key, armingKey(listOf(approve.copy(), gate.copy()), emptyList(), emptyMap()))
        val changed = listOf(
            listOf(approve),
            listOf(gate, approve),
            listOf(approve.copy(request = approve.request.copy(body = "Approved on GitHub\n\nPR #4")), gate),
            listOf(approve.copy(commit = "def"), gate),
        )
        for (shown in changed) assertNotEquals(key, armingKey(shown, emptyList(), emptyMap()))
    }

    @Test
    fun `the buttons wait again when an error comes or goes, but not while the user types`() {
        val shown = listOf(ShownRequest(request("a")), ShownRequest(request("g")))
        fun key(pageErrors: List<String> = emptyList(), input: RequestInput = RequestInput()) =
            armingKey(shown, pageErrors, mapOf("a" to input))

        assertNotEquals(key(), key(listOf("Couldn't load runs: offline")))
        assertNotEquals(key(listOf("Couldn't load runs: offline")), key(listOf("Couldn't load runs: timeout")))
        assertNotEquals(key(), key(input = RequestInput(error = "the run is paused")))
        assertNotEquals(key(), key(input = RequestInput(needsSignature = true)))
        assertEquals(key(), key(input = RequestInput(text = "use v2")))
        assertEquals(key(), armingKey(shown, emptyList(), emptyMap()))
    }

    @Test
    fun `an approval names its own ticket's commit`() {
        val run = run(status = "pr_open").copy(
            shippedHeadSha = "run-sha",
            tickets = listOf(ticket("t1").copy(shippedHeadSha = "one"), ticket("t2").copy(shippedHeadSha = "two")),
        )
        assertEquals("two", commitToApprove(request(purpose = "approve_pr", ticketId = "t2"), run))
        assertEquals("run-sha", commitToApprove(request(purpose = "approve_pr"), run))
        assertNull(commitToApprove(request(purpose = "gate", ticketId = "t2"), run))
        assertNull(commitToApprove(request(purpose = "approve_pr"), null))
        assertEquals("Reviewed at 0123456", reviewedAt("0123456789"))
    }

    @Test
    fun `a run page's buttons wait again when anything about its run changes`() {
        val shown = listOf(ShownRequest(gate))
        fun key(run: FactoryRun?) = runPageArmingKey(shown, emptyList(), emptyMap(), run)

        assertEquals(key(run()), key(run()))
        assertNotEquals(key(null), key(run()))
        assertNotEquals(key(run(status = "queued")), key(run(status = "building")))
        assertNotEquals(key(run()), runPageArmingKey(shown, listOf("offline"), emptyMap(), run()))
    }

    @Test
    fun `an answer button takes no tap while the page has just moved or an answer is being sent`() {
        assertTrue(takesTap(gate, "Approve", RequestInput(), armed = true))
        assertFalse(takesTap(gate, "Approve", RequestInput(), armed = false))
        assertFalse(takesTap(gate, "Approve", RequestInput(busy = true), armed = true))
        assertFalse(takesTap(gate, "Send back", RequestInput(), armed = true))
        assertTrue(takesTap(request(), null, RequestInput(text = "Use v2"), armed = true))
        assertFalse(takesTap(request(), null, RequestInput(text = "Use v2"), armed = false))
    }
}

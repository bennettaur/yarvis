package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.ApiException
import dev.yarvis.android.api.FactoryRunDetail
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.Repo
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class RequestAnswererTest {
    private val gate = request("g", purpose = "gate", kind = "gate", options = listOf("Approve", "Send back"))
    private val approve = request("a", purpose = "approve_pr", kind = "gate", options = listOf("Approve", "Fail the run"))
    private val api = FakeFactoryApi().apply {
        requests = listOf(gate, approve)
        details = mapOf("f1" to FactoryRunDetail(run(status = "pr_open").copy(shippedHeadSha = "abc")))
    }
    private var repos = listOf<Repo>()
    private var failRepos = false
    private var reloads = 0
    private val notices = mutableListOf<String>()
    private val answerer = RequestAnswerer(
        api,
        { if (failRepos) throw IOException("no repos") else repos },
        CoroutineScope(UnconfinedTestDispatcher()),
        { reloads++ },
        { notices += it },
    )

    private fun input(id: String) = answerer.inputs.value[id] ?: RequestInput()

    @Test
    fun `it sends the choice with the trimmed note, then clears the note and reloads`() {
        answerer.setText("g", "  cover errors ")
        answerer.answer(ShownRequest(gate), "Send back")

        assertEquals(listOf("answer:g/Send back/cover errors"), api.writes)
        assertEquals(RequestInput(), input("g"))
        assertEquals(1, reloads)
    }

    @Test
    fun `an answer the server would refuse isn't sent`() {
        answerer.answer(ShownRequest(gate), "Send back")
        answerer.answer(ShownRequest(gate), "Ship it as is")
        answerer.answer(ShownRequest(gate), null)

        assertEquals(emptyList<String>(), api.writes + api.reads)
    }

    @Test
    fun `a request that is gone sends nothing and says so on the page`() {
        api.requests = listOf(approve)

        answerer.answer(ShownRequest(gate), "Approve")

        assertEquals(emptyList<String>(), api.writes)
        assertEquals(listOf(REQUEST_GONE), notices)
        assertEquals(1, reloads)
    }

    @Test
    fun `a request that changed underneath sends nothing and says so on its card`() {
        api.requests = listOf(gate.copy(body = "Other criteria"))

        answerer.answer(ShownRequest(gate), "Approve")

        assertEquals(emptyList<String>(), api.writes)
        assertEquals(REQUEST_CHANGED, input("g").error)
        assertFalse(input("g").busy)
        assertEquals(1, reloads)
    }

    @Test
    fun `any change to what is asked stops the answer, not only one to the body`() {
        val changes = listOf(
            gate.copy(title = "Other title"),
            gate.copy(options = gate.options.reversed()),
            gate.copy(checkerNotes = "Untestable"),
            gate.copy(purpose = "gate_b"),
            gate.copy(ticketId = "t2"),
        )
        for (changed in changes) {
            api.requests = listOf(changed)
            answerer.answer(ShownRequest(gate), "Approve")
            assertEquals(REQUEST_CHANGED, input("g").error)
        }
        assertEquals(emptyList<String>(), api.writes)
    }

    @Test
    fun `a question can be answered in the user's own words`() {
        api.requests = listOf(request("q1"))
        answerer.setText("q1", "Use v2")
        answerer.answer(ShownRequest(request("q1")), null)

        assertEquals(listOf("answer:q1/null/Use v2"), api.writes)
    }

    @Test
    fun `an approval isn't sent when its repo or run can't be read`() {
        failRepos = true
        answerer.answer(ShownRequest(approve, commit = "abc"), "Approve")
        assertEquals("no repos", input("a").error)

        failRepos = false
        api.failures["run:f1"] = IOException("no run")
        answerer.answer(ShownRequest(approve, commit = "abc"), "Approve")
        assertEquals("no run", input("a").error)
        assertEquals(emptyList<String>(), api.writes)
    }

    @Test
    fun `an answer still goes when only the count of tickets it holds up changed`() {
        answerer.answer(ShownRequest(gate.copy(holdsUp = 3)), "Approve")

        assertEquals(listOf("answer:g/Approve/null"), api.writes)
    }

    @Test
    fun `nothing is sent when the request can't be read again`() {
        api.failures["requests"] = IOException("offline")

        answerer.answer(ShownRequest(gate), "Approve")

        assertEquals(emptyList<String>(), api.writes)
        assertEquals("offline", input("g").error)
    }

    @Test
    fun `approving a PR needs the commit on screen to be the one the factory ships`() {
        answerer.answer(ShownRequest(approve, commit = "old"), "Approve")
        assertEquals(REQUEST_CHANGED, input("a").error)
        answerer.answer(ShownRequest(approve, commit = null), "Approve")
        assertEquals(COMMIT_UNKNOWN, input("a").error)
        assertEquals(emptyList<String>(), api.writes)

        answerer.answer(ShownRequest(approve, commit = "abc"), "Approve")
        assertEquals(listOf("answer:a/Approve/null"), api.writes)
        assertNull(input("a").error)
    }

    @Test
    fun `failing the run needs no commit`() {
        answerer.answer(ShownRequest(approve, commit = null), "Fail the run")

        assertEquals(listOf("answer:a/Fail the run/null"), api.writes)
    }

    @Test
    fun `a repo that wants a signature is approved in a browser instead`() {
        repos = listOf(repo("r1", "widget").copy(requireSignedApproval = true))

        answerer.answer(ShownRequest(approve, commit = "abc"), "Approve")
        assertTrue(input("a").needsSignature)
        assertEquals(emptyList<String>(), api.writes)

        answerer.answer(ShownRequest(approve, commit = "abc"), "Fail the run")
        assertFalse(input("a").needsSignature)
        assertEquals(1, api.writes.size)
    }

    @Test
    fun `closing the code prompt keeps the note and shows no error`() {
        api.failures["answer"] = ReauthCancelledException()
        answerer.setText("g", "ok")

        answerer.answer(ShownRequest(gate), "Approve")

        assertEquals(RequestInput(text = "ok"), input("g"))
        assertEquals(0, reloads)
    }

    @Test
    fun `a refused answer keeps the note and reloads`() {
        api.failures["answer"] = ApiException(409, "the run is paused")
        answerer.setText("g", "ok")

        answerer.answer(ShownRequest(gate), "Approve")

        assertEquals(RequestInput(text = "ok", error = "the run is paused"), input("g"))
        assertEquals(1, reloads)
    }

    @Test
    fun `a second tap while one is on its way sends nothing more, and text typed meanwhile stays`() {
        val sending = CompletableDeferred<Unit>()
        api.gates["answer"] = sending
        answerer.answer(ShownRequest(gate), "Approve")
        assertTrue(input("g").busy)

        answerer.answer(ShownRequest(gate), "Approve")
        answerer.setText("g", "typed later")
        sending.complete(Unit)

        assertEquals(1, api.writes.size)
        assertEquals(RequestInput(text = "typed later"), input("g"))
    }
}

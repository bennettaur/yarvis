package dev.yarvis.android.ui.factory

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.FactoryProblem
import dev.yarvis.android.api.FactoryRunDetail
import dev.yarvis.android.testWrites
import dev.yarvis.android.ui.workspaces.FakeWorkspacesApi
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class FactoryRunViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeFactoryApi().apply { details = mapOf("f1" to FactoryRunDetail(run())) }

    private fun loaded() = FactoryRunViewModel(api, FakeWorkspacesApi(), "f1", testWrites()).also { it.refresh() }

    private val FactoryRunViewModel.now get() = state.value

    private val reads get() = api.reads.count { it == "run:f1" }

    @Test
    fun `it loads the run and re-reads it every ten seconds until the page is left`() = runTest {
        val vm = FactoryRunViewModel(api, FakeWorkspacesApi(), "f1", testWrites())
        assertTrue(vm.now.loading)
        vm.resume()
        assertEquals("f1", vm.now.detail?.run?.id)

        advanceTimeBy(10_001)
        assertEquals(2, reads)
        vm.pause()
        advanceTimeBy(30_000)
        assertEquals(2, reads)
    }

    @Test
    fun `each action goes to the server and reloads the run`() = runTest {
        val vm = loaded()
        vm.togglePaused()
        vm.move(up = false)
        vm.retry(ticket("t1"))
        vm.cancel()

        assertEquals(listOf("pause:f1/true", "move:f1/false", "retry:f1/t1", "cancel:f1"), api.writes)
        assertEquals(5, reads)
    }

    @Test
    fun `an answer is sent from the page and reloads it, and one to a request that is gone is reported there`() = runTest {
        val gate = request("g", purpose = "gate", kind = "gate", options = listOf("Approve"))
        api.requests = listOf(gate)
        val vm = loaded()
        vm.answerer.answer(ShownRequest(gate), "Approve")
        assertEquals(listOf("answer:g/Approve/null"), api.writes)
        assertEquals(2, reads)

        api.requests = emptyList()
        vm.answerer.answer(ShownRequest(gate), "Approve")
        assertEquals(REQUEST_GONE, vm.now.actionError)
        assertEquals(1, api.writes.size)
        assertEquals(3, reads)
    }

    @Test
    fun `a paused run is resumed`() = runTest {
        api.details = mapOf("f1" to FactoryRunDetail(run().copy(pausedAt = "2026-12-13T10:00:00Z")))
        loaded().togglePaused()

        assertEquals(listOf("pause:f1/false"), api.writes)
    }

    @Test
    fun `a failed action and a failed load are shown apart`() = runTest {
        val vm = loaded()
        api.failures["cancel"] = IOException("already ended")
        vm.cancel()
        assertEquals("Couldn't cancel the run: already ended", vm.now.actionError)
        assertNull(vm.now.loadError)

        api.failures["run:f1"] = IOException("offline")
        vm.refresh()
        assertEquals("Couldn't load the run: offline", vm.now.loadError)
        assertEquals("Couldn't cancel the run: already ended", vm.now.actionError)
        assertEquals("f1", vm.now.detail?.run?.id)
        assertFalse(vm.now.refreshing || vm.now.busy)
    }

    @Test
    fun `a load from before an action doesn't replace the one after it`() = runTest {
        val vm = loaded()
        val gate = CompletableDeferred<Unit>()
        api.gates["run:f1"] = gate
        vm.refresh()
        api.details = mapOf("f1" to FactoryRunDetail(run(status = "cancelled")))
        vm.cancel()
        gate.complete(Unit)

        assertEquals("cancelled", vm.now.detail?.run?.status)
    }

    @Test
    fun `a note is sent as typed, says where it went, and clears`() = runTest {
        val vm = loaded()
        vm.setNote("   ")
        vm.sendNote()
        assertEquals(emptyList<String>(), api.writes)

        vm.setNote("use v2")
        vm.sendNote()
        assertEquals(listOf("note:f1/use v2"), api.writes)
        assertEquals("", vm.now.note)
        assertEquals(noteOutcome(delivered = true), vm.now.noteResult)

        api.noteDelivered = false
        vm.setNote("x".repeat(3000))
        assertEquals(MAX_NOTE_CHARS, vm.now.note.length)
        vm.sendNote()
        assertEquals(noteOutcome(delivered = false), vm.now.noteResult)
    }

    @Test
    fun `text typed while a note is being sent stays`() = runTest {
        val vm = loaded()
        val gate = CompletableDeferred<Unit>()
        api.gates["note"] = gate
        vm.setNote("use v2")
        vm.sendNote()
        vm.setNote("use v2, and test it")
        gate.complete(Unit)

        assertEquals(listOf("note:f1/use v2"), api.writes)
        assertEquals("use v2, and test it", vm.now.note)
        assertEquals(noteOutcome(delivered = true), vm.now.noteResult)
    }

    @Test
    fun `a note that failed stays in the field`() = runTest {
        val vm = loaded()
        api.failures["note"] = IOException("the run ended")
        vm.setNote("use v2")
        vm.sendNote()

        assertEquals("use v2", vm.now.note)
        assertEquals("Couldn't send the note: the run ended", vm.now.actionError)
        assertNull(vm.now.noteResult)
    }

    private fun mergedRun() = run(status = "merged").copy(
        tickets = listOf(ticket("t1", status = "failed"), ticket("t2", status = "merged"), ticket("t3", status = "merged")),
    )

    @Test
    fun `a problem goes to the first merged ticket, or the one picked, and clears the form`() = runTest {
        api.details = mapOf("f1" to FactoryRunDetail(mergedRun()))
        val vm = loaded()
        assertEquals("t2", vm.now.problemTicket?.id)
        vm.reportProblem()
        assertTrue(api.writes.isEmpty())

        vm.editProblem { FactoryProblem("It crashes" + "!".repeat(300), "Open it") }
        assertEquals(MAX_PROBLEM_TITLE_CHARS, vm.now.problem.title.length)
        vm.editProblem { it.copy(title = "It crashes") }
        vm.chooseProblemTicket(ticket("t3"))
        vm.reportProblem()

        assertEquals(listOf("problem:f1/t3/It crashes/Open it"), api.writes)
        assertEquals(FactoryProblem("", ""), vm.now.problem)
        assertEquals(PROBLEM_QUEUED, vm.now.problemResult)
    }

    @Test
    fun `a ticket that merges while the user types doesn't take the problem over`() = runTest {
        val merged = mergedRun()
        api.details = mapOf("f1" to FactoryRunDetail(merged))
        val vm = loaded()
        vm.editProblem { FactoryProblem("It crashes", "") }

        val earlier = merged.tickets.first { it.id == "t2" }.copy(id = "t0")
        api.details = mapOf("f1" to FactoryRunDetail(merged.copy(tickets = listOf(earlier) + merged.tickets)))
        vm.refresh()
        vm.reportProblem()

        assertEquals(listOf("problem:f1/t2/It crashes/"), api.writes)
    }

    @Test
    fun `a problem that couldn't be queued keeps what was typed`() = runTest {
        api.details = mapOf("f1" to FactoryRunDetail(mergedRun()))
        api.failures["problem"] = IOException("offline")
        val vm = loaded()
        vm.editProblem { FactoryProblem("It crashes", "") }
        vm.reportProblem()

        assertEquals("It crashes", vm.now.problem.title)
        assertEquals("Couldn't queue a fix: offline", vm.now.actionError)
        assertNull(vm.now.problemResult)
    }

    @Test
    fun `a run with nothing merged takes no problem`() = runTest {
        assertNull(loaded().now.problemTicket)
    }
}

package dev.yarvis.android.ui.factory

import androidx.lifecycle.viewModelScope
import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.FactoryRunDetail
import dev.yarvis.android.api.FactorySettings
import dev.yarvis.android.api.PlanLine
import dev.yarvis.android.api.PlanRepo
import dev.yarvis.android.api.PlanReview
import dev.yarvis.android.api.ShapingDetail
import dev.yarvis.android.api.ShapingDoc
import dev.yarvis.android.testWrites
import dev.yarvis.android.ui.terminal.FakePtyApi
import dev.yarvis.android.ui.workspaces.FakeWorkspacesApi
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.cancel
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Rule
import org.junit.Test

class FactorySignOutTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val writes = testWrites()
    private val gate = request("g", purpose = "gate", kind = "gate", options = listOf("Approve"))
    private val api = FakeFactoryApi().apply {
        runs = listOf(run(status = "queued"))
        requests = listOf(gate)
        details = mapOf("f1" to FactoryRunDetail(run()))
        settings = FactorySettings(listOf(line("main", repos = listOf("r1"))))
    }
    private val shaping = FakeShapingApi().apply {
        detail = ShapingDetail(shapingRun(), ShapingDoc("# One", "h1"))
        plan = PlanReview(
            hash = "h1",
            doc = "# Refunds",
            title = "Refunds",
            repos = listOf(PlanRepo("https://github.com/acme/api", listOf("It refunds"), registered = "acme/api")),
            lines = listOf(PlanLine("default", "Default")),
        )
    }
    private val workspaces = FakeWorkspacesApi().apply { repos = listOf(repo("r1")) }

    private fun factory() = FactoryViewModel(api, shaping, workspaces, writes).also { it.refresh() }

    @Test
    fun `an answer still being checked when sign-out starts is never sent`() {
        val vm = factory()
        val checking = CompletableDeferred<Unit>()
        api.gates["requests"] = checking
        vm.answerer.answer(ShownRequest(gate), "Approve")

        writes.cancel()
        checking.complete(Unit)

        assertEquals(emptyList<String>(), api.writes)
    }

    private fun runPage() = FactoryRunViewModel(api, workspaces, "f1", writes).also { it.refresh() }

    private fun shapingPage() = ShapingRunViewModel(shaping, FakePtyApi(), "s1", writes).also { it.refresh() }

    // Each tap gets a page of its own: one that was cut off leaves its page busy, which would ignore the next.
    @Test
    fun `nothing tapped after sign-out starts is sent`() {
        val answering = factory()
        val queueing = factory().apply { editForm { it.copy(number = "7") } }
        val starting = factory().apply { editShapingForm { it.copy(title = "Refunds", pitch = "Money back") } }
        val answeringRun = runPage()
        val cancelling = runPage()
        val saving = shapingPage().apply {
            startEdit()
            editDoc("# Two")
        }
        val finishing = shapingPage()
        val plan = PlanReviewViewModel(shaping, "s1", writes)

        writes.cancel()
        answering.answerer.answer(ShownRequest(gate), "Approve")
        queueing.queue()
        starting.startShaping()
        answeringRun.answerer.answer(ShownRequest(gate), "Approve")
        cancelling.cancel()
        saving.saveEdit()
        finishing.confirmFinish()
        plan.accept()

        assertEquals(emptyList<String>(), api.writes + shaping.writes)
        assertEquals(emptyList<Any>(), shaping.accepted)
        assertFalse(plan.state.value.accepted)
    }

    /** Steers a run and the factory, each tap on a page of its own, and returns the names of what was sent. */
    private fun steer(signOutFirst: Boolean): List<String> {
        val runTaps = listOf<FactoryRunViewModel.() -> Unit>({ retry(ticket("t1")) }, { sendNote() }, { move(up = true) }, { togglePaused() })
            .map { tap -> runPage().apply { setNote("use v2") } to tap }
        val boardTaps = listOf<FactoryViewModel.() -> Unit>({ move(run(), up = true) }, { togglePaused() }, { saveTimeLimit() })
            .map { tap -> factory().apply { editTimeLimit("90") } to tap }

        if (signOutFirst) writes.cancel()
        for ((page, tap) in runTaps) page.tap()
        for ((board, tap) in boardTaps) board.tap()
        return api.writes.map { it.substringBefore(':') }
    }

    @Test
    fun `steering a run or the factory isn't sent after sign-out starts`() = assertEquals(emptyList<String>(), steer(signOutFirst = true))

    @Test
    fun `steering a run or the factory is sent while signed in`() =
        assertEquals(listOf("retry", "note", "move", "pause", "move", "config", "config"), steer(signOutFirst = false))

    @Test
    fun `the same taps are sent while signed in`() {
        val board = factory()
        val plan = PlanReviewViewModel(shaping, "s1", writes)
        val shapingRun = shapingPage()

        board.editForm { it.copy(number = "7") }
        board.editShapingForm { it.copy(title = "Refunds", pitch = "Money back") }

        board.answerer.answer(ShownRequest(gate), "Approve")
        board.queue()
        board.startShaping()
        runPage().cancel()
        shapingRun.startEdit()
        shapingRun.editDoc("# Two")
        shapingRun.saveEdit()
        shapingRun.confirmFinish()
        plan.accept()

        assertEquals(listOf("answer", "queue", "cancel"), api.writes.map { it.substringBefore(':') })
        assertEquals(listOf("start", "save", "finish"), shaping.writes.map { it.substringBefore(':') })
        assertEquals(1, shaping.accepted.size)
    }

    @Test
    fun `an answer still being checked when the page is left is sent`() {
        val vm = factory()
        val checking = CompletableDeferred<Unit>()
        api.gates["requests"] = checking
        vm.answerer.answer(ShownRequest(gate), "Approve")

        vm.viewModelScope.cancel()
        checking.complete(Unit)

        assertEquals(listOf("answer"), api.writes.map { it.substringBefore(':') })
    }
}

package dev.yarvis.android.ui.factory

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.FactoryRunDetail
import dev.yarvis.android.api.FactorySettings
import dev.yarvis.android.api.PlanLine
import dev.yarvis.android.api.PlanRepo
import dev.yarvis.android.api.PlanReview
import dev.yarvis.android.ui.workspaces.FakeWorkspacesApi
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.flow.MutableStateFlow
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Rule
import org.junit.Test

class StopOnSignOutTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val signingOut = MutableStateFlow(false)
    private val gate = request("g", purpose = "gate", kind = "gate", options = listOf("Approve"))
    private val api = FakeFactoryApi().apply {
        runs = listOf(run(status = "queued"))
        requests = listOf(gate)
        details = mapOf("f1" to FactoryRunDetail(run()))
        settings = FactorySettings(listOf(line("main", repos = listOf("r1"))))
    }
    private val shaping = FakeShapingApi().apply {
        plan = PlanReview(
            hash = "h1",
            doc = "# Refunds",
            title = "Refunds",
            repos = listOf(PlanRepo("https://github.com/acme/api", listOf("It refunds"), registered = "acme/api")),
            lines = listOf(PlanLine("default", "Default")),
        )
    }
    private val workspaces = FakeWorkspacesApi().apply { repos = listOf(repo("r1")) }

    private fun factory() = FactoryViewModel(api, shaping, workspaces).also {
        it.stopOnSignOut(signingOut)
        it.refresh()
    }

    @Test
    fun `an answer still being checked when sign-out starts is never sent`() {
        val vm = factory()
        val checking = CompletableDeferred<Unit>()
        api.gates["requests"] = checking
        vm.answerer.answer(ShownRequest(gate), "Approve")

        signingOut.value = true
        checking.complete(Unit)

        assertEquals(emptyList<String>(), api.writes)
    }

    @Test
    fun `nothing tapped after sign-out starts is sent`() {
        val board = factory()
        val page = FactoryRunViewModel(api, workspaces, "f1").also {
            it.stopOnSignOut(signingOut)
            it.refresh()
        }
        val plan = PlanReviewViewModel(shaping, "s1").also { it.stopOnSignOut(signingOut) }
        board.editForm { it.copy(number = "7") }
        board.editShapingForm { it.copy(title = "Refunds", pitch = "Money back") }

        signingOut.value = true
        board.answerer.answer(ShownRequest(gate), "Approve")
        board.queue()
        board.startShaping()
        page.answerer.answer(ShownRequest(gate), "Approve")
        page.cancel()
        plan.accept()

        assertEquals(emptyList<String>(), api.writes + shaping.writes)
        assertEquals(emptyList<Any>(), shaping.accepted)
        assertFalse(plan.state.value.accepted)
    }

    @Test
    fun `the same taps are sent while signed in`() {
        val board = factory()
        val plan = PlanReviewViewModel(shaping, "s1").also { it.stopOnSignOut(signingOut) }

        board.editForm { it.copy(number = "7") }

        board.answerer.answer(ShownRequest(gate), "Approve")
        board.queue()
        plan.accept()

        assertEquals(listOf("answer", "queue"), api.writes.map { it.substringBefore(':') })
        assertEquals(1, shaping.accepted.size)
    }
}

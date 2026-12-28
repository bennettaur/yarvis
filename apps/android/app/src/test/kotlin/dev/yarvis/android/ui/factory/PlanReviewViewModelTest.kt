package dev.yarvis.android.ui.factory

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.ApiException
import dev.yarvis.android.api.PlanLine
import dev.yarvis.android.api.PlanRepo
import dev.yarvis.android.api.PlanReview
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.testWrites
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class PlanReviewViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val plan = PlanReview(
        hash = "h1",
        doc = "# Refunds",
        title = "Refunds",
        repos = listOf(PlanRepo("https://github.com/acme/api", listOf("It refunds"), registered = "acme/api")),
        lines = listOf(PlanLine("default", "Default")),
    )
    private val api = FakeShapingApi().apply { plan = this@PlanReviewViewModelTest.plan }

    private val PlanReviewViewModel.now get() = state.value

    @Test
    fun `it accepts the version it shows, whatever the session wrote since`() {
        val vm = PlanReviewViewModel(api, "s1", testWrites())
        api.plan = plan.copy(hash = "h2", title = "Something else")
        vm.accept()

        assertEquals("h1", api.accepted.single().hash)
        assertEquals("Refunds", api.accepted.single().title)
        assertTrue(vm.now.accepted)
    }

    @Test
    fun `a changed plan is refused, and the edits stay until the user loads the latest`() {
        val vm = PlanReviewViewModel(api, "s1", testWrites())
        api.failures["accept"] = ApiException(409, "the session changed the plan")
        vm.edit { it.copy(title = "Money back") }
        vm.accept()
        assertEquals("Couldn't accept the plan: the session changed the plan", vm.now.actionError)
        assertEquals("Money back", vm.now.draft?.title)
        assertFalse(vm.now.accepted)

        api.plan = plan.copy(hash = "h2")
        vm.load()
        assertEquals("h2", vm.now.draft?.plan?.hash)
        assertEquals("Refunds", vm.now.draft?.title)
        assertNull(vm.now.actionError)
    }

    @Test
    fun `closing the code prompt leaves the plan up with no error`() {
        val vm = PlanReviewViewModel(api, "s1", testWrites())
        api.failures["accept"] = ReauthCancelledException()
        vm.accept()

        assertFalse(vm.now.accepted || vm.now.busy)
        assertNull(vm.now.actionError)
    }

    @Test
    fun `a second tap while accepting sends nothing more`() {
        val vm = PlanReviewViewModel(api, "s1", testWrites())
        val gate = CompletableDeferred<Unit>()
        api.gates["accept"] = gate
        vm.accept()
        vm.accept()
        vm.load()
        gate.complete(Unit)

        assertEquals(1, api.accepted.size)
        assertEquals(1, api.reads.size)
    }

    @Test
    fun `a failed load says so and can be tried again`() {
        api.failures["plan"] = IOException("offline")
        val vm = PlanReviewViewModel(api, "s1", testWrites())
        assertEquals("Couldn't load the plan: offline", vm.now.loadError)

        api.failures.clear()
        vm.load()
        assertEquals("h1", vm.now.draft?.plan?.hash)
        assertNull(vm.now.loadError)
    }
}

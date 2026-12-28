package dev.yarvis.android.ui.factory

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.FactoryConfig
import dev.yarvis.android.api.FactoryFeedSkip
import dev.yarvis.android.api.FactoryFeeder
import dev.yarvis.android.api.FactorySettings
import dev.yarvis.android.api.FactoryTiming
import dev.yarvis.android.api.NewFactoryRun
import dev.yarvis.android.api.NewShapingRun
import dev.yarvis.android.api.SlowStay
import dev.yarvis.android.testWrites
import dev.yarvis.android.ui.workspaces.FakeWorkspacesApi
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class FactoryViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeFactoryApi().apply {
        runs = listOf(run("1", status = "queued"))
        requests = listOf(request("q1"))
        settings = FactorySettings(listOf(line("main", repos = listOf("r1"))))
    }
    private val shaping = FakeShapingApi().apply { runs = listOf(shapingRun()) }
    private val workspaces = FakeWorkspacesApi().apply { repos = listOf(repo("r1")) }

    private fun loaded() = FactoryViewModel(api, shaping, workspaces, testWrites()).also { it.refresh() }

    private val FactoryViewModel.now get() = state.value

    @Test
    fun `it loads every part, and the skips only when a line has a feeder`() = runTest {
        val vm = FactoryViewModel(api, shaping, workspaces, testWrites())
        assertTrue(vm.now.loading)
        vm.refresh()

        assertEquals(listOf("1"), vm.now.runs?.map { it.id })
        assertEquals(listOf("r1"), vm.now.repos.map { it.id })
        assertEquals(60, vm.now.config?.buildTimeoutMinutes)
        assertFalse(vm.now.loading || vm.now.refreshing)
        assertFalse("skips" in api.reads)

        api.settings = FactorySettings(listOf(line("main").copy(feeder = FactoryFeeder("r1"))))
        api.skips = listOf(FactoryFeedSkip("main", 9, "Old", "edited"))
        vm.refresh()
        assertEquals(9, vm.now.skips.single().number)
    }

    @Test
    fun `one part failing leaves the others up, and the same reason is said once`() = runTest {
        val vm = loaded()
        api.failures["runs"] = IOException("offline")
        api.failures["requests"] = IOException("offline")
        api.failures["config"] = IOException("no rights")
        vm.refresh()

        assertEquals(
            listOf("Couldn't load runs, requests: offline", "Couldn't load the factory's settings: no rights"),
            vm.now.loadErrorLines,
        )
        assertEquals(listOf("1"), vm.now.runs?.map { it.id })
        assertNull(vm.now.actionError)

        api.failures.clear()
        vm.refresh()
        assertEquals(emptyList<String>(), vm.now.loadErrorLines)
    }

    @Test
    fun `a late answer doesn't replace a newer one`() = runTest {
        val vm = loaded()
        val gate = CompletableDeferred<Unit>()
        api.gates["runs"] = gate
        vm.refresh()
        api.runs = listOf(run("2"))
        vm.refresh()
        gate.complete(Unit)

        assertEquals(listOf("2"), vm.now.runs?.map { it.id })
    }

    @Test
    fun `it re-reads runs and requests every ten seconds until the page is left`() = runTest {
        val vm = FactoryViewModel(api, shaping, workspaces, testWrites())
        vm.resume()
        advanceTimeBy(20_001)
        assertEquals(3, api.reads.count { it == "runs" })
        assertEquals(3, api.reads.count { it == "requests" })
        assertEquals(1, api.reads.count { it == "config" })

        vm.pause()
        advanceTimeBy(30_000)
        assertEquals(3, api.reads.count { it == "runs" })
    }

    @Test
    fun `the timer waits for a slow answer rather than starting over`() = runTest {
        val vm = FactoryViewModel(api, shaping, workspaces, testWrites())
        val gate = CompletableDeferred<Unit>()
        api.gates["runs"] = gate
        vm.resume()
        advanceTimeBy(25_000)
        assertEquals(1, api.reads.count { it == "runs" })

        gate.complete(Unit)
        runCurrent()
        assertEquals(2, api.reads.count { it == "runs" })
        vm.pause()
    }

    @Test
    fun `queueing sends the form, clears the ticket and reloads the board`() = runTest {
        val vm = loaded()
        vm.queue()
        assertEquals(emptyList<String>(), api.writes)

        vm.editForm { it.withNumber("12") }
        vm.queue()

        assertEquals(listOf("queue:${NewFactoryRun("main", "r1", number = 12)}"), api.writes)
        assertEquals("", vm.now.form.number)
        assertEquals(2, api.reads.count { it == "runs" })
    }

    @Test
    fun `text typed while a ticket or a shaping run is being sent stays`() = runTest {
        val vm = loaded()
        val queueing = CompletableDeferred<Unit>()
        api.gates["queue"] = queueing
        vm.editForm { it.withNumber("12") }
        vm.queue()
        vm.editForm { it.withNumber("13") }
        queueing.complete(Unit)
        assertEquals(1, api.writes.size)
        assertEquals("13", vm.now.form.number)

        val starting = CompletableDeferred<Unit>()
        shaping.gates["start"] = starting
        vm.editShapingForm { it.copy(title = "Refunds", pitch = "Money back") }
        vm.startShaping()
        vm.editShapingForm { it.copy(pitch = "Money back, fast") }
        starting.complete(Unit)
        assertEquals(1, shaping.writes.size)
        assertEquals("Money back, fast", vm.now.shapingForm.pitch)
    }

    @Test
    fun `a failed queue keeps what was typed and stays up through a refresh`() = runTest {
        val vm = loaded()
        api.failures["queue"] = IOException("no such issue")
        vm.editForm { it.withNumber("12") }
        vm.queue()
        vm.refresh()

        assertEquals("Couldn't queue the ticket: no such issue", vm.now.actionError)
        assertEquals("12", vm.now.form.number)
        assertFalse(vm.now.busy)
        vm.dismissActionError()
        assertNull(vm.now.actionError)
    }

    @Test
    fun `a second action while one runs is ignored`() = runTest {
        val vm = loaded()
        val gate = CompletableDeferred<Unit>()
        api.gates["move"] = gate
        vm.move(api.runs[0], up = true)
        vm.move(api.runs[0], up = true)
        gate.complete(Unit)

        assertEquals(listOf("move:1/true"), api.writes)
    }

    @Test
    fun `saving one setting keeps the other as the server has it now`() = runTest {
        val vm = loaded()
        api.config = FactoryConfig(paused = true, buildTimeoutMinutes = 60)
        vm.editTimeLimit("9x0")
        vm.saveTimeLimit()

        assertEquals(FactoryConfig(paused = true, buildTimeoutMinutes = 90), api.config)
        assertEquals(api.config, vm.now.config)
        assertNull(vm.now.timeLimitDraft)

        vm.togglePaused()
        assertEquals(FactoryConfig(paused = false, buildTimeoutMinutes = 90), vm.now.config)
    }

    @Test
    fun `a time limit out of range goes back to the saved one`() = runTest {
        val vm = loaded()
        vm.editTimeLimit("3")
        vm.saveTimeLimit()

        assertNull(vm.now.timeLimitDraft)
        assertEquals(emptyList<String>(), api.writes)
    }

    @Test
    fun `a config read that overlaps a save doesn't undo it`() = runTest {
        val vm = loaded()
        val gate = CompletableDeferred<Unit>()
        api.gates["config"] = gate
        vm.refresh()
        vm.togglePaused()
        gate.complete(Unit)

        assertEquals(true, vm.now.config?.paused)
    }

    @Test
    fun `an answer to a request that is gone is reported on the page, and reloads it`() = runTest {
        val vm = loaded()
        val shown = ShownRequest(vm.now.requests.single())
        api.requests = emptyList()
        vm.answerer.setText("q1", "Use v2")
        vm.answerer.answer(shown, null)

        assertEquals(REQUEST_GONE, vm.now.actionError)
        assertEquals(emptyList<Any>(), vm.now.requests)
        assertEquals(emptyList<String>(), api.writes)
    }

    @Test
    fun `starting to shape clears the form and opens the run`() = runTest {
        val vm = loaded()
        assertEquals(listOf("s1"), vm.now.shaping.map { it.id })
        vm.startShaping()
        assertEquals(emptyList<String>(), shaping.writes)

        val opened = mutableListOf<String>()
        val page = launch(UnconfinedTestDispatcher(testScheduler)) { vm.startedShaping.collect { opened += it } }
        vm.editShapingForm { it.copy(kind = ShapingKind.Feature, title = "Refunds", pitch = "Money back") }
        vm.startShaping()

        assertEquals(listOf("start:${NewShapingRun("feature", "Refunds", "Money back")}"), shaping.writes)
        assertEquals(listOf("started"), opened)
        assertEquals(ShapingForm(ShapingKind.Feature), vm.now.shapingForm)
        page.cancel()
    }

    @Test
    fun `a shaping run that starts after the page was left isn't opened on the way back`() = runTest {
        val vm = loaded()
        vm.editShapingForm { it.copy(title = "Refunds", pitch = "Money back") }
        vm.startShaping()

        val opened = mutableListOf<String>()
        val page = launch(UnconfinedTestDispatcher(testScheduler)) { vm.startedShaping.collect { opened += it } }
        assertEquals(1, shaping.writes.size)
        assertEquals(emptyList<String>(), opened)
        page.cancel()
    }

    @Test
    fun `a run that ended between the server's two reads is listed once, as ended`() = runTest {
        api.runs = listOf(run("1"), run("2"), run("1", status = "merged"))

        assertEquals(listOf("1" to "merged", "2" to "building"), loaded().now.runs?.map { it.id to it.status })
    }

    @Test
    fun `working through the requests stays on one through a re-read, and ends with the whole list`() = runTest {
        api.requests = listOf(request("a"), request("b"), request("c"))
        val vm = loaded()
        vm.startWalk()
        assertEquals(listOf("a"), vm.now.shownRequests.map { it.id })

        vm.skipRequest()
        api.requests = listOf(request("new"), request("a"), request("b"), request("c"))
        vm.refresh()
        assertEquals(listOf("b"), vm.now.shownRequests.map { it.id })

        api.requests = listOf(request("a"), request("c"))
        vm.refresh()
        assertEquals(listOf("c"), vm.now.shownRequests.map { it.id })

        vm.skipRequest()
        assertNull(vm.now.walk)
        assertEquals(listOf("a", "c"), vm.now.shownRequests.map { it.id })
    }

    @Test
    fun `showing all ends the walk`() = runTest {
        api.requests = listOf(request("a"), request("b"))
        val vm = loaded()
        vm.startWalk()
        vm.endWalk()
        assertEquals(2, vm.now.shownRequests.size)
    }

    @Test
    fun `stage times that can't be read keep the last ones`() = runTest {
        api.timing = FactoryTiming(slow = listOf(SlowStay("f1", stage = "build", since = "2026-12-13T10:00:00Z", longestSeconds = 60.0)))
        val vm = loaded()
        api.failures["timing"] = IOException("offline")
        vm.refresh()
        assertEquals("f1", vm.now.timing.slow.single().runId)
        assertEquals(listOf("Couldn't load stage times: offline"), vm.now.loadErrorLines)
    }
}

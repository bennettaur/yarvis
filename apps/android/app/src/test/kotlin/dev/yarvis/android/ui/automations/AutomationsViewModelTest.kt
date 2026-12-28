package dev.yarvis.android.ui.automations

import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.BuiltInJob
import dev.yarvis.android.api.ChatTask
import dev.yarvis.android.api.HeadsDownRoutines
import dev.yarvis.android.api.JobRunOutcome
import dev.yarvis.android.api.JobSchedule
import dev.yarvis.android.api.ScheduledJobStatus
import dev.yarvis.android.testWrites
import dev.yarvis.android.ui.headsdown.FakeHeadsDownApi
import dev.yarvis.android.ui.headsdown.routine
import dev.yarvis.android.ui.headsdown.stream
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class AutomationsViewModelTest {
    private val api = FakeAutomationsApi()
    private val headsDown = FakeHeadsDownApi()
    private val writes by lazy { testWrites() }

    @Before
    fun setUp() = Dispatchers.setMain(StandardTestDispatcher())

    @After
    fun tearDown() = Dispatchers.resetMain()

    private fun TestScope.loaded(): AutomationsViewModel =
        AutomationsViewModel(api, headsDown, writes, workspaces = { emptyList() }).also {
            it.refresh()
            advanceUntilIdle()
        }

    private val AutomationsViewModel.page get() = state.value
    private val AutomationsViewModel.rows get() = buildAutomations(page)
    private fun AutomationsViewModel.row(title: String) = rows.single { it.title == title }

    @Test
    fun `one list that fails says so beside the rest`() = runTest {
        api.jobsError = IOException("timeout")
        headsDown.routines = HeadsDownRoutines(listOf(routine("triage")), maxRoutinesPerPass = 2)
        val vm = loaded()

        assertEquals(mapOf(AutomationList.Jobs to "timeout"), vm.page.loadErrors)
        assertEquals(listOf("triage"), vm.rows.map { it.title })

        api.jobsError = null
        vm.refresh()
        advanceUntilIdle()
        assertTrue(vm.page.loadErrors.isEmpty())
    }

    @Test
    fun `each kind of row is turned off its own way`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        headsDown.routines = HeadsDownRoutines(listOf(routine("triage")), maxRoutinesPerPass = 2)
        headsDown.streams = listOf(stream("w1").copy(kind = "watch"))
        val vm = loaded()

        listOf("sweep", "triage", "Stream w1").forEach { vm.toggle(vm.row(it)) }
        advanceUntilIdle()

        assertEquals(listOf("enable:sweep:false"), api.calls)
        assertEquals(setOf("routine:triage:false", "stream:w1:paused=true"), headsDown.calls.toSet())
        assertFalse(vm.row("sweep").on)
    }

    @Test
    fun `a row stays busy until the lists show the change`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        val vm = loaded()
        api.actionGate = CompletableDeferred()

        vm.toggle(vm.row("sweep"))
        vm.toggle(vm.row("sweep"))
        runCurrent()
        assertEquals(setOf("job:sweep"), vm.page.busy)

        api.actionGate!!.complete(Unit)
        advanceUntilIdle()
        assertTrue(vm.page.busy.isEmpty())
        assertEquals(listOf("enable:sweep:false"), api.calls)
    }

    @Test
    fun `a list read before a change doesn't undo it`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        val vm = loaded()
        api.jobsGate = CompletableDeferred()
        vm.refresh()
        runCurrent()

        vm.toggle(vm.row("sweep"))
        runCurrent()
        assertEquals(setOf("job:sweep"), vm.page.busy)

        api.jobsGate!!.complete(Unit)
        advanceUntilIdle()
        assertFalse(vm.row("sweep").on)
        assertTrue(vm.page.busy.isEmpty())
        assertEquals(3, api.jobLoads)
    }

    @Test
    fun `a job closed while it saves opens again only with what was saved, even if the list can't be read`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        val vm = loaded()
        val sweep = vm.row("sweep")
        vm.open(sweep)
        val pane = vm.page.pane as Pane.Job
        vm.edit(pane.copy(draft = pane.draft.copy(prompt = "Look again")))
        api.actionGate = CompletableDeferred()
        vm.save()
        runCurrent()
        vm.close()
        vm.open(sweep)
        vm.toggle(sweep)
        assertNull(vm.page.pane)

        api.jobsError = IOException("offline")
        api.actionGate!!.complete(Unit)
        advanceUntilIdle()
        assertEquals(listOf("update:sweep:${sweep.title}"), api.calls)
        vm.open(vm.row("sweep"))
        assertEquals("Look again", (vm.page.pane as Pane.Job).draft.prompt)
    }

    @Test
    fun `a job opens only once its switch has settled, so saving it keeps the switch`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        val vm = loaded()
        api.actionGate = CompletableDeferred()
        vm.toggle(vm.row("sweep"))
        runCurrent()
        vm.open(vm.row("sweep"))
        assertNull(vm.page.pane)

        api.actionGate!!.complete(Unit)
        advanceUntilIdle()
        vm.open(vm.row("sweep"))
        assertFalse((vm.page.pane as Pane.Job).draft.enabled)
    }

    @Test
    fun `a switched job shows its new state even when the list fails to load`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        val vm = loaded()
        api.jobsError = IOException("timeout")
        vm.toggle(vm.row("sweep"))
        advanceUntilIdle()

        assertFalse(vm.row("sweep").on)
        assertEquals("timeout", vm.page.loadErrors[AutomationList.Jobs])
    }

    @Test
    fun `a poll of the running jobs that began before a change doesn't undo it`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep"), running = true))
        val vm = AutomationsViewModel(api, headsDown, writes, workspaces = { emptyList() })
        val following = launch { vm.follow() }
        runCurrent()
        val slow = CompletableDeferred<Unit>()
        api.jobsGate = slow
        advanceTimeBy(5_001)
        api.jobsGate = null

        vm.toggle(vm.row("sweep"))
        runCurrent()
        assertEquals(setOf("job:sweep"), vm.page.busy)
        slow.complete(Unit)
        runCurrent()
        assertFalse(vm.row("sweep").on)
        assertTrue(vm.page.busy.isEmpty())
        following.cancel()
    }

    @Test
    fun `deleting a job closes it`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        val vm = loaded()
        vm.open(vm.row("sweep"))
        vm.askToCancel(vm.row("sweep"))
        vm.confirmCancel()
        advanceUntilIdle()

        assertEquals(listOf("delete:sweep"), api.calls)
        assertNull(vm.page.pane)
        assertTrue(vm.rows.isEmpty())
    }

    @Test
    fun `saving an open job updates it and leaves nothing to save`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        val vm = loaded()
        vm.open(vm.row("sweep"))
        advanceUntilIdle()
        val pane = vm.page.pane as Pane.Job
        vm.edit(pane.copy(draft = pane.draft.copy(name = "sweep up")))
        assertTrue(vm.page.pane!!.edited)
        vm.save()
        advanceUntilIdle()

        assertEquals(listOf("update:sweep:sweep up"), api.calls)
        assertFalse(vm.page.pane!!.edited)
        assertEquals("sweep up", vm.rows.single().title)
    }

    @Test
    fun `a saved routine closes its form`() = runTest {
        val vm = loaded()
        vm.openNew()
        vm.edit(Pane.New(NewKind.Routine, routine = RoutineForm("check", "Checks", body = "Look")))
        vm.save()
        advanceUntilIdle()

        assertEquals(1, headsDown.calls.size)
        assertNull(vm.page.pane)
        assertNull(vm.page.error)
    }

    @Test
    fun `a change finishes after the page is left, and none is sent after signing out`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        val vm = loaded()
        val sweep = vm.row("sweep")
        vm.toggle(sweep)
        vm.viewModelScope.cancel()
        advanceUntilIdle()
        assertEquals(listOf("enable:sweep:false"), api.calls)

        val next = loaded()
        writes.cancel()
        next.toggle(next.row("sweep"))
        next.runNow("sweep")
        next.openNew()
        next.edit(Pane.New(NewKind.Watch, watch = WatchForm("Release", "it is out")))
        next.save()
        advanceUntilIdle()
        assertEquals(listOf("enable:sweep:false"), api.calls)
    }

    @Test
    fun `cancelling asks first, and a refusal is shown over a fresh list`() = runTest {
        api.tasks = listOf(ChatTask("t1", "Check CI", "", "2026-12-07T10:00:00Z", ""))
        val vm = loaded()
        vm.askToCancel(vm.row("Check CI"))
        vm.keepRow()
        vm.confirmCancel()
        advanceUntilIdle()
        assertTrue(api.calls.isEmpty())

        api.actionError = IOException("A pass is already working on this")
        api.tasks = emptyList()
        vm.askToCancel(vm.row("Check CI"))
        vm.confirmCancel()
        advanceUntilIdle()
        assertEquals("A pass is already working on this", vm.page.error)
        assertTrue(vm.rows.isEmpty())
    }

    @Test
    fun `dropping the open watch closes it`() = runTest {
        headsDown.streams = listOf(stream("w1").copy(kind = "watch"))
        val vm = loaded()
        vm.open(vm.rows.single())
        vm.askToCancel(vm.rows.single())
        vm.confirmCancel()
        advanceUntilIdle()

        assertEquals(listOf("stream:w1:dropped"), headsDown.calls)
        assertNull(vm.page.pane)
    }

    @Test
    fun `marking the open watch done closes it`() = runTest {
        headsDown.streams = listOf(stream("w1").copy(kind = "watch"))
        val vm = loaded()
        vm.open(vm.rows.single())
        vm.finishWatch(headsDown.streams.single())
        advanceUntilIdle()

        assertEquals(listOf("stream:w1:done"), headsDown.calls)
        assertNull(vm.page.pane)
    }

    @Test
    fun `a new job opens with its history once saved`() = runTest {
        val vm = loaded()
        vm.openNew()
        vm.save()
        advanceUntilIdle()
        assertTrue(api.calls.isEmpty())

        vm.edit(Pane.New(job = EMPTY_JOB.copy(name = "sweep", prompt = "Look")))
        vm.save()
        advanceUntilIdle()

        assertEquals(listOf("create:sweep"), api.calls)
        val pane = vm.page.pane as Pane.Job
        assertEquals("new", pane.id)
        assertFalse(pane.edited)
        assertEquals(emptyList<Any>(), pane.runs)
        assertTrue(vm.page.canRun("new"))
    }

    @Test
    fun `a refused form keeps what was typed, and a closed one reports with the list`() = runTest {
        val vm = loaded()
        val typed = Pane.New(NewKind.Watch, watch = WatchForm(" Release ", " it is out "))
        vm.openNew()
        vm.edit(typed)
        api.actionError = IOException("no")
        vm.save()
        advanceUntilIdle()
        assertEquals(typed, vm.page.pane)
        assertEquals("no", vm.page.paneError)
        assertEquals(listOf("watch:Release:it is out"), api.calls)

        api.actionGate = CompletableDeferred()
        vm.save()
        runCurrent()
        vm.close()
        vm.openNew()
        api.actionGate!!.complete(Unit)
        advanceUntilIdle()
        assertEquals(Pane.New(), vm.page.pane)
        assertNull(vm.page.paneError)
        assertEquals("no", vm.page.error)
    }

    @Test
    fun `leaving a form asks only when something was typed`() = runTest {
        val vm = loaded()
        vm.openNew()
        vm.edit(Pane.New(NewKind.Routine))
        vm.requestClose()
        assertNull(vm.page.pane)

        vm.openNew()
        vm.edit(Pane.New(NewKind.Job, routine = RoutineForm(name = "check")))
        vm.requestClose()
        assertTrue(vm.page.confirmingDiscard)
        vm.keepEditing()
        assertTrue(vm.page.pane!!.edited)
        vm.close()
        assertNull(vm.page.pane)
    }

    @Test
    fun `run now reports the outcome and reads the history again`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep")))
        val vm = loaded()
        vm.open(vm.row("sweep"))
        advanceUntilIdle()
        api.actionGate = CompletableDeferred()

        vm.runNow("sweep")
        vm.runNow("sweep")
        runCurrent()
        assertFalse(vm.page.canRun("sweep"))
        assertEquals("Running…", (vm.page.pane as Pane.Job).notice)
        assertEquals("running", vm.row("sweep").result!!.text)

        api.runs = listOf(jobRun("r1"))
        api.jobs = api.jobs.map { it.copy(lastRun = jobRun("r1")) }
        api.actionGate!!.complete(Unit)
        advanceUntilIdle()

        val pane = vm.page.pane as Pane.Job
        assertEquals(listOf("run:sweep"), api.calls)
        assertEquals("Finished.", pane.notice)
        assertEquals(listOf("r1"), pane.runs!!.map { it.id })
        assertTrue(vm.page.canRun("sweep"))
    }

    @Test
    fun `a built-in job's outcome names the job`() = runTest {
        val sync = BuiltInJob("sync", schedule = JobSchedule("daily", hour = 2))
        api.builtIn = listOf(sync)
        api.outcome = JobRunOutcome("skipped", "nothing new")
        val vm = loaded()
        vm.runBuiltIn(sync)
        advanceUntilIdle()
        assertEquals("sync: skipped, nothing new", vm.page.builtInOutcome)
    }

    @Test
    fun `the page reads its lists more often while a job runs`() = runTest {
        api.jobs = listOf(ScheduledJobStatus(job("sweep"), running = true))
        val vm = AutomationsViewModel(api, headsDown, writes, workspaces = { emptyList() })
        val following = launch { vm.follow() }
        runCurrent()
        assertEquals(1, api.jobLoads)
        api.jobs = api.jobs.map { it.copy(running = false) }
        advanceTimeBy(5_001)
        assertEquals(2, api.jobLoads)
        assertEquals(1, api.builtInLoads)
        advanceTimeBy(5_001)
        assertEquals(2, api.jobLoads)
        advanceTimeBy(20_000)
        assertEquals(3, api.jobLoads)
        assertEquals(2, api.builtInLoads)
        following.cancel()
    }
}

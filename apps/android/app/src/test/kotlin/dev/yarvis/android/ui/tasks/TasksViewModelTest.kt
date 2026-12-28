package dev.yarvis.android.ui.tasks

import androidx.lifecycle.viewModelScope
import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.NewTask
import dev.yarvis.android.api.TaskOwner
import dev.yarvis.android.api.TaskScope
import dev.yarvis.android.testWrites
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.cancel
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class TasksViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val mine = task("m")
    private val yarvis = task("y", owner = TaskOwner.Yarvis, reporter = "yarvis")
    private val api = FakeTasksApi().apply {
        open = mapOf(TaskOwner.User to listOf(mine), TaskOwner.Yarvis to listOf(yarvis))
        done = mapOf(
            TaskOwner.User to listOf(task("d1", status = "done", completedAt = "2026-11-25T10:00:00.000Z")),
            TaskOwner.Yarvis to listOf(task("d2", status = "done", completedAt = "2026-11-26T10:00:00.000Z")),
        )
    }

    private val writes = testWrites()

    private fun viewModel() = TasksViewModel(api, writes, today = { "2026-11-27" })

    @Test
    fun `it starts on the user's own tasks and asks for no one else's`() = runTest {
        val vm = viewModel()
        assertTrue(vm.state.value.loading)

        vm.refresh()
        advanceUntilIdle()

        assertEquals(listOf("open:User", "done:User:30"), api.calls)
        assertEquals(listOf("m"), vm.state.value.open?.map { it.id })
        assertFalse(vm.state.value.loading || vm.state.value.refreshing)
    }

    @Test
    fun `All loads both owners, the newest finished first`() = runTest {
        val vm = viewModel()
        vm.setFilter(OwnerFilter.All)
        advanceUntilIdle()

        assertEquals(listOf("m", "y"), vm.state.value.open?.map { it.id })
        assertEquals(listOf("d2", "d1"), vm.state.value.done.map { it.id })
    }

    @Test
    fun `a filter change drops the answer still on its way`() = runTest {
        val gate = CompletableDeferred<Unit>()
        api.openGates[TaskOwner.User] = gate
        val vm = viewModel()
        vm.refresh()
        vm.setFilter(OwnerFilter.Yarvis)
        advanceUntilIdle()
        gate.complete(Unit)
        advanceUntilIdle()

        assertEquals(listOf("y"), vm.state.value.open?.map { it.id })
    }

    @Test
    fun `a failed refresh keeps the list and says why`() = runTest {
        val vm = viewModel()
        vm.refresh()
        advanceUntilIdle()
        api.loadFailure = IOException("offline")

        vm.refresh()
        advanceUntilIdle()

        assertEquals("Couldn't load tasks: offline", vm.state.value.loadError)
        assertEquals(listOf("m"), vm.state.value.open?.map { it.id })
        assertFalse(vm.state.value.refreshing)
    }

    @Test
    fun `a failed first load shows the error instead of loading, and the next one clears it`() = runTest {
        api.loadFailure = IOException("offline")
        val vm = viewModel()
        vm.refresh()
        advanceUntilIdle()
        assertEquals("Couldn't load tasks: offline", vm.state.value.loadError)
        assertFalse(vm.state.value.loading)

        api.loadFailure = null
        vm.refresh()
        advanceUntilIdle()
        assertNull(vm.state.value.loadError)
        assertEquals(listOf("m"), vm.state.value.open?.map { it.id })
    }

    @Test
    fun `a second tap on a task does nothing while its change runs`() = runTest {
        val change = CompletableDeferred<Unit>()
        api.changeGate = change
        val vm = viewModel()
        vm.toggleDone(mine)
        vm.toggleDone(mine)
        vm.askToDelete(mine)
        assertEquals(setOf("m"), vm.state.value.changing)

        change.complete(Unit)
        advanceUntilIdle()

        assertEquals(listOf("complete:m"), api.calls.filter { it.endsWith(":m") })
        assertTrue(vm.state.value.changing.isEmpty())
    }

    @Test
    fun `a changed task leaves the list even when the reload fails`() = runTest {
        val vm = viewModel()
        vm.refresh()
        advanceUntilIdle()
        api.loadFailure = IOException("offline")

        vm.toggleDone(mine)
        vm.toggleDone(vm.state.value.done.single())
        advanceUntilIdle()

        assertEquals(emptyList<String>(), vm.state.value.open?.map { it.id })
        assertTrue(vm.state.value.done.isEmpty())
        assertEquals("Couldn't load tasks: offline", vm.state.value.loadError)
    }

    @Test
    fun `a task whose change failed can be tapped again`() = runTest {
        api.actionFailure = IOException("offline")
        val vm = viewModel()
        vm.toggleDone(mine)
        advanceUntilIdle()
        assertTrue(vm.state.value.changing.isEmpty())

        api.actionFailure = null
        vm.toggleDone(mine)
        advanceUntilIdle()
        assertEquals(2, api.calls.count { it == "complete:m" })
        assertNull(vm.state.value.actionError)
    }

    @Test
    fun `adding sends today's date for Today and none for This week, then clears the field`() = runTest {
        val vm = viewModel()
        vm.setNewTitle("  Write tests ")
        vm.add()
        advanceUntilIdle()
        assertEquals("", vm.state.value.newTitle)

        vm.setNewTitle("Plan")
        vm.setNewScope(TaskScope.Weekly)
        vm.add()
        advanceUntilIdle()

        assertEquals(
            listOf("create:${NewTask("Write tests", TaskScope.Daily, "2026-11-27")}", "create:${NewTask("Plan", TaskScope.Weekly, null)}"),
            api.calls.filter { it.startsWith("create") },
        )
        assertTrue(api.calls.last().startsWith("done:"))
    }

    @Test
    fun `a blank title or a second tap adds nothing`() = runTest {
        val vm = viewModel()
        vm.setNewTitle("   ")
        vm.add()

        api.createGate = CompletableDeferred()
        vm.setNewTitle("Once")
        vm.add()
        vm.add()
        vm.setNewTitle("Next")
        api.createGate?.complete(Unit)
        advanceUntilIdle()

        assertEquals(1, api.calls.count { it.startsWith("create") })
        assertEquals("Next", vm.state.value.newTitle)
        assertFalse(vm.state.value.adding)
    }

    @Test
    fun `a failed add keeps the title`() = runTest {
        api.actionFailure = IOException("offline")
        val vm = viewModel()
        vm.setNewTitle("Ship it")
        vm.add()
        advanceUntilIdle()

        assertEquals("Couldn't add the task: offline", vm.state.value.actionError)
        assertEquals("Ship it", vm.state.value.newTitle)
        assertFalse(vm.state.value.adding)
    }

    @Test
    fun `the check completes an open task and reopens a done one, reloading after each`() = runTest {
        val vm = viewModel()
        vm.toggleDone(mine)
        advanceUntilIdle()
        vm.toggleDone(task("d1", status = "done"))
        advanceUntilIdle()

        assertEquals(listOf("complete:m", "open:User", "done:User:30", "reopen:d1", "open:User", "done:User:30"), api.calls)
    }

    @Test
    fun `a reload that lands after a failed action keeps the action's error`() = runTest {
        val gate = CompletableDeferred<Unit>()
        api.openGates[TaskOwner.User] = gate
        val vm = viewModel()
        vm.toggleDone(mine)
        api.actionFailure = IOException("offline")
        vm.toggleDone(task("b"))
        assertTrue(vm.state.value.refreshing)

        gate.complete(Unit)
        advanceUntilIdle()

        assertEquals(listOf("m"), vm.state.value.open?.map { it.id })
        assertEquals("Couldn't complete the task: offline", vm.state.value.actionError)
        assertNull(vm.state.value.loadError)

        vm.dismissActionError()
        assertNull(vm.state.value.actionError)
    }

    @Test
    fun `the user's task is deleted at once, Yarvis's only after a confirm`() = runTest {
        val vm = viewModel()
        vm.askToDelete(mine)
        advanceUntilIdle()
        assertTrue("delete:m" in api.calls)

        vm.askToDelete(yarvis)
        advanceUntilIdle()
        assertEquals(yarvis, vm.state.value.pendingDelete)
        vm.cancelDelete()
        assertFalse("delete:y" in api.calls)

        vm.askToDelete(yarvis)
        vm.confirmDelete()
        advanceUntilIdle()
        assertTrue("delete:y" in api.calls)
        assertNull(vm.state.value.pendingDelete)
    }

    @Test
    fun `a change and an add finish after the page is left`() = runTest {
        val change = CompletableDeferred<Unit>()
        api.changeGate = change
        api.createGate = change
        val vm = viewModel()
        vm.toggleDone(mine)
        vm.setNewTitle("Plan")
        vm.add()

        vm.viewModelScope.cancel()
        change.complete(Unit)
        advanceUntilIdle()

        assertEquals(listOf("complete:m", "create:${NewTask("Plan", TaskScope.Daily, "2026-11-27")}"), api.calls)
    }

    @Test
    fun `a change still waiting when the user signs out is never sent`() = runTest {
        val change = CompletableDeferred<Unit>()
        api.changeGate = change
        val vm = viewModel()
        vm.toggleDone(mine)

        writes.cancel()
        change.complete(Unit)
        advanceUntilIdle()

        assertEquals(emptyList<String>(), api.calls)
    }

    @Test
    fun `a changed task leaves the list while the reload is still running`() = runTest {
        val vm = viewModel()
        vm.refresh()
        advanceUntilIdle()
        val reload = CompletableDeferred<Unit>()
        api.openGates[TaskOwner.User] = reload

        vm.toggleDone(mine)
        advanceUntilIdle()

        assertTrue(vm.state.value.refreshing)
        assertEquals(emptyList<String>(), vm.state.value.open?.map { it.id })
        reload.complete(Unit)
    }
}

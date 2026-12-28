package dev.yarvis.android.ui.workspaces

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.AgentConfig
import dev.yarvis.android.api.AgentHarness
import dev.yarvis.android.api.NewWorkspace
import dev.yarvis.android.api.WorkspaceTask
import dev.yarvis.android.testWrites
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class NewWorkspaceViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeWorkspacesApi().apply {
        repos = listOf(repo("r1", "api"), repo("r2", "web"))
        branches = mapOf("r1" to listOf("main", "feature/x"))
        tasks = listOf(WorkspaceTask("t1", "Ship it"))
    }

    @Test
    fun `it loads the repos and open tasks`() = runTest {
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()

        assertEquals(listOf("api", "web"), vm.state.value.repos.map { it.name })
        assertEquals(listOf("t1"), vm.state.value.tasks.map { it.id })
        assertFalse(vm.state.value.reposLoading)
    }

    @Test
    fun `a blank name is refused before anything is sent`() = runTest {
        val vm = NewWorkspaceViewModel(api, testWrites())
        vm.setName("   ")
        vm.create()

        assertEquals("Pick a name.", vm.state.value.error)
        assertFalse(api.calls.any { it.startsWith("create") })
    }

    @Test
    fun `ticking a repo loads its branches once, and a failure can be retried`() = runTest {
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()

        vm.toggle("r1")
        vm.toggle("r2")
        advanceUntilIdle()
        assertEquals(Branches.Loaded(listOf("main", "feature/x")), vm.state.value.branches["r1"])
        assertTrue(vm.state.value.branches["r2"] is Branches.Failed)

        vm.toggle("r1")
        vm.toggle("r1")
        advanceUntilIdle()
        assertEquals(1, api.calls.count { it == "branches:r1" })

        vm.toggle("r2")
        vm.toggle("r2")
        advanceUntilIdle()
        assertEquals(2, api.calls.count { it == "branches:r2" })
    }

    @Test
    fun `submit sends the trimmed name, ticked repos in list order, their picked branches and the task`() = runTest {
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()
        vm.setName("  rename the API ")
        vm.toggle("r2")
        vm.toggle("r1")
        advanceUntilIdle()
        vm.chooseBranch("r1", "feature/x")
        vm.chooseBranch("r2", "main")
        // A branch picked for a repo later unticked is left out.
        vm.toggle("r2")
        vm.setTask("t1")

        vm.create()
        advanceUntilIdle()

        val sent = NewWorkspace(name = "rename the API", repoIds = listOf("r1"), existingBranches = mapOf("r1" to "feature/x"), taskId = "t1")
        assertEquals("create:$sent", api.calls.single { it.startsWith("create") })
        assertEquals("new-1", vm.state.value.created?.id)
        assertNull(vm.state.value.error)
    }

    @Test
    fun `a typed branch is sent trimmed, even for a repo whose list failed to load`() = runTest {
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()
        vm.setName("x")
        vm.toggle("r2")
        advanceUntilIdle()
        assertTrue(vm.state.value.branches["r2"] is Branches.Failed)
        vm.toggle("r1")
        vm.chooseBranch("r1", " fix/typed ")
        vm.chooseBranch("r2", "pasted")

        vm.create()
        advanceUntilIdle()

        val sent = NewWorkspace(name = "x", repoIds = listOf("r1", "r2"), existingBranches = mapOf("r1" to "fix/typed", "r2" to "pasted"))
        assertEquals("create:$sent", api.calls.single { it.startsWith("create") })
    }

    @Test
    fun `a branch typed while the list loads is kept and sent`() = runTest {
        val gate = CompletableDeferred<Unit>()
        api.branchesGate = gate
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()
        vm.setName("x")
        vm.toggle("r1")
        assertEquals(Branches.Loading, vm.state.value.branches["r1"])
        vm.chooseBranch("r1", "fix/typed")

        gate.complete(Unit)
        advanceUntilIdle()
        assertTrue(vm.state.value.branches["r1"] is Branches.Loaded)
        vm.create()
        advanceUntilIdle()

        val sent = NewWorkspace(name = "x", repoIds = listOf("r1"), existingBranches = mapOf("r1" to "fix/typed"))
        assertEquals("create:$sent", api.calls.single { it.startsWith("create") })
    }

    @Test
    fun `a blank branch field asks for a new branch`() = runTest {
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()
        vm.setName("x")
        vm.toggle("r1")
        vm.chooseBranch("r1", "  ")

        vm.create()
        advanceUntilIdle()

        assertEquals("create:${NewWorkspace(name = "x", repoIds = listOf("r1"))}", api.calls.single { it.startsWith("create") })
    }

    @Test
    fun `a scratch workspace sends no repos and no branches`() = runTest {
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()
        vm.setName("explore")

        vm.create()
        advanceUntilIdle()

        assertEquals("create:${NewWorkspace(name = "explore", repoIds = emptyList())}", api.calls.single { it.startsWith("create") })
    }

    @Test
    fun `the create request carries the harness the picker settled on`() = runTest {
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()
        vm.setName("explore")
        vm.pickHarness("pi")

        vm.create()
        advanceUntilIdle()

        val sent = NewWorkspace(name = "explore", repoIds = emptyList(), harness = "pi")
        assertEquals("create:$sent", api.calls.single { it.startsWith("create") })
    }

    @Test
    fun `a form opened from a task starts with its name and link, and sends startWork only when asked`() = runTest {
        for (startWork in listOf(false, true)) {
            api.calls.clear()
            val vm = NewWorkspaceViewModel(api, testWrites(), name = "Ship it", task = WorkspaceTask("t1", "Ship it"), startWork = startWork)
            advanceUntilIdle()
            assertEquals("Ship it", vm.state.value.name)
            assertEquals("t1", vm.state.value.taskId)
            assertEquals(listOf("t1"), vm.state.value.tasks.map { it.id })

            vm.create()
            advanceUntilIdle()

            val sent = NewWorkspace("Ship it", repoIds = emptyList(), taskId = "t1", startWork = if (startWork) true else null)
            assertEquals("create:$sent", api.calls.single { it.startsWith("create") })
        }
    }

    @Test
    fun `the task a form opened from can be seen and unlinked when the task list doesn't have it`() = runTest {
        val task = WorkspaceTask("t9", "Fix login")
        api.tasksFailure = IOException("offline")
        val failed = NewWorkspaceViewModel(api, testWrites(), name = "Task t9", task = task)
        advanceUntilIdle()
        assertEquals(listOf(task), failed.state.value.tasks)

        failed.setTask(null)
        failed.create()
        advanceUntilIdle()
        assertEquals("create:${NewWorkspace("Task t9", repoIds = emptyList())}", api.calls.single { it.startsWith("create") })

        api.tasksFailure = null
        val loaded = NewWorkspaceViewModel(api, testWrites(), name = "Task t9", task = task)
        advanceUntilIdle()
        assertEquals(listOf("t9", "t1"), loaded.state.value.tasks.map { it.id })
    }

    @Test
    fun `it loads the configured harnesses for the picker`() = runTest {
        api.config = AgentConfig(
            harnesses = listOf(AgentHarness("claude", "Claude"), AgentHarness("pi", "Pi")),
        )
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()

        assertEquals(2, vm.state.value.agentConfig.harnesses.size)
        // Nothing is picked until the user chooses: the default runs.
        assertNull(vm.state.value.pickedHarness)
    }

    @Test
    fun `a config that cannot be read leaves the picker off`() = runTest {
        api.configFailure = IllegalStateException("boom")
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()

        // The empty config has no harnesses, which hides the picker.
        assertEquals(AgentConfig(), vm.state.value.agentConfig)
        assertNull(vm.state.value.pickedHarness)
    }

    @Test
    fun `a failed create shows why and can be sent again`() = runTest {
        api.createFailure = IOException("name taken")
        val vm = NewWorkspaceViewModel(api, testWrites())
        advanceUntilIdle()
        vm.setName("x")

        vm.create()
        advanceUntilIdle()
        assertEquals("name taken", vm.state.value.error)
        assertFalse(vm.state.value.busy)

        api.createFailure = null
        vm.create()
        advanceUntilIdle()
        assertEquals("new-1", vm.state.value.created?.id)
    }
}

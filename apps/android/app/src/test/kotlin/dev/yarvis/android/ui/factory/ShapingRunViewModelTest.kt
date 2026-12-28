package dev.yarvis.android.ui.factory

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.ShapingDetail
import dev.yarvis.android.api.ShapingDoc
import dev.yarvis.android.testWrites
import dev.yarvis.android.ui.terminal.FakePtyApi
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
class ShapingRunViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeShapingApi().apply { detail = ShapingDetail(shapingRun(), ShapingDoc("# One", "h1")) }
    private val pty = FakePtyApi()

    private fun loaded() = ShapingRunViewModel(api, pty, "s1", testWrites()).also { it.refresh() }

    private val ShapingRunViewModel.now get() = state.value

    @Test
    fun `it follows the run and its session until the run is done`() = runTest {
        val vm = ShapingRunViewModel(api, pty, "s1", testWrites())
        vm.resume()
        assertEquals("# One", vm.now.detail?.doc?.content)
        assertTrue(vm.now.sessionLive)
        assertEquals(listOf("ws-claude:w1"), pty.existsAsked)

        api.detail = ShapingDetail(shapingRun(status = "done", workspaceStatus = "archived"), ShapingDoc("# Two"))
        advanceTimeBy(4_001)
        assertEquals("# Two", vm.now.detail?.doc?.content)
        assertFalse(vm.now.sessionLive)
        advanceTimeBy(20_000)
        assertEquals(2, api.reads.size)
    }

    @Test
    fun `a failed session check keeps what was shown`() = runTest {
        val vm = loaded()
        pty.existsError = IOException("offline")
        vm.refresh()

        assertTrue(vm.now.sessionLive)
        assertNull(vm.now.loadError)
    }

    @Test
    fun `a save names the version the edit started from`() = runTest {
        val vm = loaded()
        vm.startEdit()
        vm.editDoc("# Mine")
        vm.saveEdit()

        assertEquals(listOf("save:# Mine/h1"), api.writes)
        assertNull(vm.now.edit)
        assertEquals(ShapingDoc("# Mine", "saved"), vm.now.detail?.doc)
    }

    @Test
    fun `an edit the session has overtaken can't be saved, and stays up to copy`() = runTest {
        val vm = loaded()
        vm.startEdit()
        vm.editDoc("# Mine")
        api.detail = ShapingDetail(shapingRun(), ShapingDoc("# Newer", "h2"))
        vm.refresh()

        assertTrue(vm.now.changedSince)
        vm.saveEdit()
        assertEquals(emptyList<String>(), api.writes)
        assertEquals("# Mine", vm.now.edit?.text)
        vm.cancelEdit()
        assertFalse(vm.now.changedSince)
    }

    @Test
    fun `a refused save keeps the edit`() = runTest {
        val vm = loaded()
        api.failures["save"] = IOException("changed")
        vm.startEdit()
        vm.editDoc("# Mine")
        vm.saveEdit()

        assertEquals("Couldn't save the requirements: changed", vm.now.actionError)
        assertEquals(DocEdit("# Mine", "h1"), vm.now.edit)
    }

    @Test
    fun `a load from before a save doesn't bring the old doc back`() = runTest {
        val vm = loaded()
        vm.startEdit()
        vm.editDoc("# Mine")
        val gate = CompletableDeferred<Unit>()
        api.gates["run"] = gate
        vm.refresh()
        vm.saveEdit()
        gate.complete(Unit)

        assertEquals("# Mine", vm.now.detail?.doc?.content)
    }

    @Test
    fun `finishing asks first`() = runTest {
        val vm = loaded()
        vm.askToFinish()
        assertEquals(emptyList<String>(), api.writes)
        vm.cancelFinish()
        assertFalse(vm.now.confirmingFinish)

        vm.askToFinish()
        vm.confirmFinish()
        assertEquals(listOf("finish:s1"), api.writes)
        assertFalse(vm.now.confirmingFinish || vm.now.busy)
    }
}

package dev.yarvis.android.ui.artifacts

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.testWrites
import java.io.IOException
import java.time.ZoneOffset
import java.util.Locale
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class ArtifactsViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeArtifactsApi().apply { list = listOf(summary("a"), summary("b"), summary("c")) }
    private val vm = ArtifactsViewModel(api, testWrites())
    private val state get() = vm.state.value
    private val shown get() = state.artifacts?.map { it.id }

    @Test
    fun `a newer refresh drops the older answer`() = runTest {
        val gate = CompletableDeferred<Unit>()
        api.loadGate = gate
        vm.refresh()
        assertTrue(state.loading)
        api.list = listOf(summary("new"))
        assertTrue(state.refreshing)
        vm.refresh()
        gate.complete(Unit)

        assertEquals(listOf("new"), shown)
        assertFalse(state.refreshing)
    }

    @Test
    fun `a failed refresh keeps the list, and the next good one clears the error`() = runTest {
        vm.refresh()
        api.loadFailure = IOException("offline")
        vm.refresh()
        assertEquals("Couldn't load artifacts: offline", state.loadError)
        assertEquals(listOf("a", "b", "c"), shown)
        assertFalse(state.refreshing)

        api.loadFailure = null
        vm.refresh()
        assertNull(state.loadError)
    }

    @Test
    fun `a first load that fails shows its error, not a loading screen`() = runTest {
        api.loadFailure = IOException("offline")
        vm.refresh()

        assertFalse(state.loading)
        assertEquals("Couldn't load artifacts: offline", state.loadError)
    }

    @Test
    fun `a deleted artifact leaves the list even when the reload after it fails`() = runTest {
        vm.refresh()
        api.loadFailure = IOException("offline")
        vm.askToDelete(summary("a"))
        vm.confirmDelete()

        assertEquals(listOf("b", "c"), shown)
    }

    @Test
    fun `select all ticks everything, and again clears it`() = runTest {
        vm.refresh()
        vm.toggle("a")
        assertEquals(listOf("a"), state.selected)
        assertFalse(state.allSelected)
        vm.toggleAll()
        assertTrue(state.allSelected)
        vm.toggleAll()
        assertEquals(emptyList<String>(), state.selected)
    }

    @Test
    fun `a tick on an artifact no longer listed doesn't count`() = runTest {
        vm.refresh()
        vm.toggleAll()
        api.list = listOf(summary("b"))
        vm.refresh()

        assertEquals(listOf("b"), state.selected)
    }

    @Test
    fun `deleting several asks first and deletes exactly what it asked about`() = runTest {
        vm.refresh()
        vm.toggle("a")
        vm.toggle("b")
        vm.askToDeleteSelected()
        assertFalse(api.calls.any { it.startsWith("delete") })
        api.list = listOf(summary("b"), summary("c"))
        vm.refresh()
        vm.confirmDelete()

        assertTrue("deleteAll:[a, b]" in api.calls)
        assertNull(state.pendingDelete)
    }

    @Test
    fun `deleting one from its row uses its own route, and cancelling deletes nothing`() = runTest {
        vm.refresh()
        vm.askToDelete(summary("a"))
        vm.cancelDelete()
        vm.confirmDelete()
        assertFalse(api.calls.any { it.startsWith("delete") })

        vm.askToDelete(summary("a"))
        vm.confirmDelete()
        assertTrue("delete:a" in api.calls)
    }

    @Test
    fun `a load that began before a delete can't bring the artifact back`() = runTest {
        vm.refresh()
        val load = CompletableDeferred<Unit>()
        api.loadGate = load
        vm.refresh()
        vm.askToDelete(summary("a"))
        api.list = listOf(summary("b"), summary("c"))
        vm.confirmDelete()
        load.complete(Unit)

        assertEquals(listOf("b", "c"), shown)
    }

    @Test
    fun `a failed delete keeps the list and its error through a refresh`() = runTest {
        vm.refresh()
        api.deleteFailure = IOException("offline")
        vm.askToDelete(summary("a"))
        vm.confirmDelete()
        vm.refresh()

        assertEquals("Couldn't delete the artifact: offline", state.actionError)
        assertNull(state.loadError)
        assertEquals(listOf("a", "b", "c"), shown)
        assertFalse(state.deleting)
        vm.dismissActionError()
        assertNull(state.actionError)
    }

    @Test
    fun `a failed bulk delete keeps the selection for another try`() = runTest {
        vm.refresh()
        vm.toggle("a")
        vm.toggle("b")
        api.deleteFailure = IOException("offline")
        vm.askToDeleteSelected()
        assertEquals(ArtifactDeletion.Several(listOf("a", "b")), state.pendingDelete)
        vm.confirmDelete()

        assertEquals("Couldn't delete the artifacts: offline", state.actionError)
        assertEquals(listOf("a", "b"), state.selected)
        assertEquals(listOf("a", "b", "c"), shown)

        api.deleteFailure = null
        vm.askToDeleteSelected()
        vm.confirmDelete()
        assertNull(state.actionError)
    }

    @Test
    fun `ticks and a second delete wait while one runs`() = runTest {
        vm.refresh()
        val gate = CompletableDeferred<Unit>()
        api.deleteGate = gate
        vm.askToDelete(summary("a"))
        vm.confirmDelete()
        vm.toggle("b")
        vm.toggleAll()
        vm.askToDelete(summary("b"))

        assertTrue(state.deleting)
        assertEquals(emptyList<String>(), state.selected)
        assertNull(state.pendingDelete)
        gate.complete(Unit)
        assertFalse(state.deleting)
    }

    @Test
    fun `writers and times read as on the web`() {
        assertEquals(listOf("Chat", "Heads-down", "Specialist or job", "other"), listOf("chat", "heads-down", "specialist", "other").map(::writerLabel))
        assertTrue(artifactTime("2026-12-02T10:05:00.000Z", ZoneOffset.UTC, Locale.UK).startsWith("2 Dec 2026"))
        assertEquals("soon", artifactTime("soon"))
    }
}

package dev.yarvis.android.ui.workspaces

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.Teammate
import dev.yarvis.android.api.Teammates
import java.io.IOException
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class TeammatesViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeWorkspacesApi()
    private val tester = Teammate("ws-teammate:w1/4242/3", name = "tester", work = "testing", lastAction = "cargo test", model = "opus")

    @Test
    fun `it reads the team again while shown, and stops when left`() = runTest {
        val vm = TeammatesViewModel(api, "w1")
        vm.resume()
        assertEquals(Teammates(), vm.state.value.team)

        api.team = Teammates(listOf(tester))
        advanceTimeBy(3_001)
        assertEquals(listOf(tester), vm.state.value.team?.teammates)

        vm.pause()
        val asked = api.calls.size
        advanceTimeBy(30_000)
        assertEquals(asked, api.calls.size)
    }

    @Test
    fun `a failed read keeps the team on screen, and the next good one clears the error`() = runTest {
        api.team = Teammates(listOf(tester))
        val vm = TeammatesViewModel(api, "w1")
        vm.resume()
        api.teamFailure = IOException("offline")
        advanceTimeBy(3_001)
        assertEquals("Couldn't load teammates: offline", vm.state.value.error)
        assertEquals(listOf(tester), vm.state.value.team?.teammates)

        api.teamFailure = null
        advanceTimeBy(3_001)
        assertNull(vm.state.value.error)
        vm.pause()
    }

    @Test
    fun `a teammate's line says what was reported`() {
        assertEquals("🧪 testing · cargo test · opus", teammateStatus(tester))
        assertEquals("No activity reported yet", teammateStatus(Teammate("x")))
        assertEquals("sleeping", teammateStatus(Teammate("x", work = "sleeping")))
        assertEquals("tester", teammateName(tester))
        assertEquals("Teammate", teammateName(Teammate("x")))
    }

    @Test
    fun `an empty list says whether tmux is what's missing`() {
        assertNull(noTeammatesText(Teammates(listOf(tester))))
        assertTrue(noTeammatesText(Teammates())!!.startsWith("No agent team found"))
        assertTrue(noTeammatesText(Teammates(tmuxMissing = true))!!.contains("Install tmux"))
    }
}

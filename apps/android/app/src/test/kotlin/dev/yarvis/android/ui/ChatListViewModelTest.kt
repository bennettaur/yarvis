package dev.yarvis.android.ui

import dev.yarvis.android.FakeChatApi
import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.ApiException
import dev.yarvis.android.api.ChatSession
import dev.yarvis.android.data.ChatTurns
import dev.yarvis.android.testWrites
import dev.yarvis.android.ui.chat.ChatListViewModel
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class ChatListViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeChatApi().apply {
        sessionList += listOf("s1", "s2").map { ChatSession(it, "Chat $it", "2026-06-01T12:00:00Z", "2026-06-01T12:00:00Z") }
    }
    private val scope = CoroutineScope(SupervisorJob())

    @After
    fun stopTurns() = scope.cancel()

    private fun viewModel() = ChatListViewModel(api, ChatTurns(api, scope), testWrites())

    @Test
    fun `deletes a chat only once confirmed`() = runTest {
        val vm = viewModel()
        advanceUntilIdle()

        vm.askToDelete(vm.state.value.sessions.first())
        vm.cancelDelete()
        vm.confirmDelete()
        advanceUntilIdle()
        assertEquals(listOf("s1", "s2"), vm.state.value.sessions.map { it.id })

        vm.askToDelete(vm.state.value.sessions.first())
        vm.confirmDelete()
        advanceUntilIdle()
        assertEquals(listOf("s2"), vm.state.value.sessions.map { it.id })
        assertEquals(listOf("s2"), api.sessionList.map { it.id })
        assertNull(vm.state.value.deletion)
    }

    @Test
    fun `a refused delete keeps the chat and says why`() = runTest {
        val vm = viewModel()
        advanceUntilIdle()
        api.deleteError = ApiException(409, "A reply is still running in this chat.")

        vm.askToDelete(vm.state.value.sessions.first())
        vm.confirmDelete()
        advanceUntilIdle()

        val deletion = vm.state.value.deletion!!
        assertTrue(deletion.error!!.contains("A reply is still running"))
        assertEquals(false, deletion.busy)
        assertEquals(listOf("s1", "s2"), vm.state.value.sessions.map { it.id })
    }
}

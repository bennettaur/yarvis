package dev.yarvis.android.ui.voice

import dev.yarvis.android.FakeChatApi
import dev.yarvis.android.FakePrefs
import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.ChatEvent
import dev.yarvis.android.api.TurnSource
import dev.yarvis.android.data.ChatTurns
import dev.yarvis.android.ui.chat.ChatThreadViewModel
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

/** Voice over the chat's real view model and turns. */
class ChatVoiceViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val chat = FakeChatApi()
    private val api = FakeVoiceApi()
    private val microphone = FakeMicrophone()
    private val speaker = FakeSpeaker()
    private val scope = CoroutineScope(SupervisorJob() + main.dispatcher)

    // Lazy, since a view model needs the rule's main dispatcher.
    private val thread by lazy { ChatThreadViewModel(chat, FakePrefs(), ChatTurns(chat, scope), "s1") }
    private val voice by lazy {
        val devices = VoiceDevices({ true }, microphone, speaker, FakeFocus())
        ChatVoiceViewModel(api, devices, thread).session.also { it.setVisible(true) }
    }

    @After
    fun stop() {
        voice.cancel()
        scope.cancel()
    }

    private fun say(text: String) {
        api.transcript = text
        voice.startListening()
        microphone.hear()
        voice.stopListening()
    }

    @Test
    fun `a spoken turn is marked as spoken, and so is its retry`() = runTest {
        say("delete the old branch")
        advanceUntilIdle()
        assertEquals("delete the old branch", chat.requests.single().message)
        assertEquals(TurnSource.Voice, chat.requests.single().source)

        chat.turnEvents.send(ChatEvent(type = "error", message = "overloaded"))
        chat.turnEvents.close()
        advanceUntilIdle()
        chat.turnEvents = Channel(Channel.UNLIMITED)
        thread.retry()
        advanceUntilIdle()
        assertEquals(listOf(TurnSource.Voice, TurnSource.Voice), chat.requests.map { it.source })
    }

    @Test
    fun `a typed turn is not marked`() = runTest {
        voice
        thread.send("hello")
        advanceUntilIdle()
        assertNull(chat.requests.single().source)
    }

    @Test
    fun `speech never answers an approval, which stays up for the user's tap`() = runTest {
        api.stored = CONFIGURED.copy(continuous = true)
        voice.startListening()
        api.transcript = "delete the task"
        api.sockets.single().turn()
        chat.turnEvents.send(ChatEvent(type = "tool_approval_request", id = "c1", name = "delete_task", server = ""))
        advanceUntilIdle()

        api.transcript = "yes, approve it"
        api.sockets.single().speechStart()
        api.sockets.single().turn()
        advanceUntilIdle()
        assertTrue(chat.approvalAnswers.isEmpty())
        assertEquals("c1", thread.state.value.approvals.single().id)
        assertEquals(1, voice.state.value.queued)
        assertTrue(voice.state.value.recording)

        thread.answerApproval(thread.state.value.approvals.single(), approved = false)
        advanceUntilIdle()
        assertEquals(listOf("c1" to false), chat.approvalAnswers)
    }

    @Test
    fun `an open artifact changes nothing about voice`() = runTest {
        voice.startListening()
        thread.openArtifact("a1")
        assertTrue(voice.state.value.recording)
        microphone.hear()
        voice.stopListening()
        advanceUntilIdle()
        assertEquals(1, chat.requests.size)
        assertEquals("a1", thread.state.value.openArtifact)
    }

    @Test
    fun `the streamed reply is read aloud to its last word`() = runTest {
        say("what's the status")
        chat.turnEvents.send(ChatEvent(type = "delta", text = "The build is "))
        chat.turnEvents.send(ChatEvent(type = "delta", text = "green"))
        chat.turnEvents.close()
        advanceUntilIdle()
        assertEquals(listOf("The build is green"), api.spoken)
    }
}

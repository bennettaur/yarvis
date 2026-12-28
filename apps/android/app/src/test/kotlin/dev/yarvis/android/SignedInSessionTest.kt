package dev.yarvis.android

import dev.yarvis.android.api.YarvisClient
import dev.yarvis.android.api.json
import dev.yarvis.android.api.testHttp
import dev.yarvis.android.data.AttentionRepository
import dev.yarvis.android.data.ChatTurns
import dev.yarvis.android.data.CodePromptState
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.joinAll
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import mockwebserver3.MockWebServer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class SignedInSessionTest {
    @get:Rule
    val main = MainDispatcherRule()

    @Test
    fun `an answer waiting for a code isn't sent once the user signs out`() = MockWebServer().use { server ->
        server.start()
        server.enqueue(json(403, """{"error":"reauth_required"}"""))
        val prompt = CodePromptState()
        val client = YarvisClient(server.url("/"), "tok-123", testHttp, codePrompt = prompt)
        val scope = CoroutineScope(Job())
        val attention = AttentionRepository(FakeAttentionApi(), { emptyFlow() }, scope, onSignedOut = {})
        val session = SignedInSession(server.url("/"), client, attention, ChatTurns(client, scope))
        val waiting = session.writes.launch { client.answerApproval("ap1", approve = true) }
        runBlocking { prompt.asking.first { it } }

        session.startSigningOut()
        prompt.submit("123456")
        val late = session.writes.launch { client.answerApproval("ap2", approve = true) }
        runBlocking { joinAll(waiting, late) }

        assertTrue(waiting.isCancelled && late.isCancelled)
        assertTrue(session.signingOut.value)
        assertFalse(session.chatTurns.send("s1", "s1", "hi", "anthropic", "opus", source = null))
        assertFalse(prompt.asking.value)
        assertEquals(1, server.requestCount)
    }
}

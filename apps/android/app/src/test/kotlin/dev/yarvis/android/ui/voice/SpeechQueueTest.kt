package dev.yarvis.android.ui.voice

import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class SpeechQueueTest {
    @Test
    fun `chunks play in order though a later one is ready first, and a failed one is skipped`() = runTest {
        val audio = listOf("a", "b", "c").associateWith { CompletableDeferred<ByteArray>() }
        val played = mutableListOf<String>()
        val errors = mutableListOf<String?>()
        val queue = SpeechQueue(
            CoroutineScope(SupervisorJob() + UnconfinedTestDispatcher(testScheduler)),
            synthesize = { audio.getValue(it).await() },
            play = { played += String(it) },
            onError = { errors += it.message },
        )
        audio.keys.forEach(queue::push)

        audio.getValue("c").complete("c".toByteArray())
        assertEquals(emptyList<String>(), played)
        audio.getValue("a").complete("a".toByteArray())
        audio.getValue("b").completeExceptionally(IOException("no voice"))
        queue.drain()

        assertEquals(listOf("a", "c"), played)
        assertEquals(listOf<String?>("no voice"), errors)
    }

    @Test
    fun `cancel stops the chunk playing, drops the rest and ends the wait`() = runTest {
        val speaker = FakeSpeaker()
        val queue = SpeechQueue(
            CoroutineScope(SupervisorJob() + UnconfinedTestDispatcher(testScheduler)),
            synthesize = { it.toByteArray() },
            play = speaker::play,
            onError = { throw it },
        )
        queue.push("a")
        queue.push("b")
        queue.cancel()
        queue.push("c")
        queue.drain()
        assertEquals(listOf("a"), speaker.started)
        assertEquals(null, speaker.playing)
    }
}

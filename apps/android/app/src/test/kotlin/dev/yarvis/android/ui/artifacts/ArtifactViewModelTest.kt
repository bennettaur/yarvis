package dev.yarvis.android.ui.artifacts

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.ApiException
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class ArtifactViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeArtifactsApi().apply { artifact = written("one") }
    private val vm = ArtifactViewModel(api, "a1")
    private val state get() = vm.state.value
    private val reads get() = api.calls.count { it == "get:a1" }

    // Following never ends by itself, which would hold runTest open.
    @After
    fun tearDown() = vm.unfollow()

    private fun follow(test: suspend TestScope.() -> Unit) = runTest(main.dispatcher) {
        vm.follow()
        runCurrent()
        test()
        vm.unfollow()
    }

    @Test
    fun `it reads the artifact, and again on each change`() = follow {
        assertEquals("one", state.artifact?.content)
        api.frames.send("ping")
        api.artifact = written("two")
        api.frames.send("updated")
        runCurrent()
        assertEquals("two", state.artifact?.content)
    }

    @Test
    fun `the first frame of a connection reads again, and later pings don't`() = follow {
        api.frames.send("ping")
        runCurrent()
        assertEquals(2, reads)
        api.frames.send("ping")
        runCurrent()
        assertEquals(2, reads)
    }

    @Test
    fun `changes during a read cost one more read, and the newest content wins`() = follow {
        val gate = CompletableDeferred<Unit>()
        api.loadGate = gate
        api.frames.send("updated")
        runCurrent()
        api.artifact = written("newest")
        repeat(5) { api.frames.send("updated") }
        runCurrent()
        gate.complete(Unit)
        runCurrent()

        assertEquals(3, reads)
        assertEquals("newest", state.artifact?.content)
    }

    @Test
    fun `a dropped stream reconnects and reads what it missed`() = follow {
        api.frames.send("ping")
        runCurrent()
        val dropped = api.frames
        api.frames = Channel(Channel.UNLIMITED)
        dropped.close()
        runCurrent()
        api.artifact = written("missed")
        api.frames.send("ping")
        advanceTimeBy(2_001)
        runCurrent()

        assertEquals(2, api.calls.count { it == "stream:a1" })
        assertEquals("missed", state.artifact?.content)
    }

    @Test
    fun `a stream that fails keeps the content and connects again`() = follow {
        val failed = api.frames
        api.frames = Channel(Channel.UNLIMITED)
        failed.close(IOException("reset"))
        runCurrent()
        assertEquals("one", state.artifact?.content)
        assertNull(state.error)
        // Waits before trying again, rather than retrying in a tight loop.
        assertEquals(1, api.calls.count { it == "stream:a1" })

        advanceTimeBy(2_001)
        api.artifact = written("two")
        api.frames.send("updated")
        runCurrent()
        assertEquals(2, api.calls.count { it == "stream:a1" })
        assertEquals("two", state.artifact?.content)
    }

    @Test
    fun `a deleted frame ends it for good`() = follow {
        api.frames.send("deleted")
        runCurrent()
        assertEquals(ArtifactState(deleted = true), state)

        val calls = api.calls.size
        vm.follow()
        advanceTimeBy(10_000)
        assertEquals(calls, api.calls.size)
    }

    @Test
    fun `a read that finds nothing, or a stream refused with 404, counts as deleted`() {
        api.artifact = null
        follow { assertTrue(state.deleted) }

        val other = FakeArtifactsApi().apply {
            artifact = written("one")
            streamFailure = ApiException(404, "not found")
        }
        val refused = ArtifactViewModel(other, "a1")
        runTest(main.dispatcher) {
            refused.follow()
            runCurrent()
            assertTrue(refused.state.value.deleted)
        }
    }

    @Test
    fun `a stream refused for another reason isn't a delete`() {
        api.streamFailure = ApiException(503, "busy")
        follow {
            assertEquals(ArtifactState(written("one")), state)

            api.streamFailure = null
            advanceTimeBy(2_001)
            assertEquals(2, api.calls.count { it == "stream:a1" })
        }
    }

    @Test
    fun `a failed read keeps the last content, and the next one clears the error`() = follow {
        api.loadFailure = IOException("offline")
        api.frames.send("updated")
        runCurrent()
        assertEquals("Couldn't load the artifact: offline", state.error)
        assertEquals("one", state.artifact?.content)

        api.loadFailure = null
        api.frames.send("updated")
        runCurrent()
        assertNull(state.error)
    }

    @Test
    fun `following again after leaving the screen reads the artifact again`() = follow {
        vm.unfollow()
        api.artifact = written("later")
        vm.follow()
        runCurrent()
        assertEquals("later", state.artifact?.content)
    }
}

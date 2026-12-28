package dev.yarvis.android.ui.voice

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch

/**
 * Plays synthesized chunks in the order they were queued, while synthesizing
 * later ones in parallel, since synthesis is the slow half.
 */
class SpeechQueue(
    parent: CoroutineScope,
    private val synthesize: suspend (String) -> ByteArray,
    private val play: suspend (ByteArray) -> Unit,
    /** Called once per failed chunk; the queue continues with the next one. */
    private val onError: (Exception) -> Unit,
) {
    private val scope = CoroutineScope(parent.coroutineContext + SupervisorJob(parent.coroutineContext.job))
    private var last: Job? = null

    /** Something queued hasn't finished playing. */
    val playing: Boolean get() = last?.isActive == true

    fun push(text: String) {
        val audio = scope.async { synthesize(text) }
        val previous = last
        last = scope.launch {
            previous?.join()
            // [cancel] ends the chunk before this one first, which would otherwise let this one start.
            scope.ensureActive()
            try {
                play(audio.await())
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                onError(e)
            }
        }
    }

    /** Returns once everything queued so far has finished playing, or [cancel] was called. */
    suspend fun drain() {
        last?.join()
    }

    /** Stops the chunk playing now and drops the rest. */
    fun cancel() = scope.cancel()
}

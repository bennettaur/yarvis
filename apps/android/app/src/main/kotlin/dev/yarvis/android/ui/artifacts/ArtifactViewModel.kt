package dev.yarvis.android.ui.artifacts

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.ApiException
import dev.yarvis.android.api.Artifact
import dev.yarvis.android.api.ArtifactsApi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class ArtifactState(
    val artifact: Artifact? = null,
    /** Why the last read failed. What was read before stays up under it. */
    val error: String? = null,
    val deleted: Boolean = false,
)

/** One artifact, read again on each change the server signals while [follow] is on. */
class ArtifactViewModel(private val api: ArtifactsApi, private val id: String) : ViewModel() {
    private val _state = MutableStateFlow(ArtifactState())
    val state: StateFlow<ArtifactState> = _state.asStateFlow()

    private var following: Job? = null

    fun follow() {
        if (following?.isActive == true || _state.value.deleted) return
        // Lazy, so [following] is set before a delete could need to cancel it.
        val job = viewModelScope.launch(start = CoroutineStart.LAZY) {
            // One reader keeps replies in order. Conflated, so a burst of writes costs two reads.
            val reads = Channel<Unit>(Channel.CONFLATED)
            reads.trySend(Unit)
            launch { for (read in reads) load() }
            while (true) {
                listen(reads)
                delay(RECONNECT_MS)
            }
        }
        following = job
        job.start()
    }

    fun unfollow() {
        following?.cancel()
    }

    private suspend fun listen(reads: Channel<Unit>) {
        // A write can land before the stream connects, and it isn't replayed.
        var first = true
        try {
            api.artifactStream(id).collect { type ->
                if (type == "deleted") markDeleted() else if (type == "updated" || first) reads.trySend(Unit)
                first = false
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // How a delete sent while the stream was down still gets here.
            if (e is ApiException && e.status == 404) markDeleted()
        }
    }

    private suspend fun load() {
        try {
            val artifact = api.artifact(id)
            if (artifact == null) markDeleted() else _state.update { it.copy(artifact = artifact, error = null) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            _state.update { it.copy(error = "Couldn't load the artifact: ${e.message}") }
        }
    }

    private fun markDeleted() {
        _state.value = ArtifactState(deleted = true)
        unfollow()
    }

    private companion object {
        const val RECONNECT_MS = 2_000L
    }
}

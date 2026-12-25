package dev.yarvis.android.ui.artifacts

import dev.yarvis.android.api.Artifact
import dev.yarvis.android.api.ArtifactSummary
import dev.yarvis.android.api.ArtifactsApi
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow

/** Records every call in [calls], in order, as `name:args`. */
class FakeArtifactsApi : ArtifactsApi {
    val calls = mutableListOf<String>()
    var list = listOf<ArtifactSummary>()
    var artifact: Artifact? = null
    var loadFailure: Exception? = null
    var deleteFailure: Exception? = null
    var streamFailure: Exception? = null

    /** Holds the next load back until completed. The answer is what was there when it was asked for. */
    var loadGate: CompletableDeferred<Unit>? = null
    var deleteGate: CompletableDeferred<Unit>? = null

    /** The open stream's frames. Closing it drops the connection. */
    var frames = Channel<String>(Channel.UNLIMITED)

    override suspend fun artifacts(): List<ArtifactSummary> = load("list", list)

    override suspend fun artifact(id: String): Artifact? = load("get:$id", artifact)

    override fun artifactStream(id: String): Flow<String> = flow {
        calls += "stream:$id"
        streamFailure?.let { throw it }
        for (frame in frames) emit(frame)
    }

    override suspend fun deleteArtifact(id: String) = delete("delete:$id")

    override suspend fun deleteArtifacts(ids: List<String>) = delete("deleteAll:$ids")

    private suspend fun <T> load(call: String, answer: T): T {
        calls += call
        val failure = loadFailure
        loadGate.also { loadGate = null }?.await()
        failure?.let { throw it }
        return answer
    }

    private suspend fun delete(call: String) {
        calls += call
        deleteGate?.await()
        deleteFailure?.let { throw it }
    }
}

fun summary(id: String) = ArtifactSummary(id, "Title $id", "markdown", "chat", untrusted = false, updatedAt = "2026-12-02T10:00:00.000Z")

fun written(content: String) = Artifact("a1", "Brief", "markdown", "chat", untrusted = false, content = content, updatedAt = "2026-12-02T10:00:00.000Z")

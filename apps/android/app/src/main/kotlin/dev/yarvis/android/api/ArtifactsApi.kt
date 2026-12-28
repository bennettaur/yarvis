package dev.yarvis.android.api

import kotlinx.coroutines.flow.Flow
import kotlinx.serialization.Serializable

/** The server's artifact routes behind `/api/sidecar`. The assistant writes artifacts; the app reads and deletes them. */
interface ArtifactsApi {
    /** Most recently changed first. */
    suspend fun artifacts(): List<ArtifactSummary>

    /** Null when it was deleted. */
    suspend fun artifact(id: String): Artifact?

    /**
     * The type of each frame on the artifact's change stream: `updated`,
     * `deleted`, or `ping`, which also comes first on every connection. Frames
     * carry no content, so read the artifact again on `updated`. Throws a 404
     * [ApiException] when the artifact is gone.
     */
    fun artifactStream(id: String): Flow<String>
    suspend fun deleteArtifact(id: String)
    suspend fun deleteArtifacts(ids: List<String>)
}

/** An artifact in the list, without its content. */
@Serializable
data class ArtifactSummary(
    val id: String,
    val title: String,
    /** `markdown` or `excalidraw`. */
    val format: String,
    /** `chat`, `heads-down` or `specialist`. */
    val createdBy: String,
    /** Something other than the user may have shaped its text. */
    val untrusted: Boolean,
    val updatedAt: String,
)

@Serializable
data class Artifact(
    val id: String,
    val title: String,
    val format: String,
    val createdBy: String,
    val untrusted: Boolean,
    val content: String,
    val updatedAt: String,
) {
    val isDiagram: Boolean get() = format == "excalidraw"
}

@Serializable
internal data class ArtifactFrame(val type: String = "")

@Serializable
internal data class ArtifactIds(val ids: List<String>)

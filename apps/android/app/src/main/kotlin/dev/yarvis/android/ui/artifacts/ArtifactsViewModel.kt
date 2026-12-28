package dev.yarvis.android.ui.artifacts

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.ArtifactSummary
import dev.yarvis.android.api.ArtifactsApi
import java.time.DateTimeException
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** What the user is asked to confirm. The ids are fixed when it asks, so a refresh can't change what was agreed to. */
sealed interface ArtifactDeletion {
    /** From the artifact's own row. */
    data class One(val id: String, val title: String) : ArtifactDeletion

    /** The ticked ones, even when only one is. */
    data class Several(val ids: List<String>) : ArtifactDeletion
}

data class ArtifactsState(
    /** Null until the first load answers. */
    val artifacts: List<ArtifactSummary>? = null,
    val refreshing: Boolean = false,
    val loadError: String? = null,
    /** Why a delete failed. It stays until the user dismisses it or deletes again. */
    val actionError: String? = null,
    val ticked: Set<String> = emptySet(),
    val pendingDelete: ArtifactDeletion? = null,
    val deleting: Boolean = false,
) {
    /** Nothing to show yet, and no failure to show instead. */
    val loading: Boolean get() = artifacts == null && loadError == null

    /** Only ticks on artifacts still listed count, so the number matches what's shown. */
    val selected: List<String> get() = artifacts.orEmpty().map { it.id }.filter { it in ticked }
    val allSelected: Boolean get() = !artifacts.isNullOrEmpty() && selected.size == artifacts.size
}

/** Documents the assistant wrote. Read-only apart from delete; the assistant edits them through its tools. */
class ArtifactsViewModel(private val api: ArtifactsApi, private val writes: CoroutineScope) : ViewModel() {
    private val _state = MutableStateFlow(ArtifactsState())
    val state: StateFlow<ArtifactsState> = _state.asStateFlow()

    private var load: Job? = null

    /** A newer refresh replaces one still running, so an older answer can't land last. What was loaded stays up. */
    fun refresh() {
        load?.cancel()
        _state.update { it.copy(refreshing = true) }
        load = viewModelScope.launch {
            try {
                val artifacts = api.artifacts()
                _state.update { it.copy(artifacts = artifacts, refreshing = false, loadError = null) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(refreshing = false, loadError = "Couldn't load artifacts: ${e.message}") }
            }
        }
    }

    fun toggle(id: String) = _state.update {
        if (it.deleting) it else it.copy(ticked = if (id in it.ticked) it.ticked - id else it.ticked + id)
    }

    fun toggleAll() = _state.update {
        when {
            it.deleting -> it
            it.allSelected -> it.copy(ticked = emptySet())
            else -> it.copy(ticked = it.artifacts.orEmpty().mapTo(mutableSetOf()) { artifact -> artifact.id })
        }
    }

    fun askToDelete(artifact: ArtifactSummary) = ask(ArtifactDeletion.One(artifact.id, artifact.title))

    fun askToDeleteSelected() {
        val ids = _state.value.selected
        if (ids.isNotEmpty()) ask(ArtifactDeletion.Several(ids))
    }

    private fun ask(deletion: ArtifactDeletion) = _state.update {
        if (it.deleting) it else it.copy(pendingDelete = deletion)
    }

    fun cancelDelete() = _state.update { it.copy(pendingDelete = null) }

    fun dismissActionError() = _state.update { it.copy(actionError = null) }

    fun confirmDelete() {
        val deletion = _state.value.pendingDelete ?: return
        _state.update { it.copy(pendingDelete = null, deleting = true, actionError = null) }
        writes.launch {
            try {
                val gone = when (deletion) {
                    is ArtifactDeletion.One -> setOf(deletion.id).also { api.deleteArtifact(deletion.id) }
                    is ArtifactDeletion.Several -> deletion.ids.toSet().also { api.deleteArtifacts(deletion.ids) }
                }
                _state.update { s -> s.copy(artifacts = s.artifacts?.filterNot { it.id in gone }, ticked = s.ticked - gone, deleting = false) }
                // Replaces a load that began before the delete, which could bring them back.
                refresh()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val what = if (deletion is ArtifactDeletion.One) "the artifact" else "the artifacts"
                _state.update { it.copy(deleting = false, actionError = "Couldn't delete $what: ${e.message}") }
            }
        }
    }
}

/** Who wrote an artifact, as the list and the reader name them. */
fun writerLabel(createdBy: String): String = when (createdBy) {
    "chat" -> "Chat"
    "heads-down" -> "Heads-down"
    "specialist" -> "Specialist or job"
    else -> createdBy
}

/** A time as the list shows it, or as sent when it can't be read. */
fun artifactTime(iso: String, zone: ZoneId = ZoneId.systemDefault(), locale: Locale = Locale.getDefault()): String = try {
    DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT).withLocale(locale).withZone(zone).format(Instant.parse(iso))
} catch (_: DateTimeException) {
    iso
}

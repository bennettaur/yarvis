package dev.yarvis.android.ui.factory

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.PtyApi
import dev.yarvis.android.api.PtyIds
import dev.yarvis.android.api.ShapingApi
import dev.yarvis.android.api.ShapingDetail
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** The doc as the user edits it, with the hash of the version they started from. */
data class DocEdit(val text: String, val hash: String)

data class ShapingRunState(
    /** Null until the first load answers. */
    val detail: ShapingDetail? = null,
    /** The run's session is running, so its terminal can open. */
    val sessionLive: Boolean = false,
    val refreshing: Boolean = false,
    val loadError: String? = null,
    /** Why a save or finish failed. It stays until the user dismisses it or acts again. */
    val actionError: String? = null,
    val edit: DocEdit? = null,
    val busy: Boolean = false,
    val confirmingFinish: Boolean = false,
) {
    /** Nothing to show yet, and no failure to show instead. */
    val loading: Boolean get() = detail == null && loadError == null

    /** The session wrote a newer doc since the user started editing, so the edit can't be saved. */
    val changedSince: Boolean
        get() {
            val hash = detail?.doc?.hash ?: return false
            return edit != null && edit.hash != hash
        }
}

/** A shaping run: its session and the requirements doc it is writing. */
class ShapingRunViewModel(
    private val api: ShapingApi,
    private val pty: PtyApi,
    private val runId: String,
    private val writes: CoroutineScope,
) : ViewModel() {
    private val _state = MutableStateFlow(ShapingRunState())
    val state: StateFlow<ShapingRunState> = _state.asStateFlow()

    private var poll: Job? = null
    private var load: Job? = null

    /** The session writes the doc as it goes, so the page keeps up with it until the run is done. */
    fun resume() {
        poll?.cancel()
        poll = viewModelScope.launch {
            reload()
            while (true) {
                delay(POLL_MS)
                // A slow answer is waited for rather than cancelled by the next one.
                load?.join()
                if (_state.value.detail?.run?.let(::isActive) == false) break
                reload()
            }
        }
    }

    fun pause() {
        poll?.cancel()
        poll = null
    }

    fun refresh() {
        _state.update { it.copy(refreshing = true) }
        reload()
    }

    /** A newer load replaces one still running, so an older answer can't land last. */
    private fun reload() {
        load?.cancel()
        load = viewModelScope.launch {
            try {
                val detail = api.shapingRun(runId)
                _state.update { it.copy(detail = detail, refreshing = false, loadError = null) }
                checkSession(detail)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(refreshing = false, loadError = "Couldn't load the shaping run: ${e.message}") }
            }
        }
    }

    private suspend fun checkSession(detail: ShapingDetail) {
        val workspaceId = detail.run.workspaceId
        val live = if (workspaceId == null || !isActive(detail.run)) {
            false
        } else {
            try {
                pty.ptyExists(PtyIds.agent(workspaceId))
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                // A failed check says nothing about the session, so what's shown stays.
                return
            }
        }
        _state.update { it.copy(sessionLive = live) }
    }

    fun startEdit() {
        val doc = _state.value.detail?.doc ?: return
        val edit = DocEdit(doc.content ?: return, doc.hash ?: return)
        _state.update { it.copy(edit = edit) }
    }

    fun editDoc(text: String) = _state.update { it.copy(edit = it.edit?.copy(text = text)) }

    fun cancelEdit() = _state.update { it.copy(edit = null) }

    fun saveEdit() {
        val current = _state.value
        val edit = current.edit ?: return
        if (current.changedSince) return
        act("Couldn't save the requirements") {
            val hash = api.saveShapingDoc(runId, edit.text, edit.hash)
            _state.update {
                it.copy(edit = null, detail = it.detail?.copy(doc = it.detail.doc.copy(content = edit.text, hash = hash)))
            }
            reload()
        }
    }

    fun askToFinish() = _state.update { it.copy(confirmingFinish = true) }

    fun cancelFinish() = _state.update { it.copy(confirmingFinish = false) }

    fun confirmFinish() {
        cancelFinish()
        act("Couldn't finish the run") {
            api.finishShapingRun(runId)
            reload()
        }
    }

    fun dismissActionError() = _state.update { it.copy(actionError = null) }

    private fun act(failure: String, action: suspend () -> Unit) {
        if (_state.value.busy) return
        _state.update { it.copy(busy = true, actionError = null) }
        writes.launch {
            try {
                action()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(actionError = "$failure: ${e.message}") }
            } finally {
                _state.update { it.copy(busy = false) }
            }
        }
    }

    private companion object {
        const val POLL_MS = 4_000L
    }
}

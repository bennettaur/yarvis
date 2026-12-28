package dev.yarvis.android.ui.factory

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.FactoryApi
import dev.yarvis.android.api.FactoryProblem
import dev.yarvis.android.api.FactoryRunDetail
import dev.yarvis.android.api.FactoryTicket
import dev.yarvis.android.api.WorkspacesApi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class FactoryRunState(
    /** Null until the first load answers. */
    val detail: FactoryRunDetail? = null,
    val refreshing: Boolean = false,
    val loadError: String? = null,
    /** Why an action or an answer failed. It stays until the user dismisses it or acts again. */
    val actionError: String? = null,
    val busy: Boolean = false,
    val note: String = "",
    /** Where the last note went. */
    val noteResult: String? = null,
    val problem: FactoryProblem = FactoryProblem("", ""),
    /** The merged ticket the problem is with; null for the first one. */
    val problemTicketId: String? = null,
    val problemResult: String? = null,
) {
    /** Nothing to show yet, and no failure to show instead. */
    val loading: Boolean get() = detail == null && loadError == null

    val problemTicket: FactoryTicket?
        get() {
            val merged = detail?.let { mergedTickets(it.run) }.orEmpty()
            return merged.find { it.id == problemTicketId } ?: merged.firstOrNull()
        }
}

/** One run's page: what it waits on the user for, its actions, and what it did. */
class FactoryRunViewModel(
    private val api: FactoryApi,
    workspaces: WorkspacesApi,
    private val runId: String,
    private val writes: CoroutineScope,
) : ViewModel() {
    private val _state = MutableStateFlow(FactoryRunState())
    val state: StateFlow<FactoryRunState> = _state.asStateFlow()

    val answerer = RequestAnswerer(
        api,
        repos = workspaces::repos,
        scope = writes,
        reload = ::reload,
        notify = { message -> _state.update { it.copy(actionError = message) } },
    )

    private var poll: Job? = null
    private var load: Job? = null

    fun resume() {
        poll?.cancel()
        poll = viewModelScope.launch {
            reload()
            while (true) {
                delay(POLL_MS)
                // A slow answer is waited for rather than cancelled by the next one.
                load?.join()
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
                val detail = api.factoryRun(runId)
                _state.update { it.copy(detail = detail, refreshing = false, loadError = null) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(refreshing = false, loadError = "Couldn't load the run: ${e.message}") }
            }
        }
    }

    fun togglePaused() {
        val run = _state.value.detail?.run ?: return
        val paused = isPaused(run)
        actThenReload(if (paused) "Couldn't resume the run" else "Couldn't pause the run") { api.setFactoryRunPaused(runId, !paused) }
    }

    fun cancel() = actThenReload("Couldn't cancel the run") { api.cancelFactoryRun(runId) }

    fun move(up: Boolean) = actThenReload("Couldn't move the run") { api.moveFactoryRun(runId, up) }

    fun retry(ticket: FactoryTicket) = actThenReload("Couldn't build it again") { api.retryFactoryTicket(runId, ticket.id) }

    fun setNote(text: String) = _state.update { it.copy(note = text.take(MAX_NOTE_CHARS)) }

    fun sendNote() {
        val text = _state.value.note
        if (text.isBlank()) return
        actThenReload("Couldn't send the note") {
            _state.update { it.copy(noteResult = null) }
            val delivered = api.tellFactoryRun(runId, text)
            // Leaves anything typed while the request ran.
            _state.update { it.copy(note = if (it.note == text) "" else it.note, noteResult = noteOutcome(delivered)) }
        }
    }

    fun editProblem(edit: (FactoryProblem) -> FactoryProblem) = _state.update {
        val problem = edit(it.problem)
        it.copy(
            problem = problem.copy(title = problem.title.take(MAX_PROBLEM_TITLE_CHARS)),
            // Another ticket merging while the user types must not take the text over.
            problemTicketId = it.problemTicket?.id,
        )
    }

    fun chooseProblemTicket(ticket: FactoryTicket) = _state.update { it.copy(problemTicketId = ticket.id) }

    fun reportProblem() {
        val problem = _state.value.problem
        val ticket = _state.value.problemTicket ?: return
        if (problem.title.isBlank()) return
        actThenReload("Couldn't queue a fix") {
            _state.update { it.copy(problemResult = null) }
            api.reportFactoryProblem(runId, ticket.id, problem)
            // Leaves anything typed while the request ran.
            _state.update { it.copy(problem = if (it.problem == problem) FactoryProblem("", "") else it.problem, problemResult = PROBLEM_QUEUED) }
        }
    }

    fun dismissActionError() = _state.update { it.copy(actionError = null) }

    private fun actThenReload(failure: String, action: suspend () -> Unit) {
        if (_state.value.busy) return
        _state.update { it.copy(busy = true, actionError = null) }
        writes.launch {
            try {
                action()
                reload()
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
        const val POLL_MS = 10_000L
    }
}

package dev.yarvis.android.ui.factory

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.ShapingApi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class PlanReviewState(
    /** Null until the first load answers. */
    val draft: PlanDraft? = null,
    val busy: Boolean = false,
    val loadError: String? = null,
    /** Why accepting failed. It stays until the user dismisses it or acts again. */
    val actionError: String? = null,
    val accepted: Boolean = false,
)

/**
 * The one review between a shaping session and builds that run on their own.
 * It keeps the plan as it was when it opened, and accepting is refused if the
 * session has changed it since. Only the user loads a newer one.
 */
class PlanReviewViewModel(
    private val api: ShapingApi,
    private val runId: String,
    private val writes: CoroutineScope,
) : ViewModel() {
    private val _state = MutableStateFlow(PlanReviewState())
    val state: StateFlow<PlanReviewState> = _state.asStateFlow()

    init {
        load()
    }

    fun load() = whileIdle {
        try {
            val plan = api.shapingPlan(runId)
            _state.update { it.copy(draft = PlanDraft(plan), loadError = null) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            _state.update { it.copy(loadError = "Couldn't load the plan: ${e.message}") }
        }
    }

    fun edit(change: (PlanDraft) -> PlanDraft) = _state.update { it.copy(draft = it.draft?.let(change)) }

    fun accept() {
        val plan = _state.value.draft?.toAccept() ?: return
        whileIdle(writes) {
            try {
                api.acceptShapingPlan(runId, plan)
                _state.update { it.copy(accepted = true) }
            } catch (e: CancellationException) {
                throw e
            } catch (_: ReauthCancelledException) {
                // Nothing was sent, and the plan is still up to accept.
            } catch (e: Exception) {
                _state.update { it.copy(actionError = "Couldn't accept the plan: ${e.message}") }
            }
        }
    }

    fun dismissActionError() = _state.update { it.copy(actionError = null) }

    private fun whileIdle(scope: CoroutineScope = viewModelScope, action: suspend () -> Unit) {
        if (_state.value.busy) return
        _state.update { it.copy(busy = true, actionError = null) }
        scope.launch {
            try {
                action()
            } finally {
                _state.update { it.copy(busy = false) }
            }
        }
    }
}

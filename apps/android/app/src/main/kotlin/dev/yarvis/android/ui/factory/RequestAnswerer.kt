package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.ApiException
import dev.yarvis.android.api.FactoryAnswer
import dev.yarvis.android.api.FactoryApi
import dev.yarvis.android.api.FactoryRequest
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.Repo
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** What the user is doing with one request's card. */
data class RequestInput(
    val text: String = "",
    val busy: Boolean = false,
    val error: String? = null,
    /** Approving needs a security key, so it has to happen in a browser. */
    val needsSignature: Boolean = false,
)

/**
 * Answers the requests a page shows. The server's answer route takes only the
 * request's id, so this reads the request again first and sends nothing when
 * it isn't the one the user read.
 */
class RequestAnswerer(
    private val api: FactoryApi,
    private val repos: suspend () -> List<Repo>,
    private val scope: CoroutineScope,
    /** Loads the page again. */
    private val reload: () -> Unit,
    /** Says why nothing was sent when the card itself is about to go. */
    private val notify: (String) -> Unit,
) {
    private val _inputs = MutableStateFlow<Map<String, RequestInput>>(emptyMap())
    val inputs: StateFlow<Map<String, RequestInput>> = _inputs.asStateFlow()

    fun setText(id: String, text: String) = change(id) { it.copy(text = text) }

    /** Sends [choice], or just the user's words when it is null. */
    fun answer(shown: ShownRequest, choice: String?) {
        val id = shown.request.id
        val input = _inputs.value[id] ?: RequestInput()
        if (input.busy || !canSend(shown.request, choice, input.text)) return
        change(id) { it.copy(busy = true, error = null, needsSignature = false) }
        scope.launch {
            try {
                send(shown, choice, input.text)
            } catch (e: CancellationException) {
                throw e
            } catch (_: ReauthCancelledException) {
                // Nothing was sent, and the card is still up to answer.
            } catch (e: Exception) {
                change(id) { it.copy(error = e.message) }
                // The server refuses an answer when the request or its run has moved on.
                if (e is ApiException && e.status == 409) reload()
            } finally {
                change(id) { it.copy(busy = false) }
            }
        }
    }

    private suspend fun send(shown: ShownRequest, choice: String?, text: String) {
        val request = shown.request
        val approving = approvesPr(request, choice)
        if (approving && needsSignature(request, repos())) {
            change(request.id) { it.copy(needsSignature = true) }
            return
        }
        if (approving && shown.commit == null) return refuse(request, COMMIT_UNKNOWN)
        val current = api.factoryRequests().find { it.id == request.id }
        if (current == null) {
            notify(REQUEST_GONE)
            reload()
            return
        }
        if (!asksTheSame(request, current)) return refuse(request, REQUEST_CHANGED)
        if (approving && commitToApprove(request, api.factoryRun(request.runId).run) != shown.commit) {
            return refuse(request, REQUEST_CHANGED)
        }
        api.answerFactoryRequest(request.id, FactoryAnswer(choice, text.trim().ifEmpty { null }))
        change(request.id) { if (it.text == text) it.copy(text = "") else it }
        reload()
    }

    private fun refuse(request: FactoryRequest, why: String) {
        change(request.id) { it.copy(error = why) }
        reload()
    }

    private fun change(id: String, edit: (RequestInput) -> RequestInput) =
        _inputs.update { it + (id to edit(it[id] ?: RequestInput())) }
}

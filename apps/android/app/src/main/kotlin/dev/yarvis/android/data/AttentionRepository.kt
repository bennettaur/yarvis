package dev.yarvis.android.data

import dev.yarvis.android.api.ApiException
import dev.yarvis.android.api.AttentionApi
import dev.yarvis.android.api.AttentionItem
import dev.yarvis.android.api.EventsSignal
import dev.yarvis.android.api.ServerApproval
import dev.yarvis.android.api.UnauthorizedException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

data class AttentionState(
    /** Pending attention items, newest first. */
    val items: List<AttentionItem> = emptyList(),
    /** Pending server approvals, oldest first. */
    val approvals: List<ServerApproval> = emptyList(),
    val loaded: Boolean = false,
    val error: String? = null,
)

/** Something new that wants the user, for a notification. */
data class Arrival(val key: String, val title: String, val body: String?)

/**
 * The attention stream the app shows and notifies about, kept live from two
 * sources:
 * - The `/api/attention/stream` SSE carries the bell's items (permission
 *   prompts, questions, assistant and system items). It is forward-only, so
 *   every (re)connect reloads the pending list first.
 * - The `/api/events` socket carries `approval.*` for server approvals. After
 *   `lagged`, or a reconnect that may follow a server restart, both lists are
 *   reloaded.
 */
class AttentionRepository(
    private val api: AttentionApi,
    private val events: () -> Flow<EventsSignal>,
    private val scope: CoroutineScope,
    private val onSignedOut: () -> Unit,
    private val reconnectMs: Long = 2_000,
) {
    private val _state = MutableStateFlow(AttentionState())
    val state: StateFlow<AttentionState> = _state.asStateFlow()

    private val _arrivals = MutableSharedFlow<Arrival>(extraBufferCapacity = 32, onBufferOverflow = BufferOverflow.DROP_OLDEST)
    val arrivals: SharedFlow<Arrival> = _arrivals

    private var jobs: List<Job> = emptyList()
    private val reloading = Mutex()

    /** Ids already seen, so a reload after a reconnect only announces what's really new. */
    private val seen = mutableSetOf<String>()
    private var loadedOnce = false

    val running: Boolean get() = jobs.any { it.isActive }

    fun start() {
        if (running) return
        jobs = listOf(scope.launch { attentionLoop() }, scope.launch { eventsLoop() })
    }

    fun stop() {
        jobs.forEach { it.cancel() }
        jobs = emptyList()
    }

    /** Drops an item the user just answered, ahead of the stream saying so. */
    fun forgetItem(id: String) = _state.update { s -> s.copy(items = s.items.filterNot { it.id == id }) }

    /** Takes an item off the list, on the server too. */
    suspend fun dismissItem(id: String) {
        api.setAttentionStatus(id, "dismissed")
        forgetItem(id)
    }

    fun forgetApproval(id: String) = _state.update { s -> s.copy(approvals = s.approvals.filterNot { it.id == id }) }

    /**
     * Answers a server approval and drops it from the list. Returns what to
     * tell the user when another device answered first or it timed out (409),
     * otherwise null.
     */
    suspend fun answerApproval(approval: ServerApproval, approve: Boolean, allowForSecs: Int? = null): String? {
        val notice = try {
            api.answerApproval(approval.id, approve, allowForSecs)
            null
        } catch (e: ApiException) {
            if (e.status != 409) throw e
            e.detail ?: "It was already answered."
        }
        forgetApproval(approval.id)
        return notice
    }

    /**
     * Reloads the pending list. Both loops call this, so a lock keeps an older
     * snapshot from landing after a newer one.
     */
    suspend fun reloadAttention() = reloading.withLock {
        val items = api.pendingAttention().sortedByDescending { it.seq }
        // The first load only fills `seen`, so opening the app doesn't notify for everything already waiting.
        val announce = loadedOnce
        loadedOnce = true
        _state.update { it.copy(items = items, loaded = true, error = null) }
        for (item in items) noteArrival(item, announce)
    }

    suspend fun reloadApprovals() {
        val approvals = api.approvals()
        _state.update { it.copy(approvals = approvals) }
        for (approval in approvals) {
            if (seen.add("approval:${approval.id}")) {
                _arrivals.emit(Arrival("approval:${approval.id}", "Approval needed", approval.summary))
            }
        }
    }

    private suspend fun noteArrival(item: AttentionItem, announce: Boolean) {
        // Not marked seen, so the copy that settles it, or raises it again with new text, is announced.
        if (item.deciding || item.quiet) return
        if (seen.add(item.id) && announce) _arrivals.emit(Arrival(item.id, item.title, item.body))
    }

    private fun mergeItem(item: AttentionItem) {
        _state.update { s ->
            val rest = s.items.filterNot { it.id == item.id }
            val items = if (item.status == "pending") (rest + item).sortedByDescending { it.seq } else rest
            s.copy(items = items)
        }
    }

    private suspend fun attentionLoop() {
        while (scope.isActive) {
            try {
                reloadAttention()
                api.attentionStream().collect { item ->
                    if (item.status == "pending") noteArrival(item, announce = true)
                    mergeItem(item)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: UnauthorizedException) {
                onSignedOut()
                return
            } catch (e: Exception) {
                _state.update { it.copy(error = e.message ?: "Couldn't reach the server") }
            }
            delay(reconnectMs)
        }
    }

    private suspend fun eventsLoop() {
        reportingErrors { reloadApprovals() }
        events().collect { signal ->
            when (signal) {
                is EventsSignal.Event -> when (signal.event.kind) {
                    "approval.requested", "approval.answered" -> reportingErrors { reloadApprovals() }
                }
                EventsSignal.Lagged, EventsSignal.Reconnected -> {
                    reportingErrors { reloadApprovals() }
                    reportingErrors { reloadAttention() }
                }
                EventsSignal.SignedOut -> onSignedOut()
                // The socket gives up; the attention SSE stream still keeps the bell's items live.
                is EventsSignal.Refused -> _state.update {
                    it.copy(error = "Server approvals won't update live (the server refused the events socket: ${signal.code})")
                }
            }
        }
    }

    private suspend fun reportingErrors(block: suspend () -> Unit) {
        try {
            block()
        } catch (e: CancellationException) {
            throw e
        } catch (_: UnauthorizedException) {
            onSignedOut()
        } catch (e: Exception) {
            _state.update { it.copy(error = e.message ?: "Couldn't reach the server") }
        }
    }
}

package dev.yarvis.android.ui.chat

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.ChatApi
import dev.yarvis.android.api.ChatSession
import dev.yarvis.android.data.ChatTurns
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** A chat the user asked to delete. [error] is why the last try failed. */
data class ChatDeletion(val session: ChatSession, val busy: Boolean = false, val error: String? = null)

data class ChatListState(
    val sessions: List<ChatSession> = emptyList(),
    val loading: Boolean = true,
    val error: String? = null,
    val deletion: ChatDeletion? = null,
)

class ChatListViewModel(private val api: ChatApi, turns: ChatTurns, private val writes: CoroutineScope) : ViewModel() {
    private val _state = MutableStateFlow(ChatListState())
    val state: StateFlow<ChatListState> = _state.asStateFlow()

    /** Sessions with a turn still running, which may have been left mid-reply. */
    val replying: StateFlow<Set<String>> = turns.replying.stateIn(viewModelScope, SharingStarted.Eagerly, emptySet())

    private var load: Job? = null

    init {
        refresh()
    }

    /** A newer refresh replaces one still running, so an older answer can't land last. */
    fun refresh() {
        load?.cancel()
        _state.update { it.copy(loading = true, error = null) }
        load = viewModelScope.launch {
            try {
                val sessions = api.sessions()
                _state.update { it.copy(sessions = sessions, loading = false) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(loading = false, error = "Couldn't load chats: ${e.message}") }
            }
        }
    }

    /** Asks the user to confirm, since a deleted chat can't be brought back. */
    fun askToDelete(session: ChatSession) = _state.update { it.copy(deletion = ChatDeletion(session)) }

    fun cancelDelete() = _state.update { if (it.deletion?.busy == true) it else it.copy(deletion = null) }

    fun confirmDelete() {
        val deletion = _state.value.deletion ?: return
        if (deletion.busy) return
        _state.update { it.copy(deletion = deletion.copy(busy = true, error = null)) }
        writes.launch {
            try {
                api.deleteSession(deletion.session.id)
                _state.update { state ->
                    state.copy(sessions = state.sessions.filterNot { it.id == deletion.session.id }, deletion = null)
                }
                // Replaces a load that began before the delete, which could bring the chat back.
                refresh()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(deletion = deletion.copy(error = "Couldn't delete the chat: ${e.message}")) }
            }
        }
    }
}
